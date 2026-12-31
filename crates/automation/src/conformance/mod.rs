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
//! Times are not compared: an engine stamps writes with its own clocks.
//! Ids are: a new visit or gate takes the next id above the highest one.

mod scenarios;

use std::cell::RefCell;
use std::collections::BTreeMap;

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

/// The handle the `n`th agent launched in a scenario (from 1) reports
/// under: every engine binds the same handles, so the lines compare.
pub fn agent_handle(n: u32) -> u32 {
    100 + n
}

/// The uuid of the row behind handle `pid`.
pub fn agent_uuid(pid: u32) -> String {
    format!("row-{pid}")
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
    /// running run whose own wait is over).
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
}

impl Step {
    pub fn new(feed: Feed, expect: Vec<Vec<String>>) -> Step {
        Step {
            feed,
            set: None,
            expect,
            observed: None,
            refused: None,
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

/// One decision an engine made: its lines ([`render`]) and the questions
/// it asked, in order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Decided {
    pub lines: Vec<String>,
    pub observed: Vec<String>,
}

/// What an engine did for one step.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fed {
    pub decided: Vec<Decided>,
    /// For a tick: whether the engine reports that the run moved.
    pub moved: Option<bool>,
    /// The refusal its sender got, if any.
    pub refused: Option<String>,
}

/// An engine taking part in the suite.
pub trait Engine {
    /// The feature level it runs.
    fn level(&self) -> Level;
    /// Start the scenario's run, at its definition's entry.
    fn start(&mut self, s: &Scenario) -> Result<(), String>;
    /// Make `feed` happen under `answers`.
    fn feed(&mut self, feed: &Feed, answers: &Answers) -> Result<Fed, String>;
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
    let a = s.automation()?;
    let needed = s.needs.max(level::needed(&a));
    if let Some(why) = level::refusal(needed, engine.level()) {
        return Ok(Replay::Refused(format!("{}: {why}", s.name)));
    }
    engine.start(s)?;
    let mut answers = s.answers.clone();
    for (i, step) in s.steps.iter().enumerate() {
        if let Some(f) = step.set {
            f(&mut answers);
        }
        let fed = engine
            .feed(&step.feed, &answers)
            .map_err(|e| format!("{} step {}: {e}", s.name, i + 1))?;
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
    }
    Ok(Replay::Passed)
}

fn show(lists: &[Vec<String>]) -> String {
    lists
        .iter()
        .map(|l| format!("  [{}]", l.join(" | ")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a rendered line is a journal write (not an action or a watch).
pub fn is_write(line: &str) -> bool {
    !line.starts_with("then ") && !line.starts_with("watch ")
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

/// A transition as lines: its effects, then its actions, then a watch.
pub fn render(t: &Transition) -> Vec<String> {
    let mut out: Vec<String> = t.journal.iter().map(effect_line).collect();
    out.extend(t.after.iter().map(action_line));
    if let Some(id) = t.watch {
        out.push(format!("watch visit {id}"));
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
    pub log: RefCell<Vec<String>>,
}

impl<'a> Scripted<'a> {
    pub fn new(answers: &'a Answers, hash: &str) -> Scripted<'a> {
        Scripted {
            answers,
            hash: hash.to_owned(),
            log: RefCell::new(Vec::new()),
        }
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

/// The engine made of [`machine::decide`] and [`journal::apply`].
#[derive(Debug, Default)]
pub struct InMemory {
    journal: Option<Journal>,
    now: i64,
    launched: u32,
    /// The visit of the script started last.
    script: Option<i64>,
    /// A level other than the one it runs, to show a refusal.
    pub level: Option<Level>,
}

impl InMemory {
    pub fn new() -> InMemory {
        InMemory {
            now: 1_000_000_000,
            ..InMemory::default()
        }
    }

    /// The journal as it stands.
    pub fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }

    fn decide(
        &mut self,
        event: &Event,
        answers: &Answers,
        fed: &mut Fed,
    ) -> Result<Transition, String> {
        let j = self.journal.as_mut().ok_or("not started")?;
        let obs = Scripted::new(answers, &j.run.automation_hash);
        let ctx = Ctx {
            retry_backoff_ms: 0,
        };
        let t = machine::decide(j, event, &obs, &ctx)?;
        journal::apply(j, &t.journal);
        fed.decided.push(Decided {
            lines: render(&t),
            observed: obs.take(),
        });
        if let Answer::Refused(r) = &t.answer {
            fed.refused = Some(refusal_text(r));
        }
        Ok(t)
    }

    /// Do what a transition asks after its commit: a launch is answered at
    /// once, as the scenario says.
    fn act(&mut self, t: &Transition, answers: &Answers, fed: &mut Fed) -> Result<(), String> {
        for a in &t.after {
            match a {
                Action::RunScript(s) => self.script = Some(s.visit_id),
                Action::Launch(l) => {
                    let event = match &answers.launch {
                        Ok(()) => {
                            self.launched += 1;
                            let pid = agent_handle(self.launched);
                            Event::Launched {
                                visit_id: l.visit_id,
                                binding: Binding {
                                    process_id: pid,
                                    uuid: agent_uuid(pid),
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
                    self.decide(&event, answers, fed)?;
                }
                Action::StopAgent { .. } | Action::Notify => {}
            }
        }
        Ok(())
    }

    fn report(&mut self, body: &Value, reused: bool, answers: &Answers) -> Result<Fed, String> {
        let mut fed = Fed::default();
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
            return Ok(fed);
        };
        let row_uuid = if reused {
            format!("{}-reused", agent_uuid(pid))
        } else {
            agent_uuid(pid)
        };
        let event = Event::Report {
            visit_id,
            from: pid,
            row_uuid: Some(row_uuid),
            body: body.clone(),
            now: self.now,
        };
        let t = self.decide(&event, answers, &mut fed)?;
        self.act(&t, answers, &mut fed)?;
        Ok(fed)
    }
}

impl Engine for InMemory {
    fn level(&self) -> Level {
        self.level.unwrap_or(BASE)
    }

    fn start(&mut self, s: &Scenario) -> Result<(), String> {
        self.journal = Some(start_journal(s)?);
        Ok(())
    }

    fn feed(&mut self, feed: &Feed, answers: &Answers) -> Result<Fed, String> {
        let mut fed = Fed::default();
        match feed {
            Feed::Tick => {
                let j = self.journal.as_ref().ok_or("not started")?;
                let looked_at = matches!(j.run.state, RunState::Queued | RunState::Running)
                    && j.run.not_before.is_none_or(|t| t <= self.now);
                if looked_at {
                    let event = Event::Tick {
                        now: self.now,
                        wall: self.now,
                    };
                    let t = self.decide(&event, answers, &mut fed)?;
                    fed.moved = Some(t.moved());
                    self.act(&t, answers, &mut fed)?;
                } else {
                    fed.moved = Some(false);
                }
            }
            Feed::Script(outcome) => {
                let visit_id = self.script.ok_or("no script was started")?;
                let event = Event::ScriptFinished {
                    visit_id,
                    outcome: outcome.clone(),
                    now: self.now,
                };
                let t = self.decide(&event, answers, &mut fed)?;
                self.act(&t, answers, &mut fed)?;
            }
            Feed::Report(body) => return self.report(body, false, answers),
            Feed::ReportFromReusedHandle(body) => return self.report(body, true, answers),
            Feed::Person(action) => {
                let revision = self.journal.as_ref().ok_or("not started")?.run.revision;
                let event = Event::Person {
                    action: action.clone(),
                    revision,
                    now: self.now,
                };
                let t = self.decide(&event, answers, &mut fed)?;
                self.act(&t, answers, &mut fed)?;
            }
            Feed::ContinueOpenGate => {
                let j = self.journal.as_ref().ok_or("not started")?;
                let gate = j
                    .gates
                    .iter()
                    .find(|g| g.open)
                    .map(|g| g.id.to_string())
                    .unwrap_or_default();
                return self.feed(&Feed::Person(PersonAction::Continue { gate }), answers);
            }
            Feed::Clock(ms) => self.now += ms,
        }
        Ok(fed)
    }
}
