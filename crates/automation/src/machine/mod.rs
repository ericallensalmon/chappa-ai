//! The run loop's decisions, as a pure state machine.
//!
//! Given one run's journal ([`Journal`]: the run, its visits and its person
//! gates), one [`Event`] and a read-only view of the world ([`Observe`]),
//! [`decide`] answers a [`Transition`]: the journal writes to make, all in
//! one transaction ([`Effect`]), and what to do once they are committed
//! ([`Action`]: start a script, launch an agent, stop one). It reads no
//! clock, draws no random number and touches nothing: time and ids come in
//! with the event and the journal, and everything else it needs to know is
//! asked of the [`Observe`] it is given, in an order that is part of its
//! behaviour (no checks are listed for a step that was not approved, no
//! admission is asked before the environment is settled).
//!
//! The caller is plumbing: it builds the journal from its store, calls
//! [`decide`], writes the effects in one transaction, then performs the
//! actions in order. A transition "moved" the run exactly when its effect
//! list is not empty.
//!
//! Every decision reads exactly one time, the `now` its event carries: a
//! write is stamped with it and a wait is measured against it, so an
//! engine whose clock is moved (a test's) decides as one whose clock runs.
//!
//! Beyond one run's events, two decisions take more: [`stop_switch`] stops
//! every live run at once, and [`Event::Restart`] is what an engine feeds
//! each run it finds after it starts again.

mod decide;
pub mod journal;
pub mod review;

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::facts::{FactValue, Facts};
use crate::model::{Automation, StepKind};
use crate::report::{Outcome, Verdict};

pub use decide::{decide, facts_before, fail, stop, stop_switch};

/// Attempts one visit gets: a failed or interrupted visit is tried once
/// more, then the run is parked.
pub const MAX_ATTEMPTS: i64 = 2;

/// Visits one run may make before it is parked, whatever its loops say:
/// every loop is bounded by its definition, and this bounds a definition
/// that bounds them generously. The visit that reaches it is parked as it
/// is about to start, so it never runs. A dry run stops at the same place
/// ([`visit_limit_reached`]).
pub const VISIT_LIMIT: usize = 200;

/// Whether a run whose journal holds `written` visits (the one about to
/// start among them) is at the visit limit: that visit does not start.
pub fn visit_limit_reached(written: usize) -> bool {
    written >= VISIT_LIMIT
}

/// How many times one step's `ci` gate may send the run to fix failing
/// checks before it stops, whatever the definition's own visit limits say.
pub const MAX_CI_ROUNDS: usize = 10;

/// How long a `ci` gate waits before it looks at the checks again.
pub const CI_POLL_MS: i64 = 60_000;

/// Who the engine's own writes are attributed to.
pub const ENGINE_ACTOR: &str = "automation";

/// The person, for actions they ask for.
pub const PERSON_ACTOR: &str = "person";

/// Gate kinds: before a step's effect.
pub const GATE_STEP: &str = "step";
/// Routing sent the run to a person.
pub const GATE_ROUTE: &str = "route";
/// A step's own request to the person (see [`ScriptOutcome::NeedsPerson`]).
pub const GATE_REQUEST: &str = "request";
/// Opened before a run first uses an environment whose use needs the
/// person.
pub const GATE_ENV: &str = "environment";

/// Why a visit an engine finds started after it starts again fails: tried
/// once more.
pub const INTERRUPTED: &str = "interrupted: the app stopped while this step ran";

/// Why the stop switch stopped a run.
pub const STOP_SWITCH: &str = "stopped by the stop switch";

/// Why an agent's report is refused when no visit waits on it.
pub const NO_VISIT_WAITS: &str =
    "no step of an automation run is waiting on a report from this agent";

// ---- states -----------------------------------------------------------------------

/// Where an automation run is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Running,
    WaitingPerson,
    /// Reserved: no decision writes it.
    WaitingExternal,
    Done,
    Parked,
    Stopped,
    Superseded,
}

impl RunState {
    pub const ALL: [RunState; 8] = [
        RunState::Queued,
        RunState::Running,
        RunState::WaitingPerson,
        RunState::WaitingExternal,
        RunState::Done,
        RunState::Parked,
        RunState::Stopped,
        RunState::Superseded,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Queued => "queued",
            RunState::Running => "running",
            RunState::WaitingPerson => "waiting-person",
            RunState::WaitingExternal => "waiting-external",
            RunState::Done => "done",
            RunState::Parked => "parked",
            RunState::Stopped => "stopped",
            RunState::Superseded => "superseded",
        }
    }

    pub fn parse(s: &str) -> Option<RunState> {
        RunState::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// Still under way: the engine advances it or it waits on something.
    pub fn is_live(self) -> bool {
        matches!(
            self,
            RunState::Queued
                | RunState::Running
                | RunState::WaitingPerson
                | RunState::WaitingExternal
        )
    }
}

/// Where one visit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisitState {
    /// Written, nothing launched yet.
    Pending,
    /// Written as started before anything was launched.
    Started,
    /// Its typed result is recorded.
    Reported,
    /// Routing chose where the run goes next.
    Routed,
    Failed,
}

impl VisitState {
    pub const ALL: [VisitState; 5] = [
        VisitState::Pending,
        VisitState::Started,
        VisitState::Reported,
        VisitState::Routed,
        VisitState::Failed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            VisitState::Pending => "pending",
            VisitState::Started => "started",
            VisitState::Reported => "reported",
            VisitState::Routed => "routed",
            VisitState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<VisitState> {
        VisitState::ALL.into_iter().find(|v| v.as_str() == s)
    }
}

// ---- the journal ------------------------------------------------------------------

/// The agent a visit launched: the handle it reports under and the uuid of
/// its row (a handle is reused, a uuid never).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub process_id: u32,
    pub uuid: String,
}

/// One run as the decisions read and write it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunView {
    pub id: String,
    pub automation_id: String,
    /// The content hash the run started with.
    pub automation_hash: String,
    /// The canonical definition the run follows.
    pub definition: String,
    pub trigger: String,
    pub item_facts: Value,
    pub run_facts: Value,
    pub executor: String,
    pub project_id: Option<u32>,
    pub work_dir: Option<String>,
    pub state: RunState,
    pub reason: Option<String>,
    pub current_step: Option<String>,
    pub not_before: Option<i64>,
    /// Bumped by every save; a person's action names the one they saw.
    pub revision: i64,
    pub ended_at: Option<i64>,
}

/// One visit as the decisions read and write it.
#[derive(Debug, Clone, PartialEq)]
pub struct VisitView {
    pub id: i64,
    pub step: String,
    pub visit: i64,
    pub attempt: i64,
    pub kind: String,
    pub state: VisitState,
    pub values: BTreeMap<String, String>,
    pub facts: Option<Value>,
    pub report: Option<Value>,
    pub result: Option<String>,
    pub routed_row: Option<i64>,
    pub routed_goto: Option<String>,
    pub routed_why: Option<String>,
    pub agent_tool: Option<u32>,
    pub agent_tool_name: Option<String>,
    /// The identity its agent is launched under, written with `started`
    /// before anything is launched: what finds that agent when the launch
    /// was never bound to the visit (the app went away in between).
    pub launched_as: Option<String>,
    /// Written once, when the agent is launched; never cleared.
    pub binding: Option<Binding>,
    pub record_id: Option<String>,
    pub model: Option<String>,
    pub usage: Option<Value>,
    pub cost_micros: Option<i64>,
    pub error: Option<String>,
    pub not_before: Option<i64>,
    pub started_at: Option<i64>,
    pub reported_at: Option<i64>,
    pub ended_at: Option<i64>,
}

/// One person gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateView {
    pub id: i64,
    pub visit_id: i64,
    pub step: String,
    pub kind: String,
    pub needs_key: bool,
    pub open: bool,
    pub resolution: Option<String>,
}

/// One run's journal: the run, its visits oldest first, its gates oldest
/// first.
#[derive(Debug, Clone, PartialEq)]
pub struct Journal {
    pub run: RunView,
    pub visits: Vec<VisitView>,
    pub gates: Vec<GateView>,
}

// ---- what the world says ----------------------------------------------------------

/// The approval a run goes on under, as far as the decisions read it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApprovalView {
    /// The content hash approved.
    pub hash: String,
    /// Role name to agent tool id.
    pub roles: BTreeMap<String, u32>,
    /// A `tool` value a step may name, to agent tool id.
    pub tools: BTreeMap<String, u32>,
}

/// What one visit and one automation run may use. `None`: no budget.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Budgets {
    /// How long one visit may run.
    pub visit_ms: Option<i64>,
    /// How long the visits of one run may run in all.
    pub run_ms: Option<i64>,
    /// What one run's agents may cost in all, in millionths of a US dollar.
    pub run_spend_micros: Option<i64>,
}

/// What the limits say about starting a visit now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admit {
    Go,
    /// Not now, and why; the visit stays pending and is asked about again.
    Wait(String),
}

/// A visit about to start, as the limits are asked about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmitQuestion {
    pub step: String,
    pub kind: StepKind,
}

/// The pull request a run posted, for its `ci` gate: `owner/name#n` and
/// the source it went through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedPr {
    pub pr: String,
    pub source: Option<String>,
}

/// A pull request's checks, as its source lists them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Checks {
    /// `pending`, `passing`, `failing` (or `none`: it runs no checks).
    pub state: String,
    pub failing: Vec<FailingCheck>,
}

/// One failing check: its name and, when the source gives one, a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailingCheck {
    pub name: String,
    pub url: Option<String>,
}

/// What a project's environments add to the facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvFacts {
    pub stale: bool,
    pub kinds: Vec<String>,
}

/// A visit about to work in one of its project's environments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvQuestion {
    pub project_id: u32,
    pub name: String,
    /// The run uses it already: an earlier visit of this run worked in it.
    pub held: bool,
}

/// Whether a visit may work in an environment now: ready, and free of
/// other runs when it is exclusive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvAnswer {
    /// It may; `ask_person`: a run asks the person before it first uses it.
    Go { ask_person: bool },
    /// Not yet, and why: the visit stays pending.
    Wait(String),
    /// It cannot be used at all: the visit fails.
    Refuse(String),
}

/// What an agent's CLI reported it used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    /// Millionths of a US dollar, when the CLI reports cost.
    pub cost_micros: Option<i64>,
    /// The model the CLI named.
    pub model: Option<String>,
}

impl Usage {
    /// The token counts as stored on a visit.
    pub fn tokens_json(&self) -> Value {
        json!({
            "inputTokens": self.input_tokens,
            "outputTokens": self.output_tokens,
            "cacheReadTokens": self.cache_read_tokens,
            "cacheWriteTokens": self.cache_write_tokens,
            "reasoningTokens": self.reasoning_tokens,
        })
    }
}

/// Read-only answers about the world outside the run's journal. Every
/// method is a question; none changes anything. The decisions ask them in
/// a fixed order and stop asking at the first answer that settles the
/// event.
pub trait Observe {
    /// The automation's approval, or why it does not stand.
    fn approval(&self) -> Result<ApprovalView, String>;
    /// The time and spend budgets of a visit and a run.
    fn budgets(&self) -> Budgets;
    /// The pull request the run posted, if it posted one.
    fn posted_pr(&self) -> Option<PostedPr>;
    /// The checks of that pull request; `None` when nothing says.
    fn checks(&self, pr: &PostedPr) -> Option<Checks>;
    /// What the project's environments add to the facts; `None` when it
    /// describes none.
    fn env_summary(&self, project_id: u32) -> Option<EnvFacts>;
    /// Whether a visit may work in an environment now.
    fn environment(&self, q: &EnvQuestion) -> EnvAnswer;
    /// Whether a visit may start now under the limits.
    fn admit(&self, q: &AdmitQuestion) -> Admit;
    /// Why agent tool `tool` cannot be asked for `model`, if it cannot.
    fn model_refusal(&self, tool: u32, model: &str) -> Option<String>;
    /// What the agent bound as `binding` reported it used so far, while it
    /// is still that row.
    fn usage(&self, binding: &Binding) -> Option<Usage>;
    /// Whether the agent bound as `binding` still runs, as that row.
    fn bound_alive(&self, binding: &Binding) -> bool;
    /// The handle of a running agent launched under identity `uuid`, if
    /// one runs.
    fn running_agent(&self, uuid: &str) -> Option<u32>;
    /// Why a feedback run's verdicts are refused, if they are.
    fn verdict_refusal(&self, verdicts: &[Verdict]) -> Option<String>;
}

// ---- events -----------------------------------------------------------------------

/// How a script step ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptOutcome {
    /// It ran: pass or fail (a fail is a result routing reads, not an
    /// error).
    Done(Outcome),
    /// It cannot run in this build, so trying again cannot help: the run
    /// is parked with the reason.
    Unavailable(String),
    /// It broke; tried again once.
    Failed(String),
    /// It passed and prepared where the run works from now on: later
    /// steps' agents launch in that project and folder.
    WorksIn(RunPlace),
    /// It cannot go on until the person does something (the reason says
    /// what). The run waits in Needs you; once they continue, the same
    /// visit runs again from the start, so the action must be safe to
    /// repeat.
    NeedsPerson(String),
}

/// Where an automation run works: a project, a folder in it, and the
/// branch checked out there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPlace {
    pub project_id: u32,
    pub work_dir: String,
    pub branch: Option<String>,
}

/// What a person can ask of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonAction {
    Rerun { step: String },
    Skip { step: String },
    SendBack { step: String },
    Stop,
    Continue { gate: String },
}

/// Something that happened to a run.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The loop looks at the run. `launch_as` is a new identity, made by
    /// the caller for this look: an agent this look starts is launched
    /// under it, and it is written with the visit before the launch.
    Tick { now: i64, launch_as: String },
    /// The engine started again and finds the run as its journal says: a
    /// started visit was interrupted, and an agent the run launched that
    /// still runs is stopped.
    Restart { now: i64 },
    /// What a launch needs could not be made before the visit started
    /// (its review section): the pending visit fails, not tried again.
    NotPrepared {
        visit_id: i64,
        why: String,
        now: i64,
    },
    /// The visit's agent started as `binding`.
    Launched {
        visit_id: i64,
        binding: Binding,
        record_id: Option<String>,
        tool_name: String,
        now: i64,
    },
    /// The agent did not start: tried again once.
    LaunchFailed {
        visit_id: i64,
        why: String,
        now: i64,
    },
    /// The agent was not launched because what it is given could not be
    /// made: not tried again.
    NotLaunched {
        visit_id: i64,
        why: String,
        now: i64,
    },
    /// A script step's outcome arrived.
    ScriptFinished {
        visit_id: i64,
        outcome: ScriptOutcome,
        now: i64,
    },
    /// An agent's report. `from` is the handle it reports under and
    /// `row_uuid` the uuid that handle names now (`None`: no row).
    Report {
        visit_id: i64,
        from: u32,
        row_uuid: Option<String>,
        body: Value,
        now: i64,
    },
    /// A person's action, as of the revision they saw.
    Person {
        action: PersonAction,
        revision: i64,
        now: i64,
    },
}

/// Settings the decisions read that are not part of any run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Ctx {
    /// How long a failed visit waits before its second attempt.
    pub retry_backoff_ms: i64,
}

// ---- transitions ------------------------------------------------------------------

/// One audit record of the run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuditEntry {
    pub visit_id: Option<i64>,
    pub step: Option<String>,
    pub action: String,
    pub actor: String,
    pub matched_row: Option<i64>,
    pub agent_tool: Option<String>,
    pub model: Option<String>,
    pub usage: Option<Value>,
    pub cost_micros: Option<i64>,
    pub output_ref: Option<String>,
    pub detail: Option<Value>,
}

/// One journal write. `at` is the time it is stamped with. No effect
/// refers to a row another effect of the same transition inserts.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Write the visit as it is now (the binding only when it has one).
    SaveVisit(VisitView),
    /// Write a pending visit.
    InsertVisit {
        step: String,
        visit: i64,
        attempt: i64,
        kind: String,
        not_before: Option<i64>,
        at: i64,
    },
    /// Remove a visit that never started.
    DropPendingVisit {
        id: i64,
    },
    /// Write the run as it is now (its revision goes up by one).
    SaveRun {
        run: RunView,
        at: i64,
    },
    OpenGate {
        visit_id: i64,
        kind: String,
        needs_key: bool,
        ask: String,
        at: i64,
    },
    /// Resolve one gate, if it is still open.
    ResolveGate {
        id: i64,
        how: String,
        by: String,
        at: i64,
    },
    /// Resolve every open gate of the run.
    ResolveOpenGates {
        how: String,
        by: String,
        at: i64,
    },
    Audit {
        entry: AuditEntry,
        at: i64,
    },
}

/// A script step to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptSpec {
    pub visit_id: i64,
    pub step: String,
    /// The step's `run`: `builtin:<name>` or a command.
    pub run: String,
    pub values: BTreeMap<String, String>,
    /// The same for every attempt of one visit and different for every
    /// other visit.
    pub effect_key: String,
    pub work_dir: Option<String>,
}

/// An agent to launch for a visit, once its prompt is made.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchSpec {
    pub visit_id: i64,
    pub step: String,
    pub tool: u32,
    pub model: Option<String>,
    /// The identity to launch it under (written on the visit already).
    pub uuid: String,
    /// What a review section of its prompt holds, when it has one.
    pub review: Option<review::ReviewPart>,
}

/// What to do after the effects are committed, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    RunScript(ScriptSpec),
    Launch(LaunchSpec),
    /// Stop that agent; `if_live`: only while its row is still the bound one
    /// and running.
    StopAgent {
        binding: Binding,
        if_live: bool,
    },
    /// Tell whoever shows runs that something changed.
    Notify,
}

/// Why an event is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Invalid(String),
    Forbidden(String),
    /// The run changed since the revision the action was asked from.
    Conflict {
        revision: i64,
    },
}

/// What the event's sender is answered.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Answer {
    #[default]
    None,
    /// A report was accepted for this visit.
    Accepted {
        step: String,
        visit: i64,
    },
    Refused(Refusal),
}

/// What one event does.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Transition {
    /// Written in one transaction.
    pub journal: Vec<Effect>,
    /// Done after the commit, in order.
    pub after: Vec<Action>,
    pub answer: Answer,
}

impl Transition {
    /// Whether the run moved: the effect list is not empty.
    pub fn moved(&self) -> bool {
        !self.journal.is_empty()
    }
}

/// What the stop switch does: per run id, what it does to that run. Every
/// run's writes go in one transaction; then every run's actions, in order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sweep {
    pub runs: Vec<(String, Transition)>,
}

// ---- texts and small rules ----------------------------------------------------------

/// A US cent in millionths of a dollar (how cost is stored).
pub const CENT_MICROS: i64 = 10_000;

const MINUTE_MS: i64 = 60_000;

/// `$1.23` from millionths of a dollar.
pub fn dollars(micros: i64) -> String {
    let cents = micros.max(0) / CENT_MICROS;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// How long `ms` is, in whole minutes, for a reason a person reads.
pub fn minutes(ms: i64) -> String {
    let m = (ms / MINUTE_MS).max(1);
    if m == 1 {
        "1 minute".into()
    } else {
        format!("{m} minutes")
    }
}

/// The longest model name passed on.
pub const MODEL_MAX: usize = 128;

/// Why `model` cannot be passed to an agent tool as a model name, if it
/// cannot. It comes from an automation's values table, so it must be one
/// plain word: never a switch of its own (`--…`), never two words, nothing
/// a shell or a reader would see differently from what is passed.
pub fn model_word_refusal(model: &str) -> Option<String> {
    let ok_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@');
    if model.is_empty() || model.len() > MODEL_MAX {
        return Some(format!("a model name is 1 to {MODEL_MAX} characters"));
    }
    if model.starts_with('-') {
        return Some(format!("`{model}` is not a model name: it starts with `-`"));
    }
    if !model.chars().all(ok_char) {
        return Some("a model name is letters, digits and . _ - : / @ only".to_owned());
    }
    None
}

/// The definition a run follows, read back from its stored canonical bytes.
/// Those are what was approved only while they still hash to what the run
/// started with: a definition changed in the store after the start is not
/// the one that was approved.
pub fn parse_definition(run: &RunView) -> Result<Automation, String> {
    let a = crate::parse_canonical(run.definition.as_bytes()).map_err(|e| e.to_string())?;
    if crate::content_hash(&a) != run.automation_hash {
        return Err("its stored definition no longer matches the one it started with".into());
    }
    Ok(a)
}

/// The visit number the next visit of `step` gets.
pub fn next_visit_no(visits: &[VisitView], step: &str) -> i64 {
    visits
        .iter()
        .filter(|v| v.step == step)
        .map(|v| v.visit)
        .max()
        .unwrap_or(0)
        + 1
}

/// A step's kind as stored on its visits.
pub fn kind_of(a: &Automation, step: &str) -> &'static str {
    a.steps
        .get(step)
        .map(|s| s.kind.as_str())
        .unwrap_or("script")
}

/// A step's label, or its id.
pub fn label_of(a: &Automation, step: &str) -> String {
    a.steps
        .get(step)
        .and_then(|s| s.label.clone())
        .unwrap_or_else(|| step.to_owned())
}

/// Set one run fact in a stored facts object.
pub fn set_fact(facts: &mut Value, name: &str, value: Value) {
    if let Some(m) = facts.as_object_mut() {
        m.insert(name.to_owned(), value);
    }
}

/// How long the visits of a run have run in all, as of `now`.
pub fn run_active_ms(visits: &[VisitView], now: i64) -> i64 {
    visits
        .iter()
        .filter_map(|v| {
            let start = v.started_at?;
            let end = match v.state {
                VisitState::Started => now,
                _ => v.reported_at.or(v.ended_at).unwrap_or(start),
            };
            Some((end - start).max(0))
        })
        .sum()
}

/// What a run's agents cost so far, in millionths of a US dollar.
pub fn run_spent(visits: &[VisitView]) -> i64 {
    visits.iter().filter_map(|v| v.cost_micros).sum()
}

/// The start of the local day `now` is in, `offset_min` minutes east of
/// UTC.
pub fn day_start(now: i64, offset_min: i32) -> i64 {
    const DAY_MS: i64 = 86_400_000;
    let off = i64::from(offset_min) * 60_000;
    (now + off).div_euclid(DAY_MS) * DAY_MS - off
}

/// A visit its `ci` gate sent on as failed checks: reported as a fail
/// without the step ever starting.
pub fn is_ci_failure(v: &VisitView) -> bool {
    v.started_at.is_none() && v.result.as_deref() == Some("fail") && v.report.is_some()
}

/// The facts as a fact list reads them, for an account of a routing row.
pub(crate) fn fact_text(v: &FactValue) -> String {
    match v {
        FactValue::Text(t) => format!("\"{t}\""),
        FactValue::Number(n) => n.to_string(),
        FactValue::Flag(b) => b.to_string(),
        FactValue::List(items) => format!(
            "[{}]",
            items
                .iter()
                .map(|i| format!("\"{i}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn literal_text(l: &crate::model::Literal) -> String {
    use crate::model::Literal;
    match l {
        Literal::Text(t) => format!("\"{t}\""),
        Literal::Number(n) => n.to_string(),
        Literal::Flag(b) => b.to_string(),
        Literal::List(items) => format!(
            "[{}]",
            items
                .iter()
                .map(literal_text)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The engine's account of why routing row `row` (from 1) matched, with
/// the value of each fact it tested.
pub fn explain(row: usize, r: &crate::model::RouteRow, facts: &Facts) -> String {
    use crate::model::{Condition, Guard};
    match &r.guard {
        Guard::Otherwise => format!(
            "row {row}: no earlier row matched, so `otherwise` goes to {}",
            r.goto
        ),
        Guard::When(conds) => {
            let tested: Vec<String> = conds
                .iter()
                .map(|c| match c {
                    Condition::Compare(cmp) => format!(
                        "{} {} {} (it is {})",
                        cmp.field,
                        cmp.op.as_str(),
                        literal_text(&cmp.value),
                        facts
                            .get(&cmp.field)
                            .map(fact_text)
                            .unwrap_or_else(|| "not set".into())
                    ),
                })
                .collect();
            format!(
                "row {row}: {}, so it goes to {}",
                tested.join(" and "),
                r.goto
            )
        }
    }
}
