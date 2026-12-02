//! Clean stops through the registry, end to end with real terminals:
//!  - a command's run ends recorded as stopped, with the step that ended it;
//!  - a second stop does not shorten the grace period, Force stop does;
//!  - agents and plain terminals stop at once, with no grace period;
//!  - a close racing the child's own exit never deadlocks against a lock the
//!    exit report needs, and either order leaves the run's record closed.
//!
//! `sh` on Unix; `node` (skipped when missing) and `cmd` on Windows.

use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::coordination::Coordination;
use app_lib::projects::Projects;
use app_lib::records::{Records, Scope};
use app_lib::registry::{EventSink, GracefulStop, JsonEvent, RecordBinding, Registry};
use app_lib::workspace::Workspace;
use project_model::projects::ProjectStore;
use project_model::records::{RecordKind, Run, TailKind, TerminalRecord};
use project_model::workspace::WorkspaceStore;
use term_core::actor::ActorConfig;
use term_core::pty::PtySpec;
use term_core::status::ProcessStatus;
use term_core::stop::{Plan, StopControl, StopEnd};

#[derive(Default)]
struct MockSink {
    events: Mutex<Vec<JsonEvent>>,
}

impl EventSink for MockSink {
    fn send_binary(&self, _: Vec<u8>) {}
    fn emit_json(&self, event: JsonEvent) {
        self.events.lock().unwrap().push(event);
    }
}

fn spec(command: &str, args: &[&str]) -> PtySpec {
    PtySpec {
        command: command.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: None,
        env: Vec::new(),
        cols: 80,
        rows: 24,
        handoff: None,
        run_as: None,
    }
}

/// A program that prints `ready`, then stops cleanly on the interrupt.
#[cfg(not(windows))]
fn handles_the_interrupt() -> Option<PtySpec> {
    Some(spec(
        "sh",
        &[
            "-c",
            "trap 'echo bye; exit 0' INT; echo ready; while :; do sleep 0.1; done",
        ],
    ))
}

#[cfg(windows)]
fn handles_the_interrupt() -> Option<PtySpec> {
    has_node().then(|| {
        spec(
            "node",
            &[
                "-e",
                "process.on('SIGINT', () => { console.log('bye'); process.exit(0); }); console.log('ready'); setInterval(() => {}, 1000);",
            ],
        )
    })
}

/// A program that prints `ready` and ignores every request to stop.
#[cfg(not(windows))]
fn ignores_everything() -> Option<PtySpec> {
    Some(spec(
        "sh",
        &[
            "-c",
            "trap '' INT TERM HUP; echo ready; while :; do sleep 0.1; done",
        ],
    ))
}

#[cfg(windows)]
fn ignores_everything() -> Option<PtySpec> {
    has_node().then(|| {
        spec(
            "node",
            &[
                "-e",
                "process.on('SIGINT', () => {}); console.log('ready'); setInterval(() => {}, 1000);",
            ],
        )
    })
}

#[cfg(windows)]
fn has_node() -> bool {
    std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A child that exits by itself at once.
#[cfg(windows)]
fn exits_at_once() -> PtySpec {
    spec("cmd.exe", &["/c", "echo done"])
}

#[cfg(not(windows))]
fn exits_at_once() -> PtySpec {
    spec("sh", &["-c", "echo done"])
}

/// A child that stays until it is killed.
#[cfg(windows)]
fn lingering() -> PtySpec {
    spec(
        "powershell.exe",
        &["-NoProfile", "-Command", "Start-Sleep -Seconds 30"],
    )
}

#[cfg(not(windows))]
fn lingering() -> PtySpec {
    spec("sh", &["-c", "sleep 30"])
}

fn wait_until<T>(mut pred: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = pred() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting");
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct World {
    _dir: tempfile::TempDir,
    registry: Registry,
    records: Records,
    projects: Projects,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    store
        .add(dir.path().join("proj"), "proj".into(), None)
        .unwrap();
    let projects = Projects::with_store(store);
    let workspace = Workspace::with_store(WorkspaceStore::new(dir.path().join("workspace.json")));
    let records = Records::new(
        projects.clone(),
        workspace,
        Coordination::in_memory().unwrap(),
    );
    let registry = Registry::default();
    registry.set_run_recorder(Arc::new(records.clone()));
    World {
        _dir: dir,
        registry,
        records,
        projects,
    }
}

/// A recorded terminal for a new record, the way the app spawns one.
fn spawn(w: &World, record_id: &str, spec: PtySpec) -> u32 {
    w.records
        .add_terminal_record(
            Scope::Workspace,
            TerminalRecord {
                record_id: record_id.into(),
                name: "cmd".into(),
                shell_profile: None,
                cwd: None,
                last_run: None,
            },
        )
        .unwrap();
    let run_uuid = format!("{record_id}-run");
    w.records
        .begin_run(
            Scope::Workspace,
            RecordKind::Terminal,
            record_id,
            &Run::begin(run_uuid.clone(), 1, TailKind::Text),
        )
        .unwrap();
    w.registry
        .create_recorded_terminal(
            ActorConfig {
                spec,
                scrollback_lines: 1000,
                ..ActorConfig::default()
            },
            Arc::new(MockSink::default()),
            None,
            "cmd".into(),
            RecordBinding {
                record_id: record_id.into(),
                run_uuid,
            },
        )
        .expect("spawn")
}

fn wait_for_text(w: &World, id: u32, needle: &str) {
    let handle = w.registry.handle(id).expect("live terminal");
    wait_until(|| {
        handle
            .dump_text(100)
            .join("\n")
            .contains(needle)
            .then_some(())
    });
}

fn closed_run(w: &World, record_id: &str) -> Run {
    wait_until(|| {
        w.records
            .get(record_id)
            .and_then(|(_, r)| r.last_run)
            .filter(|run| !run.is_open())
    })
}

#[test]
fn a_clean_stop_records_the_run_stopped_with_the_step_that_ended_it() {
    let Some(spec) = handles_the_interrupt() else {
        eprintln!("no program to stop on this host; skipped");
        return;
    };
    let w = world();
    let id = spawn(&w, "c-clean", spec);
    w.registry.set_graceful_stop(id);
    wait_for_text(&w, id, "ready");

    let end = w
        .registry
        .close_gracefully(id, &Plan::native(), Arc::new(StopControl::new()));
    assert_eq!(end, GracefulStop::Ended(StopEnd::Interrupt));
    assert!(w.registry.handle(id).is_none(), "closed once it was over");

    let run = closed_run(&w, "c-clean");
    assert_eq!(run.status, ProcessStatus::Stopped);
    assert_eq!(run.stopped_by, Some(StopEnd::Interrupt));
    assert!(
        run.tail
            .iter()
            .any(|line| line.as_str().is_some_and(|s| s.contains("ready"))),
        "the tail holds the screen the stop left: {:?}",
        run.tail
    );
}

#[test]
fn a_second_stop_does_not_shorten_the_grace_and_force_stop_does() {
    let Some(spec) = ignores_everything() else {
        eprintln!("no program to stop on this host; skipped");
        return;
    };
    let w = world();
    let id = spawn(&w, "c-force", spec);
    w.registry.set_graceful_stop(id);
    wait_for_text(&w, id, "ready");

    let registry = w.registry.clone();
    let started = Instant::now();
    let first = std::thread::spawn(move || {
        registry.close_gracefully(id, &Plan::native(), Arc::new(StopControl::new()))
    });
    wait_until(|| w.registry.is_stopping(id).then_some(()));

    // The second stop is told one is under way, and changes nothing.
    let second = w
        .registry
        .close_gracefully(id, &Plan::native(), Arc::new(StopControl::new()));
    assert_eq!(second, GracefulStop::AlreadyStopping);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        w.registry.is_stopping(id) && !first.is_finished(),
        "a second stop cut the grace period short"
    );

    // Force stop does.
    assert!(w.registry.force_stop(id));
    let end = first.join().unwrap();
    assert_eq!(end, GracefulStop::Ended(StopEnd::Forced));
    assert!(
        started.elapsed() < Duration::from_millis(2900),
        "Force stop waited out the grace period: {:?}",
        started.elapsed()
    );
    assert_eq!(closed_run(&w, "c-force").stopped_by, Some(StopEnd::Forced));
}

/// The grace period is for commands only: an agent or a plain terminal
/// (an entry not marked as a command) is closed at once, even when its
/// program would ignore every request to stop.
#[test]
fn agents_and_plain_terminals_stop_at_once() {
    let Some(spec) = ignores_everything() else {
        eprintln!("no program to stop on this host; skipped");
        return;
    };
    let w = world();
    let id = spawn(&w, "t-plain", spec);
    wait_for_text(&w, id, "ready");
    let started = Instant::now();
    let end = w
        .registry
        .close_gracefully(id, &Plan::native(), Arc::new(StopControl::new()));
    assert_eq!(end, GracefulStop::Ended(StopEnd::NoGrace));
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "a plain terminal was given the grace period: {:?}",
        started.elapsed()
    );
    assert!(w.registry.handle(id).is_none());
    assert_eq!(closed_run(&w, "t-plain").status, ProcessStatus::Stopped);
}

/// Run `f` on its own thread; a deadlock fails the test instead of hanging
/// it.
fn within(limit: Duration, f: impl FnOnce() + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        f();
        let _ = tx.send(());
    });
    rx.recv_timeout(limit)
        .expect("deadlocked: the close waited on a lock it held itself");
}

/// A close made while holding the projects lock (the stop paths do), racing
/// the child's own exit, whose report needs that same lock. In both orders
/// the close returns and the record ends closed: `exited` when the exit came
/// first, `stopped` when the close did.
#[test]
fn a_stop_racing_an_exit_never_deadlocks_and_both_orders_leave_a_closed_record() {
    for round in 0..3 {
        // The exit first: the child is gone and its report is waiting on the
        // lock when the close joins the pump.
        let w = world();
        let record = format!("race-exit-{round}");
        let id = spawn(&w, &record, exits_at_once());
        let (registry, projects) = (w.registry.clone(), w.projects.clone());
        within(Duration::from_secs(20), move || {
            projects
                .store_access(|_| {
                    // The pump has seen the exit (the row reads it) ...
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while Instant::now() < deadline
                        && registry.list().iter().any(|row| {
                            row.id == id
                                && matches!(
                                    row.status,
                                    ProcessStatus::Starting | ProcessStatus::Running
                                )
                        })
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    // ... and has gone on to report it.
                    std::thread::sleep(Duration::from_millis(300));
                    registry.close(id);
                })
                .unwrap();
        });
        assert_eq!(closed_run(&w, &record).status, ProcessStatus::Exited);

        // The close first: the child is still running.
        let w = world();
        let record = format!("race-close-{round}");
        let id = spawn(&w, &record, lingering());
        let (registry, projects) = (w.registry.clone(), w.projects.clone());
        within(Duration::from_secs(20), move || {
            projects
                .store_access(|_| {
                    registry.close(id);
                })
                .unwrap();
        });
        assert_eq!(closed_run(&w, &record).status, ProcessStatus::Stopped);
    }

    // And with no ordering forced at all: short-lived children closed at
    // whatever point they reached.
    let w = world();
    for round in 0..15u64 {
        let record = format!("race-any-{round}");
        let id = spawn(&w, &record, exits_at_once());
        std::thread::sleep(Duration::from_millis(round * 7 % 60));
        let (registry, projects) = (w.registry.clone(), w.projects.clone());
        within(Duration::from_secs(20), move || {
            projects
                .store_access(|_| {
                    registry.close(id);
                })
                .unwrap();
        });
        let status = closed_run(&w, &record).status;
        assert!(
            matches!(status, ProcessStatus::Exited | ProcessStatus::Stopped),
            "round {round}: {status:?}"
        );
    }
}
