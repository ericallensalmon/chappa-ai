//! Terminal registry + event pump. Owns every live terminal the
//! app spawned and the one thread that forwards each terminal's `TermEvent`s
//! to the frontend.
//!
//! Shape: `State<Registry>` = a mutex-protected `HashMap<TermId, Entry>`.
//! `TermId` is a monotonic u32. Each `Entry` holds the `TermHandle` (the only
//! way to drive the actor), the pump's join handle, and the metadata the
//! rail and the control surface read back out (status/cols/rows/seq).
//!
//! The pump is the only piece that touches the outside world per terminal.
//! It sits between the actor's `TermEvent` channel and an [`EventSink`] — the
//! 2-method trait that abstracts the Tauri Channel (binary frames) and the
//! global `term://*` event emit (JSON events). Tests implement the trait with
//! a mock, so the pump is unit-testable without a Tauri runtime.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use project_model::records::{
    RecordKind, Run, RunHead, Session, SessionSource, SummarySource, TailKind, TAIL_LINES,
};
use project_model::settings::Settings;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter};
use term_core::actor::{
    self, epoch_ms, spawn_actor, spawn_actor_nopty, ActorConfig, FrameKind, MarkKind, TermEvent,
    TermHandle,
};
use term_core::keys::KeyEvent;
use term_core::status::ProgramStatus;
use term_core::stop::{Plan, StopControl, StopEnd};

use crate::agent_json::JsonAgent;
use crate::caller::{AgentTokens, Caller};
use crate::delivery_hold::{DeliveryHolds, HoldGate};
use crate::launch_deny::LaunchFiles;
use crate::person_draft::{Drafts, Effect, Submits};
use crate::spawn_gate::{GatePass, GateRequest, SpawnGate, SpawnKind};
use term_core::frame::encode_frame;
use term_core::pty::PtySpec;
use term_core::status::{
    transition, ActivityLimiter, ProcessStatus, StatusEvent, TerminalSnapshot,
};

use crate::agents::{
    kill_container_side, remove_pid_file, AgentMeta, Bridge, CloseVerification, ContainerState,
    DockerCli, ProbeTarget, RealDocker, KILL_GRACE, SHUTDOWN_CAP, SHUTDOWN_PER_CONTAINER,
    TERM_GRACE,
};
use crate::stats::{StatsTarget, StatsWaker};

pub type TermId = u32;

/// Scrollback every spawn path uses unless the caller asks for another size
/// (only `create_terminal`'s optional argument ever does).
pub const DEFAULT_SCROLLBACK_LINES: usize = 10_000;

/// The ONE place an [`ActorConfig`] is assembled. Every spawn path — the
/// interactive `create_terminal` command, project processes, the control
/// surface's `POST /processes`, source actions, workspace commands — must
/// agree on the scrollback size and on the per-actor controls seeded at spawn
/// time (both live-settable actor controls are also seeded at SPAWN).
pub fn actor_config(
    spec: PtySpec,
    scrollback_lines: Option<usize>,
    settings: &Settings,
) -> ActorConfig {
    ActorConfig {
        spec,
        scrollback_lines: scrollback_lines.unwrap_or(DEFAULT_SCROLLBACK_LINES),
        synthetic_prompt_marks: settings.synthetic_prompt_marks,
        wheel_speed: settings.scroll_wheel_speed,
        session_matcher: None,
        theme: crate::appearance::terminal_theme(),
    }
}

/// The `term://session` event name: a run learned (or changed) the provider
/// session it is having. Carries `{term_id, record_id, run_uuid, session}`.
pub const TERM_SESSION: &str = "term://session";

/// The `term://summary` event name: a run's summary was posted (or
/// replaced). Carries `{term_id, record_id, run_uuid, summary,
/// summary_source}`.
pub const TERM_SUMMARY: &str = "term://summary";

/// The `term://program_status` event name: the running program reported
/// what it is doing (`OSC 777;status;<state>`). Carries `{term_id,
/// status}`. Only a change is broadcast; the row's status is cleared when
/// the run exits (the webview drops it with the dead status).
pub const TERM_PROGRAM_STATUS: &str = "term://program_status";

/// Called by the pump when a terminal's child exits: `(term_id, exit_code,
/// success)`. The project runner uses this to drive `auto_restart`
/// on its processes; plain shells leave it `None`.
pub type ExitHandler = Arc<dyn Fn(TermId, Option<i32>, bool) + Send + Sync>;

/// How long a clean stop of a pane that stays waits, once nothing is left
/// running, for the pane's own reader to see the child's exit.
const EXIT_SEEN_WAIT: Duration = Duration::from_secs(2);

/// One outbound JSON event. `event` is the wire kind (`term://title`, …) and
/// also the Tauri global event name the frontend listens on; `seq` is the
/// per-terminal monotonic stream position (frames included), so a listener
/// can order an event against the frames around it.
#[derive(Debug, Clone, Serialize)]
pub struct JsonEvent {
    pub event: &'static str,
    pub term_id: TermId,
    pub seq: u64,
    #[serde(flatten)]
    pub data: serde_json::Map<String, serde_json::Value>,
}

/// The 2-method sink the pump writes through. [`ChannelSink`] maps it onto
/// real IPC; tests use a mock.
pub trait EventSink: Send + Sync + 'static {
    /// Binary frame bytes (`encode_frame` output) → the frontend channel.
    fn send_binary(&self, bytes: Vec<u8>);
    /// JSON event → the app-wide `term://*` event.
    fn emit_json(&self, event: JsonEvent);
}

/// The real sink: binary frames over the per-terminal `frames` Channel, JSON
/// events emitted app-wide under their `term://…` name. Built inside a
/// command, where the AppHandle and the Channel are both available.
pub struct ChannelSink {
    frames: Channel<InvokeResponseBody>,
    app: AppHandle,
}

impl ChannelSink {
    pub fn new(frames: Channel<InvokeResponseBody>, app: AppHandle) -> Self {
        Self { frames, app }
    }
}

impl EventSink for ChannelSink {
    fn send_binary(&self, bytes: Vec<u8>) {
        let _ = self.frames.send(InvokeResponseBody::Raw(bytes));
    }

    fn emit_json(&self, event: JsonEvent) {
        let _ = self.app.emit(event.event, &event);
    }
}

/// Sink for a terminal no webview channel is attached to (agent and
/// control-surface spawns, tests): frames and events go nowhere, and readers
/// take the screen text through `TermHandle::dump_text` instead.
pub struct NullSink;

impl EventSink for NullSink {
    fn send_binary(&self, _bytes: Vec<u8>) {}
    fn emit_json(&self, _event: JsonEvent) {}
}

/// One `send_input` / `send_bytes` delivery record: the
/// audit trail that answers "did my send land" without screen-scraping.
/// `text` is the UTF-8 form for text sends and the lossy rendering for raw
/// byte sends; `bytes_len` is always the exact payload size written.
#[derive(Debug, Clone, Serialize)]
pub struct InputRecord {
    /// Unix-epoch ms at the write.
    pub ts: u64,
    pub bytes_len: usize,
    pub text: String,
    pub submit: bool,
    /// Who caused the input when it was not the user at the keyboard or an
    /// unattributed control call: `source:<id>` for a launch or call a
    /// source action made. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// How the text reached the program when not through the pty:
    /// `argv` (a first prompt passed on the command line) or `launch` (the
    /// spawn itself, recorded for attribution; `bytes_len` is 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

/// Bound on the per-process input journal ("last 100").
pub const INPUT_JOURNAL_CAP: usize = 100;

/// One process row for the control surface: the rail
/// snapshot fields plus byte-stream liveness straight off the actor's
/// `IoCounters`. `has_output == false` = still booting; `child_alive == false`
/// = the child is gone (exit observed) even if the row still says running
/// for a beat.
///
/// STATS HOOK: when process stats land, `cpu_pct` / `mem_bytes` /
/// `subproc_count` ride along HERE (optional fields, `null` until the first
/// poll) — the control surface is the only consumer that needs them
/// serialized, and the route table below already documents the slot. Not
/// implemented.
#[derive(Debug, Clone, Serialize)]
pub struct ControlSnapshot {
    /// The rail row (`id, name, status, exit_code, cols, rows, seq`),
    /// built by the SAME `Entry` → [`TerminalSnapshot`] helper `Registry::list`
    /// uses, and flattened so the two listings can never disagree about a
    /// shared field. The wire shape is byte-identical to the hand-copied
    /// struct it replaced — same keys, same order (flatten emits the base
    /// fields where the field is declared), same lowercase status strings —
    /// the wire shape `CONTROL_API.md` documents.
    #[serde(flatten)]
    pub base: TerminalSnapshot,
    /// Monotonic count of pty bytes the reader delivered (byte flow, not
    /// render). The `send_input` receipt's `seq_before`/`seq_after`.
    pub output_bytes: u64,
    /// Unix-epoch ms of the last pty byte; `null` while booting.
    pub last_output_at: Option<u64>,
    pub has_output: bool,
    pub child_alive: bool,
    /// `"shell"` or `"agent"`.
    pub kind: &'static str,
    /// The agent block (tool, model, runtime, container, bridge,
    /// close verification) — `null` for plain terminals.
    pub agent: Option<AgentMeta>,
    /// The STABLE identity of this spawn. Numeric ids restart
    /// at 1 on every launch, so anything that outlives the process table (a
    /// persisted timer target) must pin the uuid and treat a mismatch as
    /// "process gone" rather than re-binding to whatever reused the number.
    /// An agent's uuid is its `CHAPPA_AI_SPAWN_UUID`.
    pub uuid: String,
    /// The project that owns this process (a project process or an agent
    /// spawned into a project); `null` for a bare terminal.
    pub project_id: Option<u32>,
    /// The spawn's `close_on_exit` lifecycle flag, read-only — lets
    /// an orchestrator see which rows will self-reap when their child exits.
    /// `agent.parent_process_id` (the spawner) rides on the `agent` block, so
    /// the `/processes` row exposes both nesting facts.
    pub close_on_exit: bool,
    /// The durable record this row belongs to, `null` for a record-less
    /// (ephemeral) row. A stopped row with a record id can be started again.
    pub record_id: Option<String>,
    /// The current run minus its tail (the tail is fetched through the
    /// records routes); `null` for an ephemeral row.
    pub last_run: Option<RunHead>,
    /// What the running program last reported about itself
    /// (`OSC 777;status`: working | blocked | done | failed | idle), `null`
    /// when it never did or the run ended. `blocked` holds timer and
    /// queued-prompt deliveries the way the ready gate's quiet window does.
    pub program_status: Option<ProgramStatus>,
}

/// Whose command a terminal runs ([`Registry::start_command`]): a project's
/// (the entry is attributed to it) or the workspace's (no project).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandOwner {
    Project(u32),
    Workspace,
}

/// Which durable record a spawn belongs to, and which run it is. Passed INTO
/// the spawn so the binding exists before the pump can observe an exit (a
/// command that exits instantly must still land on its record), and so the
/// run's uuid is the one the caller already wrote to the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordBinding {
    pub record_id: String,
    pub run_uuid: String,
}

/// The facts of a finished run, captured by the pump at exit: the outcome
/// plus the automatic tail — the last [`TAIL_LINES`] screen lines, or for a
/// json-transport agent the last [`TAIL_LINES`] typed events.
#[derive(Debug, Clone, PartialEq)]
pub struct RunExit {
    pub ended_at_ms: u64,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub tail_kind: TailKind,
    pub tail: Vec<Value>,
}

/// The end of a run that was stopped cleanly ([`Registry::close_gracefully`]):
/// which step ended it, the exit the root reported if it was seen, and the
/// screen as the stop left it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStop {
    pub ended_at_ms: u64,
    pub end: StopEnd,
    pub exit_code: Option<i32>,
    pub success: Option<bool>,
    pub tail: Vec<Value>,
}

/// How [`Registry::close_gracefully`] went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GracefulStop {
    /// Stopped and closed; the step that ended it.
    Ended(StopEnd),
    /// A stop of this entry is already under way; nothing changed.
    AlreadyStopping,
    /// No such entry.
    Unknown,
}

/// What a clean stop begun by [`Registry::stop_terminal`] does with the
/// entry once nothing its run started is left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterStop {
    /// Close it: the person (or a caller) closed the pane.
    Close,
    /// Keep it, showing how its run ended, like a stopped command's: the
    /// run was stopped or its job cancelled, nobody asked for the pane to go.
    Keep,
}

/// How [`Registry::stop_terminal`] answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopTerminal {
    /// A clean stop is under way (begun now, or already); the entry closes,
    /// or stays showing its end, once it is over.
    Stopping,
    /// Closed at once: the entry takes no clean stop.
    Closed,
    /// No such entry.
    Unknown,
}

/// What a clean stop found when it began ([`Registry::close_gracefully`]).
enum Begin {
    Unknown,
    AlreadyStopping,
    /// The entry takes no clean stop: close it now.
    Now,
    Begun(Begun),
}

struct Begun {
    handle: TermHandle,
    /// The run the stop records; `None` when its exit was recorded already.
    binding: Option<RecordBinding>,
    /// The child was still running when the stop began.
    alive: bool,
}

/// Where a record-bound entry reports its run's end. Set once at app setup
/// to the records service; tests record into a fake. Both calls carry the
/// run uuid so the receiver can drop a fact for a run the record has since
/// left behind.
pub trait RunRecorder: Send + Sync + 'static {
    /// A clean stop ended the run (its exit, if any, was held back for
    /// this): it is recorded as stopped, with the step that ended it.
    fn run_stop_ended(&self, record_id: &str, run_uuid: &str, stop: RunStop);
    /// The child exited (tail captured). Called BEFORE the exit handler,
    /// which may respawn into the same terminal id, on a thread of its own
    /// (never the pump's: it may wait on a lock a closer holds).
    fn run_exited(&self, record_id: &str, run_uuid: &str, exit: RunExit);
    /// The row was closed before any exit was observed.
    fn run_stopped(&self, record_id: &str, run_uuid: &str, ended_at_ms: u64);
    /// The run named the provider session it is having (a later sighting
    /// replaces an earlier one). Same run-uuid rule as every other late fact.
    fn run_session(&self, record_id: &str, run_uuid: &str, session: Session);
    /// The process posted a summary of the run (a later post replaces an
    /// earlier one). Same run-uuid rule as every other late fact.
    fn run_summary(&self, record_id: &str, run_uuid: &str, text: &str, source: SummarySource);
    /// The row's last title (status symbols already taken off), reported
    /// just before the run's end so the stopped row keeps it. A recorder
    /// that does not name rows ignores it.
    fn run_title(&self, _record_id: &str, _run_uuid: &str, _title: &str) {}
}

/// What became of a posted run summary ([`Registry::record_summary`]).
#[derive(Debug, Clone, PartialEq)]
pub enum SummaryOutcome {
    /// No such terminal.
    Unknown,
    /// The terminal's run already ended: a finished run is not edited after
    /// the fact.
    Ended,
    /// Stored on the live row (and, with a binding, on the record's run).
    /// `changed` is false for a repeat of the same text.
    Stored {
        binding: Option<RecordBinding>,
        changed: bool,
    },
}

/// The byte-stream liveness of one entry, read for many ids under ONE
/// registry lock ([`Registry::liveness_many`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRow {
    pub uuid: String,
    pub name: String,
    pub project_id: Option<u32>,
    pub child_alive: bool,
    pub last_output_at: Option<u64>,
    pub output_bytes: u64,
}

/// The app-wide `term://created` broadcast. Emitted by every
/// successful spawn PATH (never from inside `Registry::create_terminal*`
/// itself — tests create through the registry directly and stay out of the
/// rail). The webview adopts an id it does not know into a rail row from this.
pub const TERM_CREATED: &str = "term://created";

/// One `term://created` payload. `kind` is `terminal | agent | process`; the
/// binding facts (`project_id`, `agent_tool_id`) let the frontend drop the
/// row into the right rail section without a second round-trip.
#[derive(Debug, Clone, Serialize)]
pub struct CreatedEvent {
    pub term_id: TermId,
    pub name: String,
    pub kind: &'static str,
    pub project_id: Option<u32>,
    pub agent_tool_id: Option<u32>,
    /// The local account an agent row's CLI runs as; absent for the person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_as: Option<String>,
    /// The creating process's registry id — what the rail nests this
    /// row under (the child of a spawned agent). `None` for a root.
    pub parent_process_id: Option<TermId>,
    /// The record this spawn belongs to — a webview that already shows the
    /// record as a stopped row binds the new terminal to it instead of
    /// adding a second row. `None` for an ephemeral spawn.
    pub record_id: Option<String>,
    pub last_run: Option<RunHead>,
    /// The record's kind when the row kind alone does not say it: a source
    /// job's pane is a `terminal` row whose record is a `job` (no start
    /// again, its own card). Absent for every other spawn.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_kind: Option<RecordKind>,
}

/// The `term://created` broadcast seam. The real impl forwards to
/// the Tauri app handle; tests use a recording fake — the "fake app handle
/// seam", the same injection discipline as
/// `FakeDocker`/`FakeControlServer` elsewhere.
pub trait CreatedBroadcast: Send + Sync + 'static {
    fn created(&self, event: &CreatedEvent);
}

/// The real broadcast: `term://created` via the tauri `Emitter` on the app
/// handle. The webview listens on this to adopt backend-spawned terminals
/// (MCP/control `spawn_terminal`, `spawn_agent`, project processes +
/// auto-restarts).
pub struct AppCreatedBroadcast(pub AppHandle);

impl CreatedBroadcast for AppCreatedBroadcast {
    fn created(&self, event: &CreatedEvent) {
        let _ = self.0.emit(TERM_CREATED, event);
    }
}

/// Fire `term://created` through a [`CreatedBroadcast`]. A thin convenience
/// so call sites read "emit_created(...)" instead of the raw trait call;
/// the trait object is what makes the spawn paths unit-testable without a
/// Tauri runtime.
pub fn emit_created(broadcast: &dyn CreatedBroadcast, event: CreatedEvent) {
    broadcast.created(&event);
}

/// The app-wide `term://closed` broadcast — the mirror of
/// `term://created`, emitted by [`Registry::close`] for EVERY close (the
/// frontend's ×, control/MCP `close_terminal`, project stop, `close_on_exit`).
/// This is the gap that lets an MCP-side `close_terminal` leave a STALE rail
/// row today; the frontend drops the row off this event.
pub const TERM_CLOSED: &str = "term://closed";

/// The `reason` vocabulary for a [`ClosedEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    /// A manual/ordinary close: the frontend ×, control/MCP `close_terminal`,
    /// project stop, respawn, shutdown.
    Closed,
    /// The entry closed itself because its child process exited with
    /// the spawn's `close_on_exit` flag set.
    CloseOnExit,
}

impl CloseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            CloseReason::Closed => "closed",
            CloseReason::CloseOnExit => "close_on_exit",
        }
    }
}

/// One `term://closed` payload: `{term_id, reason: "closed" | "close_on_exit"}`.
#[derive(Debug, Clone, Serialize)]
pub struct ClosedEvent {
    pub term_id: TermId,
    pub reason: &'static str,
}

/// The `term://closed` broadcast seam — the created seam's mirror
/// (real impl forwards to the Tauri app handle; tests use a recording fake).
pub trait ClosedBroadcast: Send + Sync + 'static {
    fn closed(&self, event: &ClosedEvent);
    /// A clean stop of a running entry began; `term://closed` follows once
    /// it is over, or `term://stopped` when the entry stays.
    fn stopping(&self, _event: &StoppingEvent) {}
    /// A clean stop of an entry that stays ([`AfterStop::Keep`]) is over.
    fn stopped(&self, _event: &StoppingEvent) {}
}

/// The app-wide `term://stopping` broadcast: a row's run is being stopped
/// cleanly (it reads "Stopping…" until its `term://closed`, or its
/// `term://stopped` when the pane stays).
pub const TERM_STOPPING: &str = "term://stopping";

/// The app-wide `term://stopped` broadcast: the clean stop of a row that
/// stays open is over (it shows how its run ended).
pub const TERM_STOPPED: &str = "term://stopped";

/// One `term://stopping` payload.
#[derive(Debug, Clone, Serialize)]
pub struct StoppingEvent {
    pub term_id: TermId,
}

/// The real `term://closed` broadcast via the tauri `Emitter`.
pub struct AppClosedBroadcast(pub AppHandle);

impl ClosedBroadcast for AppClosedBroadcast {
    fn closed(&self, event: &ClosedEvent) {
        let _ = self.0.emit(TERM_CLOSED, event);
    }

    fn stopping(&self, event: &StoppingEvent) {
        let _ = self.0.emit(TERM_STOPPING, event);
    }

    fn stopped(&self, event: &StoppingEvent) {
        let _ = self.0.emit(TERM_STOPPED, event);
    }
}

/// A no-op `term://closed` seam: the default registry's, until the app
/// installs the real one (tests with no Tauri runtime keep it).
pub struct NullClosedBroadcast;

impl ClosedBroadcast for NullClosedBroadcast {
    fn closed(&self, _: &ClosedEvent) {}
}

/// Fire `term://closed` through a [`ClosedBroadcast`] (the [`emit_created`]
/// mirror).
pub fn emit_closed(broadcast: &dyn ClosedBroadcast, event: ClosedEvent) {
    broadcast.closed(&event);
}

/// The RICH rail row the frontend reconciles/adopts from. `base` is
/// the exact `TerminalSnapshot` (so the flattened wire shape of the shared
/// fields is byte-identical to `Registry::list`), plus the kind/binding facts
/// the frontend needs to place a row. `attach_terminal` answers the same
/// shape. The remedy, in one sentence: this is the primitive the
/// dock window builds on — the frames channel of an EXISTING terminal is
/// hand-off-able to any webview, not only the one that spawned it.
#[derive(Debug, Clone, Serialize)]
pub struct RailRow {
    #[serde(flatten)]
    pub base: TerminalSnapshot,
    /// `"terminal" | "agent" | "process"` — the created-event vocabulary.
    pub kind: &'static str,
    pub project_id: Option<u32>,
    pub agent_tool_id: Option<u32>,
    /// The local account an agent row's CLI runs as; absent for the person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_as: Option<String>,
    /// Mirror of the created-event/agent parent — the rail nests this
    /// row under whichever live row has this id (a spawned agent's child).
    pub parent_process_id: Option<TermId>,
    /// The record this row belongs to and its current run (minus the tail);
    /// both `None` for an ephemeral row.
    pub record_id: Option<String>,
    pub last_run: Option<RunHead>,
    /// What the running program last reported about itself
    /// (`OSC 777;status`), `None` when it never did or the run ended.
    pub program_status: Option<ProgramStatus>,
    /// A clean stop of the row's run is under way (`term://stopping`).
    pub stopping: bool,
}

/// The registry's projection of one agent for the pure guards:
/// busy counting per tool / per container, and the delete refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub id: TermId,
    pub name: String,
    pub tool_id: u32,
    pub container: Option<String>,
    pub child_alive: bool,
    pub last_output_at: Option<u64>,
    /// Unix ms at spawn: a child inside the busy window counts as busy
    /// before its first byte.
    pub spawned_at_ms: u64,
    /// The spawn uuid (the identity the reaper matches container
    /// markers against — a live row's uuid is never an orphan). Missing here,
    /// the sweep could not tell a LIVE row from an orphan.
    pub spawn_uuid: String,
}

/// What a close reports. `verification` is `None` for a plain
/// terminal — only docker-exec agents have a container-side process to
/// verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseOutcome {
    pub verification: Option<CloseVerification>,
}

/// One live terminal: the actor handle, the pump thread, and the metadata the
/// shell layer reads back out.
struct Entry {
    handle: TermHandle,
    event_pump: Option<JoinHandle<()>>,
    name: String,
    status: ProcessStatus,
    exit_code: Option<i32>,
    cols: u16,
    rows: u16,
    /// Sequence number of the last binary frame pushed (listed as `seq`).
    seq: u32,
    /// OS pid of the pty child — the root of the stats tree walk. `None`
    /// for a no-pty actor (the headless test path).
    pid: Option<u32>,
    /// Fired by the pump on child exit (auto_restart hook).
    on_exit: Option<ExitHandler>,
    /// The bounded delivery audit for `send_input` / `send_bytes`.
    input_journal: VecDeque<InputRecord>,
    /// Set for agent spawns (`kind: "agent"`).
    agent: Option<AgentMeta>,
    /// Random per spawn (the agent's spawn uuid for agents).
    uuid: String,
    /// The owning project: a project's command ([`Registry::start_command`])
    /// or a shell opened under it ([`Registry::set_project_shell`]); agents
    /// carry theirs in `agent`.
    project_id: Option<u32>,
    /// The entry runs a command ([`Registry::start_command`]): its row is the
    /// command's card, never a terminal row, whoever lists it and whenever.
    command: bool,
    /// The SHARED sink state the pump reads on every event, so a
    /// mid-life swap ([`Registry::attach_terminal`]) takes effect for the very
    /// next event the actor emits. This is the dock-window primitive:
    /// the frames channel of a terminal is a hand-off, not a birthright.
    sink: Arc<Mutex<Arc<dyn EventSink>>>,
    /// True from an attach until the actor's forced
    /// FULL flows — a delta emitted between the swap and the actor handling
    /// `request_full` would otherwise race ahead of the FULL onto the fresh
    /// subscriber's EMPTY decoder. The pump holds BINARY delivery while set;
    /// registry state (seq, status) still advances.
    sink_awaiting_full: Arc<AtomicBool>,
    /// The spawn's `close_on_exit` lifecycle instruction — when the
    /// child EXITS, the pump closes this entry through the same path
    /// `close_terminal` uses. Stored HERE (not on `AgentMeta`: it is a
    /// lifecycle instruction, not an agent fact), surfaced read-only on the
    /// `/processes` row.
    close_on_exit: bool,
    /// The durable record this entry runs for (`uuid` is then the run's
    /// uuid). `None` for an ephemeral row: a control `spawn_terminal`, or a
    /// spawn that opted out.
    record: Option<String>,
    /// The run's timeline for the live row's `last_run` head.
    started_at_ms: u64,
    ended_at_ms: Option<u64>,
    success: Option<bool>,
    /// The provider session this run is having, as last learned — the live
    /// row's `last_run.session`. Seeded with the resume origin when the
    /// spawn was a resume.
    session: Option<Session>,
    /// The run's summary as last posted — the live row's `last_run.summary`.
    summary: Option<(String, SummarySource)>,
    /// The program's last title with its status symbols taken off (see
    /// [`crate::row_title`]); what the run records as its title when it
    /// ends. `None` until the program sets one.
    title: Option<String>,
    /// What the program last reported about itself (`OSC 777;status`).
    /// Cleared at exit; a new run is a new entry, so it starts empty.
    program_status: Option<ProgramStatus>,
    /// The folder the child was started in (`None` = the home directory):
    /// what data safety judges an agent's deliveries by.
    cwd: Option<PathBuf>,
    /// The row that spawned this one with its own agent token (its
    /// authority reaches this row), `None` for anything the person started.
    spawned_by: Option<TermId>,
    /// A command or a source job's pane: a stop gives it the grace period of
    /// this plan to clean up ([`Registry::close_gracefully`]). Agents and
    /// plain terminals stop at once, so they never get one.
    stop_plan: Option<Plan>,
    /// The clean stop under way, if any: what Force stop cuts short.
    stop: Option<Arc<StopControl>>,
    /// Shared with the pump. While a stop is under way an exit is the stop's
    /// to report: the pump fires no exit hook and records no exit, and the
    /// stop records the run as stopped, with the step that ended it.
    stopping: Arc<AtomicBool>,
}

struct Inner {
    entries: HashMap<TermId, Entry>,
    next_id: TermId,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            next_id: 1,
        }
    }
}

/// Clonable app state (managed by Tauri). Commands borrow it via `State`; the
/// control server and the background threads keep their own clones.
#[derive(Clone)]
pub struct Registry {
    inner: Arc<Mutex<Inner>>,
    /// Released when a terminal is created, so the stats poller can
    /// park (cost nothing at all) while there is nothing to sample.
    waker: Arc<StatsWaker>,
    /// Released when a docker-exec agent is spawned, so the bridge
    /// probe can park while there is nothing to inspect.
    bridge_waker: Arc<StatsWaker>,
    /// The ONE docker seam — real CLI in the app, a scripted fake
    /// in tests. Every close/probe/stats call goes through it.
    docker: Arc<dyn DockerCli>,
    /// Held by an agent spawn from its busy-guard check until its
    /// entry exists, so two spawns can never both pass a `max_busy` limit
    /// off the same "0 busy" reading. Separate from `inner` on purpose — the
    /// spawn talks to docker and the pty while holding it.
    spawn_guard: Arc<Mutex<()>>,
    /// The json-transport agents (piped child + event ring)
    /// keyed by their entry id. Separate from `inner` so a send/receipt wait
    /// never holds the registry lock; `close` / `shutdown_all` kill them
    /// before the fronting actor goes.
    json_agents: Arc<Mutex<HashMap<TermId, Arc<JsonAgent>>>>,
    /// The `term://closed` broadcast seam, set once at app setup to
    /// the real app handle (so EVERY close — including the backend-initiated
    /// `close_on_exit` and MCP `close_terminal` — reaches the webview). Tests
    /// swap in a recording fake; the default ([`NullClosedBroadcast`]) stays
    /// silent so test closes emit nothing.
    closed_broadcast: Arc<Mutex<Arc<dyn ClosedBroadcast>>>,
    /// Where record-bound entries report their runs' ends (set once at app
    /// setup to the records service). `None` = nothing is recorded, which is
    /// what most tests want.
    run_recorder: Arc<Mutex<Option<Arc<dyn RunRecorder>>>>,
    /// Deliveries from the control surface and timers held back from an
    /// agent until it is safe to make them ([`crate::delivery_hold`]).
    holds: DeliveryHolds,
    /// Whether each pane's line holds text the person typed and has not
    /// sent ([`crate::person_draft`]). Kept off `inner`: it changes on the
    /// keystroke path, which must not wait on the registry lock.
    drafts: Drafts,
    /// The prompts each pane's program reported accepting.
    submits: Submits,
    /// The live agent tokens, one per row an agent token was minted for;
    /// revoked when that row exits or closes.
    tokens: AgentTokens,
    /// The settings file each launched agent CLI was given its deny rules
    /// in, removed when that row exits or closes.
    launch_files: LaunchFiles,
    /// Each contained agent's sockets, gateway and containers, ended when
    /// its row exits or closes.
    contained: crate::contained::Sessions,
    /// The launch gate the spawn path runs when a spawn arrives without a
    /// pass (set once at app setup; see [`crate::spawn_gate`]).
    spawn_gate: Arc<Mutex<Option<Arc<dyn SpawnGate>>>>,
    /// Where this run's control surface answers (`http://ip:port`), once it
    /// is serving: handed to every row given an agent token, beside it.
    control_url: Arc<Mutex<Option<String>>>,
    /// The folder a workspace agent starts in when the person names none
    /// (set once at app setup; see [`crate::start_folder`]).
    agent_scratch: Arc<Mutex<Option<PathBuf>>>,
}

/// Who a spawn is for and what the launch gate said about it.
#[derive(Debug, Clone, Default)]
pub struct Origin {
    pub caller: Caller,
    pub pass: Option<GatePass>,
}

impl Origin {
    /// The person (or the app itself), no pass: a terminal starts as asked.
    pub fn person() -> Self {
        Self::default()
    }

    pub fn with_pass(caller: Caller, pass: GatePass) -> Self {
        Self {
            caller,
            pass: Some(pass),
        }
    }
}

impl Default for Registry {
    fn default() -> Self {
        Self::with_docker(Arc::new(RealDocker))
    }
}

impl Registry {
    /// A registry over an explicit docker seam (tests: `FakeDocker`).
    pub fn with_docker(docker: Arc<dyn DockerCli>) -> Self {
        Self {
            inner: Arc::default(),
            waker: Arc::default(),
            bridge_waker: Arc::default(),
            docker,
            spawn_guard: Arc::default(),
            json_agents: Arc::default(),
            closed_broadcast: Arc::new(Mutex::new(
                Arc::new(NullClosedBroadcast) as Arc<dyn ClosedBroadcast>
            )),
            run_recorder: Arc::default(),
            holds: DeliveryHolds::default(),
            drafts: Drafts::default(),
            submits: Submits::default(),
            tokens: AgentTokens::default(),
            launch_files: LaunchFiles::default(),
            contained: crate::contained::Sessions::default(),
            spawn_gate: Arc::default(),
            control_url: Arc::default(),
            agent_scratch: Arc::default(),
        }
    }

    // ---- caller identity ------------------------------------------------------

    /// The live agent tokens.
    pub fn tokens(&self) -> &AgentTokens {
        &self.tokens
    }

    /// Record where the control surface answers (see [`Self::control_url`]).
    pub fn set_control_url(&self, url: String) {
        *self.control_url.lock().unwrap_or_else(|e| e.into_inner()) = Some(url);
    }

    /// Where the control surface answers, `None` while it is not serving.
    /// An agent is told this in `CHAPPA_AI_CONTROL_URL` beside its token: an
    /// agent running as another user, or in a sandbox, cannot read the
    /// person's endpoint file, and the token alone does not say where to
    /// send it.
    pub fn control_url(&self) -> Option<String> {
        self.control_url
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The launch files of live agent rows ([`crate::launch_deny`]).
    pub fn launch_files(&self) -> &LaunchFiles {
        &self.launch_files
    }

    /// The contained agents' running sessions.
    pub fn contained(&self) -> &crate::contained::Sessions {
        &self.contained
    }

    /// Set the workspace agents' scratch folder ([`crate::start_folder`]).
    pub fn set_agent_scratch(&self, dir: PathBuf) {
        *self.agent_scratch.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    }

    /// The workspace agents' scratch folder, `None` until the app set one.
    pub fn agent_scratch(&self) -> Option<PathBuf> {
        self.agent_scratch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The gate the spawn path runs for a spawn that brings no pass.
    pub fn set_spawn_gate(&self, gate: Arc<dyn SpawnGate>) {
        *self.spawn_gate.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate);
    }

    fn spawn_gate(&self) -> Option<Arc<dyn SpawnGate>> {
        self.spawn_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Run `gate` for one spawn: the pass for the folder it cleared, and any
    /// notice to raise. The pass is what the spawn path then accepts.
    pub fn gate_spawn(
        &self,
        gate: &dyn SpawnGate,
        req: &GateRequest<'_>,
    ) -> Result<(GatePass, Option<crate::secret_scan::ScanNotice>), String> {
        let outcome = gate.check(req)?;
        Ok((GatePass::issue(outcome.cwd, req.caller), outcome.notice))
    }

    /// The row an agent token holder's row was spawned by, `None` for a row
    /// the person started (or an unknown id).
    pub fn spawned_by(&self, id: TermId) -> Option<TermId> {
        self.inner
            .lock()
            .ok()?
            .entries
            .get(&id)
            .and_then(|e| e.spawned_by)
    }

    /// Whether `id` is `root` or was spawned, directly or through rows that
    /// are still listed, by `root` with its own token.
    pub fn in_subtree(&self, root: TermId, id: TermId) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        subtree_contains(&inner, root, id)
    }

    /// `root` and every listed row it spawned, transitively.
    pub fn subtree(&self, root: TermId) -> Vec<TermId> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids: Vec<TermId> = inner
            .entries
            .keys()
            .copied()
            .filter(|id| subtree_contains(&inner, root, *id))
            .collect();
        ids.sort_unstable();
        ids
    }

    /// The row's display name.
    pub fn name_of(&self, id: TermId) -> Option<String> {
        self.inner
            .lock()
            .ok()?
            .entries
            .get(&id)
            .map(|e| e.name.clone())
    }

    /// Whether `id` is a live agent row.
    pub fn is_agent(&self, id: TermId) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.entries.get(&id).map(|e| e.agent.is_some()))
            .unwrap_or(false)
    }

    /// The confirmation-shaped state on `id`'s screen now (its label), if
    /// any: what holds an agent's delivery to it.
    pub fn confirmation_on_screen(&self, id: TermId) -> Option<String> {
        let handle = self.handle(id)?;
        crate::startup_questions::detect_confirmation(&handle.dump_text(0))
            .map(|q| q.label.to_owned())
    }

    /// Queue an agent's delivery to `id` while a question is on its screen.
    /// Answers the entry's id and how many are held for the pane.
    pub fn hold_for_screen(
        &self,
        id: TermId,
        reason: String,
        from: String,
        text: String,
        deliver: crate::delivery_hold::Deliver,
    ) -> (u64, usize) {
        self.holds.hold_as(
            id,
            crate::delivery_hold::HoldKind::Screen,
            reason,
            from,
            text,
            deliver,
        )
    }

    /// What is held for pane `id` (every pane when `None`), oldest first.
    pub fn held_list(&self, id: Option<TermId>) -> Vec<crate::delivery_hold::HeldEntry> {
        self.holds.list(id)
    }

    /// The person releases one held delivery now.
    pub fn release_held_one(&self, entry_id: u64) -> Option<crate::delivery_hold::HeldEntry> {
        self.holds.release_one(entry_id)
    }

    /// The person drops one held delivery.
    pub fn discard_held(&self, entry_id: u64) -> Option<crate::delivery_hold::HeldEntry> {
        self.holds.discard(entry_id)
    }

    // ---- held deliveries --------------------------------------------------------

    /// What decides whether deliveries to an agent wait (once, at setup:
    /// the data-safety blocks).
    pub fn set_hold_gate(&self, gate: Arc<dyn HoldGate>) {
        self.holds.set_gate(gate);
    }

    /// The folder an AGENT entry was started in: `Some(None)` for an agent
    /// started in the home directory, `None` when `id` is not a live entry.
    /// Plain terminals answer `Some(None)`: what reaches them is never held.
    fn agent_cwd(&self, id: TermId) -> Option<Option<PathBuf>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.entries.get(&id)?;
        Some(if entry.agent.is_some() {
            entry.cwd.clone()
        } else {
            None
        })
    }

    /// Why a delivery from the control surface or a timer to `id` must wait
    /// now, or `None` to deliver it: the data-safety gate (only agents are
    /// ever held by it), or earlier held deliveries for the pane, which it
    /// queues behind so the order never changes. Never for what the person
    /// types (that does not come through here).
    pub fn hold_reason(&self, id: TermId) -> Option<String> {
        let cwd = self.agent_cwd(id)?;
        self.holds.reason_for(id, cwd.as_deref())
    }

    /// [`Self::hold_reason`] for the person's own raw bytes: exact keys
    /// they chose, so what waits only on their unsent line does not hold
    /// them back.
    pub fn hold_reason_for_person_bytes(&self, id: TermId) -> Option<String> {
        let cwd = self.agent_cwd(id)?;
        self.holds
            .reason_for_except(id, cwd.as_deref(), crate::delivery_hold::HoldKind::Draft)
    }

    /// Queue a delivery for `id`, made by `deliver` once the hold lifts.
    /// Answers the entry's id and how many are held for it now.
    pub fn hold_delivery(
        &self,
        id: TermId,
        from: String,
        text: String,
        deliver: Box<dyn FnOnce() + Send>,
    ) -> (u64, usize) {
        self.holds.hold_entry(id, from, text, deliver)
    }

    /// Make the held deliveries whose hold lifted, in order (the data-safety
    /// watcher calls this every second). Answers how many were made.
    pub fn release_held(&self) -> usize {
        self.holds.release_with(
            &|id| self.agent_cwd(id),
            &|id| self.confirmation_on_screen(id),
            &|id| self.draft_dirty(id),
        )
    }

    // ---- the person's line ----------------------------------------------------

    /// A key the person pressed in pane `id`: noted on its draft, then
    /// written. A key that dirties the line is noted first, so a delivery
    /// racing it already sees the line taken; one that sends or clears it is
    /// noted after the write, so nothing held can go out ahead of the
    /// person's own Enter.
    pub fn person_key(&self, id: TermId, ev: KeyEvent) -> Result<(), String> {
        let handle = self
            .handle(id)
            .ok_or_else(|| format!("no such terminal: {id}"))?;
        self.person_input(id, crate::person_draft::key_effect(&ev), || {
            handle.write_key(ev)
        });
        Ok(())
    }

    /// A paste the person made into pane `id` (see [`Self::person_key`]).
    pub fn person_paste(&self, id: TermId, text: &str) -> Result<(), String> {
        let handle = self
            .handle(id)
            .ok_or_else(|| format!("no such terminal: {id}"))?;
        self.person_input(id, crate::person_draft::paste_effect(text), || {
            handle.paste(text)
        });
        Ok(())
    }

    fn person_input(&self, id: TermId, effect: Effect, write: impl FnOnce()) {
        let now = epoch_ms();
        if effect == Effect::Dirty {
            self.drafts.note(id, effect, now);
            write();
            return;
        }
        write();
        if self.drafts.note(id, effect, now) {
            self.release_soon(id);
        }
    }

    /// The line of pane `id` became clean: what waited on it goes out, off
    /// the caller's thread (a delivery may wait for the program to be ready).
    fn release_soon(&self, id: TermId) {
        if !self.holds.counts().iter().any(|(pane, _)| *pane == id) {
            return;
        }
        let registry = self.clone();
        let spawned = std::thread::Builder::new()
            .name("release held".into())
            .spawn(move || {
                registry.release_held();
            });
        if let Err(e) = spawned {
            log::warn!("[holds] cannot release what waited on pane {id}: {e}");
        }
    }

    /// Whether pane `id`'s line holds text the person typed and has not
    /// sent. A pane whose program exited, a json-transport agent (its input
    /// is whole messages, not a shared line) and an unknown id answer no. A
    /// dirty line the program has visibly cleared (only a prompt left on the
    /// cursor's line, read once the person paused) turns clean here.
    pub fn draft_dirty(&self, id: TermId) -> bool {
        let Some((true, last)) = self.drafts.state(id) else {
            return false;
        };
        let Some(handle) = self.handle(id) else {
            self.drafts.forget(id);
            return false;
        };
        if !handle.io().child_alive() {
            self.drafts.forget(id);
            return false;
        }
        if self.json_agent(id).is_some() {
            return false;
        }
        if epoch_ms().saturating_sub(last) >= crate::person_draft::SCREEN_SETTLE_MS {
            let cleared = handle
                .cursor_line()
                .is_some_and(|line| crate::person_draft::is_bare_prompt(&line));
            if cleared && self.drafts.clear_if_unchanged(id, last) {
                log::info!("[draft] pane {id}: the program cleared the line");
                return false;
            }
        }
        true
    }

    /// Why an automated delivery to `id` must wait for the person's line,
    /// `None` when the line is clean.
    pub fn draft_hold_reason(&self, id: TermId) -> Option<String> {
        self.draft_dirty(id)
            .then(|| crate::person_draft::DRAFT_REASON.to_owned())
    }

    /// Queue a delivery for `id` until the person's line is clean. Answers
    /// the entry's id and how many are held for the pane.
    pub fn hold_for_draft(
        &self,
        id: TermId,
        from: String,
        text: String,
        deliver: crate::delivery_hold::Deliver,
    ) -> (u64, usize) {
        self.holds.hold_as(
            id,
            crate::delivery_hold::HoldKind::Draft,
            crate::person_draft::DRAFT_REASON.to_owned(),
            from,
            text,
            deliver,
        )
    }

    /// Whether the person typed or pasted into `id` after `since_ms`.
    pub fn typed_since(&self, id: TermId, since_ms: u64) -> bool {
        self.drafts
            .state(id)
            .is_some_and(|(_, last)| last > since_ms)
    }

    /// Pane `id`'s program reported accepting a prompt. Answers how many it
    /// has reported.
    pub fn note_prompt_submitted(&self, id: TermId) -> u64 {
        self.submits.note(id)
    }

    /// How many prompts pane `id`'s program has reported accepting.
    pub fn submit_count(&self, id: TermId) -> u64 {
        self.submits.count(id)
    }

    /// Whether pane `id`'s program reports the prompts it accepts.
    pub fn submit_hooked(&self, id: TermId) -> bool {
        self.submits.hooked(id)
    }

    /// Pane `id` runs a program that reports the prompts it accepts.
    pub fn mark_submit_hooked(&self, id: TermId) {
        self.submits.mark_hooked(id);
    }

    /// How many deliveries are held per pane.
    pub fn held_counts(&self) -> Vec<(TermId, usize)> {
        self.holds.counts()
    }

    /// Every live agent with the folder it was started in (agents started in
    /// the home directory are left out): `(id, name, cwd)`.
    pub fn live_agent_cwds(&self) -> Vec<(TermId, String, PathBuf)> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<(TermId, String, PathBuf)> = inner
            .entries
            .iter()
            .filter(|(_, e)| e.agent.is_some() && e.handle.io().child_alive())
            .filter_map(|(id, e)| Some((*id, e.name.clone(), e.cwd.clone()?)))
            .collect();
        out.sort_by_key(|(id, _, _)| *id);
        out
    }

    /// Point the `term://closed` broadcast at the real app handle.
    /// Called once in `lib.rs` setup; everything afterwards (manual closes,
    /// project stop, `close_on_exit`) broadcasts through it automatically.
    pub fn set_closed_broadcast(&self, broadcast: Arc<dyn ClosedBroadcast>) {
        *self
            .closed_broadcast
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = broadcast;
    }

    /// Point run reporting at the records service (once, at setup).
    pub fn set_run_recorder(&self, recorder: Arc<dyn RunRecorder>) {
        *self.run_recorder.lock().unwrap_or_else(|e| e.into_inner()) = Some(recorder);
    }

    pub fn run_recorder(&self) -> Option<Arc<dyn RunRecorder>> {
        self.run_recorder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn docker(&self) -> Arc<dyn DockerCli> {
        self.docker.clone()
    }

    /// The check-and-reserve lock for agent spawns (see the field).
    pub fn spawn_guard(&self) -> Arc<Mutex<()>> {
        self.spawn_guard.clone()
    }

    /// Reserve the next id WITHOUT creating an entry (the identity
    /// env `CHAPPA_AI_PROCESS_ID` must be in the child's environment, so the
    /// id has to exist before the spawn). The id is then passed to
    /// [`Registry::create_agent_terminal`].
    pub fn reserve_id(&self) -> TermId {
        let mut inner = self.inner.lock().unwrap();
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);
        id
    }

    /// Spawn an agent terminal into a reserved id with its metadata attached
    /// before the pump starts. Wakes the bridge probe for
    /// docker-exec runtimes. `record` is the agent's record id when the
    /// spawn is durable (its run uuid is the spawn uuid).
    #[allow(clippy::too_many_arguments)]
    pub fn create_agent_terminal(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        id: TermId,
        meta: AgentMeta,
        close_on_exit: bool,
        record: Option<String>,
    ) -> Result<TermId, String> {
        self.create_agent_terminal_as(
            cfg,
            sink,
            on_notify,
            name,
            id,
            meta,
            close_on_exit,
            record,
            Origin::person(),
        )
    }

    /// [`Registry::create_agent_terminal`] for a caller, with the launch
    /// gate's pass for the folder.
    #[allow(clippy::too_many_arguments)]
    pub fn create_agent_terminal_as(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        id: TermId,
        meta: AgentMeta,
        close_on_exit: bool,
        record: Option<String>,
        origin: Origin,
    ) -> Result<TermId, String> {
        let docker = meta.runtime.is_docker();
        let binding = agent_binding(&meta, record);
        let id = self.create_terminal_full(
            cfg,
            sink,
            on_notify,
            name,
            Some(id),
            None,
            Some(meta),
            false,
            close_on_exit,
            binding,
            origin,
            None,
        )?;
        if docker {
            self.bridge_waker.wake();
        }
        Ok(id)
    }

    /// Call `handler` when this terminal's child exits (in place of any
    /// handler it had). For an agent, which is created without one: the
    /// spawn path sets it right after creating the row.
    pub fn set_exit_handler(&self, id: TermId, handler: ExitHandler) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.on_exit = Some(handler);
            }
        }
    }

    /// Seed the live row's session (a spawn that resumes a saved id knows
    /// it before the child prints anything). Not reported to the recorder:
    /// the caller wrote it into the run it began.
    pub fn seed_session(&self, id: TermId, session: Session) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.session = Some(session);
            }
        }
    }

    /// A run learned its provider session: the live row's head takes it and
    /// the recorder is told (the store head under the run-uuid rule, the
    /// ledger row). Returns the entry's record binding — `None` for an
    /// unknown id or an ephemeral row (nothing durable to resume later) —
    /// and whether anything changed (a repeat of the same id is not news).
    /// Does NOT emit `term://session`; the caller owns the event seam it
    /// has (the pump's sink, an app handle).
    pub fn record_session(
        &self,
        id: TermId,
        mut session: Session,
    ) -> Option<(Option<RecordBinding>, bool)> {
        // Every capture point checks the shape already; this is the one
        // place they all pass through, so a new one cannot forget it.
        if !term_core::session::is_valid_session_id(&session.session_id) {
            return None;
        }
        let (binding, changed) = {
            let mut inner = self.inner.lock().ok()?;
            let entry = inner.entries.get_mut(&id)?;
            if session.resumed_from.is_none() {
                session.resumed_from = entry.session.as_ref().and_then(|s| s.resumed_from.clone());
            }
            let changed = entry
                .session
                .as_ref()
                .is_none_or(|s| s.session_id != session.session_id || s.source != session.source);
            entry.session = Some(session.clone());
            let binding = entry.record.clone().map(|record_id| RecordBinding {
                record_id,
                run_uuid: entry.uuid.clone(),
            });
            (binding, changed)
        };
        if changed {
            if let (Some(binding), Some(recorder)) = (binding.as_ref(), self.run_recorder()) {
                recorder.run_session(&binding.record_id, &binding.run_uuid, session);
            }
        }
        Some((binding, changed))
    }

    /// The process posted a summary of its run: the live row's head takes
    /// it and the recorder is told (the store head under the run-uuid rule,
    /// the ledger row). Only while the run is open — starting or running; a
    /// summary printed on the way out still counts, because the pump handles
    /// it before the exit. A repeat of the same text is not news (the
    /// recorder is not called again). Does NOT emit `term://summary`; the
    /// caller owns the event seam it has.
    pub fn record_summary(
        &self,
        id: TermId,
        text: String,
        source: SummarySource,
    ) -> SummaryOutcome {
        // Kept on the row and served with it: a credential in it is masked
        // here, before anything holds it.
        let text = stack_core::credentials::mask_text(&text);
        let (binding, changed) = {
            let Ok(mut inner) = self.inner.lock() else {
                return SummaryOutcome::Unknown;
            };
            let Some(entry) = inner.entries.get_mut(&id) else {
                return SummaryOutcome::Unknown;
            };
            if !matches!(
                entry.status,
                ProcessStatus::Starting | ProcessStatus::Running
            ) {
                return SummaryOutcome::Ended;
            }
            let changed = entry
                .summary
                .as_ref()
                .is_none_or(|(t, s)| *t != text || *s != source);
            entry.summary = Some((text.clone(), source));
            let binding = entry.record.clone().map(|record_id| RecordBinding {
                record_id,
                run_uuid: entry.uuid.clone(),
            });
            (binding, changed)
        };
        if changed {
            if let (Some(binding), Some(recorder)) = (binding.as_ref(), self.run_recorder()) {
                recorder.run_summary(&binding.record_id, &binding.run_uuid, &text, source);
            }
        }
        SummaryOutcome::Stored { binding, changed }
    }

    /// The program reported what it is doing. Kept only while the run is
    /// open (starting or running). Returns whether the row's status changed
    /// (`None` for an unknown or ended terminal), so a repeat is not news.
    pub fn record_program_status(&self, id: TermId, state: ProgramStatus) -> Option<bool> {
        let mut inner = self.inner.lock().ok()?;
        let entry = inner.entries.get_mut(&id)?;
        if !matches!(
            entry.status,
            ProcessStatus::Starting | ProcessStatus::Running
        ) {
            return None;
        }
        let changed = entry.program_status != Some(state);
        entry.program_status = Some(state);
        Some(changed)
    }

    /// What the program behind `id` last reported, `None` when it never did,
    /// the run ended, or there is no such terminal.
    pub fn program_status(&self, id: TermId) -> Option<ProgramStatus> {
        self.inner.lock().ok()?.entries.get(&id)?.program_status
    }

    /// The session id entry `id`'s current run holds, if it has one.
    pub fn session_id(&self, id: TermId) -> Option<String> {
        let inner = self.inner.lock().ok()?;
        let session = inner.entries.get(&id)?.session.as_ref()?;
        Some(session.session_id.clone())
    }

    /// The provider name a session learned on entry `id` is filed under:
    /// the agent's tool type, or `shell` for a plain terminal.
    pub fn session_provider(&self, id: TermId) -> Option<String> {
        self.inner.lock().ok().and_then(|inner| {
            inner.entries.get(&id).map(|e| {
                e.agent
                    .as_ref()
                    .map(|meta| meta.tool_type.as_str().to_owned())
                    .unwrap_or_else(|| "shell".to_owned())
            })
        })
    }

    /// An agent entry fronted by a NO-PTY actor — the json
    /// transport runs its child over pipes and reports bytes/exit to the
    /// actor by hand (`TermHandle::note_output` / `note_child_exit`). Returns
    /// the handle the [`JsonAgent`] drives; `attach_json_agent` registers
    /// the agent so close/shutdown and the send/events routes find it.
    #[allow(clippy::too_many_arguments)]
    pub fn create_json_agent_terminal(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        id: TermId,
        meta: AgentMeta,
        close_on_exit: bool,
        record: Option<String>,
    ) -> Result<TermHandle, String> {
        self.create_json_agent_terminal_as(
            cfg,
            sink,
            on_notify,
            name,
            id,
            meta,
            close_on_exit,
            record,
            Origin::person(),
        )
    }

    /// [`Registry::create_json_agent_terminal`] for a caller, with the
    /// launch gate's pass for the folder.
    #[allow(clippy::too_many_arguments)]
    pub fn create_json_agent_terminal_as(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        id: TermId,
        meta: AgentMeta,
        close_on_exit: bool,
        record: Option<String>,
        origin: Origin,
    ) -> Result<TermHandle, String> {
        let docker = meta.runtime.is_docker();
        let binding = agent_binding(&meta, record);
        let id = self.create_terminal_full(
            cfg,
            sink,
            on_notify,
            name,
            Some(id),
            None,
            Some(meta),
            true,
            close_on_exit,
            binding,
            origin,
            None,
        )?;
        if docker {
            self.bridge_waker.wake();
        }
        self.handle(id)
            .ok_or_else(|| "entry vanished during spawn".to_owned())
    }

    pub fn attach_json_agent(&self, id: TermId, agent: Arc<JsonAgent>) {
        self.json_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, agent);
    }

    /// The json agent behind `id`, if the entry is a json-transport agent.
    pub fn json_agent(&self, id: TermId) -> Option<Arc<JsonAgent>> {
        self.json_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
    }

    /// Forget the json agent behind `id` and mark it closing (no more
    /// events, sends or `awaiting_input`) — WITHOUT killing its child. The
    /// close path kills the container side first (the host client must
    /// still be alive for that), then calls `kill` on what this returns.
    fn detach_json_agent(&self, id: TermId) -> Option<Arc<JsonAgent>> {
        let agent = self
            .json_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        if let Some(agent) = &agent {
            agent.begin_close();
        }
        agent
    }

    /// `awaiting_input` on the agent block
    /// is DERIVED at read time from the json agent — never mirrored, so it
    /// cannot go stale — and gated on the entry being alive: a dead agent
    /// is never "waiting".
    fn derive_awaiting(&self, id: TermId, meta: &mut AgentMeta, child_alive: bool) {
        meta.awaiting_input = child_alive
            && self
                .json_agent(id)
                .is_some_and(|agent| agent.awaiting_input());
    }
    /// Spawn a terminal actor plus its event pump and register it. `name` is
    /// the display label. Errors propagate from the pty spawn and leave
    /// the registry untouched. Plain shells pass no exit handler.
    pub fn create_terminal(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
    ) -> Result<TermId, String> {
        self.create_terminal_inner(cfg, sink, on_notify, name, None, None, None)
    }

    /// A shell that runs for a terminal record: same as
    /// [`Registry::create_terminal`] with the record binding attached before
    /// the pump starts.
    pub fn create_recorded_terminal(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        record: RecordBinding,
    ) -> Result<TermId, String> {
        self.create_terminal_inner(cfg, sink, on_notify, name, None, None, Some(record))
    }

    /// Same as [`Registry::create_terminal`], plus an exit handler (project
    /// processes; see [`ExitHandler`]) and the command's record binding.
    pub fn create_terminal_with_exit(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        on_exit: Option<ExitHandler>,
        record: Option<RecordBinding>,
    ) -> Result<TermId, String> {
        self.create_terminal_inner(cfg, sink, on_notify, name, None, on_exit, record)
    }

    /// Start a command's run. With `at`, the run goes back into the id the
    /// previous run had (auto_restart, a restart): the frontend keeps one
    /// panel/term-id across restarts, so the respawned
    /// actor reuses the same registry key and frames channel. Any entry under
    /// that id is closed first. The old pump is joined before the new spawn,
    /// so the old actor's `Exited` cannot race the fresh one's `Starting`.
    /// Every respawn is a NEW run of the same record: the term id is a
    /// pointer, the record binding's run uuid is the identity.
    ///
    /// With `at` empty it is a command's first run, into the next id. The
    /// entry is a command of `owner` from the moment it exists, so a listing
    /// taken at any point of the spawn reports it as that command, never as a
    /// plain terminal a window would file under its terminals.
    #[allow(clippy::too_many_arguments)]
    pub fn start_command(
        &self,
        owner: CommandOwner,
        at: Option<TermId>,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        on_exit: Option<ExitHandler>,
        record: Option<RecordBinding>,
    ) -> Result<TermId, String> {
        if let Some(id) = at {
            self.close(id);
        }
        self.create_terminal_full(
            cfg,
            sink,
            on_notify,
            name,
            at,
            on_exit,
            None,
            false,
            false,
            record,
            Origin::person(),
            Some(owner),
        )
    }

    /// Whether entry `id` runs a command (a project's or the workspace's).
    pub fn is_command(&self, id: TermId) -> bool {
        self.inner
            .lock()
            .ok()
            .is_some_and(|inner| inner.entries.get(&id).is_some_and(|e| e.command))
    }

    #[allow(clippy::too_many_arguments)]
    fn create_terminal_inner(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        at: Option<TermId>,
        on_exit: Option<ExitHandler>,
        record: Option<RecordBinding>,
    ) -> Result<TermId, String> {
        self.create_terminal_full(
            cfg,
            sink,
            on_notify,
            name,
            at,
            on_exit,
            None,
            false,
            false,
            record,
            Origin::person(),
            None,
        )
    }

    /// A terminal started for `origin`'s caller into `at` (a reserved id,
    /// so its identity env can name it) or the next id: an agent's terminal
    /// starts only with the launch gate's pass.
    pub fn create_terminal_as(
        &self,
        cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        name: String,
        at: Option<TermId>,
        origin: Origin,
    ) -> Result<TermId, String> {
        self.create_terminal_full(
            cfg, sink, None, name, at, None, None, false, false, None, origin, None,
        )
    }

    /// The launch gate's verdict for a spawn reaching the spawn path: a
    /// pass must cover the folder and caller of the spawn it came with;
    /// without one the registry's own gate runs (and its folder replaces
    /// the asked-for one), except for the person's own terminals. An
    /// agent's spawn with neither a pass nor a gate is refused.
    fn admit(
        &self,
        cfg: &mut ActorConfig,
        agent: Option<&AgentMeta>,
        origin: &Origin,
    ) -> Result<(), String> {
        if let Some(pass) = &origin.pass {
            return if pass.covers(cfg.spec.cwd.as_deref(), &origin.caller) {
                Ok(())
            } else {
                Err("refused: the launch gate cleared a different folder or caller".into())
            };
        }
        if !origin.caller.is_agent() && agent.is_none() {
            return Ok(());
        }
        let Some(gate) = self.spawn_gate() else {
            return if origin.caller.is_agent() {
                Err("refused: no launch gate is set up for an agent's spawn".into())
            } else {
                Ok(())
            };
        };
        let asked = cfg.spec.cwd.as_ref().map(|p| p.display().to_string());
        let kind = match agent {
            Some(meta) => SpawnKind::Agent {
                container: meta.runtime.is_docker(),
                contained: meta.runtime.is_contained(),
            },
            None => SpawnKind::Terminal,
        };
        let outcome = gate.check(&GateRequest {
            free_folder: None,
            caller: &origin.caller,
            kind,
            project_id: agent.and_then(|m| m.project_id),
            working_dir: asked.as_deref(),
            launch_anyway: None,
            scratch: None,
        })?;
        cfg.spec.cwd = outcome.cwd;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn create_terminal_full(
        &self,
        mut cfg: ActorConfig,
        sink: Arc<dyn EventSink>,
        on_notify: Option<AppHandle>,
        name: String,
        at: Option<TermId>,
        on_exit: Option<ExitHandler>,
        agent: Option<AgentMeta>,
        nopty: bool,
        close_on_exit: bool,
        record: Option<RecordBinding>,
        origin: Origin,
        command: Option<CommandOwner>,
    ) -> Result<TermId, String> {
        self.admit(&mut cfg, agent.as_ref(), &origin)?;
        let spawned_by = origin.caller.grant().map(|g| g.process_id);
        // The stable identity, before anything else can fail: an agent keeps
        // its spawn uuid (one identity end to end), a recorded spawn the run
        // uuid its caller already wrote to the store, a bare shell a fresh one.
        let uuid = match (agent.as_ref(), record.as_ref()) {
            (Some(meta), _) => meta.spawn_uuid.clone(),
            (None, Some(binding)) => binding.run_uuid.clone(),
            (None, None) => crate::control_http::random_hex(16)
                .map_err(|e| format!("cannot generate a process uuid: {e}"))?,
        };
        // Every child carries its run's id, so a process that leaves its
        // tree (daemonized, re-parented) is still found by the stop and the
        // stats. Always this run's own: a marker that arrived in the spawn's
        // env (a request's, a definition's) is replaced, or this row's stop
        // would reach whatever carries the copied one.
        if !nopty {
            set_spawn_marker(&mut cfg.spec.env, &uuid);
        }
        let record = record.map(|binding| binding.record_id);
        let project_id = match command {
            Some(CommandOwner::Project(id)) => Some(id),
            _ => agent.as_ref().and_then(|meta| meta.project_id),
        };
        let (events_tx, events_rx) = std::sync::mpsc::channel();
        let handle = if nopty {
            // No child of its own — the json transport's
            // piped child reports through `note_output` / `note_child_exit`.
            spawn_actor_nopty(cfg.clone(), events_tx).0
        } else {
            spawn_actor(cfg.clone(), events_tx).map_err(|e| e.to_string())?
        };
        let pid = handle.child_pid();

        let mut inner = self.inner.lock().unwrap();
        let id = at.unwrap_or_else(|| {
            let id = inner.next_id;
            inner.next_id = inner.next_id.wrapping_add(1);
            id
        });
        // The sink becomes SHARED state the pump reads per event and
        // the entry hands to `attach_terminal` for a mid-life swap. The pump
        // and the entry hold the SAME Arc, so a swap the pump sees is exactly
        // the swap `Entry.sink` now holds.
        let sink: Arc<Mutex<Arc<dyn EventSink>>> = Arc::new(Mutex::new(sink));
        let sink_awaiting_full = Arc::new(AtomicBool::new(false));
        let stopping = Arc::new(AtomicBool::new(false));
        let entry = Entry {
            handle,
            event_pump: None,
            name,
            // spawn = starting; the pump flips it to running on the first
            // frame (term://status).
            status: ProcessStatus::Starting,
            exit_code: None,
            cols: cfg.spec.cols,
            rows: cfg.spec.rows,
            seq: 0,
            pid,
            on_exit,
            input_journal: VecDeque::with_capacity(INPUT_JOURNAL_CAP),
            agent,
            uuid: uuid.clone(),
            project_id,
            command: command.is_some(),
            sink: sink.clone(),
            sink_awaiting_full: sink_awaiting_full.clone(),
            close_on_exit,
            record: record.clone(),
            started_at_ms: epoch_ms(),
            ended_at_ms: None,
            success: None,
            session: None,
            summary: None,
            title: None,
            program_status: None,
            cwd: cfg.spec.cwd.clone(),
            spawned_by,
            stop_plan: None,
            stop: None,
            stopping: stopping.clone(),
        };
        inner.entries.insert(id, entry);
        // Entry in place before the pump starts, so the pump can never race a
        // missing entry while pushing the actor's initial frame.
        inner.entries.get_mut(&id).unwrap().event_pump = Some(spawn_pump(
            id,
            events_rx,
            sink,
            sink_awaiting_full,
            self.inner.clone(),
            on_notify,
            self.clone(),
            record.map(|record_id| RecordBinding {
                record_id,
                run_uuid: uuid,
            }),
            stopping,
        ));
        drop(inner);
        // There is something to sample now: release a parked stats poller.
        // After the lock, so the poller's first `stats_targets()` can never
        // contend with the tail of this spawn.
        self.waker.wake();
        Ok(id)
    }

    pub fn handle(&self, id: TermId) -> Option<TermHandle> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .get(&id)
            .map(|entry| entry.handle.clone())
    }

    /// Attribute a plain shell to the project it was opened under. The row
    /// stays a `"terminal"` (only [`Registry::start_command`] makes a
    /// command), so the frontend files it in the project's terminals section.
    pub fn set_project_shell(&self, id: TermId, project_id: u32) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.project_id = Some(project_id);
            }
        }
    }

    /// Rename a live entry (a renamed record's attached terminal), so the
    /// listings and the control surface report the new name. Unknown id: no-op.
    pub fn set_name(&self, id: TermId, name: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.name = name.to_owned();
            }
        }
    }

    /// The stable uuid of one entry, `None` when unknown.
    pub fn uuid_of(&self, id: TermId) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.entries.get(&id).map(|e| e.uuid.clone()))
    }

    /// The entry whose stable uuid is `uuid`, if one is open.
    pub fn id_of_uuid(&self, uuid: &str) -> Option<TermId> {
        self.inner.lock().ok().and_then(|inner| {
            inner
                .entries
                .iter()
                .find(|(_, e)| e.uuid == uuid)
                .map(|(id, _)| *id)
        })
    }

    /// The record id entry `id` runs for; `None` for an unknown id or an
    /// ephemeral row. How a spawner's terminal id becomes a child's
    /// `parent_record_id`.
    pub fn record_of(&self, id: TermId) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.entries.get(&id).and_then(|e| e.record.clone()))
    }

    /// The entry currently bound to `record_id` (live or exited-but-open),
    /// with its run head. `None` when the record has no terminal attached.
    pub fn term_of_record(&self, record_id: &str) -> Option<(TermId, RunHead)> {
        let inner = self.inner.lock().ok()?;
        inner
            .entries
            .iter()
            .find(|(_, e)| e.record.as_deref() == Some(record_id))
            .map(|(id, e)| (*id, run_head(e)))
    }

    /// The current run of entry `id` minus its tail; `None` for an unknown
    /// id or an ephemeral row.
    pub fn run_head(&self, id: TermId) -> Option<RunHead> {
        self.inner.lock().ok().and_then(|inner| {
            inner
                .entries
                .get(&id)
                .filter(|e| e.record.is_some())
                .map(run_head)
        })
    }

    /// Every record-bound entry whose run is still open: `(record_id,
    /// run_uuid)`. App exit marks these `stopped` synchronously before the
    /// actors are killed, so a clean quit never reads as a crash at the next
    /// launch.
    pub fn open_runs(&self) -> Vec<(String, String)> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .entries
                    .values()
                    // A run whose child exited during a clean stop is still
                    // open: the stop has not recorded it yet. (A sweep of
                    // what an exited run left behind is not its stop: that
                    // run recorded its exit.)
                    .filter(|e| e.ended_at_ms.is_none() || e.stopping.load(Ordering::SeqCst))
                    .filter_map(|e| e.record.clone().map(|r| (r, e.uuid.clone())))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// [`Registry::open_runs`] with each row's last title, for a quit that
    /// records how every open run's row was titled before it stops them.
    pub fn open_runs_with_titles(&self) -> Vec<(String, String, Option<String>)> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .entries
                    .values()
                    .filter(|e| e.ended_at_ms.is_none() || e.stopping.load(Ordering::SeqCst))
                    .filter_map(|e| {
                        e.record
                            .clone()
                            .map(|r| (r, e.uuid.clone(), e.title.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Byte-stream liveness for MANY ids under one lock (the timer tick reads
    /// every watched process plus every delivery target once per second —
    /// one lock, not one per id). Missing ids are simply absent.
    pub fn liveness_many(&self, ids: &[TermId]) -> HashMap<TermId, LiveRow> {
        let Ok(inner) = self.inner.lock() else {
            return HashMap::new();
        };
        ids.iter()
            .filter_map(|id| inner.entries.get(id).map(|entry| (*id, live_row(entry))))
            .collect()
    }

    /// Shut the actor down, join the pump, drop the entry. The user asked for
    /// the terminal to close: the child is killed (the actor's session Drop)
    /// and the rail row is removed by the frontend that initiated the close.
    ///
    /// For a docker-exec agent the CONTAINER-side process is
    /// killed and verified FIRST (TERM → poll → KILL → verify), THEN the host
    /// client, THEN the pid file goes — killing docker.exe first would leave
    /// the in-container process an invisible orphan (the 2026-08-07 48 % CPU
    /// incident). The verification rides on the outcome.
    ///
    /// Blocks for the whole docker sequence (up to TERM_GRACE + KILL_GRACE
    /// plus a few CLI calls) — callers on the webview's main thread go
    /// through the async `close_terminal` command, which `spawn_blocking`s
    /// this.
    pub fn close(&self, id: TermId) -> Option<CloseOutcome> {
        self.close_inner(id, CloseReason::Closed)
    }

    /// Close an entry because its child EXITED with the spawn's
    /// `close_on_exit` flag set (the pump's exit-branch dispatch). Takes the
    /// SAME path `close_terminal` uses (docker verification + pid-file
    /// removal, json-agent detach) — nothing bespoke — but the broadcast
    /// reason is `close_on_exit` so the rail/observers can tell a self-reap
    /// from a manual close.
    pub fn close_on_exit(&self, id: TermId) -> Option<CloseOutcome> {
        self.close_inner(id, CloseReason::CloseOnExit)
    }

    /// Mark entry `id` as a command: [`Registry::close_gracefully`] gives it
    /// the grace period. Unknown id: no-op.
    pub fn set_graceful_stop(&self, id: TermId) {
        self.set_stop_plan(id, Plan::native());
    }

    /// Mark entry `id` as stopped cleanly with `plan` by
    /// [`Registry::stop_terminal`] (and as eligible for
    /// [`Registry::close_gracefully`]), and as ending everything its child
    /// started however it closes. For what is neither a shell nor an agent:
    /// a command, a source job's pane. Unknown id: no-op.
    pub fn set_stop_plan(&self, id: TermId, plan: Plan) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.stop_plan = Some(plan);
                entry.handle.end_tree_on_close();
            }
        }
    }

    /// Whether entry `id` is stopped cleanly ([`Registry::set_stop_plan`]).
    pub fn has_stop_plan(&self, id: TermId) -> bool {
        self.inner.lock().ok().is_some_and(|inner| {
            inner
                .entries
                .get(&id)
                .is_some_and(|e| e.stop_plan.is_some())
        })
    }

    /// Stop entry `id` the way its kind is stopped: a running entry with a
    /// stop plan ([`Registry::set_stop_plan`]) cleanly with that plan, on a
    /// thread of its own, then closed or kept (`after`) once nothing it
    /// started is left; anything else is closed now. Answers once the stop
    /// has begun. While a stop is under way a second one changes nothing,
    /// and `force` (Force stop) cuts it short.
    pub fn stop_terminal(&self, id: TermId, force: bool, after: AfterStop) -> StopTerminal {
        let control = Arc::new(StopControl::new());
        if force {
            control.force();
        }
        let plan = match self.inner.lock() {
            Ok(inner) => inner.entries.get(&id).and_then(|e| e.stop_plan.clone()),
            Err(_) => return StopTerminal::Unknown,
        };
        match self.begin_stop(id, &control) {
            Begin::Unknown => StopTerminal::Unknown,
            Begin::AlreadyStopping => {
                if force {
                    self.force_stop(id);
                }
                StopTerminal::Stopping
            }
            Begin::Now => match self.close(id) {
                Some(_) => StopTerminal::Closed,
                None => StopTerminal::Unknown,
            },
            Begin::Begun(begun) => {
                // Begun only where a plan was set (or the entry was replaced
                // in between by one that has one).
                let plan = plan.unwrap_or_else(Plan::native);
                let registry = self.clone();
                std::thread::spawn(move || {
                    registry.run_stop(id, &plan, control, begun, after);
                });
                StopTerminal::Stopping
            }
        }
    }

    /// Stop entry `id` cleanly, then close it: the program gets an
    /// interrupt and the grace period of `plan` to clean up, everything the
    /// run started is stopped with it ([`term_core::stop`]), and the entry
    /// closes only once nothing is left. The run is recorded as stopped,
    /// with the step that ended it.
    ///
    /// A command whose child already exited still has what it started
    /// swept the same way (a daemonized child can outlive its parent and
    /// keep a port), and its run keeps the exit it recorded.
    ///
    /// Blocks for up to the grace period: call it on a thread of its own,
    /// never one holding a lock the pump or an exit hook takes. A second
    /// call while a stop is under way changes nothing (a second Stop does
    /// not shorten the grace) — [`Registry::force_stop`] does. An entry that
    /// is not a command (an agent, a plain terminal) is closed at once.
    /// `control` is the stop's: forcing it (now or later) skips what is left
    /// of the grace.
    pub fn close_gracefully(
        &self,
        id: TermId,
        plan: &Plan,
        control: Arc<StopControl>,
    ) -> GracefulStop {
        match self.begin_stop(id, &control) {
            Begin::Unknown => GracefulStop::Unknown,
            Begin::AlreadyStopping => GracefulStop::AlreadyStopping,
            Begin::Now => match self.close(id) {
                Some(_) => GracefulStop::Ended(StopEnd::NoGrace),
                None => GracefulStop::Unknown,
            },
            Begin::Begun(begun) => {
                GracefulStop::Ended(self.run_stop(id, plan, control, begun, AfterStop::Close))
            }
        }
    }

    /// The part of a clean stop taken under the lock: the entry is marked
    /// as stopping (Force stop reaches `control` from here on), or found
    /// not to take one.
    fn begin_stop(&self, id: TermId, control: &Arc<StopControl>) -> Begin {
        let begun = {
            let Ok(mut inner) = self.inner.lock() else {
                return Begin::Unknown;
            };
            let Some(entry) = inner.entries.get_mut(&id) else {
                return Begin::Unknown;
            };
            if entry.stop.is_some() {
                return Begin::AlreadyStopping;
            }
            if entry.stop_plan.is_none() {
                return Begin::Now;
            }
            entry.stop = Some(control.clone());
            // A run still going is the stop's to record; one that already
            // exited has its exit recorded, and only what it left behind is
            // stopped.
            let alive = entry.ended_at_ms.is_none();
            let binding = if alive {
                entry.stopping.store(true, Ordering::SeqCst);
                entry.record.clone().map(|record_id| RecordBinding {
                    record_id,
                    run_uuid: entry.uuid.clone(),
                })
            } else {
                None
            };
            Begun {
                handle: entry.handle.clone(),
                binding,
                alive,
            }
        };
        if begun.alive {
            let broadcast = self
                .closed_broadcast
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            broadcast.stopping(&StoppingEvent { term_id: id });
        }
        Begin::Begun(begun)
    }

    /// The part of a clean stop that waits: the stop sequence, the close
    /// (or, for an entry that stays, the end of its stop), and the run's
    /// record.
    fn run_stop(
        &self,
        id: TermId,
        plan: &Plan,
        control: Arc<StopControl>,
        begun: Begun,
        after: AfterStop,
    ) -> StopEnd {
        let Begun {
            handle,
            binding,
            alive,
        } = begun;
        let end = handle.stop(plan, &control);
        let ended_at_ms = epoch_ms();
        if after == AfterStop::Keep && alive {
            // The pane stays showing how the run ended: let its pump see
            // the exit first, so the exit code is the one it shows.
            self.wait_exit_seen(id, EXIT_SEEN_WAIT);
        }
        // The exit the root reported, if it was seen, and the screen as the
        // stop left it.
        let (exit_code, success, title) = self
            .inner
            .lock()
            .ok()
            .and_then(|inner| {
                inner
                    .entries
                    .get(&id)
                    .map(|e| (e.exit_code, e.success, e.title.clone()))
            })
            .unwrap_or((None, None, None));
        let tail = binding
            .as_ref()
            .map(|_| text_tail(handle.dump_text(TAIL_LINES)))
            .unwrap_or_default();
        // Only the entry this stop began on: one that replaced it meanwhile
        // (a restart into the same id) is not this stop's to close.
        let ours = self.inner.lock().ok().is_some_and(|inner| {
            inner
                .entries
                .get(&id)
                .and_then(|e| e.stop.as_ref())
                .is_some_and(|c| Arc::ptr_eq(c, &control))
        });
        let mut ended_hook = None;
        if ours {
            match after {
                AfterStop::Close => {
                    self.close(id);
                }
                AfterStop::Keep => ended_hook = self.end_kept_stop(id, alive),
            }
        }
        if let (Some(binding), Some(recorder)) = (binding, self.run_recorder()) {
            if let Some(title) = &title {
                recorder.run_title(&binding.record_id, &binding.run_uuid, title);
            }
            recorder.run_stop_ended(
                &binding.record_id,
                &binding.run_uuid,
                RunStop {
                    ended_at_ms,
                    end,
                    exit_code,
                    success,
                    tail,
                },
            );
        }
        // The run of a pane that stays has ended: whoever started it learns
        // so the way an exit tells it (a job's source gets its exit report),
        // since the exit during the stop told nobody. Only an entry stopped
        // and kept gets here, so this never restarts what was stopped.
        if let Some(hook) = ended_hook {
            hook(id, exit_code, success.unwrap_or(false));
        }
        end
    }

    /// Wait (bounded) until the pump of entry `id` has seen its child exit.
    fn wait_exit_seen(&self, id: TermId, limit: Duration) {
        let deadline = Instant::now() + limit;
        loop {
            let seen = self.inner.lock().ok().is_none_or(|inner| {
                inner
                    .entries
                    .get(&id)
                    .is_none_or(|e| e.ended_at_ms.is_some())
            });
            if seen || Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The clean stop of entry `id`, which stays, is over: it no longer
    /// reads as stopping, and a later close is an ordinary one. Answers the
    /// entry's exit hook when the run was still going at the start of the
    /// stop (its exit reported nothing then).
    fn end_kept_stop(&self, id: TermId, alive: bool) -> Option<ExitHandler> {
        let hook = {
            let mut inner = self.inner.lock().ok()?;
            let entry = inner.entries.get_mut(&id)?;
            entry.stop = None;
            // An exit not seen yet stays the stop's when it comes: it must
            // not read as an exit of its own (no hook, no second record).
            if entry.ended_at_ms.is_some() {
                entry.stopping.store(false, Ordering::SeqCst);
            }
            entry.on_exit.clone().filter(|_| alive)
        };
        let broadcast = self
            .closed_broadcast
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        broadcast.stopped(&StoppingEvent { term_id: id });
        hook
    }

    /// Force stop: cut the clean stop of entry `id` short (kill now).
    /// False when no stop is under way there.
    pub fn force_stop(&self, id: TermId) -> bool {
        let control = self
            .inner
            .lock()
            .ok()
            .and_then(|inner| inner.entries.get(&id).and_then(|e| e.stop.clone()));
        match control {
            Some(control) => {
                control.force();
                true
            }
            None => false,
        }
    }

    /// Whether a clean stop of entry `id` is under way.
    pub fn is_stopping(&self, id: TermId) -> bool {
        self.inner
            .lock()
            .ok()
            .is_some_and(|inner| inner.entries.get(&id).is_some_and(|e| e.stop.is_some()))
    }

    fn close_inner(&self, id: TermId, reason: CloseReason) -> Option<CloseOutcome> {
        let entry = self.inner.lock().unwrap().entries.remove(&id)?;
        self.tokens.revoke(id);
        self.launch_files.forget(id);
        self.contained.forget(id);
        self.drafts.forget(id);
        self.submits.forget(id);
        // The json agent is marked closing (no more events) but its
        // piped child — for docker, the host `docker exec -i` client — stays
        // alive through the container-side kill, exactly like a pty agent's
        // client. Killing it first would orphan the in-container process.
        let json_agent = self.detach_json_agent(id);
        let verification = entry
            .agent
            .as_ref()
            .filter(|meta| meta.runtime.is_docker())
            .map(|meta| kill_container_side(self.docker.as_ref(), meta, TERM_GRACE, KILL_GRACE));
        // THEN the host side: the piped child, then the fronting actor.
        if let Some(agent) = json_agent {
            agent.kill();
        }
        entry.handle.shutdown();
        if let Some(pump) = entry.event_pump {
            let _ = pump.join();
        }
        // The pid file goes LAST (`remove_pid_file` skips the verdicts where
        // the exec could only fail or hang).
        if let (Some(meta), Some(v)) = (entry.agent.as_ref(), verification) {
            remove_pid_file(self.docker.as_ref(), meta, v);
        }
        if let Some(v) = verification {
            if v != CloseVerification::Gone {
                eprintln!(
                    "[agents] close: agent {id} container-side verification = {}",
                    v.as_str()
                );
            }
        }
        // Announce the close LAST — the entry is already gone and
        // the teardown done, so a webview dropping the row on this event sees
        // a fully-reaped terminal. This is the seam that stops an MCP/control
        // `close_terminal` from leaving a stale rail row.
        // Clone the Arc out from under the lock so the broadcast itself
        // (which may re-enter the app handle) never runs while holding it.
        let broadcast = self
            .closed_broadcast
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        emit_closed(
            broadcast.as_ref(),
            ClosedEvent {
                term_id: id,
                reason: reason.as_str(),
            },
        );
        Some(CloseOutcome { verification })
    }

    /// Window close: children must not outlive the app. Entries are taken out
    /// under the lock first, so a pump that briefly locks the same mutex while
    /// an event lands can never deadlock against these joins. Hard-kills every
    /// child ("hard-kill stragglers after 2s"): the graceful path is
    /// just dropping the pty, so the hard kill is the whole story here — a
    /// SIGKILL on the session leader takes the tree down, and the actor's
    /// post-kill flush (EXIT_FLUSH_TIMEOUT) bounds the join to well under 2s.
    ///
    /// Docker-exec agents get the container-side kill sequence
    /// first — one thread per container (containers in parallel, agents in
    /// one container sequentially), each bounded to
    /// [`SHUTDOWN_PER_CONTAINER`], the whole wait never past [`SHUTDOWN_CAP`].
    /// A hung docker simply stops being waited for; the host clients are then
    /// killed regardless. Returns each agent's verification (logging).
    pub fn shutdown_all(&self) -> Vec<(TermId, CloseVerification)> {
        let entries: Vec<(TermId, Entry)> = {
            let mut inner = self.inner.lock().unwrap();
            std::mem::take(&mut inner.entries).into_iter().collect()
        };
        // Json agents: closing now (no more events), killed with the host
        // clients below — AFTER the container-side sequence.
        let json_agents: Vec<Arc<JsonAgent>> = entries
            .iter()
            .filter_map(|(id, _)| self.detach_json_agent(*id))
            .collect();
        // Group the docker agents by container.
        let mut by_container: HashMap<String, Vec<(TermId, AgentMeta)>> = HashMap::new();
        for (id, entry) in &entries {
            if let Some(meta) = &entry.agent {
                if let Some(container) = meta.container_name() {
                    by_container
                        .entry(container.to_owned())
                        .or_default()
                        .push((*id, meta.clone()));
                }
            }
        }
        let started = Instant::now();
        let (tx, rx) = std::sync::mpsc::channel::<(TermId, CloseVerification)>();
        let mut expected = 0usize;
        for (_, agents) in by_container {
            let docker = self.docker.clone();
            let tx = tx.clone();
            expected += agents.len();
            std::thread::spawn(move || {
                let deadline = Instant::now() + SHUTDOWN_PER_CONTAINER;
                for (id, meta) in agents {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    // The per-container budget is split between the two
                    // graces; the whole thing is bounded by SHUTDOWN_CAP
                    // regardless (a hung docker simply stops being waited
                    // for).
                    let verdict = if remaining.is_zero() {
                        CloseVerification::Unresolved
                    } else {
                        let term = remaining.min(TERM_GRACE);
                        let kill = remaining.saturating_sub(term).min(KILL_GRACE);
                        kill_container_side(docker.as_ref(), &meta, term, kill)
                    };
                    let _ = tx.send((id, verdict));
                }
            });
        }
        drop(tx);
        let mut results = Vec::with_capacity(expected);
        while results.len() < expected {
            let remaining = SHUTDOWN_CAP.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining) {
                Ok(item) => results.push(item),
                Err(_) => break,
            }
        }
        // Host clients LAST, all of them, hung docker or not: the json
        // agents' piped children first, then every fronting actor.
        for agent in json_agents {
            agent.kill();
        }
        // What the commands started goes with them, processes that left the
        // tree included: one read of the process table, then each run's own
        // are killed (identity checked), before the actors' own kills. A
        // program launched from a shell or by an agent is left running.
        let owners: Vec<_> = entries
            .iter()
            .filter(|(_, entry)| entry.stop_plan.is_some() && entry.pid.is_some())
            .map(|(_, entry)| entry.handle.ownership())
            .collect();
        term_core::stop::kill_owned(&owners);
        for (id, entry) in entries {
            entry.handle.kill();
            if let Some(pump) = entry.event_pump {
                let _ = pump.join();
            }
            if let Some(meta) = &entry.agent {
                if meta.runtime.is_docker() && !results.iter().any(|(rid, _)| *rid == id) {
                    results.push((id, CloseVerification::Unresolved));
                }
            }
        }
        for (id, verdict) in &results {
            if *verdict != CloseVerification::Gone {
                eprintln!(
                    "[agents] shutdown: agent {id} container-side verification = {}",
                    verdict.as_str()
                );
            }
        }
        results
    }

    // ---- agent projections ------------------------------------------

    /// Every agent entry as the pure guards see it.
    pub fn agent_rows(&self) -> Vec<AgentRow> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .entries
                    .iter()
                    .filter_map(|(id, entry)| {
                        let meta = entry.agent.as_ref()?;
                        let io = entry.handle.io();
                        Some(AgentRow {
                            id: *id,
                            name: entry.name.clone(),
                            tool_id: meta.tool_id,
                            container: meta.container_name().map(str::to_owned),
                            child_alive: io.child_alive(),
                            last_output_at: io.last_output_ms(),
                            spawned_at_ms: meta.spawned_at_ms,
                            spawn_uuid: meta.spawn_uuid.clone(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The docker-exec agents whose client is still alive — what the bridge
    /// probe inspects. Handles are CLONES (the probe pokes them outside the
    /// lock).
    pub fn probe_targets(&self) -> Vec<ProbeTarget> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .entries
                    .iter()
                    .filter_map(|(id, entry)| {
                        let meta = entry.agent.as_ref()?;
                        let container = meta.container_name()?.to_owned();
                        if !entry.handle.io().child_alive() {
                            return None;
                        }
                        Some(ProbeTarget {
                            id: *id,
                            container,
                            spawned_at_ms: meta.spawned_at_ms,
                            handle: entry.handle.clone(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Record the probe's latest reading. Returns true when the BRIDGE
    /// changed (the once-per-transition `agent://bridge` gate); the container
    /// state is refreshed either way.
    pub fn update_bridge(&self, id: TermId, container: ContainerState, bridge: Bridge) -> bool {
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        let Some(meta) = inner.entries.get_mut(&id).and_then(|e| e.agent.as_mut()) else {
            return false;
        };
        let changed = meta.bridge != bridge;
        meta.bridge = bridge;
        meta.container = Some(container);
        changed
    }

    pub fn agent_meta(&self, id: TermId) -> Option<AgentMeta> {
        let (mut meta, alive) = self.inner.lock().ok().and_then(|inner| {
            inner.entries.get(&id).and_then(|e| {
                e.agent
                    .clone()
                    .map(|meta| (meta, e.handle.io().child_alive()))
            })
        })?;
        self.derive_awaiting(id, &mut meta, alive);
        Some(meta)
    }

    /// The park/wake pair the bridge probe blocks on while no docker-exec
    /// agent is alive.
    pub fn bridge_waker(&self) -> Arc<StatsWaker> {
        self.bridge_waker.clone()
    }

    /// Every live terminal's handle (`set_settings` broadcasts the
    /// per-actor live controls — synthetic marks, wheel speed — to all of
    /// them, because "a toggle must not require restarting terminals").
    /// Returns CLONES so the caller never holds the registry lock while it
    /// talks to actors.
    pub fn handles(&self) -> Vec<TermHandle> {
        self.inner
            .lock()
            .map(|inner| inner.entries.values().map(|e| e.handle.clone()).collect())
            .unwrap_or_default()
    }

    /// The rail snapshot: one entry per live terminal.
    pub fn list(&self) -> Vec<TerminalSnapshot> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .map(|(id, entry)| snapshot_of(*id, entry))
            .collect()
    }

    /// The RICH rail listing the frontend reconciler adopts from —
    /// the `list` rows plus the kind/binding facts. Unlike [`Registry::list`]
    /// and the control listing (whose wire shapes CONTROL_API.md
    /// pins), this is the FRONTEND's own contract, so it can
    /// carry the placement facts without disturbing either pinned surface.
    pub fn list_rows(&self) -> Vec<RailRow> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .iter()
            .map(|(id, entry)| rail_row(*id, entry))
            .collect()
    }

    /// Swap a webview's frames channel in as the sink for an
    /// EXISTING registry entry, and request a FULL so the new subscriber
    /// starts from a complete frame (the dock-window primitive needs).
    /// Re-attach (a panel rebuilt for the same terminal) is legal and
    /// idempotent — the actor's `request_full` is a cheap drop-in control
    /// message either way. A missing id is a clear error, not a silent no-op.
    pub fn attach_terminal(&self, id: TermId, sink: Arc<dyn EventSink>) -> Result<RailRow, String> {
        let row = {
            let mut inner = self.inner.lock().unwrap();
            let entry = inner
                .entries
                .get_mut(&id)
                .ok_or_else(|| format!("no such terminal: {id}"))?;
            *entry.sink.lock().unwrap_or_else(|e| e.into_inner()) = sink;
            entry.sink_awaiting_full.store(true, Ordering::SeqCst);
            (rail_row(id, entry), entry.handle.clone())
        };
        // Outside the registry lock: the actor's request_full is non-blocking,
        // but never hold a shared lock across it.
        row.1.request_full();
        Ok(row.0)
    }

    /// The control-surface listing: every live terminal with its
    /// byte-stream liveness fields.
    pub fn list_control(&self) -> Vec<ControlSnapshot> {
        let inner = self.inner.lock().unwrap();
        let mut rows: Vec<ControlSnapshot> = inner
            .entries
            .iter()
            .map(|(id, entry)| self.control_snapshot_of(*id, entry))
            .collect();
        rows.sort_by_key(|r| r.base.id);
        rows
    }

    /// One terminal's control-surface row, `None` when unknown.
    pub fn control_snapshot(&self, id: TermId) -> Option<ControlSnapshot> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .get(&id)
            .map(|entry| self.control_snapshot_of(id, entry))
    }

    /// The control row with the derived agent facts filled in.
    fn control_snapshot_of(&self, id: TermId, entry: &Entry) -> ControlSnapshot {
        let mut row = control_snapshot(id, entry);
        if let Some(meta) = row.agent.as_mut() {
            self.derive_awaiting(id, meta, row.child_alive);
        }
        row
    }

    /// ONE atomic write of `bytes` to the pty (the
    /// caller has already appended `\r` for `submit` — text and Enter must
    /// never be split into two writes), journaled on the entry. Returns
    /// `false` for an unknown id. A write to an exited child is refused by
    /// the handle and goes nowhere; the attempt is still journaled, and the
    /// caller's receipt shows no output came back.
    pub fn write_journaled(&self, id: TermId, bytes: &[u8], text: String, submit: bool) -> bool {
        self.write_journaled_as(id, bytes, text, submit, None)
    }

    /// [`Registry::write_journaled`], the journal naming `actor` as the
    /// sender (an agent's deliveries: `agent:<process id>`).
    pub fn write_journaled_as(
        &self,
        id: TermId,
        bytes: &[u8],
        text: String,
        submit: bool,
        actor: Option<&str>,
    ) -> bool {
        let handle = match self.handle(id) {
            Some(handle) => handle,
            None => return false,
        };
        let _ = handle.write_input(bytes);
        self.record_input_as(id, bytes.len(), text, submit, actor, None);
        true
    }

    /// Journal one delivery WITHOUT a pty write (the json
    /// transport writes its own stdin line; the audit trail is the same).
    pub fn record_input(&self, id: TermId, bytes_len: usize, text: String, submit: bool) {
        self.record_input_as(id, bytes_len, text, submit, None, None);
    }

    /// [`Registry::record_input`] with attribution: `actor` names who caused
    /// it (`source:<id>`), `via` how it travelled when not through the pty
    /// (`argv`, `launch`).
    pub fn record_input_as(
        &self,
        id: TermId,
        bytes_len: usize,
        text: String,
        submit: bool,
        actor: Option<&str>,
        via: Option<&str>,
    ) {
        let record = InputRecord {
            ts: epoch_ms(),
            bytes_len,
            text,
            submit,
            actor: actor.map(str::to_owned),
            via: via.map(str::to_owned),
        };
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.get_mut(&id) {
                if entry.input_journal.len() >= INPUT_JOURNAL_CAP {
                    entry.input_journal.pop_front();
                }
                entry.input_journal.push_back(record);
            }
        }
    }

    /// The input journal (oldest first, at most [`INPUT_JOURNAL_CAP`]);
    /// `None` for an unknown id.
    pub fn input_journal(&self, id: TermId) -> Option<Vec<InputRecord>> {
        self.inner
            .lock()
            .unwrap()
            .entries
            .get(&id)
            .map(|entry| entry.input_journal.iter().cloned().collect())
    }

    /// What the stats poller needs per tick: one row per live
    /// terminal, with the tree root and whether it is still alive. Kept
    /// separate from [`Registry::list`] deliberately — the pid is an internal
    /// fact, not part of the rail snapshot the frontend and the control
    /// listing read.
    pub fn stats_targets(&self) -> Vec<StatsTarget> {
        self.inner
            .lock()
            .map(|inner| {
                inner
                    .entries
                    .iter()
                    .map(|(id, entry)| StatsTarget {
                        id: *id,
                        pid: entry.pid,
                        alive: matches!(
                            entry.status,
                            ProcessStatus::Starting | ProcessStatus::Running
                        ),
                        marker: entry.pid.and(entry.handle.ownership().1),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The park/wake pair the stats poller blocks on while the registry is
    /// empty.
    pub fn stats_waker(&self) -> Arc<StatsWaker> {
        self.waker.clone()
    }

    /// Keep the listed size honest after a resize.
    pub fn set_size(&self, id: TermId, cols: u16, rows: u16) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.cols = cols;
                entry.rows = rows;
            }
        }
    }
}

/// Largest OSC 52 store (decoded UTF-8 bytes) the pump forwards. Nothing a
/// person means to paste comes near this; a payload past it is a flood, not a
/// copy. The frontend applies the same cap.
pub const OSC52_MAX_BYTES: usize = 100 * 1024;

/// The per-terminal event pump: forward frames as binary, everything else as a
/// `term://*` JSON event, and keep the entry's metadata current.
/// Runs until the actor's `TermEvent` sender drops (terminal closed or child
/// exited). `seq` is a per-terminal monotonic counter over every event the
/// actor emitted.
///
/// `_on_notify` is no longer read here: the OS notification it was named for
/// moved to the frontend's `os_notify` command, and the OSC 52 clipboard write
/// it later served is now gated by the frontend (see the `Clipboard` arm). The
/// parameter is left in place deliberately: `tests/pump.rs` pins the 4-arg
/// `create_terminal(cfg, sink, None, name)` shape.
// Everything the pump thread owns for the terminal's life, moved in once.
#[allow(clippy::too_many_arguments)]
fn spawn_pump(
    term_id: TermId,
    rx: Receiver<TermEvent>,
    sink: Arc<Mutex<Arc<dyn EventSink>>>,
    sink_awaiting_full: Arc<AtomicBool>,
    registry: Arc<Mutex<Inner>>,
    _on_notify: Option<AppHandle>,
    // The owning Registry, held so the `close_on_exit` exit branch
    // can dispatch a real `Registry::close` (which needs the whole registry,
    // not just the inner lock) OFF the registry lock and OFF this thread.
    registry_owned: Registry,
    // The record + run this entry runs for, when durable. Captured at spawn
    // because the entry is already gone from the registry by the time the
    // pump sees its channel close.
    record: Option<RecordBinding>,
    // Set while a clean stop is under way (see `Entry::stopping`).
    stopping: Arc<AtomicBool>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut seq = 0u64;
        // term://activity rate limiter: at most one emit per second.
        let started_at = Instant::now();
        let mut activity = ActivityLimiter::new(Duration::from_secs(1));
        // True once this run's exit reached the recorder, so the pump's end
        // (a close) does not also report a stop for it.
        let mut exit_recorded = false;
        // The row's last title (status symbols off), kept here as well as on
        // the entry: the entry is gone by the time a close ends the pump.
        let mut last_title: Option<String> = None;
        while let Ok(event) = rx.recv() {
            seq += 1;
            // Read the CURRENT sink once per event. A mid-life swap
            // ([`Registry::attach_terminal`]) therefore takes effect for the
            // very next event — never the event it was racing — and an event
            // is never split across two sinks. The lock is a pointer swap: it
            // is only contended on the rare attach path, not the frame path.
            let sink: Arc<dyn EventSink> = sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match event {
                TermEvent::Frame(frame) => {
                    // After an attach, hold deltas
                    // until the forced FULL flows — the fresh subscriber's
                    // decoder is empty and a racing delta would seed it with
                    // a partial picture. Seq/status below still advance.
                    let deliver = if sink_awaiting_full.load(Ordering::SeqCst) {
                        if frame.kind == FrameKind::Full {
                            sink_awaiting_full.store(false, Ordering::SeqCst);
                            true
                        } else {
                            false
                        }
                    } else {
                        true
                    };
                    if deliver {
                        let mut buf = Vec::new();
                        encode_frame(&frame, &mut buf);
                        sink.send_binary(buf);
                    }
                    if let Ok(mut inner) = registry.lock() {
                        if let Some(entry) = inner.entries.get_mut(&term_id) {
                            entry.seq = frame.seq;
                        }
                    }
                    // spawn = starting → running on the first frame.
                    apply_status(
                        term_id,
                        seq,
                        StatusEvent::FirstFrame,
                        None,
                        &sink,
                        &registry,
                    );
                    // Activity is emit-only and rate-limited: the rail shows a
                    // subtle dot for hidden terminals that produced output.
                    if activity.due(started_at.elapsed().as_millis() as u64) {
                        sink.emit_json(JsonEvent {
                            event: "term://activity",
                            term_id,
                            seq,
                            data: json_map(&[]),
                        });
                    }
                }
                TermEvent::Title(title) => {
                    // A row named after its title reads without the
                    // program's status symbol in front (`✳ Fixing the
                    // parser`): the symbol says what the program is doing
                    // right now, the row's dot already says that.
                    let title = crate::row_title::strip_status_symbols(&title).to_owned();
                    last_title = Some(title.clone()).filter(|t| !t.trim().is_empty());
                    if let Ok(mut inner) = registry.lock() {
                        if let Some(entry) = inner.entries.get_mut(&term_id) {
                            entry.title = last_title.clone();
                        }
                    }
                    push(
                        term_id,
                        seq,
                        "term://title",
                        &sink,
                        json_map(&[("title", json!(title))]),
                    )
                }
                TermEvent::Bell => push(term_id, seq, "term://bell", &sink, json_map(&[])),
                // Removed the unconditional OS notification that used
                // to fire here: "pump keeps emitting raw events — filtering
                // happens at the decision function, so levels change with zero
                // Rust churn". The frontend now runs
                // `decide(event_kind, level, is_active, window_focused)` on
                // this event and calls `os_notify` only when the answer says
                // to.
                TermEvent::Notify { title, body } => push(
                    term_id,
                    seq,
                    "term://notify",
                    &sink,
                    json_map(&[("title", json!(title)), ("body", json!(body))]),
                ),
                TermEvent::PromptMark { kind, row } => {
                    let kind = match kind {
                        MarkKind::PromptStart => "prompt_start",
                        MarkKind::PromptEnd => "prompt_end",
                        MarkKind::CommandStart => "command_start",
                        MarkKind::CommandEnd => "command_end",
                    };
                    push(
                        term_id,
                        seq,
                        "term://prompt_mark",
                        &sink,
                        json_map(&[("kind", json!(kind)), ("row", json!(row))]),
                    );
                }
                TermEvent::HyperlinkTable(links) => {
                    let links: Vec<_> = links
                        .iter()
                        .map(|(id, uri)| json!({"id": id, "uri": uri}))
                        .collect();
                    push(
                        term_id,
                        seq,
                        "term://links",
                        &sink,
                        json_map(&[("links", json!(links))]),
                    );
                }
                TermEvent::SearchStatus { total } => {
                    // Low-rate (new search / resize / request_full only): the
                    // frontend's "N matches" label. The count is a scan-time
                    // snapshot and can drift stale as scrollback scrolls.
                    push(
                        term_id,
                        seq,
                        "term://search",
                        &sink,
                        json_map(&[("total", json!(total))]),
                    );
                }
                TermEvent::Clipboard(text) => {
                    // OSC 52 store. ClipboardLoad is deliberately unanswered:
                    // a terminal that can READ the OS clipboard is an
                    // exfiltration surface, so only the store direction is
                    // forwarded (documented asymmetry).
                    //
                    // The pump does NOT write the OS clipboard itself: any
                    // program's output can carry this sequence, so whether it
                    // lands is the `clipboardWrites` setting's call (off / ask
                    // / allow), enforced by the frontend — the only layer that
                    // can put a confirm in front of the user. It writes through
                    // `write_clipboard_text` once allowed. Oversized payloads
                    // stop here so a hostile stream cannot push megabytes
                    // through the event bus at all.
                    if text.len() > OSC52_MAX_BYTES {
                        eprintln!(
                            "[clipboard] terminal {term_id}: dropped an OSC 52 write of {} bytes (cap {OSC52_MAX_BYTES})",
                            text.len()
                        );
                        continue;
                    }
                    push(
                        term_id,
                        seq,
                        "term://clipboard",
                        &sink,
                        json_map(&[("text", json!(text))]),
                    );
                }
                TermEvent::Session { id, source } => {
                    // The child named its session (announced, or matched in
                    // a printed line). Every sighting is applied, so the
                    // latest one — an id printed on the way out — wins.
                    let source = match source {
                        actor::SessionSource::Announced => SessionSource::Announced,
                        actor::SessionSource::Matched => SessionSource::Regex,
                    };
                    let provider = registry_owned.session_provider(term_id).unwrap_or_default();
                    let session = Session::new(provider, id, source, epoch_ms());
                    if let Some((binding, changed)) =
                        registry_owned.record_session(term_id, session.clone())
                    {
                        if changed {
                            push(
                                term_id,
                                seq,
                                TERM_SESSION,
                                &sink,
                                session_map(binding.as_ref(), &session),
                            );
                        }
                    }
                }
                TermEvent::Summary { text } => {
                    // The child posted a summary of its run. Handled before
                    // the exit that may follow it in the same flush, so one
                    // printed on the way out still lands on the open run.
                    if let SummaryOutcome::Stored {
                        binding,
                        changed: true,
                    } = registry_owned.record_summary(term_id, text.clone(), SummarySource::Osc)
                    {
                        push(
                            term_id,
                            seq,
                            TERM_SUMMARY,
                            &sink,
                            summary_map(binding.as_ref(), &text, SummarySource::Osc),
                        );
                    }
                }
                TermEvent::Status(state) => {
                    // The program reported what it is doing. Only a change
                    // is news; the webview derives attention from it.
                    if registry_owned.record_program_status(term_id, state) == Some(true) {
                        push(
                            term_id,
                            seq,
                            TERM_PROGRAM_STATUS,
                            &sink,
                            json_map(&[("status", json!(state))]),
                        );
                    }
                }
                TermEvent::Exited(status) => {
                    // The row's agent token dies with its run: a resumed or
                    // restarted row is given a new one.
                    registry_owned.tokens.revoke(term_id);
                    registry_owned.launch_files.forget(term_id);
                    registry_owned.contained.forget(term_id);
                    // An exit during a clean stop is the stop's to report:
                    // the row reads stopped, no exit hook runs (nothing is
                    // restarted), and the stop records the run.
                    let stopping_now = stopping.load(Ordering::SeqCst);
                    let event = if stopping_now {
                        StatusEvent::UserClosed
                    } else {
                        StatusEvent::Exited {
                            code: status.code,
                            success: status.success,
                        }
                    };
                    apply_status(term_id, seq, event, status.code, &sink, &registry);
                    // Fire the auto_restart hook OUTSIDE the registry
                    // lock: the project runner re-locks its own state and may
                    // spawn a respawn thread, but must never contend on the
                    // registry mutex while this pump still holds it.
                    // Read the spawn's `close_on_exit` flag in the
                    // same lock — the close itself happens OFF the lock and
                    // OFF this thread, below.
                    let ended_at_ms = epoch_ms();
                    let (on_exit, close_on_exit, handle, started_at_ms) = match registry.lock() {
                        Ok(mut inner) => {
                            if let Some(entry) = inner.entries.get_mut(&term_id) {
                                entry.exit_code = status.code;
                                entry.ended_at_ms = Some(ended_at_ms);
                                entry.success = Some(status.success);
                                // An ended run reports nothing: a `blocked`
                                // left behind would hold deliveries forever.
                                entry.program_status = None;
                                (
                                    entry.on_exit.clone(),
                                    entry.close_on_exit,
                                    Some(entry.handle.clone()),
                                    entry.started_at_ms,
                                )
                            } else {
                                (None, false, None, ended_at_ms)
                            }
                        }
                        Err(_) => (None, false, None, ended_at_ms), // poisoned: nothing to report
                    };
                    let mut late_exit = None;
                    let mut program_missing = false;
                    // The record's run ends HERE, before `on_exit`: a project
                    // command's exit handler may respawn into this same
                    // terminal id, replacing the actor whose screen holds
                    // the tail. The actor outlives its child, so the dump is
                    // an ordinary request; a json agent's output is its event
                    // ring, not a screen.
                    if let (Some(binding), Some(handle)) = (record.as_ref(), handle) {
                        if let Some(recorder) = registry_owned.run_recorder() {
                            let json_agent = registry_owned.json_agent(term_id);
                            // A json agent's adapter holds the CLI's own
                            // session id: copied onto the run once more at
                            // exit, so a run that ended before its hooks
                            // caught up still resumes.
                            if let Some(session_id) =
                                json_agent.as_ref().and_then(|agent| agent.session_id())
                            {
                                let provider =
                                    registry_owned.session_provider(term_id).unwrap_or_default();
                                let session = Session::new(
                                    provider,
                                    session_id,
                                    SessionSource::Json,
                                    ended_at_ms,
                                );
                                if let Some((binding, true)) =
                                    registry_owned.record_session(term_id, session.clone())
                                {
                                    push(
                                        term_id,
                                        seq,
                                        TERM_SESSION,
                                        &sink,
                                        session_map(binding.as_ref(), &session),
                                    );
                                }
                            }
                            let (tail_kind, tail) = match json_agent {
                                Some(agent) => {
                                    (TailKind::Events, events_tail(agent.events_since(0)))
                                }
                                None => (TailKind::Text, text_tail(handle.dump_text(TAIL_LINES))),
                            };
                            if !stopping_now {
                                let mut ended = Run::begin("", started_at_ms, tail_kind);
                                ended.finish(
                                    ended_at_ms,
                                    status.code,
                                    status.success,
                                    tail.clone(),
                                );
                                program_missing = ended.program_was_missing();
                                late_exit = Some((
                                    recorder,
                                    binding.clone(),
                                    RunExit {
                                        ended_at_ms,
                                        exit_code: status.code,
                                        success: status.success,
                                        tail_kind,
                                        tail,
                                    },
                                    last_title.clone(),
                                ));
                            }
                        }
                        exit_recorded = true;
                    }
                    let on_exit = on_exit.filter(|_| !stopping_now);
                    // The run's exit fact and the exit hook both take other
                    // components' locks (the record store, the project
                    // runner). They run on a thread of their own, in that
                    // order, so whoever joins this pump while holding one of
                    // those locks (a stop) never waits on itself.
                    if late_exit.is_some() || on_exit.is_some() {
                        std::thread::spawn(move || {
                            if let Some((recorder, binding, exit, title)) = late_exit {
                                if let Some(title) = title {
                                    recorder.run_title(
                                        &binding.record_id,
                                        &binding.run_uuid,
                                        &title,
                                    );
                                }
                                recorder.run_exited(&binding.record_id, &binding.run_uuid, exit);
                            }
                            if let Some(on_exit) = on_exit {
                                on_exit(term_id, status.code, status.success);
                            }
                        });
                    }
                    push(
                        term_id,
                        seq,
                        "term://exited",
                        &sink,
                        json_map(&[
                            ("code", json!(status.code)),
                            ("success", json!(status.success)),
                            ("program_missing", json!(program_missing)),
                        ]),
                    );
                    // `close_on_exit`: the exit branch's LAST act.
                    // This runs OFF the registry lock (the on_exit precedent
                    // above) and OFF this pump thread: `Registry::close` joins
                    // the pump, so calling it inline would deadlock on our own
                    // JoinHandle. A NON-ZERO exit closes too — the notification
                    // and the `term://exited` event already carried the
                    // failure; a lingering row is not the error report.
                    if close_on_exit {
                        let close = registry_owned.clone();
                        std::thread::spawn(move || {
                            let _ = close.close_on_exit(term_id);
                        });
                    }
                }
            }
        }
        // The channel closed: the entry was closed (or the app is shutting
        // down) while the run was still open, so the run ends as `stopped`.
        // Reported from a detached thread: whoever closed us may be holding
        // its own store lock while it joins this pump, and the recorder
        // needs that lock. The run-uuid rule makes the delay harmless — a
        // restart that lands first simply makes this stop stale.
        // A clean stop reports its run itself, with the step that ended it.
        let stopped_cleanly = stopping.load(Ordering::SeqCst);
        if let (Some(binding), false) = (record, exit_recorded || stopped_cleanly) {
            if let Some(recorder) = registry_owned.run_recorder() {
                std::thread::spawn(move || {
                    if let Some(title) = last_title {
                        recorder.run_title(&binding.record_id, &binding.run_uuid, &title);
                    }
                    recorder.run_stopped(&binding.record_id, &binding.run_uuid, epoch_ms());
                });
            }
        }
    })
}

/// The automatic text tail: the dump is history + the whole screen, oldest
/// first, so trailing blank screen rows (below the cursor) are dropped and
/// the last [`TAIL_LINES`] of what remains are kept.
pub fn text_tail(mut rows: Vec<String>) -> Vec<Value> {
    while rows.last().is_some_and(|row| row.trim().is_empty()) {
        rows.pop();
    }
    let skip = rows.len().saturating_sub(TAIL_LINES);
    rows.into_iter().skip(skip).map(Value::String).collect()
}

/// The automatic events tail: the last [`TAIL_LINES`] typed events of a
/// json-transport agent, serialized as the `/agent_events` rows are.
pub fn events_tail(events: Vec<crate::agent_json::AgentEvent>) -> Vec<Value> {
    let skip = events.len().saturating_sub(TAIL_LINES);
    events
        .into_iter()
        .skip(skip)
        .filter_map(|event| serde_json::to_value(event).ok())
        .collect()
}

/// The `term://session` payload: which run, and the session it learned.
pub fn session_map(
    binding: Option<&RecordBinding>,
    session: &Session,
) -> serde_json::Map<String, Value> {
    json_map(&[
        ("record_id", json!(binding.map(|b| b.record_id.as_str()))),
        ("run_uuid", json!(binding.map(|b| b.run_uuid.as_str()))),
        ("session", json!(session)),
    ])
}

/// The `term://summary` payload: which run, and the summary it was given.
pub fn summary_map(
    binding: Option<&RecordBinding>,
    text: &str,
    source: SummarySource,
) -> serde_json::Map<String, Value> {
    json_map(&[
        ("record_id", json!(binding.map(|b| b.record_id.as_str()))),
        ("run_uuid", json!(binding.map(|b| b.run_uuid.as_str()))),
        ("summary", json!(text)),
        ("summary_source", json!(source)),
    ])
}

/// Broadcast `term://summary` off an app handle — for a summary posted
/// outside the pump (`set_summary` over the control surface). `seq` is 0,
/// as for [`emit_session`].
pub fn emit_summary(
    app: &AppHandle,
    term_id: TermId,
    binding: Option<&RecordBinding>,
    text: &str,
    source: SummarySource,
) {
    let event = JsonEvent {
        event: TERM_SUMMARY,
        term_id,
        seq: 0,
        data: summary_map(binding, text, source),
    };
    let _ = app.emit(event.event, &event);
}

/// Broadcast `term://session` off an app handle — for the sightings that
/// arrive outside the pump (a json agent's typed event, a `set_session`
/// over the control surface). `seq` is 0: these are not in the frame
/// stream.
pub fn emit_session(
    app: &AppHandle,
    term_id: TermId,
    binding: Option<&RecordBinding>,
    session: &Session,
) {
    let event = JsonEvent {
        event: TERM_SESSION,
        term_id,
        seq: 0,
        data: session_map(binding, session),
    };
    let _ = app.emit(event.event, &event);
}

/// An agent's binding: its record id with the spawn uuid as the run uuid.
fn agent_binding(meta: &AgentMeta, record: Option<String>) -> Option<RecordBinding> {
    record.map(|record_id| RecordBinding {
        record_id,
        run_uuid: meta.spawn_uuid.clone(),
    })
}

/// Apply a status event to the entry; when the status actually changed, emit a
/// `term://status` event carrying the status string and the current exit code.
fn apply_status(
    term_id: TermId,
    seq: u64,
    event: StatusEvent,
    exit_code: Option<i32>,
    sink: &Arc<dyn EventSink>,
    registry: &Arc<Mutex<Inner>>,
) {
    let (changed, status) = {
        let mut inner = match registry.lock() {
            Ok(inner) => inner,
            Err(_) => return, // poisoned: the terminal is gone anyway
        };
        match inner.entries.get_mut(&term_id) {
            Some(entry) => {
                let next = transition(entry.status, event);
                let changed = next != entry.status;
                entry.status = next;
                (changed, next)
            }
            None => return, // terminal already closed: nothing to announce
        }
    };
    if changed {
        let data = json_map(&[
            ("status", json!(status.as_str())),
            ("exit_code", json!(exit_code)),
        ]);
        push(term_id, seq, "term://status", sink, data);
    }
}

/// Build and forward one JSON event.
fn push(
    term_id: TermId,
    seq: u64,
    kind: &'static str,
    sink: &Arc<dyn EventSink>,
    data: serde_json::Map<String, serde_json::Value>,
) {
    sink.emit_json(JsonEvent {
        event: kind,
        term_id,
        seq,
        data,
    });
}

/// The ONE `Entry` → rail-row conversion, shared by [`Registry::list`] and the
/// control snapshot below (which flattens it).
fn snapshot_of(id: TermId, entry: &Entry) -> TerminalSnapshot {
    TerminalSnapshot::new(
        id,
        entry.name.clone(),
        entry.status,
        entry.exit_code,
        entry.cols,
        entry.rows,
        entry.seq,
    )
}

/// The rich-row conversion for `list_terminals` / `attach_terminal`.
/// `kind` reuses the created-event vocabulary, so the frontend places a row
/// identically whether it learned of it from the broadcast or the reconcile.
fn rail_row(id: TermId, entry: &Entry) -> RailRow {
    RailRow {
        base: snapshot_of(id, entry),
        kind: if entry.agent.is_some() {
            "agent"
        } else if entry.command {
            "process"
        } else {
            "terminal"
        },
        project_id: entry_project(entry),
        agent_tool_id: entry.agent.as_ref().map(|meta| meta.tool_id),
        run_as: entry.agent.as_ref().and_then(|meta| meta.run_as.clone()),
        parent_process_id: entry.agent.as_ref().and_then(|meta| meta.parent_process_id),
        record_id: entry.record.clone(),
        last_run: entry.record.as_ref().map(|_| run_head(entry)),
        program_status: entry.program_status,
        stopping: entry.stop.is_some() && entry.stopping.load(Ordering::SeqCst),
    }
}

fn control_snapshot(id: TermId, entry: &Entry) -> ControlSnapshot {
    let io = entry.handle.io();
    ControlSnapshot {
        base: snapshot_of(id, entry),
        output_bytes: io.output_bytes(),
        last_output_at: io.last_output_ms(),
        has_output: io.has_output(),
        child_alive: io.child_alive(),
        kind: if entry.agent.is_some() {
            "agent"
        } else {
            "shell"
        },
        agent: entry.agent.clone(),
        uuid: entry.uuid.clone(),
        project_id: entry_project(entry),
        close_on_exit: entry.close_on_exit,
        record_id: entry.record.clone(),
        last_run: entry.record.as_ref().map(|_| run_head(entry)),
        program_status: entry.program_status,
    }
}

/// The live row's view of its current run: the registry knows the run uuid
/// (the entry's), when it started, and — once observed — how it ended. The
/// tail is never on a row (`tail_len: 0` here; the stored head has it).
fn run_head(entry: &Entry) -> RunHead {
    RunHead {
        run_uuid: entry.uuid.clone(),
        status: entry.status,
        started_at_ms: entry.started_at_ms,
        ended_at_ms: entry.ended_at_ms,
        exit_code: entry.exit_code,
        success: entry.success,
        tail_kind: match entry.agent.as_ref().map(|meta| meta.transport) {
            Some(crate::agent_tools::Transport::Json) => TailKind::Events,
            _ => TailKind::Text,
        },
        tail_len: 0,
        summary: entry.summary.as_ref().map(|(text, _)| text.clone()),
        summary_source: entry.summary.as_ref().map(|(_, source)| *source),
        session: entry.session.clone(),
        stopped_by: None,
        title: entry.title.clone(),
        interrupted: false,
        // Read off the tail, which a live row does not carry.
        program_missing: false,
    }
}

/// Whether walking `id`'s `spawned_by` links reaches `root` (bounded: a
/// chain longer than the registry is a cycle and reaches nothing).
fn subtree_contains(inner: &Inner, root: TermId, id: TermId) -> bool {
    let mut at = id;
    for _ in 0..=inner.entries.len() {
        if at == root {
            return inner.entries.contains_key(&root);
        }
        match inner.entries.get(&at).and_then(|e| e.spawned_by) {
            Some(parent) => at = parent,
            None => return false,
        }
    }
    false
}

fn entry_project(entry: &Entry) -> Option<u32> {
    entry
        .project_id
        .or_else(|| entry.agent.as_ref().and_then(|meta| meta.project_id))
}

fn live_row(entry: &Entry) -> LiveRow {
    let io = entry.handle.io();
    LiveRow {
        uuid: entry.uuid.clone(),
        name: entry.name.clone(),
        project_id: entry_project(entry),
        child_alive: io.child_alive(),
        last_output_at: io.last_output_ms(),
        output_bytes: io.output_bytes(),
    }
}

/// `env` with exactly one run marker, `uuid`: any other value it held is
/// dropped (the stop and the stats find a run's processes by the marker).
pub fn set_spawn_marker(env: &mut Vec<(String, String)>, uuid: &str) {
    env.retain(|(k, _)| k != term_core::stop::SPAWN_MARKER_ENV);
    env.push((
        term_core::stop::SPAWN_MARKER_ENV.to_owned(),
        uuid.to_owned(),
    ));
}

fn json_map(pairs: &[(&str, serde_json::Value)]) -> serde_json::Map<String, serde_json::Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text tail drops the blank screen rows below the cursor, keeps
    /// blank lines INSIDE the output, and caps at the tail length from the
    /// end (the newest lines win).
    /// A spawn's env never keeps a run marker it arrived with: the run's
    /// own replaces it, so a stop cannot be pointed at another run's
    /// processes.
    #[test]
    fn a_spawn_marker_in_the_requested_env_is_replaced_by_the_runs_own() {
        let marker = term_core::stop::SPAWN_MARKER_ENV;
        let mut env = vec![
            ("A".to_owned(), "1".to_owned()),
            (marker.to_owned(), "another-rows-uuid".to_owned()),
            (marker.to_owned(), "and-another".to_owned()),
        ];
        set_spawn_marker(&mut env, "this-run");
        let markers: Vec<&str> = env
            .iter()
            .filter(|(k, _)| k == marker)
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(markers, ["this-run"]);
        assert!(env.contains(&("A".to_owned(), "1".to_owned())));
    }

    #[test]
    fn text_tail_trims_trailing_blanks_and_keeps_the_newest_lines() {
        let rows: Vec<String> = ["one", "", "three", "   ", ""]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            text_tail(rows),
            vec![json!("one"), json!(""), json!("three")]
        );
        assert!(text_tail(vec![String::new(); 5]).is_empty());

        let many: Vec<String> = (0..TAIL_LINES + 5).map(|i| format!("line {i}")).collect();
        let tail = text_tail(many);
        assert_eq!(tail.len(), TAIL_LINES);
        assert_eq!(tail[0], json!("line 5"));
        assert_eq!(
            tail[TAIL_LINES - 1],
            json!(format!("line {}", TAIL_LINES + 4))
        );
    }
}
