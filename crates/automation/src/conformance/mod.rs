//! The conformance suite: scenarios any engine that runs definitions must
//! replay with the same journal writes as [`crate::machine`].
//!
//! A [`Scenario`] is a definition, the item a run starts with, scripted
//! answers of the world ([`Answers`]: the approval, the limits, checks,
//! environments, what launches do), and a list of [`Step`]s: something
//! that happens ([`Feed`]) and what the engine must write for it, one list
//! of lines per decision ([`render`]), with the questions it asked of the
//! world in order where the order is what is tested.
//!
//! An engine takes part through the small [`Engine`] trait. It declares
//! the feature level it runs ([`crate::level`]); a scenario needing more is
//! refused rather than run. [`InMemory`] is the engine made of the
//! decisions here and a journal kept in memory: the suite's own baseline.
//!
//! Ids are compared: a new visit or gate takes the next id above the
//! highest one. Times are compared between engines: every engine starts a
//! scenario's clock at [`START`], so every write a decision stamps carries
//! the same time on each ([`times_of`], [`same_as`]).
//!
//! Every scenario is replayed with restarts too ([`replay_with_restarts`]):
//! at each step, the engine stops as a crash would after each committed
//! effect list and after each post-commit action in turn, starts again,
//! settles, and must then hold the suite's [`invariants`]: no agent runs
//! that no started visit waits on, and a script step's every attempt
//! carries one effect key. A case does not replay the steps before its own:
//! it starts from a copy of the engine taken before its step
//! ([`Engine::snapshot`]), which gives every case exactly as a replay from
//! the start does ([`restart_cases`] runs either way).

mod scenarios;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::facts::{FactValue, Facts};
use crate::level::{self, Level, BASE};
use crate::machine::{
    self, journal, Action, Admit, AdmitQuestion, Answer, ApprovalView, Binding, Budgets, Checks,
    Ctx, Effect, EnvAnswer, EnvFacts, EnvQuestion, Event, GateView, Journal, Observe, PersonAction,
    PostedPr, Refusal, RunState, RunView, ScriptOutcome, Transition, Usage, VisitState, VisitView,
};
use crate::model::Trigger;
use crate::report::Verdict;

pub use scenarios::scenarios;

/// The id the in-memory engine gives the one run of a scenario.
pub const RUN_ID: &str = "run-1";

/// The time every engine's clock reads when a scenario starts.
pub const START: i64 = 1_000_000_000;

/// The handle the `n`th agent launched in a scenario (from 1) reports
/// under: every engine binds the same handles, so the lines compare.
pub fn agent_handle(n: u32) -> u32 {
    100 + n
}

/// The durable record of the agent behind handle `pid`.
pub fn agent_record(pid: u32) -> String {
    format!("record-{pid}")
}

/// The name of every launched agent's tool.
pub const AGENT_TOOL_NAME: &str = "agent";

/// The approval a scenario's automation runs under.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Approval {
    pub roles: BTreeMap<String, u32>,
    pub tools: BTreeMap<String, u32>,
    /// Approved again as another definition after the run started.
    pub changed: bool,
}

/// What the world answers, as a scenario scripts it. A step may change
/// them for itself and every step after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Answers {
    pub approval: Result<Approval, String>,
    pub budgets: Budgets,
    pub posted_pr: Option<PostedPr>,
    pub checks: Option<Checks>,
    pub env_summary: Option<EnvFacts>,
    pub environment: EnvAnswer,
    pub admit: Admit,
    pub model_refusal: Option<String>,
    pub usage: Option<Usage>,
    pub verdict_refusal: Option<String>,
    /// Whether an agent launch starts it, or why it does not.
    pub launch: Result<(), String>,
}

/// The reviewer and worker roles' agent tools in the default approval.
pub const REVIEWER_TOOL: u32 = 7;
pub const WORKER_TOOL: u32 = 8;

impl Default for Answers {
    fn default() -> Answers {
        Answers {
            approval: Ok(Approval {
                roles: BTreeMap::from([
                    ("reviewer".to_owned(), REVIEWER_TOOL),
                    ("worker".to_owned(), WORKER_TOOL),
                ]),
                tools: BTreeMap::new(),
                changed: false,
            }),
            budgets: Budgets::default(),
            posted_pr: None,
            checks: None,
            env_summary: None,
            environment: EnvAnswer::Go { ask_person: false },
            admit: Admit::Go,
            model_refusal: None,
            usage: None,
            verdict_refusal: None,
            launch: Ok(()),
        }
    }
}

/// Something that happens to the scenario's run.
#[derive(Debug, Clone, PartialEq)]
pub enum Feed {
    /// The loop looks at the run once (it looks only at a queued or
    /// running run whose own wait is over, and not while the stop switch
    /// is on).
    Tick,
    /// The script step started last ends so.
    Script(ScriptOutcome),
    /// The agent launched last reports this body.
    Report(Value),
    /// The agent launched last reports, but its handle names another row
    /// now (handles are reused).
    ReportFromReusedHandle(Value),
    /// A person's action, as of the run's current revision.
    Person(PersonAction),
    /// A person continues the run's open gate.
    ContinueOpenGate,
    /// The loop's clock moves on.
    Clock(i64),
    /// The engine goes away and starts again over the same journal: what
    /// it held only in memory is gone (a script outcome on its way), the
    /// agents it launched run on, and it recovers each run.
    Restart,
    /// The stop switch is turned on or off.
    StopSwitch(bool),
    /// The agent launched last stops running on its own.
    AgentExits,
}

/// One step of a scenario.
#[derive(Debug, Clone)]
pub struct Step {
    pub feed: Feed,
    /// Changes to the answers, from this step on.
    pub set: Option<fn(&mut Answers)>,
    /// One list of lines per decision the step causes, in order.
    pub expect: Vec<Vec<String>>,
    /// The questions asked of the world, in order, when the order is what
    /// is tested.
    pub observed: Option<Vec<String>>,
    /// Part of the refusal the event's sender gets, when it is refused.
    pub refused: Option<String>,
    /// The engine stops as a crash would at this point of the step (see
    /// [`Engine::crash_at`]).
    pub crash: Option<usize>,
}

impl Step {
    pub fn new(feed: Feed, expect: Vec<Vec<String>>) -> Step {
        Step {
            feed,
            set: None,
            expect,
            observed: None,
            refused: None,
            crash: None,
        }
    }

    pub fn set(mut self, f: fn(&mut Answers)) -> Step {
        self.set = Some(f);
        self
    }

    pub fn observed(mut self, names: &[&str]) -> Step {
        self.observed = Some(names.iter().map(|s| (*s).to_owned()).collect());
        self
    }

    pub fn refused(mut self, part: &str) -> Step {
        self.refused = Some(part.to_owned());
        self
    }

    pub fn crash(mut self, point: usize) -> Step {
        self.crash = Some(point);
        self
    }
}

/// One scenario.
#[derive(Debug, Clone)]
pub struct Scenario {
    pub name: &'static str,
    /// The level the scenario needs beyond what its definition needs.
    pub needs: Level,
    /// The definition, as an automation's YAML.
    pub definition: &'static str,
    pub trigger: Trigger,
    /// The item's facts.
    pub facts: Vec<(&'static str, FactValue)>,
    pub answers: Answers,
    /// How long a failed visit waits before its second attempt.
    pub backoff_ms: i64,
    pub steps: Vec<Step>,
}

impl Scenario {
    pub fn automation(&self) -> Result<crate::model::Automation, String> {
        crate::parse_automation(self.definition).map_err(|e| e.to_string())
    }

    pub fn item_facts(&self) -> Facts {
        let mut f = Facts::new();
        for (k, v) in &self.facts {
            // Scenario facts are written to be valid; a wrong one shows as
            // a fact the run does not have.
            let _ = f.set(k, v.clone());
        }
        f
    }
}

/// One decision an engine made: its lines ([`render`]), the questions it
/// asked, in order, and the times it stamped ([`times_of`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Decided {
    pub lines: Vec<String>,
    pub observed: Vec<String>,
    pub times: Vec<i64>,
}

/// What an engine did for one step.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fed {
    pub decided: Vec<Decided>,
    /// For a tick: whether the engine reports that the run moved.
    pub moved: Option<bool>,
    /// The refusal its sender got, if any.
    pub refused: Option<String>,
    /// The engine stopped as a crash would, at the point it was told to.
    pub crashed: bool,
}

/// An agent running in an engine's world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAgent {
    pub process_id: u32,
    pub uuid: String,
}

/// What an engine's run and world are now: the journal, the agents that
/// still run, and every script it started (its visit id and effect key).
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub journal: Journal,
    pub agents: Vec<LiveAgent>,
    pub scripts: Vec<(i64, String)>,
}

/// An engine taking part in the suite.
pub trait Engine {
    /// The feature level it runs.
    fn level(&self) -> Level;
    /// Start the scenario's run, at its definition's entry.
    fn start(&mut self, s: &Scenario) -> Result<(), String>;
    /// Make `feed` happen under `answers`.
    fn feed(&mut self, feed: &Feed, answers: &Answers) -> Result<Fed, String>;
    /// From the next feed on, stop as a crash would at its `point`th point
    /// (from 1), counting a point after every effect list committed and
    /// after every post-commit action done (an agent's launch is done once
    /// the launcher answered, before its binding is decided). Nothing after
    /// that point is done, and the feed answers [`Fed::crashed`]. `None`:
    /// never.
    fn crash_at(&mut self, point: Option<usize>);
    /// The run and the world as they are now.
    fn seen(&self) -> Result<Seen, String>;
    /// A copy of the engine as it stands between two feeds: its journal,
    /// its world and what it holds in memory, sharing nothing with this
    /// one, so that feeding either leaves the other as it was. A restart
    /// case starts from a copy taken before its step instead of replaying
    /// every step before it ([`Origin::Snapshot`]). `None` when the engine
    /// cannot be copied as it stands now: the case starts from an earlier
    /// copy, or from the start.
    fn snapshot(&self) -> Result<Option<Box<dyn Engine>>, String>;
}

/// How a replay ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replay {
    Passed,
    /// The engine's level is too low for the scenario: not run.
    Refused(String),
}

/// Replay `s` on `engine`. `Err` says where it went otherwise than the
/// scenario says.
pub fn replay(s: &Scenario, engine: &mut dyn Engine) -> Result<Replay, String> {
    replay_recorded(s, engine).map(|(r, _)| r)
}

/// Why `engine` does not run `s`, if it does not.
fn level_refusal(s: &Scenario, engine: &dyn Engine) -> Result<Option<String>, String> {
    let a = s.automation()?;
    let needed = s.needs.max(level::needed(&a));
    Ok(level::refusal(needed, engine.level()).map(|why| format!("{}: {why}", s.name)))
}

/// [`replay`], answering too what the engine did at every step.
pub fn replay_recorded(
    s: &Scenario,
    engine: &mut dyn Engine,
) -> Result<(Replay, Vec<Fed>), String> {
    if let Some(why) = level_refusal(s, engine)? {
        return Ok((Replay::Refused(why), Vec::new()));
    }
    engine.start(s)?;
    let mut answers = s.answers.clone();
    let mut all = Vec::new();
    for (i, step) in s.steps.iter().enumerate() {
        all.push(run_step(s, i, step, engine, &mut answers)?);
    }
    Ok((Replay::Passed, all))
}

/// Feed step `i` of `s` and check what the engine did against it.
fn run_step(
    s: &Scenario,
    i: usize,
    step: &Step,
    engine: &mut dyn Engine,
    answers: &mut Answers,
) -> Result<Fed, String> {
    if let Some(f) = step.set {
        f(answers);
    }
    engine.crash_at(step.crash);
    let fed = engine.feed(&step.feed, answers);
    engine.crash_at(None);
    let fed = fed.map_err(|e| format!("{} step {}: {e}", s.name, i + 1))?;
    check(s, i, step, &fed)?;
    Ok(fed)
}

fn check(s: &Scenario, i: usize, step: &Step, fed: &Fed) -> Result<(), String> {
    let lines: Vec<Vec<String>> = fed.decided.iter().map(|d| d.lines.clone()).collect();
    if lines != step.expect {
        return Err(format!(
            "{} step {} ({:?}): expected\n{}\ngot\n{}",
            s.name,
            i + 1,
            step.feed,
            show(&step.expect),
            show(&lines)
        ));
    }
    if let Some(want) = &step.observed {
        let got: Vec<String> = fed
            .decided
            .iter()
            .flat_map(|d| d.observed.clone())
            .collect();
        if &got != want {
            return Err(format!(
                "{} step {}: asked {got:?}, expected {want:?}",
                s.name,
                i + 1
            ));
        }
    }
    match (&step.refused, &fed.refused) {
        (None, None) => {}
        (Some(want), Some(got)) if got.contains(want.as_str()) => {}
        (want, got) => {
            return Err(format!(
                "{} step {}: refused {got:?}, expected {want:?}",
                s.name,
                i + 1
            ))
        }
    }
    if fed.crashed != step.crash.is_some() {
        return Err(format!(
            "{} step {}: crashed = {}, expected a crash at {:?}",
            s.name,
            i + 1,
            fed.crashed,
            step.crash
        ));
    }
    if let Some(moved) = fed.moved {
        let wrote = step.expect.iter().flatten().any(|l| is_write(l));
        if moved != wrote {
            return Err(format!(
                "{} step {}: the engine says moved = {moved}, and it wrote {}",
                s.name,
                i + 1,
                if wrote { "something" } else { "nothing" }
            ));
        }
    }
    Ok(())
}

fn show(lists: &[Vec<String>]) -> String {
    lists
        .iter()
        .map(|l| format!("  [{}]", l.join(" | ")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a rendered line is a journal write (not an action).
pub fn is_write(line: &str) -> bool {
    !line.starts_with("then ")
}

/// Whether two replays of one scenario made the same decisions, with the
/// same lines and the same times. `Err` says where they differ.
pub fn same_as(name: &str, a: &[Fed], b: &[Fed]) -> Result<(), String> {
    if a.len() != b.len() {
        return Err(format!("{name}: {} steps against {}", a.len(), b.len()));
    }
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        if x.crashed != y.crashed || x.decided.len() != y.decided.len() {
            return Err(format!("{name} step {}: {x:?}\nagainst\n{y:?}", i + 1));
        }
        for (d, e) in x.decided.iter().zip(&y.decided) {
            if d.lines != e.lines || d.times != e.times {
                return Err(format!(
                    "{name} step {}: {:?} at {:?}\nagainst\n{:?} at {:?}",
                    i + 1,
                    d.lines,
                    d.times,
                    e.lines,
                    e.times
                ));
            }
        }
    }
    Ok(())
}

// ---- restarts ---------------------------------------------------------------------

/// Scenarios with more steps than this are not replayed with a restart at
/// every step: they repeat one loop up to a limit (the visit and round
/// limits), and each turn of it before the end is a point a shorter
/// scenario restarts at already. Their end is replayed with restarts by
/// [`replay_limits_with_restarts`].
pub const RESTART_STEPS: usize = 40;

/// How many of a long scenario's last steps are replayed with a restart at
/// each of their points. The boundary is where a restart could let a run
/// slip past its limit: a visit interrupted there is tried again, and the
/// retry must count toward the limit as any visit does. Nine steps take in
/// at least the three before the step that reaches the limit, that step,
/// and the step after it where the run is parked or refused: for the visit
/// limit the park and the eight steps before it (nearly three turns of
/// its loop, three steps each); for the round limit the three steps before the last round's
/// failure, that failure, and the rest of the round up to the refusal.
pub const LIMIT_WINDOW: usize = 9;

/// Ticks a run gets after a restart to settle.
const SETTLE: usize = 12;

/// Feeds a run gets after a restart near its limit to reach its end.
const DRIVE: usize = 40;

/// One restart a replay went through: at which step (from 1) and point,
/// and what the engine did from that step on (the crashed step, the
/// restart, then each settling tick).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartCase {
    pub step: usize,
    pub point: usize,
    pub fed: Vec<Fed>,
}

/// Where a replay's restart cases start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Each case starts a new engine and replays every step before its own.
    Start,
    /// The scenario is replayed once; each case starts from a copy of that
    /// replay's engine taken before its step ([`Engine::snapshot`]), or
    /// before the nearest earlier step it could be copied at, and replays
    /// only the steps in between.
    Snapshot,
}

/// Which restart cases a replay goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cases {
    /// Every point of every step, each case given a few ticks to settle:
    /// scenarios of at most [`RESTART_STEPS`] steps.
    Every,
    /// Every point of the last [`LIMIT_WINDOW`] steps, each case driven to
    /// the run's end: the longer scenarios.
    Limits,
}

/// Replay `s` once for every point at which an engine can stop: at each
/// step in turn, an engine that has gone through the steps before it as
/// the scenario says (one `make` built, or a copy of one) stops as a crash
/// would at that point of the step, starts again, gets a few ticks to
/// settle, and must hold the
/// [`invariants`]. A step whose own feed is a restart, a clock or a crash
/// is not restarted in. Answers every case, for comparing engines.
pub fn replay_with_restarts(
    s: &Scenario,
    make: &mut dyn FnMut() -> Box<dyn Engine>,
) -> Result<Vec<RestartCase>, String> {
    restart_cases(s, make, Cases::Every, Origin::Snapshot).map(cases_only)
}

/// The end of every scenario too long for [`replay_with_restarts`], with a
/// restart at each point of its last [`LIMIT_WINDOW`] steps. After the
/// restart the run is driven to its end (ticks, and a pass for each
/// script it starts); it must then hold the [`invariants`], have written
/// no more visits than [`machine::VISIT_LIMIT`] and no more failed rounds
/// of checks per step than [`machine::MAX_CI_ROUNDS`], and end as the
/// replay without a restart ends: parked, for the same reason.
pub fn replay_limits_with_restarts(
    s: &Scenario,
    make: &mut dyn FnMut() -> Box<dyn Engine>,
) -> Result<Vec<RestartCase>, String> {
    restart_cases(s, make, Cases::Limits, Origin::Snapshot).map(cases_only)
}

fn cases_only(cases: Vec<(RestartCase, Seen)>) -> Vec<RestartCase> {
    cases.into_iter().map(|(case, _)| case).collect()
}

/// The restart cases of `s` that `cases` names (see
/// [`replay_with_restarts`] and [`replay_limits_with_restarts`]), each with
/// the run and the world as the case left them, every case started as
/// `origin` says. Either origin gives the same cases with the same ends:
/// a copy taken before a step is the engine a replay from the start has
/// there.
pub fn restart_cases(
    s: &Scenario,
    make: &mut dyn FnMut() -> Box<dyn Engine>,
    cases: Cases,
    origin: Origin,
) -> Result<Vec<(RestartCase, Seen)>, String> {
    let limits = cases == Cases::Limits;
    let mut out = Vec::new();
    if (s.steps.len() > RESTART_STEPS) != limits || level_refusal(s, &*make())?.is_some() {
        return Ok(out);
    }
    let first = if limits {
        s.steps.len() - LIMIT_WINDOW
    } else {
        0
    };
    // The replay without a restart, which every case branches off.
    let mut plain = make();
    plain.start(s)?;
    let mut answers = s.answers.clone();
    // Its latest copy: the step it was taken before, the copy, and the
    // answers as they stood there.
    let mut copy: Option<(usize, Box<dyn Engine>, Answers)> = None;
    for (i, step) in s.steps.iter().enumerate() {
        if i >= first && restartable(step) {
            if origin == Origin::Snapshot {
                if let Some(e) = plain.snapshot()? {
                    copy = Some((i, e, answers.clone()));
                }
            }
            for point in 1.. {
                let (from, mut engine, mut ans) = match &copy {
                    Some((k, e, a)) => {
                        let e = e.snapshot()?.ok_or_else(|| {
                            format!("{} step {}: the copy cannot be copied", s.name, k + 1)
                        })?;
                        (*k, e, a.clone())
                    }
                    None => {
                        let mut e = make();
                        e.start(s)?;
                        (0, e, s.answers.clone())
                    }
                };
                for (k, before) in s.steps.iter().enumerate().take(i).skip(from) {
                    run_step(s, k, before, &mut *engine, &mut ans)?;
                }
                match restart_case(s, &mut *engine, ans, i, point, limits)? {
                    Some(case) => out.push(case),
                    None => break,
                }
            }
        }
        run_step(s, i, step, &mut *plain, &mut answers)?;
    }
    if limits {
        let want = plain.seen()?.journal.run;
        if want.state != RunState::Parked {
            return Err(format!("{}: ends {:?}, not parked", s.name, want.state));
        }
        for (case, seen) in &out {
            let at = format!("{} step {} crash at {}", s.name, case.step, case.point);
            let run = &seen.journal.run;
            if (run.state, &run.reason) != (want.state, &want.reason) {
                return Err(format!(
                    "{at}: ends {:?} ({:?}), not {:?} ({:?})",
                    run.state, run.reason, want.state, want.reason
                ));
            }
            within_limits(&seen.journal).map_err(|e| format!("{at}: {e}"))?;
        }
    }
    Ok(out)
}

/// Whether a case restarts in this step: not in one whose own feed is a
/// restart, a clock or a crash.
fn restartable(step: &Step) -> bool {
    !matches!(step.feed, Feed::Restart | Feed::Clock(_)) && step.crash.is_none()
}

/// No more visits than the visit limit, and no more failed rounds of
/// checks for one step than the round limit.
fn within_limits(j: &Journal) -> Result<(), String> {
    if j.visits.len() > machine::VISIT_LIMIT {
        return Err(format!(
            "{} visits written, over the limit of {}",
            j.visits.len(),
            machine::VISIT_LIMIT
        ));
    }
    let mut rounds: BTreeMap<&str, usize> = BTreeMap::new();
    for v in j.visits.iter().filter(|v| machine::is_ci_failure(v)) {
        *rounds.entry(v.step.as_str()).or_default() += 1;
    }
    for (step, n) in rounds {
        if n > machine::MAX_CI_ROUNDS {
            return Err(format!(
                "{n} failed rounds of checks at {step}, over the limit of {}",
                machine::MAX_CI_ROUNDS
            ));
        }
    }
    Ok(())
}

/// Step `i` of `s` on `engine`, which has gone through the steps before
/// it, with `answers` as they stood before it: the engine stops at the
/// step's `point`th point and starts again; `None` when the step went by
/// without reaching it. Then a few ticks to settle, or, with `drive`, feeds
/// until the run is at rest. The engine must hold the [`invariants`]
/// afterwards.
fn restart_case(
    s: &Scenario,
    engine: &mut dyn Engine,
    mut answers: Answers,
    i: usize,
    point: usize,
    drive: bool,
) -> Result<Option<(RestartCase, Seen)>, String> {
    let step = &s.steps[i];
    if let Some(f) = step.set {
        f(&mut answers);
    }
    let at = |e: String| format!("{} step {} crash at {point}: {e}", s.name, i + 1);
    engine.crash_at(Some(point));
    let fed = engine.feed(&step.feed, &answers);
    engine.crash_at(None);
    let fed = fed.map_err(at)?;
    if !fed.crashed {
        return Ok(None);
    }
    let mut seen = vec![fed, engine.feed(&Feed::Restart, &answers).map_err(at)?];
    let rounds = if drive { DRIVE } else { SETTLE };
    for _ in 0..rounds {
        let tick = engine.feed(&Feed::Tick, &answers).map_err(at)?;
        let moved = tick.moved == Some(true);
        seen.push(tick);
        if moved {
            continue;
        }
        if !drive || !waits_on_a_script(&engine.seen().map_err(at)?.journal) {
            break;
        }
        let pass = Feed::Script(ScriptOutcome::Done(crate::report::Outcome::Pass));
        seen.push(engine.feed(&pass, &answers).map_err(at)?);
    }
    let found = engine.seen().map_err(at)?;
    invariants(&found).map_err(at)?;
    Ok(Some((
        RestartCase {
            step: i + 1,
            point,
            fed: seen,
        },
        found,
    )))
}

/// The run's latest visit is a script step that started and has no outcome.
fn waits_on_a_script(j: &Journal) -> bool {
    j.run.state.is_live()
        && j.visits.last().is_some_and(|v| {
            v.state == VisitState::Started && v.kind == crate::model::StepKind::Script.as_str()
        })
}

/// What must hold whenever an engine is at rest: every agent that runs is
/// the one a started visit waits on (bound to it, or launched under its
/// identity and not bound yet), and every attempt of one step's visit runs
/// its script under one effect key, so what the script did once it can
/// recognise on a second attempt.
pub fn invariants(seen: &Seen) -> Result<(), String> {
    let visits = &seen.journal.visits;
    for a in &seen.agents {
        let waited = visits.iter().any(|v| {
            v.state == VisitState::Started
                && match &v.binding {
                    Some(b) => b.process_id == a.process_id && b.uuid == a.uuid,
                    None => v.launched_as.as_deref() == Some(a.uuid.as_str()),
                }
        });
        if !waited {
            return Err(format!(
                "agent {} runs, and no started visit waits on it",
                a.process_id
            ));
        }
    }
    let mut keys: BTreeMap<(String, i64), &str> = BTreeMap::new();
    for (visit_id, key) in &seen.scripts {
        let Some(v) = visits.iter().find(|v| v.id == *visit_id) else {
            continue;
        };
        let first = *keys.entry((v.step.clone(), v.visit)).or_insert(key);
        if first != key.as_str() {
            return Err(format!(
                "visit {} of {} ran its script as `{first}` and as `{key}`",
                v.visit, v.step
            ));
        }
    }
    Ok(())
}

// ---- rendering ------------------------------------------------------------------

fn visit_line(v: &VisitView) -> String {
    let mut s = format!("visit {} {}", v.id, v.state.as_str());
    if v.state == VisitState::Pending && v.not_before.is_some() {
        s.push_str(" waits");
    }
    if let Some(r) = &v.result {
        s.push_str(&format!(" {r}"));
    }
    if let (Some(row), Some(goto)) = (v.routed_row, &v.routed_goto) {
        s.push_str(&format!(" row {row} to {goto}"));
    }
    if let Some(t) = v.agent_tool {
        s.push_str(&format!(" tool {t}"));
    }
    if let Some(m) = &v.model {
        s.push_str(&format!(" model {m}"));
    }
    if let Some(b) = &v.binding {
        s.push_str(&format!(" agent {}", b.process_id));
    }
    if let Some(c) = v.cost_micros {
        s.push_str(&format!(" cost {c}"));
    }
    if let Some(e) = &v.error {
        s.push_str(&format!(": {e}"));
    }
    s
}

/// One effect as a line: what it writes, without times.
pub fn effect_line(e: &Effect) -> String {
    match e {
        Effect::SaveVisit(v) => visit_line(v),
        Effect::InsertVisit {
            step,
            visit,
            attempt,
            not_before,
            ..
        } => format!(
            "insert {step} visit {visit} attempt {attempt}{}",
            if not_before.is_some() { " waits" } else { "" }
        ),
        Effect::DropPendingVisit { id } => format!("drop visit {id}"),
        Effect::SaveRun { run, .. } => match &run.reason {
            Some(r) => format!("run {}: {r}", run.state.as_str()),
            None => format!("run {}", run.state.as_str()),
        },
        Effect::OpenGate {
            visit_id,
            kind,
            needs_key,
            ask,
            ..
        } => format!(
            "gate {kind} on visit {visit_id}{}: {ask}",
            if *needs_key { " (key)" } else { "" }
        ),
        Effect::ResolveGate { id, how, by, .. } => format!("resolve gate {id} {how} by {by}"),
        Effect::ResolveOpenGates { how, by, .. } => format!("resolve open gates {how} by {by}"),
        Effect::Audit { entry, .. } => match entry.matched_row {
            Some(row) => format!("audit {} by {} row {row}", entry.action, entry.actor),
            None => format!("audit {} by {}", entry.action, entry.actor),
        },
    }
}

/// One action as a line.
pub fn action_line(a: &Action) -> String {
    match a {
        Action::RunScript(s) => format!("then run script {} for visit {}", s.run, s.visit_id),
        Action::Launch(l) => {
            let mut s = format!("then launch tool {} for visit {}", l.tool, l.visit_id);
            if let Some(m) = &l.model {
                s.push_str(&format!(" model {m}"));
            }
            if l.review.is_some() {
                s.push_str(" with review");
            }
            s
        }
        Action::StopAgent { binding, if_live } => format!(
            "then stop agent {}{}",
            binding.process_id,
            if *if_live { " if live" } else { "" }
        ),
        Action::Notify => "then notify".into(),
    }
}

/// A transition as lines: its effects, then its actions.
pub fn render(t: &Transition) -> Vec<String> {
    let mut out: Vec<String> = t.journal.iter().map(effect_line).collect();
    out.extend(t.after.iter().map(action_line));
    out
}

/// Every time a transition writes, in order: each effect's stamp, and the
/// times on the rows it writes.
pub fn times_of(t: &Transition) -> Vec<i64> {
    let mut out = Vec::new();
    for e in &t.journal {
        match e {
            Effect::SaveVisit(v) => out.extend(
                [v.not_before, v.started_at, v.reported_at, v.ended_at]
                    .into_iter()
                    .flatten(),
            ),
            Effect::InsertVisit { not_before, at, .. } => {
                out.extend(*not_before);
                out.push(*at);
            }
            Effect::SaveRun { run, at } => {
                out.extend([run.not_before, run.ended_at].into_iter().flatten());
                out.push(*at);
            }
            Effect::OpenGate { at, .. }
            | Effect::ResolveGate { at, .. }
            | Effect::ResolveOpenGates { at, .. }
            | Effect::Audit { at, .. } => out.push(*at),
            Effect::DropPendingVisit { .. } => {}
        }
    }
    out
}

/// A refusal as its sender reads it.
pub fn refusal_text(r: &Refusal) -> String {
    match r {
        Refusal::Invalid(m) | Refusal::Forbidden(m) => m.clone(),
        Refusal::Conflict { revision } => format!("the run changed (revision {revision})"),
    }
}

// ---- the in-memory engine -------------------------------------------------------

/// The world as a scenario scripts it, writing down every question.
pub struct Scripted<'a> {
    pub answers: &'a Answers,
    /// The hash an approval that still stands names.
    pub hash: String,
    /// The agents that run: uuid to handle.
    pub agents: BTreeMap<String, u32>,
    pub log: RefCell<Vec<String>>,
}

impl<'a> Scripted<'a> {
    pub fn new(answers: &'a Answers, hash: &str) -> Scripted<'a> {
        Scripted {
            answers,
            hash: hash.to_owned(),
            agents: BTreeMap::new(),
            log: RefCell::new(Vec::new()),
        }
    }

    /// The same, with these agents running (uuid to handle).
    pub fn with_agents(mut self, agents: BTreeMap<String, u32>) -> Scripted<'a> {
        self.agents = agents;
        self
    }

    fn note(&self, what: &str) {
        self.log.borrow_mut().push(what.to_owned());
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.borrow_mut())
    }
}

impl Observe for Scripted<'_> {
    fn approval(&self) -> Result<ApprovalView, String> {
        self.note("approval");
        let a = self.answers.approval.clone()?;
        Ok(ApprovalView {
            hash: if a.changed {
                "changed".into()
            } else {
                self.hash.clone()
            },
            roles: a.roles,
            tools: a.tools,
        })
    }

    fn budgets(&self) -> Budgets {
        self.note("budgets");
        self.answers.budgets
    }

    fn posted_pr(&self) -> Option<PostedPr> {
        self.note("posted-pr");
        self.answers.posted_pr.clone()
    }

    fn checks(&self, _pr: &PostedPr) -> Option<Checks> {
        self.note("checks");
        self.answers.checks.clone()
    }

    fn env_summary(&self, _project_id: u32) -> Option<EnvFacts> {
        self.note("env-summary");
        self.answers.env_summary.clone()
    }

    fn environment(&self, _q: &EnvQuestion) -> EnvAnswer {
        self.note("environment");
        self.answers.environment.clone()
    }

    fn admit(&self, _q: &AdmitQuestion) -> Admit {
        self.note("admit");
        self.answers.admit.clone()
    }

    fn model_refusal(&self, _tool: u32, _model: &str) -> Option<String> {
        self.note("model-refusal");
        self.answers.model_refusal.clone()
    }

    fn usage(&self, _binding: &Binding) -> Option<Usage> {
        self.note("usage");
        self.answers.usage.clone()
    }

    fn bound_alive(&self, binding: &Binding) -> bool {
        self.note("alive");
        self.agents.get(&binding.uuid) == Some(&binding.process_id)
    }

    fn running_agent(&self, uuid: &str) -> Option<u32> {
        self.note("running-agent");
        self.agents.get(uuid).copied()
    }

    fn verdict_refusal(&self, _verdicts: &[Verdict]) -> Option<String> {
        self.note("verdicts");
        self.answers.verdict_refusal.clone()
    }
}

/// The scenario's run as a fresh journal: queued, its first visit pending
/// at the entry that takes the item.
pub fn start_journal(s: &Scenario) -> Result<Journal, String> {
    let a = s.automation()?;
    let facts = s.item_facts();
    let (_, entry) = crate::eval::entry_for(&a, s.trigger, &facts)
        .ok_or_else(|| format!("{}: no entry takes the item", s.name))?;
    let at = entry.at.clone();
    let definition = String::from_utf8(crate::canonical_bytes(&a)).map_err(|e| e.to_string())?;
    Ok(Journal {
        run: RunView {
            id: RUN_ID.into(),
            automation_id: s.name.into(),
            automation_hash: crate::content_hash(&a),
            definition,
            trigger: s.trigger.as_str().into(),
            item_facts: facts.to_json(),
            run_facts: json!({}),
            executor: "local".into(),
            project_id: None,
            work_dir: None,
            state: RunState::Queued,
            reason: None,
            current_step: Some(at.clone()),
            not_before: None,
            revision: 1,
            ended_at: None,
        },
        visits: vec![VisitView {
            id: 1,
            kind: machine::kind_of(&a, &at).into(),
            step: at,
            visit: 1,
            attempt: 1,
            state: VisitState::Pending,
            values: BTreeMap::new(),
            facts: None,
            report: None,
            result: None,
            routed_row: None,
            routed_goto: None,
            routed_why: None,
            agent_tool: None,
            agent_tool_name: None,
            launched_as: None,
            binding: None,
            record_id: None,
            model: None,
            usage: None,
            cost_micros: None,
            error: None,
            not_before: None,
            started_at: None,
            reported_at: None,
            ended_at: None,
        }],
        gates: Vec::<GateView>::new(),
    })
}

/// What a crashed engine's work ends with.
const CRASHED: &str = "the engine stopped as a crash would";

/// The engine made of [`machine::decide`] and [`journal::apply`].
#[derive(Debug, Default, Clone)]
pub struct InMemory {
    journal: Option<Journal>,
    now: i64,
    backoff_ms: i64,
    launched: u32,
    /// Looks made so far: each gives a launch a new identity.
    looks: u32,
    /// The visit of the script started last.
    script: Option<i64>,
    /// Every agent launched: handle to uuid.
    rows: BTreeMap<u32, String>,
    /// The handles of the agents that run.
    live: BTreeSet<u32>,
    /// Every script started: visit id and effect key.
    scripts: Vec<(i64, String)>,
    stopped: bool,
    crash: Option<usize>,
    points: usize,
    crashed: bool,
    /// A level other than the one it runs, to show a refusal.
    pub level: Option<Level>,
}

impl InMemory {
    pub fn new() -> InMemory {
        InMemory {
            now: START,
            ..InMemory::default()
        }
    }

    /// The journal as it stands.
    pub fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }

    fn agents(&self) -> BTreeMap<String, u32> {
        self.live
            .iter()
            .filter_map(|pid| self.rows.get(pid).map(|u| (u.clone(), *pid)))
            .collect()
    }

    /// One point at which a crash can stop the engine.
    fn point(&mut self) -> Result<(), String> {
        self.points += 1;
        if self.crash == Some(self.points) {
            self.crashed = true;
            return Err(CRASHED.into());
        }
        Ok(())
    }

    fn ctx(&self) -> Ctx {
        Ctx {
            retry_backoff_ms: self.backoff_ms,
        }
    }

    fn decide(
        &mut self,
        event: &Event,
        answers: &Answers,
        fed: &mut Fed,
    ) -> Result<Transition, String> {
        let agents = self.agents();
        let ctx = self.ctx();
        let j = self.journal.as_mut().ok_or("not started")?;
        let obs = Scripted::new(answers, &j.run.automation_hash).with_agents(agents);
        let t = machine::decide(j, event, &obs, &ctx)?;
        journal::apply(j, &t.journal);
        fed.decided.push(Decided {
            lines: render(&t),
            observed: obs.take(),
            times: times_of(&t),
        });
        if let Answer::Refused(r) = &t.answer {
            fed.refused = Some(refusal_text(r));
        }
        if !t.journal.is_empty() {
            self.point()?;
        }
        Ok(t)
    }

    /// Do what a transition asks after its commit: a launch is answered at
    /// once, as the scenario says.
    fn act(&mut self, after: &[Action], answers: &Answers, fed: &mut Fed) -> Result<(), String> {
        for a in after {
            match a {
                Action::RunScript(s) => {
                    self.script = Some(s.visit_id);
                    self.scripts.push((s.visit_id, s.effect_key.clone()));
                    self.point()?;
                }
                Action::Launch(l) => {
                    let event = match &answers.launch {
                        Ok(()) => {
                            self.launched += 1;
                            let pid = agent_handle(self.launched);
                            self.rows.insert(pid, l.uuid.clone());
                            self.live.insert(pid);
                            Event::Launched {
                                visit_id: l.visit_id,
                                binding: Binding {
                                    process_id: pid,
                                    uuid: l.uuid.clone(),
                                },
                                record_id: Some(agent_record(pid)),
                                tool_name: AGENT_TOOL_NAME.into(),
                                now: self.now,
                            }
                        }
                        Err(why) => Event::LaunchFailed {
                            visit_id: l.visit_id,
                            why: why.clone(),
                            now: self.now,
                        },
                    };
                    self.point()?;
                    let t = self.decide(&event, answers, fed)?;
                    self.act(&t.after, answers, fed)?;
                }
                Action::StopAgent { binding, if_live } => {
                    let pid = binding.process_id;
                    let live = self.live.contains(&pid)
                        && self.rows.get(&pid).map(String::as_str) == Some(binding.uuid.as_str());
                    if !*if_live || live {
                        self.live.remove(&pid);
                    }
                    self.point()?;
                }
                Action::Notify => self.point()?,
            }
        }
        Ok(())
    }

    /// Decide `event` and do what comes after.
    fn event(&mut self, event: &Event, answers: &Answers, fed: &mut Fed) -> Result<(), String> {
        let t = self.decide(event, answers, fed)?;
        self.act(&t.after, answers, fed)
    }

    fn report(
        &mut self,
        body: &Value,
        reused: bool,
        answers: &Answers,
        fed: &mut Fed,
    ) -> Result<(), String> {
        let pid = agent_handle(self.launched);
        let j = self.journal.as_ref().ok_or("not started")?;
        // What the store finds for the handle: its started agent visit.
        let Some(visit_id) = j
            .visits
            .iter()
            .rev()
            .find(|v| {
                v.state == VisitState::Started
                    && v.kind == "agent"
                    && v.binding.as_ref().is_some_and(|b| b.process_id == pid)
            })
            .map(|v| v.id)
        else {
            fed.refused = Some(machine::NO_VISIT_WAITS.into());
            return Ok(());
        };
        let row = self.rows.get(&pid).cloned().unwrap_or_default();
        let row_uuid = if reused { format!("{row}-reused") } else { row };
        let event = Event::Report {
            visit_id,
            from: pid,
            row_uuid: Some(row_uuid),
            body: body.clone(),
            now: self.now,
        };
        self.event(&event, answers, fed)
    }

    fn feed_into(&mut self, feed: &Feed, answers: &Answers, fed: &mut Fed) -> Result<(), String> {
        match feed {
            Feed::Tick => {
                let j = self.journal.as_ref().ok_or("not started")?;
                let looked_at = !self.stopped
                    && matches!(j.run.state, RunState::Queued | RunState::Running)
                    && j.run.not_before.is_none_or(|t| t <= self.now);
                fed.moved = Some(false);
                if looked_at {
                    self.looks += 1;
                    let event = Event::Tick {
                        now: self.now,
                        launch_as: format!("launch-{}", self.looks),
                    };
                    let t = self.decide(&event, answers, fed)?;
                    fed.moved = Some(t.moved());
                    self.act(&t.after, answers, fed)?;
                }
            }
            Feed::Script(outcome) => {
                let visit_id = self.script.ok_or("no script was started")?;
                let event = Event::ScriptFinished {
                    visit_id,
                    outcome: outcome.clone(),
                    now: self.now,
                };
                self.event(&event, answers, fed)?;
            }
            Feed::Report(body) => self.report(body, false, answers, fed)?,
            Feed::ReportFromReusedHandle(body) => self.report(body, true, answers, fed)?,
            Feed::Person(action) => {
                let revision = self.journal.as_ref().ok_or("not started")?.run.revision;
                let event = Event::Person {
                    action: action.clone(),
                    revision,
                    now: self.now,
                };
                self.event(&event, answers, fed)?;
            }
            Feed::ContinueOpenGate => {
                let j = self.journal.as_ref().ok_or("not started")?;
                let gate = j
                    .gates
                    .iter()
                    .find(|g| g.open)
                    .map(|g| g.id.to_string())
                    .unwrap_or_default();
                self.feed_into(&Feed::Person(PersonAction::Continue { gate }), answers, fed)?;
            }
            Feed::Clock(ms) => self.now += ms,
            Feed::AgentExits => {
                self.live.remove(&agent_handle(self.launched));
            }
            Feed::Restart => {
                // What was held in memory is gone: a script's outcome on its
                // way is never written.
                self.script = None;
                self.event(&Event::Restart { now: self.now }, answers, fed)?;
            }
            Feed::StopSwitch(on) => {
                self.stopped = *on;
                if *on {
                    let j = self.journal.as_ref().ok_or("not started")?;
                    let sweep = machine::stop_switch(std::slice::from_ref(j), self.now);
                    for (_, t) in &sweep.runs {
                        let j = self.journal.as_mut().ok_or("not started")?;
                        journal::apply(j, &t.journal);
                        fed.decided.push(Decided {
                            lines: render(t),
                            observed: Vec::new(),
                            times: times_of(t),
                        });
                    }
                    if sweep.runs.iter().any(|(_, t)| !t.journal.is_empty()) {
                        self.point()?;
                    }
                    for (_, t) in &sweep.runs {
                        self.act(&t.after, answers, fed)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Engine for InMemory {
    fn level(&self) -> Level {
        self.level.unwrap_or(BASE)
    }

    fn start(&mut self, s: &Scenario) -> Result<(), String> {
        self.journal = Some(start_journal(s)?);
        self.backoff_ms = s.backoff_ms;
        Ok(())
    }

    fn feed(&mut self, feed: &Feed, answers: &Answers) -> Result<Fed, String> {
        let mut fed = Fed::default();
        match self.feed_into(feed, answers, &mut fed) {
            Ok(()) => Ok(fed),
            Err(_) if self.crashed => {
                fed.crashed = true;
                fed.moved = None;
                self.crashed = false;
                self.crash = None;
                Ok(fed)
            }
            Err(e) => Err(e),
        }
    }

    fn crash_at(&mut self, point: Option<usize>) {
        self.crash = point;
        self.points = 0;
    }

    fn seen(&self) -> Result<Seen, String> {
        Ok(Seen {
            journal: self.journal.clone().ok_or("not started")?,
            agents: self
                .agents()
                .into_iter()
                .map(|(uuid, process_id)| LiveAgent { process_id, uuid })
                .collect(),
            scripts: self.scripts.clone(),
        })
    }

    /// Everything it holds is its own (no shared cells), so a clone is a
    /// copy; between feeds its crash count is at rest.
    fn snapshot(&self) -> Result<Option<Box<dyn Engine>>, String> {
        Ok(Some(Box::new(self.clone())))
    }
}
