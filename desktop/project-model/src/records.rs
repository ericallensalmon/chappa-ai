//! Durable row records: what a rail row is when no terminal is attached.
//!
//! A rail row's identity used to be its terminal id, so an exit left a dead
//! pane, a close dropped the row and a restart forgot every agent. A RECORD
//! separates the two: it has a stable `record_id` (a random 128-bit hex
//! string, never a terminal id — terminal ids restart at 1 every launch and
//! recycle) and points at its CURRENT terminal only while one is live.
//!
//! Three kinds of row get a record:
//! - a **command** — the process definition the store already owns; its
//!   record state (`record_id`, `last_run`) rides the per-command
//!   `ProcessOverride` so an untouched file stays byte-identical;
//! - an **agent** — the durable half of a spawn request ([`AgentRecord`]);
//! - a **terminal** — a shell ([`TerminalRecord`]);
//! - a **job** — the pane a source opened to run one of its jobs
//!   ([`JobRecord`]). It is history, not a recipe: running the job again is
//!   the source's own action again (which mints a new job id and a new
//!   record), so a job record is never started or resumed from here.
//!
//! Every record keeps `last_run`: the denormalized head of the run ledger
//! (`runs` in coordination.db, last [`RUNS_RETAINED`] per record), so the
//! rail opens without touching the database. A run is tagged by its
//! `run_uuid` (the spawn uuid of the terminal that ran it) and every LATE
//! fact about a run — exit, tail, and later a summary or a session id —
//! carries that uuid and is dropped when the record has moved on to a newer
//! run ([`RunUpdate::Stale`]). That rule is what makes a respawn into the
//! same terminal id, a close racing an exit, or a slow writer harmless.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use term_core::status::ProcessStatus;
use term_core::stop::StopEnd;

/// How many output lines (or, for a json-transport agent, typed events) the
/// automatic tail keeps when a run exits. Enough to read why something
/// stopped; small enough that projects.json stays a quick read.
pub const TAIL_LINES: usize = 200;

/// Runs kept per record in the ledger; older rows are pruned on insert.
pub const RUNS_RETAINED: usize = 20;

/// Job records kept per project (and in the workspace). Every run of a
/// source job is a new record, so without a cap a busy stack would grow
/// projects.json forever; the oldest finished ones go first.
pub const JOB_RECORDS_RETAINED: usize = 50;

/// A fresh record id: 16 random bytes as lowercase hex, the same form as a
/// spawn uuid. An RNG failure is an error, never a weaker fallback — two
/// records sharing an id would merge their histories.
pub fn new_record_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("cannot generate a record id: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The record kinds, as they appear on the wire and in the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecordKind {
    Command,
    Agent,
    Terminal,
    Job,
}

impl RecordKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RecordKind::Command => "command",
            RecordKind::Agent => "agent",
            RecordKind::Terminal => "terminal",
            RecordKind::Job => "job",
        }
    }

    /// Whether a record of this kind can be started again from its row. A
    /// job cannot: what it ran belongs to the source, and running it again
    /// is the source's action (a new job, a new record) — never a replay of
    /// an old argv the source may no longer stand behind.
    pub fn can_start(self) -> bool {
        !matches!(self, RecordKind::Job)
    }

    /// Whether a record of this kind can continue a provider session.
    pub fn can_resume(self) -> bool {
        matches!(self, RecordKind::Agent)
    }
}

/// What the automatic tail holds: terminal text lines, or — for a
/// json-transport agent, whose output is typed events rather than a screen —
/// the serialized events themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TailKind {
    #[default]
    Text,
    Events,
}

impl TailKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TailKind::Text => "text",
            TailKind::Events => "events",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "events" => TailKind::Events,
            _ => TailKind::Text,
        }
    }
}

/// How a run's [`Session`] id was learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSource {
    /// The CLI's machine-mode event stream carried it (exact, no scraping).
    Json,
    /// The tool's configured regex matched a printed line.
    Regex,
    /// The process announced it (`OSC 777;session;<id>`).
    Announced,
    /// The process set it through the control surface (`set_session`).
    Mcp,
    /// This run was STARTED as a resume of that id; the provider has not
    /// (yet) confirmed it by naming the session itself.
    Resume,
}

/// The provider's own identity for the conversation a run is (or was)
/// having — the ONE thing a resume needs. Never a transcript: whether the
/// conversation can be picked up again depends on the provider's own
/// history, not on anything stored here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// The tool type that owns the id (`claude`, `opencode`, `custom`, …).
    pub provider: String,
    pub session_id: String,
    pub captured_at_ms: u64,
    pub source: SessionSource,
    /// When this run was started as a resume: the id it was asked to
    /// continue, kept even after the provider names the session again, so
    /// the row can say what it was resumed from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
}

impl Session {
    pub fn new(
        provider: impl Into<String>,
        session_id: impl Into<String>,
        source: SessionSource,
        captured_at_ms: u64,
    ) -> Self {
        Self {
            provider: provider.into(),
            session_id: session_id.into(),
            captured_at_ms,
            source,
            resumed_from: None,
        }
    }

    /// The last four characters of the id — what a row label shows.
    pub fn short_id(&self) -> &str {
        let n = self.session_id.len();
        let cut = self
            .session_id
            .char_indices()
            .map(|(i, _)| i)
            .nth(n.saturating_sub(4).min(n));
        &self.session_id[cut.unwrap_or(0)..]
    }
}

/// Who posted a run's [`Run::summary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummarySource {
    /// The process printed `OSC 777;summary;<text>`.
    Osc,
    /// The process (or anyone on its behalf) called `set_summary` over the
    /// control surface.
    Mcp,
}

impl SummarySource {
    pub fn as_str(self) -> &'static str {
        match self {
            SummarySource::Osc => "osc",
            SummarySource::Mcp => "mcp",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "osc" => Some(SummarySource::Osc),
            "mcp" => Some(SummarySource::Mcp),
            _ => None,
        }
    }
}

/// One run of a record. Serialized the same way in projects.json /
/// workspace.json (`last_run`) and on the ledger route. `summary` is what
/// the process said its run was about (markdown, capped — see
/// [`Run::set_summary`]); `session` is the provider session the run is (or
/// was) having, when one was learned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub run_uuid: String,
    /// `running` while the terminal is live; `exited` / `failed` once the
    /// child's exit was observed; `stopped` when the row was closed before
    /// that (the user closed it, the app quit, or a crash — reconciled to
    /// `exited` with no exit code at the next launch).
    pub status: ProcessStatus,
    pub started_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
    #[serde(default)]
    pub tail_kind: TailKind,
    /// The last [`TAIL_LINES`] lines (`tail_kind: text`, strings) or events
    /// (`tail_kind: events`, objects) at exit; empty while running.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tail: Vec<Value>,
    /// The run's summary, posted by the process itself. Read leniently: a
    /// file written while this slot was still an untyped reservation (any
    /// JSON) loads instead of failing the whole store.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "summary_text"
    )]
    pub summary: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub summary_source: Option<SummarySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Session>,
    /// For a run a clean stop ended: the step it ended after (interrupt,
    /// terminate, hangup, forced). Only `forced` is worth an error mark.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub stopped_by: Option<StopEnd>,
    /// The row's name as the program last titled it (status symbols
    /// taken off), kept when the run ends so a stopped row still reads
    /// the way the live one did instead of falling back to the tool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The run ended because the app went away (it quit, crashed or was
    /// killed) rather than because the program exited or someone stopped
    /// it: what an offer to resume after a restart is built from.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
}

/// A stored summary: a string, or the `text` of an object an earlier build
/// may have written into the reserved slot; anything else reads as absent.
fn summary_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(text) => Some(text),
        Value::Object(map) => map.get("text").and_then(Value::as_str).map(str::to_owned),
        _ => None,
    })
}

/// Any value this build does not understand reads as absent.
fn lenient<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

impl Run {
    /// A run that just started.
    pub fn begin(run_uuid: impl Into<String>, started_at_ms: u64, tail_kind: TailKind) -> Self {
        Self {
            run_uuid: run_uuid.into(),
            status: ProcessStatus::Running,
            started_at_ms,
            ended_at_ms: None,
            exit_code: None,
            success: None,
            tail_kind,
            tail: Vec::new(),
            summary: None,
            summary_source: None,
            session: None,
            stopped_by: None,
            title: None,
            interrupted: false,
        }
    }

    /// The child exited: record the outcome and the automatic tail.
    pub fn finish(
        &mut self,
        ended_at_ms: u64,
        exit_code: Option<i32>,
        success: bool,
        tail: Vec<Value>,
    ) {
        self.status = if success {
            ProcessStatus::Exited
        } else {
            ProcessStatus::Failed
        };
        self.ended_at_ms = Some(ended_at_ms);
        self.exit_code = exit_code;
        self.success = Some(success);
        self.tail = tail;
    }

    /// The row was closed while the child was still running.
    pub fn stop(&mut self, ended_at_ms: u64) {
        self.status = ProcessStatus::Stopped;
        self.ended_at_ms = Some(ended_at_ms);
    }

    /// A clean stop ended the run: stopped, with the step that ended it,
    /// the exit the child reported on the way out (if it was seen) and the
    /// screen as the stop left it.
    pub fn stop_cleanly(
        &mut self,
        ended_at_ms: u64,
        end: StopEnd,
        exit_code: Option<i32>,
        success: Option<bool>,
        tail: Vec<Value>,
    ) {
        self.status = ProcessStatus::Stopped;
        self.ended_at_ms = Some(ended_at_ms);
        self.exit_code = exit_code;
        self.success = success;
        self.tail_kind = TailKind::Text;
        self.tail = tail;
        self.stopped_by = Some(end);
    }

    /// The provider named the session: the id replaces whatever the run
    /// held (a later sighting wins — an id printed at exit is the one to
    /// resume), while `resumed_from` survives so the row can still say what
    /// this run continued.
    pub fn set_session(&mut self, mut session: Session) {
        if session.resumed_from.is_none() {
            session.resumed_from = self.session.as_ref().and_then(|s| s.resumed_from.clone());
        }
        self.session = Some(session);
    }

    /// The process posted a summary of this run: it replaces any earlier
    /// one (a process refines its summary as it goes — last writer wins,
    /// whichever path it came by). The text is stored as given; writers cap
    /// it first.
    pub fn set_summary(&mut self, text: impl Into<String>, source: SummarySource) {
        self.summary = Some(text.into());
        self.summary_source = Some(source);
    }

    /// The app quit while the run was still going: stopped, and marked as
    /// cut off by the app rather than ended on purpose.
    pub fn interrupt(&mut self, ended_at_ms: u64) {
        self.stop(ended_at_ms);
        self.interrupted = true;
    }

    /// True while no end has been recorded — the only state a late fact may
    /// still land on.
    pub fn is_open(&self) -> bool {
        matches!(
            self.status,
            ProcessStatus::Starting | ProcessStatus::Running
        )
    }

    /// A run still `running` when the app starts was interrupted by a crash
    /// or a hard kill: nothing observed its exit, so it ends as `exited`
    /// with no exit code, no success and whatever tail it had. Returns true
    /// when something changed.
    pub fn reconcile_crash(&mut self) -> bool {
        if !self.is_open() {
            return false;
        }
        self.status = ProcessStatus::Exited;
        self.exit_code = None;
        self.success = None;
        self.interrupted = true;
        true
    }

    /// The row-surface projection: everything but the tail itself.
    pub fn head(&self) -> RunHead {
        RunHead {
            run_uuid: self.run_uuid.clone(),
            status: self.status,
            started_at_ms: self.started_at_ms,
            ended_at_ms: self.ended_at_ms,
            exit_code: self.exit_code,
            success: self.success,
            tail_kind: self.tail_kind,
            tail_len: self.tail.len(),
            summary: self.summary.clone(),
            summary_source: self.summary_source,
            session: self.session.clone(),
            stopped_by: self.stopped_by,
            title: self.title.clone(),
            interrupted: self.interrupted,
        }
    }
}

/// `last_run` minus the tail — what every row surface broadcasts (the tail is
/// fetched through the ledger route, never pushed with a row). `tail_len`
/// says whether there is anything to fetch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunHead {
    pub run_uuid: String,
    pub status: ProcessStatus,
    pub started_at_ms: u64,
    pub ended_at_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub success: Option<bool>,
    pub tail_kind: TailKind,
    pub tail_len: usize,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "summary_text"
    )]
    pub summary: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub summary_source: Option<SummarySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Session>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub stopped_by: Option<StopEnd>,
    /// The row's name as the program last titled it (status symbols
    /// taken off), kept when the run ends so a stopped row still reads
    /// the way the live one did instead of falling back to the tool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The run ended because the app went away (it quit, crashed or was
    /// killed) rather than because the program exited or someone stopped
    /// it: what an offer to resume after a restart is built from.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
}

/// The outcome of applying a late fact to a record's current run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunUpdate {
    /// The record's current run carried that uuid and was still open.
    Applied,
    /// The record has a different (newer) run, or that run already ended:
    /// the fact is dropped. The ledger row for the run may still take it.
    Stale,
    /// No record with that id.
    NotFound,
}

/// Apply `edit` to `last_run` when it is the run `run_uuid` names and still
/// open — the one rule every late fact goes through.
pub fn update_run(
    last_run: Option<&mut Run>,
    run_uuid: &str,
    edit: impl FnOnce(&mut Run),
) -> RunUpdate {
    match last_run {
        Some(run) if run.run_uuid == run_uuid && run.is_open() => {
            edit(run);
            RunUpdate::Applied
        }
        Some(_) => RunUpdate::Stale,
        None => RunUpdate::Stale,
    }
}

/// The durable half of an agent spawn: enough to start the same agent again
/// (the tool, the project it belongs to by its location in the store, the
/// extra args) plus the row's own state (name, favorite, renaming toggle,
/// notification level). `prompt` is kept for display and for a later
/// resume feature; starting the record again never replays it — a fresh
/// session that silently re-sends an old prompt would be a surprise.
///
/// `parent_record_id` is the RECORD id of the agent that spawned this one
/// (resolved from the spawner's terminal at spawn time; none when the
/// spawner had no record). Stored, not interpreted here: the stopped-row
/// forest nests by it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRecord {
    pub record_id: String,
    pub name: String,
    pub tool_id: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub favorite: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_auto_rename: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_record_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The directory the agent was launched in when it was not the
    /// project root (a worktree, a folder a source named), so starting the
    /// record again lands in the same place. Absent = the project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<Run>,
}

/// A partial edit of an agent record's own row state: the name, the
/// favorite flag, the automatic-renaming toggle and the notification level.
/// An absent field is left alone. `notification_level` has three states on
/// the wire: absent (untouched), `null` (cleared — the row inherits) or one
/// of the level literals.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRecordPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorite: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_auto_rename: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub notification_level: Option<Option<String>>,
}

/// A present key (even `null`) is `Some(..)`; an absent one falls back to
/// the field default (`None`). What lets a patch tell "clear" from "keep".
fn present_option<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(d).map(Some)
}

impl AgentRecordPatch {
    /// Check the patch without touching anything: a blank name or a level
    /// outside the vocabulary refuses the whole patch.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(name) = &self.name {
            if name.trim().is_empty() {
                return Err("agent name must not be blank".to_owned());
            }
        }
        if let Some(level) = &self.notification_level {
            crate::projects::validate_level(level.as_deref())?;
        }
        Ok(())
    }

    /// Apply a validated patch. The name is stored trimmed.
    pub fn apply(&self, record: &mut AgentRecord) {
        if let Some(name) = &self.name {
            record.name = name.trim().to_owned();
        }
        if let Some(favorite) = self.favorite {
            record.favorite = favorite;
        }
        if let Some(disabled) = self.disable_auto_rename {
            record.disable_auto_rename = disabled;
        }
        if let Some(level) = &self.notification_level {
            record.notification_level = level.clone();
        }
    }
}

/// A shell row. `shell_profile` names a settings profile (none = the
/// platform default shell) and `cwd` is where the shell was opened, so
/// starting the record again resumes in the same place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalRecord {
    pub record_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<Run>,
}

/// The pane a source opened for one of its jobs (a `202` answer with a
/// `run` block): which source and action started it, the source's own job
/// id (the link back to the source's job log), and the run itself. The
/// argv and folder are kept for display — what ran, where — not to run
/// them again (see [`RecordKind::can_start`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    pub record_id: String,
    /// The pane's title.
    pub name: String,
    /// The app's id for the source (its registry key).
    pub source_id: String,
    /// The source as the user knows it (its manifest label).
    pub source_label: String,
    pub action_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub action_label: String,
    /// The view and item key the action was offered on.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub view: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The source's id for the job.
    pub job_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<Run>,
}

/// Keep the newest [`JOB_RECORDS_RETAINED`] job records of one bucket,
/// dropping the oldest FINISHED ones first (a job still running is never
/// dropped). Returns the record ids that went, so the ledger can follow.
pub fn prune_job_records(jobs: &mut Vec<JobRecord>) -> Vec<String> {
    let mut dropped = Vec::new();
    while jobs.len() > JOB_RECORDS_RETAINED {
        // Records are appended in creation order: the first finished one is
        // the oldest.
        match jobs
            .iter()
            .position(|j| !j.last_run.as_ref().is_some_and(Run::is_open))
        {
            Some(i) => dropped.push(jobs.remove(i).record_id),
            None => break,
        }
    }
    dropped
}

/// Where a record was found: its kind and, for a command, the name it is
/// keyed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordRef {
    pub kind: RecordKind,
    pub name: String,
}

/// The ONE list every store answers for a record id (the location —
/// project or workspace — is the store's own business). Used by the
/// services above the stores to dispatch start / remove / list.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRecord {
    pub record_id: String,
    pub kind: RecordKind,
    pub name: String,
    pub last_run: Option<Run>,
    pub agent: Option<AgentRecord>,
    pub terminal: Option<TerminalRecord>,
    pub job: Option<JobRecord>,
}

impl StoredRecord {
    /// A job record as the stores list it.
    pub fn of_job(job: &JobRecord) -> Self {
        Self {
            record_id: job.record_id.clone(),
            kind: RecordKind::Job,
            name: job.name.clone(),
            last_run: job.last_run.clone(),
            agent: None,
            terminal: None,
            job: Some(job.clone()),
        }
    }
}

/// Reconcile every run in `runs` that is still open (see
/// [`Run::reconcile_crash`]); returns the uuids that changed so the ledger
/// rows can follow.
pub fn reconcile_runs<'a>(runs: impl Iterator<Item = &'a mut Run>) -> Vec<String> {
    runs.filter_map(|run| run.reconcile_crash().then(|| run.run_uuid.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent(name: &str) -> AgentRecord {
        AgentRecord {
            record_id: "a".repeat(32),
            name: name.into(),
            tool_id: 1,
            favorite: false,
            disable_auto_rename: false,
            notification_level: Some("none".into()),
            parent_record_id: None,
            extra_args: vec![],
            prompt: None,
            working_dir: None,
            last_run: None,
        }
    }

    /// A run the app's crash cut off, and one its quit stopped, are both
    /// marked interrupted; a run the program ended or someone stopped is
    /// not, and the mark survives a save and a load.
    #[test]
    fn only_runs_the_app_cut_off_are_marked_interrupted() {
        let mut crashed = Run::begin("r1", 1, TailKind::Text);
        assert!(crashed.reconcile_crash());
        assert!(crashed.interrupted);
        let mut quit = Run::begin("r2", 1, TailKind::Text);
        quit.interrupt(5);
        assert!(quit.interrupted);
        assert_eq!(quit.status, ProcessStatus::Stopped);
        assert_eq!(quit.ended_at_ms, Some(5));

        let mut stopped = Run::begin("r3", 1, TailKind::Text);
        stopped.stop(5);
        let mut exited = Run::begin("r4", 1, TailKind::Text);
        exited.finish(5, Some(0), true, vec![]);
        let mut cleanly = Run::begin("r5", 1, TailKind::Text);
        cleanly.stop_cleanly(5, StopEnd::Interrupt, None, None, vec![]);
        for run in [&stopped, &exited, &cleanly] {
            assert!(!run.interrupted, "{}", run.run_uuid);
        }
        // A finished run is not reconciled again, so it is not marked.
        assert!(!exited.reconcile_crash());
        assert!(!exited.interrupted);

        let text = serde_json::to_string(&quit).unwrap();
        let back: Run = serde_json::from_str(&text).unwrap();
        assert!(back.interrupted && back.head().interrupted);
        // A run stored before the mark existed reads as not interrupted.
        let plain = serde_json::to_string(&stopped).unwrap();
        assert!(!plain.contains("interrupted"), "{plain}");
    }

    /// The last title rides on the stored run and its head.
    #[test]
    fn a_run_keeps_its_last_title() {
        let mut run = Run::begin("r1", 1, TailKind::Text);
        assert!(run.head().title.is_none());
        run.title = Some("Fixing the parser".into());
        run.stop(2);
        let back: Run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert_eq!(back.head().title.as_deref(), Some("Fixing the parser"));
    }

    /// An absent level key keeps the stored level; `null` clears it; a
    /// literal sets it.
    #[test]
    fn an_agent_patch_tells_a_cleared_level_from_an_absent_one() {
        let keep: AgentRecordPatch = serde_json::from_value(json!({"favorite": true})).unwrap();
        let clear: AgentRecordPatch =
            serde_json::from_value(json!({"notification_level": null})).unwrap();
        let set: AgentRecordPatch =
            serde_json::from_value(json!({"notification_level": "important"})).unwrap();
        assert_eq!(keep.notification_level, None);
        assert_eq!(clear.notification_level, Some(None));
        assert_eq!(set.notification_level, Some(Some("important".into())));

        let mut a = agent("claude");
        keep.apply(&mut a);
        assert!(a.favorite);
        assert_eq!(a.notification_level.as_deref(), Some("none"));
        clear.apply(&mut a);
        assert_eq!(a.notification_level, None);
        set.apply(&mut a);
        assert_eq!(a.notification_level.as_deref(), Some("important"));
    }

    #[test]
    fn an_agent_patch_refuses_a_blank_name_or_an_unknown_level() {
        let blank = AgentRecordPatch {
            name: Some("   ".into()),
            ..Default::default()
        };
        assert!(blank.validate().is_err());
        let level = AgentRecordPatch {
            notification_level: Some(Some("loud".into())),
            ..Default::default()
        };
        assert!(level.validate().is_err());
        let ok = AgentRecordPatch {
            name: Some("  reviewer ".into()),
            disable_auto_rename: Some(true),
            ..Default::default()
        };
        ok.validate().unwrap();
        let mut a = agent("claude");
        ok.apply(&mut a);
        assert_eq!(a.name, "reviewer");
        assert!(a.disable_auto_rename);
    }

    #[test]
    fn record_ids_are_32_hex_and_distinct() {
        let a = new_record_id().unwrap();
        let b = new_record_id().unwrap();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    /// A run written by this build round-trips through JSON, and a run
    /// written with ONLY the required keys (an older or sparser writer)
    /// loads with every optional field at its default — never an error.
    #[test]
    fn runs_round_trip_and_missing_fields_default() {
        let mut run = Run::begin("r1", 10, TailKind::Text);
        run.finish(20, Some(3), false, vec![json!("line a"), json!("line b")]);
        let text = serde_json::to_string(&run).unwrap();
        let back: Run = serde_json::from_str(&text).unwrap();
        assert_eq!(back, run);
        assert_eq!(back.status, ProcessStatus::Failed);
        assert_eq!(back.head().tail_len, 2);

        let sparse: Run =
            serde_json::from_str(r#"{"run_uuid":"r2","status":"running","started_at_ms":5}"#)
                .unwrap();
        assert_eq!(sparse.tail_kind, TailKind::Text);
        assert!(sparse.tail.is_empty());
        assert_eq!(sparse.summary, None);
        assert_eq!(sparse.session, None);
        assert!(sparse.is_open());

        // A summary and a session round-trip typed.
        let future: Run = serde_json::from_str(
            r##"{"run_uuid":"r3","status":"exited","started_at_ms":1,"summary":"# ok\n- done","summary_source":"mcp","session":{"provider":"claude","session_id":"ses-y","captured_at_ms":7,"source":"json"}}"##,
        )
        .unwrap();
        assert_eq!(future.summary.as_deref(), Some("# ok\n- done"));
        assert_eq!(future.summary_source, Some(SummarySource::Mcp));
        assert_eq!(future.head().summary, future.summary);
        assert_eq!(future.head().summary_source, Some(SummarySource::Mcp));
        let session = future.session.as_ref().unwrap();
        assert_eq!(
            (session.provider.as_str(), session.session_id.as_str()),
            ("claude", "ses-y")
        );
        assert_eq!(session.source, SessionSource::Json);
        assert_eq!(session.resumed_from, None);
        assert_eq!(session.short_id(), "es-y");
        let again: Run = serde_json::from_str(&serde_json::to_string(&future).unwrap()).unwrap();
        assert_eq!(again, future);
    }

    /// The summary slot was an untyped reservation before it was a string:
    /// whatever an earlier writer put there loads (an object's `text`, or
    /// nothing) instead of failing the file, an unknown source reads as
    /// absent, and a later post replaces the summary and its source.
    #[test]
    fn summaries_read_leniently_and_a_later_post_wins() {
        let old: Run = serde_json::from_str(
            r#"{"run_uuid":"r","status":"exited","started_at_ms":1,"summary":{"text":"kept","source":"x"},"summary_source":"carrier-pigeon"}"#,
        )
        .unwrap();
        assert_eq!(
            (old.summary.as_deref(), old.summary_source),
            (Some("kept"), None)
        );
        let odd: RunHead = serde_json::from_str(
            r#"{"run_uuid":"r","status":"exited","started_at_ms":1,"ended_at_ms":null,"exit_code":null,"success":null,"tail_kind":"text","tail_len":0,"summary":[1,2]}"#,
        )
        .unwrap();
        assert_eq!(odd.summary, None);
        let absent = serde_json::to_value(Run::begin("r", 1, TailKind::Text)).unwrap();
        assert!(
            absent.get("summary").is_none() && absent.get("summary_source").is_none(),
            "absent stays absent"
        );

        let mut run = Run::begin("r", 1, TailKind::Text);
        run.set_summary("draft", SummarySource::Osc);
        run.set_summary("final", SummarySource::Mcp);
        assert_eq!(
            (run.summary.as_deref(), run.summary_source),
            (Some("final"), Some(SummarySource::Mcp))
        );
        let v = serde_json::to_value(&run).unwrap();
        assert_eq!(
            (v["summary"].as_str(), v["summary_source"].as_str()),
            (Some("final"), Some("mcp"))
        );
    }

    /// A later sighting of the session replaces the id, and the id a run was
    /// resumed from survives every replacement.
    #[test]
    fn a_later_session_sighting_wins_and_keeps_the_resume_origin() {
        let mut run = Run::begin("r", 1, TailKind::Text);
        let mut asked = Session::new("claude", "old-id", SessionSource::Resume, 1);
        asked.resumed_from = Some("old-id".into());
        run.set_session(asked);
        run.set_session(Session::new("claude", "old-id", SessionSource::Json, 2));
        let s = run.session.as_ref().unwrap();
        assert_eq!(
            (s.source, s.resumed_from.as_deref()),
            (SessionSource::Json, Some("old-id"))
        );
        run.set_session(Session::new(
            "claude",
            "new-id",
            SessionSource::Announced,
            3,
        ));
        let s = run.session.as_ref().unwrap();
        assert_eq!(
            (s.session_id.as_str(), s.resumed_from.as_deref()),
            ("new-id", Some("old-id"))
        );
        assert_eq!(
            Session::new("x", "ab", SessionSource::Mcp, 0).short_id(),
            "ab"
        );
        assert_eq!(run.head().session, run.session);
    }

    /// The late-fact rule: a fact for the current, open run applies; a fact
    /// for an older run (or for a run that already ended) is dropped; a
    /// record without a run has nothing to apply it to.
    #[test]
    fn late_facts_apply_only_to_the_current_open_run() {
        let mut head = Some(Run::begin("new", 2, TailKind::Text));
        assert_eq!(
            update_run(head.as_mut(), "old", |r| r.stop(9)),
            RunUpdate::Stale
        );
        assert!(
            head.as_ref().unwrap().is_open(),
            "the stale stop touched nothing"
        );
        assert_eq!(
            update_run(head.as_mut(), "new", |r| r.finish(5, Some(0), true, vec![])),
            RunUpdate::Applied
        );
        assert_eq!(head.as_ref().unwrap().status, ProcessStatus::Exited);
        // A second fact for the SAME run after it ended is stale too: first
        // writer wins (a close racing an exit cannot turn exited into stopped).
        assert_eq!(
            update_run(head.as_mut(), "new", |r| r.stop(6)),
            RunUpdate::Stale
        );
        assert_eq!(head.as_ref().unwrap().status, ProcessStatus::Exited);
        assert_eq!(update_run(None, "new", |_| {}), RunUpdate::Stale);
    }

    /// Crash reconcile: an open run becomes `exited` with no code and no
    /// success, keeping its tail; ended runs are untouched.
    #[test]
    fn crash_reconcile_closes_open_runs_only() {
        let mut open = Run::begin("a", 1, TailKind::Events);
        open.tail = vec![json!({"kind": "text"})];
        let mut stopped = Run::begin("b", 1, TailKind::Text);
        stopped.stop(2);
        let changed = reconcile_runs([&mut open, &mut stopped].into_iter());
        assert_eq!(changed, vec!["a".to_owned()]);
        assert_eq!(open.status, ProcessStatus::Exited);
        assert_eq!(
            (open.exit_code, open.success, open.ended_at_ms),
            (None, None, None)
        );
        assert_eq!(open.tail.len(), 1, "whatever tail it had stays");
        assert_eq!(stopped.status, ProcessStatus::Stopped);
    }

    /// Agent and terminal records serialize only what is set, and load with
    /// defaults for everything absent.
    #[test]
    fn agent_and_terminal_records_round_trip_sparsely() {
        let agent = AgentRecord {
            record_id: "id".into(),
            name: "claude".into(),
            tool_id: 3,
            favorite: false,
            disable_auto_rename: false,
            notification_level: None,
            parent_record_id: None,
            extra_args: vec![],
            prompt: None,
            working_dir: None,
            last_run: None,
        };
        let text = serde_json::to_string(&agent).unwrap();
        assert_eq!(text, r#"{"record_id":"id","name":"claude","tool_id":3}"#);
        let back: AgentRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(back, agent);

        let terminal: TerminalRecord =
            serde_json::from_str(r#"{"record_id":"t","name":"shell"}"#).unwrap();
        assert_eq!(terminal.shell_profile, None);
        assert_eq!(terminal.cwd, None);
        assert_eq!(terminal.last_run, None);
    }

    fn job(id: &str, open: bool) -> JobRecord {
        let mut run = Run::begin(format!("run-{id}"), 1, TailKind::Text);
        if !open {
            run.finish(2, Some(0), true, vec![json!("done")]);
        }
        JobRecord {
            record_id: id.into(),
            name: "local db: start".into(),
            source_id: "src-1".into(),
            source_label: "Stack local".into(),
            action_id: "start".into(),
            action_label: "Start".into(),
            view: "environment".into(),
            key: Some("db".into()),
            job_id: "j1".into(),
            argv: vec!["chappa-stack".into(), "run-job".into(), "j1".into()],
            cwd: Some("/srv/example".into()),
            last_run: Some(run),
        }
    }

    /// A job record round-trips with its run, and a sparse one (only the
    /// required keys) loads.
    #[test]
    fn job_records_round_trip() {
        let j = job("job-a", false);
        let text = serde_json::to_string(&j).unwrap();
        let back: JobRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(back, j);
        assert_eq!(serde_json::to_value(RecordKind::Job).unwrap(), json!("job"));
        assert_eq!(RecordKind::Job.as_str(), "job");
        let sparse: JobRecord = serde_json::from_str(
            r#"{"record_id":"r","name":"n","source_id":"s","source_label":"S","action_id":"a","job_id":"j"}"#,
        )
        .unwrap();
        assert_eq!(
            (
                sparse.action_label.as_str(),
                sparse.key.as_ref(),
                sparse.last_run.as_ref()
            ),
            ("", None, None)
        );
        let stored = StoredRecord::of_job(&j);
        assert_eq!(
            (stored.kind, stored.job.as_ref()),
            (RecordKind::Job, Some(&j))
        );
    }

    /// Only agents resume; every kind but a job starts again.
    #[test]
    fn a_job_record_is_neither_started_nor_resumed() {
        assert!(!RecordKind::Job.can_start() && !RecordKind::Job.can_resume());
        assert!(RecordKind::Agent.can_start() && RecordKind::Agent.can_resume());
        for kind in [RecordKind::Command, RecordKind::Terminal] {
            assert!(kind.can_start() && !kind.can_resume(), "{kind:?}");
        }
    }

    /// The cap drops the oldest finished job records, never a running one.
    #[test]
    fn job_records_are_capped_oldest_finished_first() {
        let mut jobs: Vec<JobRecord> = vec![job("open-0", true)];
        for i in 0..JOB_RECORDS_RETAINED {
            jobs.push(job(&format!("done-{i}"), false));
        }
        let dropped = prune_job_records(&mut jobs);
        assert_eq!(dropped, vec!["done-0".to_owned()]);
        assert_eq!(jobs.len(), JOB_RECORDS_RETAINED);
        assert_eq!(jobs[0].record_id, "open-0", "a running job stays");
        let mut all_open: Vec<JobRecord> = (0..JOB_RECORDS_RETAINED + 2)
            .map(|i| job(&format!("o{i}"), true))
            .collect();
        assert!(prune_job_records(&mut all_open).is_empty());
    }
}
