//! Adopt backend-spawned terminals:
//!  - the SWAPPABLE sink: replacing the sink delivers subsequent events to the
//!    NEW sink and triggers a FULL (the dock-window primitive);
//!  - attach-to-missing is a clean error; re-attach is idempotent;
//!  - the rich rail rows carry kind/binding facts for each spawn kind;
//!  - the `term://created` broadcast seam records every spawn kind (fake app
//!    handle, the `CreatedBroadcast` trait).
//!
//! Any fixture touching OS process semantics is cfg-gated (`sh` on unix,
//! `cmd` on Windows).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::agent_tools::{Runtime, ToolType, Transport};
use app_lib::agents::{AgentMeta, Bridge, NsPid};
use app_lib::registry::{
    emit_created, CommandOwner, CreatedBroadcast, CreatedEvent, EventSink, JsonEvent, Registry,
    TERM_CREATED,
};
use term_core::actor::ActorConfig;
use term_core::frame::FRAME_MAGIC;
use term_core::pty::PtySpec;

/// A sink that records whatever the pump pushes (the pump.rs MockSink).
#[derive(Default)]
struct MockSink {
    binary: Mutex<Vec<Vec<u8>>>,
    events: Mutex<Vec<JsonEvent>>,
}

impl EventSink for MockSink {
    fn send_binary(&self, bytes: Vec<u8>) {
        self.binary.lock().unwrap().push(bytes);
    }
    fn emit_json(&self, event: JsonEvent) {
        self.events.lock().unwrap().push(event);
    }
}

/// The test's created-broadcast: records what a real AppHandle would emit.
#[derive(Default)]
struct FakeCreated {
    events: Mutex<Vec<CreatedEvent>>,
}

impl CreatedBroadcast for FakeCreated {
    fn created(&self, event: &CreatedEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}

/// A child that prints `a`, pauses ~1s, then prints `b` — `sh` in the
/// container/CI, `cmd` on the Windows host.
#[cfg(not(windows))]
fn pausing_spec() -> PtySpec {
    PtySpec {
        command: "sh".into(),
        args: vec!["-c".into(), "printf a; sleep 1; printf b".into()],
        cwd: None,
        env: Vec::new(),
        cols: 20,
        rows: 5,
        handoff: None,
        run_as: None,
    }
}

#[cfg(windows)]
fn pausing_spec() -> PtySpec {
    // The pty CHILD must be the process that pauses. cmd compounds die under
    // the CreateProcessW quoting (3fbcc93 family) and the `py` LAUNCHER exits
    // immediately while real python runs as ITS child — either way the actor
    // finish_exits before the test can attach, which mimics a sink-swap
    // failure (seen 2026-09-01). powershell is one process and
    // waits out its own Start-Sleep.
    PtySpec {
        command: "powershell.exe".into(),
        args: vec![
            "-NoProfile".into(),
            "-Command".into(),
            "'a'; Start-Sleep -Seconds 3; 'b'".into(),
        ],
        cwd: None,
        env: Vec::new(),
        cols: 20,
        rows: 5,
        handoff: None,
        run_as: None,
    }
}

/// A short-lived child for plain-shell rows (prints nothing, exits quickly).
#[cfg(not(windows))]
fn spec() -> PtySpec {
    PtySpec {
        command: "sh".into(),
        args: vec!["-c".into(), "printf x".into()],
        cwd: None,
        env: Vec::new(),
        cols: 20,
        rows: 5,
        handoff: None,
        run_as: None,
    }
}

#[cfg(windows)]
fn spec() -> PtySpec {
    PtySpec {
        command: "cmd.exe".into(),
        args: vec!["/c".into(), "echo x".into()],
        cwd: None,
        env: Vec::new(),
        cols: 20,
        rows: 5,
        handoff: None,
        run_as: None,
    }
}

fn cfg() -> ActorConfig {
    ActorConfig {
        spec: spec(),
        scrollback_lines: 10_000,
        ..ActorConfig::default()
    }
}

/// Wait until a predicate over the recorded payloads holds.
fn wait_until<T>(mut pred: impl FnMut() -> Option<T>) -> T {
    // Generous: a cold shell start on a loaded Windows runner has taken
    // more than 15 s; a real hang still fails, only later.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(value) = pred() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pump output"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Seq number from the wire header: magic u8, version u8, seq u32 LE.
fn frame_seq(frame: &[u8]) -> u32 {
    assert_eq!(frame[0], FRAME_MAGIC, "wire frame magic");
    u32::from_le_bytes(frame[2..6].try_into().unwrap())
}

/// Frame kind byte (offset 6): 0 = FULL, 1 = DELTA.
fn frame_kind(frame: &[u8]) -> u8 {
    frame[6]
}

/// A non-docker agent meta (Runtime::Host needs no docker CLI).
fn agent_meta(project_id: Option<u32>) -> AgentMeta {
    AgentMeta {
        tool_id: 3,
        tool_type: ToolType::Custom,
        model: Some("m".into()),
        runtime: Runtime::Host,
        project_id,
        parent_process_id: None,
        spawned_at_ms: 0,
        spawn_uuid: "u47".into(),
        nspid: NsPid::Unresolved,
        container: None,
        bridge: Bridge::Ok,
        transport: Transport::Tty,
        awaiting_input: false,
        placed_instructions: false,
        run_as: None,
    }
}

/// Replacing the sink hands the stream to the NEW sink and the new subscriber
/// starts from a FULL frame (the `attach_terminal` contract / dock
/// primitive): a child that prints `a`, pauses, then prints `b` lets the
/// attach land between the two prompts deterministically.
#[test]
fn attach_swaps_sink_delivers_subsequent_events_and_triggers_a_full() {
    let registry = Registry::default();
    let sink_a = Arc::new(MockSink::default());
    let sink_b = Arc::new(MockSink::default());
    let id = registry
        .create_terminal(
            ActorConfig {
                spec: pausing_spec(),
                scrollback_lines: 10_000,
                ..ActorConfig::default()
            },
            sink_a.clone(),
            None,
            "swap".into(),
        )
        .expect("pty spawn");

    // Ack EVERY frame as it lands while scanning for 'a' — the ack gate
    // otherwise wedges this test: an early non-'a' damage frame left
    // un-acked holds the gate shut, the 'a' output coalesces unsent, and
    // the next frame the test sees is finish_exit's final Full (dead actor
    // by attach time). Seen 2026-09-01: acking only the frames
    // the test cared about was the original sin here.
    wait_until(|| {
        let bufs = sink_a.binary.lock().unwrap().clone();
        for b in &bufs {
            registry.handle(id).expect("handle").ack(frame_seq(b));
        }
        bufs.iter()
            .any(|b| b.windows(4).any(|w| w == [0x61, 0, 0, 0]))
            .then_some(())
    });
    // Swap sink_b in; the answer carries the terminal's row facts.
    let row = registry
        .attach_terminal(id, sink_b.clone())
        .expect("attach");
    assert_eq!(row.kind, "terminal");
    assert_eq!(row.base.name, "swap");
    assert!(row.project_id.is_none() && row.agent_tool_id.is_none());

    // The replacement sink's FIRST frame is a FULL (the forced resync).
    let b_first = wait_until(|| sink_b.binary.lock().unwrap().first().cloned());
    assert_eq!(
        frame_kind(&b_first),
        0,
        "replacement sink starts from a FULL frame"
    );
    // Counted once the new sink has its first frame, which proves the swap
    // took effect: a frame already on its way to the old sink when the swap
    // was asked for may still land there before that.
    let a_count = sink_a.binary.lock().unwrap().len();

    // The later 'b' output reaches the NEW sink, and the OLD one sees nothing
    // new after the swap. Every frame the new sink gets is acked as it lands,
    // for the reason above: the child may repaint (a cursor move, a line
    // break) before it prints 'b', and that frame left un-acked would hold
    // 'b' back for good.
    wait_until(|| {
        let bufs = sink_b.binary.lock().unwrap().clone();
        for b in &bufs {
            registry.handle(id).expect("handle").ack(frame_seq(b));
        }
        bufs.iter()
            .any(|b| b.windows(4).any(|w| w == [0x62, 0, 0, 0]))
            .then_some(())
    });
    assert_eq!(
        sink_a.binary.lock().unwrap().len(),
        a_count,
        "the old sink stops receiving frames after the swap"
    );

    registry.close(id);
}

/// Attaching to a missing id is a clear error, not a silent no-op; re-attach
/// on a live terminal is legal and idempotent.
#[test]
fn attach_to_a_missing_id_is_a_clean_error_and_re_attach_is_idempotent() {
    let registry = Registry::default();
    let err = registry
        .attach_terminal(42, Arc::new(MockSink::default()))
        .unwrap_err();
    assert!(
        err.contains("no such terminal"),
        "clear error naming the id, got: {err}"
    );

    let id = registry
        .create_terminal(cfg(), Arc::new(MockSink::default()), None, "t".into())
        .expect("pty spawn");
    let row1 = registry
        .attach_terminal(id, Arc::new(MockSink::default()))
        .expect("attach");
    let row2 = registry
        .attach_terminal(id, Arc::new(MockSink::default()))
        .expect("re-attach");
    assert_eq!(row1.base.id, id);
    assert_eq!(row2.base.id, id);
    registry.close(id);
}

/// `list_rows` (the reconcile/adoption source) carries the same kind/binding
/// facts the created broadcast does, for every spawn kind.
#[test]
fn rail_rows_carry_kind_and_binding_facts_for_each_spawn_kind() {
    let registry = Registry::default();
    // plain workspace terminal
    let plain = registry
        .create_terminal(cfg(), Arc::new(MockSink::default()), None, "plain".into())
        .expect("spawn");
    // a project's command
    let proc = registry
        .start_command(
            CommandOwner::Project(9),
            None,
            cfg(),
            Arc::new(MockSink::default()),
            None,
            "proc".into(),
            None,
            None,
        )
        .expect("spawn");
    // a workspace command: a command with no project, still never a terminal
    let ws = registry
        .start_command(
            CommandOwner::Workspace,
            None,
            cfg(),
            Arc::new(MockSink::default()),
            None,
            "ws".into(),
            None,
            None,
        )
        .expect("spawn");
    // a shell opened under a project stays a terminal
    let shell = registry
        .create_terminal(cfg(), Arc::new(MockSink::default()), None, "shell".into())
        .expect("spawn");
    registry.set_project_shell(shell, 9);
    // an agent (non-docker) bound to a project
    let aid = registry.reserve_id();
    registry
        .create_agent_terminal(
            cfg(),
            Arc::new(MockSink::default()),
            None,
            "agent".into(),
            aid,
            agent_meta(Some(4)),
            false,
            None,
        )
        .expect("agent spawn");

    let rows = registry.list_rows();
    let plain_row = rows.iter().find(|r| r.base.id == plain).expect("plain row");
    assert_eq!(plain_row.kind, "terminal");
    assert_eq!(plain_row.project_id, None);
    let proc_row = rows.iter().find(|r| r.base.id == proc).expect("proc row");
    assert_eq!(proc_row.kind, "process");
    assert_eq!(proc_row.project_id, Some(9));
    let ws_row = rows.iter().find(|r| r.base.id == ws).expect("ws row");
    assert_eq!(ws_row.kind, "process");
    assert_eq!(ws_row.project_id, None);
    let shell_row = rows.iter().find(|r| r.base.id == shell).expect("shell row");
    assert_eq!(shell_row.kind, "terminal");
    assert_eq!(shell_row.project_id, Some(9));
    let agent_row = rows.iter().find(|r| r.base.id == aid).expect("agent row");
    assert_eq!(agent_row.kind, "agent");
    assert_eq!(agent_row.project_id, Some(4));
    assert_eq!(agent_row.agent_tool_id, Some(3));

    registry.close(plain);
    registry.close(proc);
    registry.close(ws);
    registry.close(shell);
    registry.close(aid);
}

/// A command restarted into the id of its previous run (auto_restart, a
/// restart) is still its owner's command: the respawn never turns it into a
/// plain terminal row, for a project's command or the workspace's.
#[test]
fn a_restarted_command_is_still_a_command_in_the_rail_rows() {
    let registry = Registry::default();
    for owner in [CommandOwner::Project(5), CommandOwner::Workspace] {
        let first = registry
            .start_command(
                owner,
                None,
                cfg(),
                Arc::new(MockSink::default()),
                None,
                "cmd".into(),
                None,
                None,
            )
            .expect("spawn");
        let again = registry
            .start_command(
                owner,
                Some(first),
                cfg(),
                Arc::new(MockSink::default()),
                None,
                "cmd".into(),
                None,
                None,
            )
            .expect("respawn");
        assert_eq!(again, first, "the restart reuses the command's id");
        assert!(registry.is_command(again));
        let rows = registry.list_rows();
        let row = rows.iter().find(|r| r.base.id == again).expect("row");
        assert_eq!(row.kind, "process");
        let project = match owner {
            CommandOwner::Project(id) => Some(id),
            CommandOwner::Workspace => None,
        };
        assert_eq!(row.project_id, project);
        registry.close(again);
    }
}

/// The created-broadcast seam records every spawn kind with its binding facts
/// (a fake app handle; a real AppHandle cannot exist without Tauri).
#[test]
fn created_broadcast_records_every_spawn_kind() {
    let fake = FakeCreated::default();
    for (kind, project_id, tool_id) in [
        ("terminal", None, None),
        ("agent", Some(1), Some(7)),
        ("process", Some(2), None),
    ] {
        emit_created(
            &fake,
            CreatedEvent {
                term_id: 1,
                name: "x".into(),
                kind,
                parent_process_id: None,
                project_id,
                agent_tool_id: tool_id,
                run_as: None,
                record_id: None,
                last_run: None,
                record_kind: None,
            },
        );
    }
    assert_eq!(TERM_CREATED, "term://created");
    let events = fake.events.lock().unwrap().clone();
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].kind, "terminal");
    assert_eq!(events[0].project_id, None);
    assert_eq!(events[1].kind, "agent");
    assert_eq!(events[1].project_id, Some(1));
    assert_eq!(events[1].agent_tool_id, Some(7));
    assert_eq!(events[2].kind, "process");
    assert_eq!(events[2].project_id, Some(2));
    assert_eq!(events[2].agent_tool_id, None);
}
