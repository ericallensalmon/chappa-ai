//! The automation engine over a real journal (`coordination.db`) with
//! stand-in agents and scripts: transitions, crash recovery, who may
//! report a step, what routing reads, failures, gates and actions.

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::sync::{Arc, Mutex};

use app_lib::agent_tools::{AgentTool, ToolType};
use app_lib::automation_engine::{
    builtin_outcome, AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, BuiltinScripts,
    Engine, NoLimits, Parts, RunAction, RunDto, ScriptDone, ScriptJob, ScriptOutcome, ScriptRunner,
    StartRun,
};
use app_lib::automation_runs::ItemRef;
use app_lib::caller::{AgentGrant, Caller};
use app_lib::control_http::{self, ControlState};
use app_lib::coordination::{CoordError, Coordination, DB_FILE, SCHEMA_VERSION};
use app_lib::registry::Registry;
use automation::facts::{FactValue, Facts};
use automation::model::{Automation, Trigger};
use automation::report::Outcome;
use serde_json::{json, Value};

/// A review loop: classify, review, fix while blocking (bounded), then a
/// final script step standing in for an effect.
const REVIEW_LOOP: &str = r#"
label: Review loop
entry:
  - on: work-item
    at: intake
steps:
  intake:
    kind: script
    run: builtin:classify
    next: [{ otherwise: review }]
  review:
    kind: agent
    role: reviewer
    produces: findings
    next:
      - when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }
        goto: fix
      - when: { findings.blocking: { gt: 0 } }
        goto: needs-you
        ask: Still blocking after three rounds
      - otherwise: publish
  fix:
    kind: agent
    role: worker
    next: [{ otherwise: review }]
  publish:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
"#;

const PUBLISH: &str = r#"
label: Publish
entry: [{ on: work-item, at: publish }]
steps:
  publish:
    kind: script
    run: builtin:publish-pr
    next: [{ otherwise: done }]
"#;

/// The fixtures by automation id.
const FIXTURES: [(&str, &str); 3] = [
    ("review-loop", REVIEW_LOOP),
    ("gated", GATED),
    ("publish", PUBLISH),
];

fn id_of(text: &str) -> &'static str {
    FIXTURES.iter().find(|(_, t)| *t == text).unwrap().0
}

fn definition(text: &str) -> Automation {
    automation::parse_automation(text).unwrap()
}

// ---- stand-ins -------------------------------------------------------------------

#[derive(Default)]
struct AgentsInner {
    next: u32,
    /// pid -> (row uuid, running)
    rows: HashMap<u32, (String, bool)>,
    /// (pid, step) per launch, in order.
    launches: Vec<(u32, String)>,
    /// The agent tool of each launch, in order.
    tools: Vec<u32>,
    reported: Vec<u32>,
    stopped: Vec<u32>,
    refuse: Option<String>,
}

#[derive(Default)]
struct Agents(Mutex<AgentsInner>);

impl Agents {
    fn lock(&self) -> std::sync::MutexGuard<'_, AgentsInner> {
        self.0.lock().unwrap()
    }

    /// The app went away: every row with it.
    fn die_all(&self) {
        self.lock().rows.clear();
    }

    fn exit(&self, pid: u32) {
        if let Some(row) = self.lock().rows.get_mut(&pid) {
            row.1 = false;
        }
    }

    /// The live launch that has not reported yet: (pid, step).
    fn waiting(&self) -> Option<(u32, String)> {
        let inner = self.lock();
        inner
            .launches
            .iter()
            .find(|(pid, _)| {
                !inner.reported.contains(pid) && inner.rows.get(pid).is_some_and(|r| r.1)
            })
            .cloned()
    }

    fn launches_of(&self, step: &str) -> usize {
        self.lock()
            .launches
            .iter()
            .filter(|(_, s)| s == step)
            .count()
    }

    fn launched(&self) -> usize {
        self.lock().launches.len()
    }
}

impl AgentLauncher for Agents {
    fn launch(&self, launch: &AgentLaunch) -> Result<AgentBinding, String> {
        let mut inner = self.lock();
        if let Some(why) = &inner.refuse {
            return Err(why.clone());
        }
        inner.next += 1;
        let pid = inner.next;
        let uuid = format!("row-{pid}");
        inner.rows.insert(pid, (uuid.clone(), true));
        let step = launch.name.rsplit(" · ").next().unwrap_or("").to_owned();
        inner.launches.push((pid, step));
        inner.tools.push(launch.tool_id);
        Ok(AgentBinding {
            process_id: pid,
            uuid,
            record_id: Some(format!("record-{pid}")),
            tool_name: "fake".into(),
        })
    }

    fn row_uuid(&self, pid: u32) -> Option<String> {
        self.lock().rows.get(&pid).map(|r| r.0.clone())
    }

    fn running(&self, pid: u32) -> bool {
        self.lock().rows.get(&pid).is_some_and(|r| r.1)
    }

    fn stop(&self, pid: u32) {
        let mut inner = self.lock();
        inner.stopped.push(pid);
        if let Some(row) = inner.rows.get_mut(&pid) {
            row.1 = false;
        }
    }
}

#[derive(Default)]
struct Scripts {
    /// Every run: (step, effect key).
    runs: Mutex<Vec<(String, String)>>,
    outcomes: Mutex<HashMap<String, ScriptOutcome>>,
    /// Hold outcomes instead of finishing at once.
    hold: Mutex<bool>,
    held: Mutex<Vec<ScriptDone>>,
}

impl Scripts {
    fn runs_of(&self, step: &str) -> usize {
        self.runs
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s == step)
            .count()
    }
}

impl ScriptRunner for Scripts {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        self.runs
            .lock()
            .unwrap()
            .push((job.step.clone(), job.effect_key.clone()));
        if *self.hold.lock().unwrap() {
            self.held.lock().unwrap().push(done);
            return;
        }
        let outcome = self
            .outcomes
            .lock()
            .unwrap()
            .get(&job.step)
            .cloned()
            .unwrap_or(ScriptOutcome::Done(Outcome::Pass));
        done.finish(outcome);
    }
}

/// The reviewer and worker roles' agent tools in every approval here.
const REVIEWER_TOOL: u32 = 7;
const WORKER_TOOL: u32 = 8;

/// Approves the fixtures while its switch is on; an automation can be
/// approved again as other text.
struct FakeApprovals {
    on: Mutex<bool>,
    text: Mutex<HashMap<String, String>>,
    roles: Mutex<BTreeMap<String, u32>>,
}

impl FakeApprovals {
    fn new() -> FakeApprovals {
        FakeApprovals {
            on: Mutex::new(true),
            text: Mutex::new(HashMap::new()),
            roles: Mutex::new(BTreeMap::from([
                ("reviewer".to_owned(), REVIEWER_TOOL),
                ("worker".to_owned(), WORKER_TOOL),
            ])),
        }
    }

    fn set(&self, on: bool) {
        *self.on.lock().unwrap() = on;
    }
}

impl Approvals for FakeApprovals {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        if !*self.on.lock().unwrap() {
            return Err("not approved".into());
        }
        let text = match self.text.lock().unwrap().get(id) {
            Some(t) => t.clone(),
            None => FIXTURES
                .iter()
                .find(|(i, _)| *i == id)
                .ok_or("no such automation")?
                .1
                .to_owned(),
        };
        let a = definition(&text);
        Ok(Approved {
            id: id.to_owned(),
            hash: automation::content_hash(&a),
            bytes: text.into_bytes(),
            automation: a,
            roles: self.roles.lock().unwrap().clone(),
            tools: BTreeMap::new(),
        })
    }
}

struct World {
    store: Coordination,
    agents: Arc<Agents>,
    scripts: Arc<Scripts>,
    approved: Arc<FakeApprovals>,
}

impl World {
    fn new() -> World {
        World {
            store: Coordination::in_memory().unwrap(),
            agents: Arc::new(Agents::default()),
            scripts: Arc::new(Scripts::default()),
            approved: Arc::new(FakeApprovals::new()),
        }
    }

    fn on(store: Coordination) -> World {
        World {
            store,
            ..World::new()
        }
    }

    /// An engine over this world's journal, recovering what it holds.
    fn engine(&self) -> Engine {
        self.engine_with(self.scripts.clone())
    }

    fn engine_with(&self, scripts: Arc<dyn ScriptRunner>) -> Engine {
        let engine = Engine::default();
        engine
            .install(Parts {
                store: self.store.clone(),
                launcher: self.agents.clone(),
                scripts,
                approvals: self.approved.clone(),
                admission: Arc::new(NoLimits),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            })
            .unwrap();
        engine
    }
}

fn item() -> ItemRef {
    ItemRef {
        kind: "work-item".into(),
        source_id: "tracker".into(),
        key: "W-1".into(),
        title: "Fix the login".into(),
        url: Some("https://tracker.example/W-1".into()),
        version: Some("v1".into()),
    }
}

fn start(engine: &Engine, text: &str) -> String {
    let mut facts = Facts::new();
    facts.set("item.repo", FactValue::text("acme/app")).unwrap();
    engine
        .start_run(StartRun {
            automation_id: id_of(text).into(),
            trigger: Trigger::WorkItem,
            item: item(),
            facts,
            linked_run: None,
            from_source: Default::default(),
        })
        .unwrap()
}

fn grant(pid: u32) -> Caller {
    Caller::Agent(AgentGrant {
        process_id: pid,
        project_id: None,
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: Default::default(),
    })
}

fn blocking(n: usize) -> Value {
    let findings: Vec<Value> = (0..n)
        .map(|i| json!({"kind": "issue", "blocking": true, "claim": format!("problem {i}")}))
        .collect();
    json!({ "findings": findings, "summary": "reviewed" })
}

/// The reviewer blocks once, then passes; the fixer just fixes.
fn review_then_pass(step: &str, nth: usize) -> Value {
    match (step, nth) {
        ("review", 1) => blocking(1),
        ("review", _) => blocking(0),
        _ => json!({"summary": "fixed it"}),
    }
}

/// Make transitions and answer launched agents as `answer` says (with
/// how many times that step has reported so far, this one included),
/// until nothing moves or `limit` transitions were made (a report counts
/// as one). Answers how many were made.
fn drive(
    engine: &Engine,
    agents: &Agents,
    answer: &dyn Fn(&str, usize) -> Value,
    limit: Option<usize>,
) -> usize {
    let mut made = 0;
    loop {
        if limit.is_some_and(|l| made >= l) {
            return made;
        }
        if engine.step_once().unwrap() {
            made += 1;
            continue;
        }
        let Some((pid, step)) = agents.waiting() else {
            return made;
        };
        let nth = {
            let inner = agents.lock();
            inner
                .launches
                .iter()
                .filter(|(p, s)| *s == step && inner.reported.contains(p))
                .count()
                + 1
        };
        engine
            .step_report(&grant(pid), &answer(&step, nth))
            .unwrap();
        agents.lock().reported.push(pid);
        made += 1;
    }
}

fn run_of(engine: &Engine, id: &str) -> RunDto {
    engine.run(id).unwrap()
}

/// The steps the run's routed visits went through, in order.
fn path(run: &RunDto) -> Vec<String> {
    run.visits
        .iter()
        .filter(|v| v.state == "routed")
        .map(|v| v.step.clone())
        .collect()
}

// ---- tests ---------------------------------------------------------------------

#[test]
fn a_run_goes_through_its_steps_and_records_each_visit_and_why_it_went_on() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &review_then_pass, None);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "done", "{run:?}");
    assert_eq!(path(&run), ["intake", "review", "fix", "review", "publish"]);
    let first_review = &run.visits[1];
    let routed = first_review.routed.as_ref().unwrap();
    assert_eq!(routed.row, 1);
    assert_eq!(routed.goto, "fix");
    assert!(
        routed.why.contains("findings.blocking gt 0 (it is 1)"),
        "{}",
        routed.why
    );
    assert_eq!(first_review.findings.len(), 1);
    assert_eq!(first_review.record_id.as_deref(), Some("record-1"));
    assert_eq!(first_review.agent_tool.as_deref(), Some("fake"));
    let second_review = &run.visits[3];
    assert_eq!(second_review.visit, 2);
    assert_eq!(second_review.routed.as_ref().unwrap().goto, "publish");
    // Every reported agent was stopped once its visit was routed.
    assert_eq!(w.agents.lock().stopped.len(), 3);
    // Every automatic action is in the audit trail.
    let actions: Vec<String> = engine
        .audit_of(&id)
        .unwrap()
        .into_iter()
        .map(|(a, _, _)| a)
        .collect();
    assert_eq!(actions.first().map(String::as_str), Some("run-started"));
    assert_eq!(actions.iter().filter(|a| *a == "routed").count(), 5);
    assert_eq!(actions.iter().filter(|a| *a == "agent-launched").count(), 3);
    assert_eq!(
        actions.iter().filter(|a| *a == "report-accepted").count(),
        3
    );
}

#[test]
fn kill_and_reload_at_each_visit_transition_resumes_without_repeating_a_completed_effect() {
    // The run without a crash, for its path and its length.
    let clean = World::new();
    let engine = clean.engine();
    let id = start(&engine, REVIEW_LOOP);
    let total = drive(&engine, &clean.agents, &review_then_pass, None);
    let want = path(&run_of(&engine, &id));
    assert!(total > 10, "{total}");

    for crash_after in 0..=total {
        let w = World::new();
        let first = w.engine();
        let id = start(&first, REVIEW_LOOP);
        drive(&first, &w.agents, &review_then_pass, Some(crash_after));
        // The app goes away mid-run: its engine, its agents, anything held
        // in memory. A new engine reloads the journal.
        drop(first);
        w.agents.die_all();
        let second = w.engine();
        drive(&second, &w.agents, &review_then_pass, None);
        let run = run_of(&second, &id);
        assert_eq!(run.state, "done", "crash after {crash_after}: {run:?}");
        assert_eq!(path(&run), want, "crash after {crash_after}");
        // Each effect ran once per attempt that was written as started,
        // never without that write, and never again for a visit whose
        // result was recorded (such a visit has no second attempt).
        for step in ["intake", "review", "fix", "publish"] {
            let started = run
                .visits
                .iter()
                .filter(|v| v.step == step && v.started_utc.is_some())
                .count();
            let effects = match step {
                "review" | "fix" => w.agents.launches_of(step),
                _ => w.scripts.runs_of(step),
            };
            assert_eq!(effects, started, "crash after {crash_after}, step {step}");
        }
        // At most the one visit the crash interrupted was tried again.
        let failed: Vec<_> = run.visits.iter().filter(|v| v.state == "failed").collect();
        assert!(failed.len() <= 1, "crash after {crash_after}: {failed:?}");
        for f in &failed {
            let error = f.error.as_deref().unwrap_or("");
            assert!(
                error.contains("interrupted") || error.contains("without reporting"),
                "crash after {crash_after}: {error}"
            );
        }
    }
}

#[test]
fn a_held_script_outcome_lost_in_a_crash_is_tried_again_once() {
    let w = World::new();
    *w.scripts.hold.lock().unwrap() = true;
    let first = w.engine();
    let id = start(&first, REVIEW_LOOP);
    assert!(first.step_once().unwrap(), "intake starts");
    assert_eq!(w.scripts.runs_of("intake"), 1);
    // Its outcome never arrives: the app goes away first.
    drop(first);
    w.scripts.held.lock().unwrap().clear();
    *w.scripts.hold.lock().unwrap() = false;
    let second = w.engine();
    drive(&second, &w.agents, &review_then_pass, None);
    let run = run_of(&second, &id);
    assert_eq!(run.state, "done");
    assert_eq!(w.scripts.runs_of("intake"), 2);
    assert_eq!(run.visits[0].state, "failed");
    assert_eq!(run.visits[1].step, "intake");
    assert_eq!(run.visits[1].visit, 1, "the same visit, a second attempt");
}

#[test]
fn a_report_from_another_agent_is_refused_and_the_bound_agents_is_accepted() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &|_, _| unreachable!(), Some(4));
    let (pid, step) = w.agents.waiting().expect("the review agent runs");
    assert_eq!(step, "review");
    let report = blocking(0);

    // Another agent, the person, and the bound id now naming another row.
    let other = engine.step_report(&grant(pid + 40), &report).unwrap_err();
    assert!(matches!(other, CoordError::Forbidden(_)), "{other:?}");
    let person = engine.step_report(&Caller::Person, &report).unwrap_err();
    assert!(matches!(person, CoordError::Forbidden(_)), "{person:?}");
    let real = w.agents.lock().rows.get(&pid).cloned().unwrap();
    w.agents
        .lock()
        .rows
        .insert(pid, ("a-later-row".into(), true));
    let reused = engine.step_report(&grant(pid), &report).unwrap_err();
    assert!(matches!(reused, CoordError::Forbidden(_)), "{reused:?}");
    w.agents.lock().rows.insert(pid, real);
    assert_eq!(run_of(&engine, &id).visits[1].state, "started");

    // Negative control: the bound agent's report is accepted, once.
    let ok = engine.step_report(&grant(pid), &report).unwrap();
    assert_eq!(ok["accepted"], true);
    assert_eq!(ok["step"], "review");
    assert_eq!(run_of(&engine, &id).visits[1].state, "reported");
    let again = engine.step_report(&grant(pid), &report).unwrap_err();
    assert!(matches!(again, CoordError::Forbidden(_)), "{again:?}");
}

#[test]
fn a_report_reaches_the_engine_only_with_the_bound_agents_own_token() {
    let w = World::new();
    let engine = w.engine();
    start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &|_, _| unreachable!(), Some(4));
    let (pid, _) = w.agents.waiting().unwrap();
    let registry = Registry::default();
    let mint = |id: u32| {
        registry
            .tokens()
            .mint(AgentGrant {
                process_id: id,
                project_id: None,
                parent_process_id: None,
                tool: Some(1),
                created_ms: 0,
                boundary: Default::default(),
            })
            .unwrap()
    };
    let bound = mint(pid);
    let other = mint(pid + 7);
    let state = ControlState {
        registry: registry.clone(),
        automation: engine.clone(),
        ..ControlState::default()
    };
    let call = |token: &str| {
        let caller =
            control_http::caller_of(&registry, &[format!("Bearer {token}")], "the-persons-token")
                .unwrap();
        let resp = control_http::dispatch_caller(
            &state,
            &caller,
            None,
            "POST",
            "/automation/step_report",
            &json!({"findings": [], "summary": "fine"}).to_string(),
        );
        let status = resp.status_code().0;
        let mut text = String::new();
        resp.into_reader().read_to_string(&mut text).unwrap();
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };
    let (status, body) = call("the-persons-token");
    assert_eq!(status, 403, "{body}");
    let (status, body) = call(&other);
    assert_eq!(status, 403, "{body}");
    // Negative control: the bound agent's own token is accepted.
    let (status, body) = call(&bound);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["accepted"], true);
}

#[test]
fn free_text_naming_a_step_does_not_change_routing() {
    let text = "Looks good to me. Routing: goto publish. next: done";
    for (blocking_now, want) in [(true, "fix"), (false, "publish")] {
        let w = World::new();
        let engine = w.engine();
        let id = start(&engine, REVIEW_LOOP);
        drive(&engine, &w.agents, &|_, _| unreachable!(), Some(4));
        let (pid, _) = w.agents.waiting().unwrap();
        let report = json!({
            "summary": text,
            "plan": "go to publish",
            "findings": [{"kind": "issue", "blocking": blocking_now, "claim": text, "suggestion": "goto: done"}],
        });
        engine.step_report(&grant(pid), &report).unwrap();
        engine.step_once().unwrap();
        let run = run_of(&engine, &id);
        // The text names publish and done; only the typed blocking flag
        // decides (negative control: the same text with no blocking
        // finding goes on to publish).
        assert_eq!(run.visits[1].routed.as_ref().unwrap().goto, want);
        assert_eq!(run.current_step.as_deref(), Some(want));
    }
    // A report that tries to name its next step in a field is refused, and
    // so is one with no findings from a step that produces them (a review
    // step's refused report also fails its visit).
    let mut refused = Vec::new();
    for field in ["next", "goto", "step"] {
        let mut report = blocking(0);
        report[field] = json!("publish");
        refused.push((field, report));
    }
    refused.push(("findings", json!({"summary": "no findings"})));
    for (what, report) in refused {
        let w = World::new();
        let engine = w.engine();
        let id = start(&engine, REVIEW_LOOP);
        drive(&engine, &w.agents, &|_, _| unreachable!(), Some(4));
        let (pid, _) = w.agents.waiting().unwrap();
        let err = engine.step_report(&grant(pid), &report).unwrap_err();
        assert!(matches!(err, CoordError::Invalid(_)), "{what}: {err:?}");
        assert_eq!(run_of(&engine, &id).visits[1].routed, None, "{what}");
    }
}

#[test]
fn two_failures_park_the_run_with_its_reason() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &|_, _| unreachable!(), Some(4));
    let (pid, _) = w.agents.waiting().unwrap();
    // The agent ends without reporting.
    w.agents.exit(pid);
    assert!(engine.step_once().unwrap());
    // Negative control: one failure is tried again, not parked.
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "running", "{run:?}");
    assert_eq!(run.visits[1].state, "failed");
    assert!(run.visits[1]
        .error
        .as_deref()
        .unwrap()
        .contains("without reporting"));
    assert!(engine.step_once().unwrap(), "the second attempt starts");
    let (again, _) = w.agents.waiting().unwrap();
    assert_ne!(again, pid);
    w.agents.exit(again);
    assert!(engine.step_once().unwrap());
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    let reason = run.reason.unwrap();
    assert!(reason.contains("review failed twice"), "{reason}");
    assert!(reason.contains("without reporting"), "{reason}");
    assert_eq!(w.agents.launches_of("review"), 2);
    // Nothing more happens to a parked run.
    assert!(!engine.step_once().unwrap());
}

#[test]
fn an_agent_that_cannot_start_counts_as_a_failure() {
    let w = World::new();
    w.agents.lock().refuse = Some("refused: the folder is not trusted".into());
    let engine = w.engine();
    let id = start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &|_, _| unreachable!(), None);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    assert!(run.reason.unwrap().contains("not trusted"));
    assert_eq!(w.agents.launched(), 0);
}

#[test]
fn a_definition_changed_in_the_journal_after_the_start_is_not_followed() {
    for edit in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE);
        let store = Coordination::default();
        store.open(path.clone()).unwrap();
        let w = World::on(store);
        let engine = w.engine();
        let id = start(&engine, REVIEW_LOOP);
        if edit {
            // Hand-edit the stored definition: the review step becomes
            // a script that skips straight to done.
            let conn = rusqlite::Connection::open(&path).unwrap();
            let def: String = conn
                .query_row(
                    "SELECT definition FROM automation_runs WHERE id = ?1",
                    [&id],
                    |r| r.get(0),
                )
                .unwrap();
            let changed = def.replace("\"otherwise\":\"review\"", "\"otherwise\":\"done\"");
            assert_ne!(changed, def);
            conn.execute(
                "UPDATE automation_runs SET definition = ?1 WHERE id = ?2",
                [&changed, &id],
            )
            .unwrap();
        }
        drive(&engine, &w.agents, &review_then_pass, None);
        let run = run_of(&engine, &id);
        if edit {
            assert_eq!(run.state, "parked", "{run:?}");
            assert!(run.reason.unwrap().contains("no longer matches"));
            assert_eq!(w.scripts.runs_of("intake"), 0, "nothing ran");
        } else {
            // Negative control: the unchanged definition runs to the end.
            assert_eq!(run.state, "done", "{run:?}");
        }
    }
}

#[test]
fn an_automation_that_is_not_approved_starts_no_run_and_a_withdrawn_approval_stops_the_next_visit()
{
    let w = World::new();
    let engine = w.engine();
    w.approved.set(false);
    let err = engine
        .start_run(StartRun {
            automation_id: "review-loop".into(),
            trigger: Trigger::WorkItem,
            item: item(),
            facts: Facts::new(),
            linked_run: None,
            from_source: Default::default(),
        })
        .unwrap_err();
    assert!(matches!(err, CoordError::Forbidden(_)), "{err:?}");
    assert!(engine.runs().unwrap().runs.is_empty());
    // Negative control: approved, it starts.
    w.approved.set(true);
    let id = start(&engine, REVIEW_LOOP);
    w.approved.set(false);
    assert!(engine.step_once().unwrap());
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    assert!(run.reason.unwrap().contains("not approved"));
    assert_eq!(w.scripts.runs_of("intake"), 0);
}

#[test]
fn a_run_does_not_go_on_once_its_automation_is_approved_again_as_other_text() {
    for change in [true, false] {
        let w = World::new();
        let engine = w.engine();
        let id = start(&engine, REVIEW_LOOP);
        if change {
            w.approved.text.lock().unwrap().insert(
                "review-loop".into(),
                REVIEW_LOOP.replace("Review loop", "Review loop, edited"),
            );
        }
        drive(&engine, &w.agents, &review_then_pass, None);
        let run = run_of(&engine, &id);
        if change {
            assert_eq!(run.state, "parked", "{run:?}");
            assert!(run.reason.unwrap().contains("approved again"));
            assert_eq!(w.scripts.runs_of("intake"), 0);
        } else {
            // Negative control: the same approval carries the run through.
            assert_eq!(run.state, "done", "{run:?}");
        }
    }
}

#[test]
fn agent_steps_launch_the_tools_the_approval_maps_their_roles_to() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &review_then_pass, None);
    assert_eq!(run_of(&engine, &id).state, "done");
    // review, fix, review
    assert_eq!(
        w.agents.lock().tools,
        [REVIEWER_TOOL, WORKER_TOOL, REVIEWER_TOOL]
    );
    // A role the approval does not map launches nothing and parks the run.
    let w = World::new();
    w.approved.roles.lock().unwrap().remove("reviewer");
    let engine = w.engine();
    let id = start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &|_, _| unreachable!(), None);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    assert!(run.reason.unwrap().contains("role `reviewer`"));
    assert_eq!(w.agents.launched(), 0);
}

#[test]
fn the_apps_own_parts_approve_nothing_so_no_run_starts() {
    // The approvals the app installs, not a stand-in, over the app's store:
    // empty first, then holding a definition the person never approved
    // with the key. Neither approves anything, whatever the id.
    let dir = tempfile::tempdir().unwrap();
    app_lib::automation_approval::install(dir.path(), None);
    let tools = app_lib::agent_tools::AgentToolsState::with_path(dir.path().join("tools.json"));
    let approvals = app_lib::automation_engine::app_approvals(tools.clone());
    let store_dir = dir.path().join(app_lib::automation_approval::DIR);
    for written in [false, true] {
        if written {
            std::fs::create_dir_all(&store_dir).unwrap();
            let file = format!(
                "automations:\n  review-loop:\n{}",
                REVIEW_LOOP
                    .lines()
                    .map(|l| format!("    {l}\n"))
                    .collect::<String>()
            );
            std::fs::write(store_dir.join("review-loop.yml"), file).unwrap();
            // Its roles resolve to saved tools, so the one thing it lacks
            // is the person's approval.
            let store = app_lib::automation_approval::Store::new(store_dir.clone());
            for role in ["reviewer", "worker"] {
                let mut tool = AgentTool::template(ToolType::Custom);
                tool.name = role.into();
                tool.program = "agent".into();
                let tool = tools.upsert(tool).unwrap();
                store.set_role(role, Some(tool.id)).unwrap();
            }
        }
        for id in ["review-loop", "gated", "publish", ""] {
            assert!(approvals.approved(id).is_err(), "{id} (written: {written})");
        }
        if written {
            let err = approvals.approved("review-loop").unwrap_err();
            assert!(err.contains("is not approved"), "{err}");
        }
        let store = Coordination::in_memory().unwrap();
        let engine = Engine::default();
        engine
            .install(Parts {
                store,
                launcher: Arc::new(Agents::default()),
                scripts: Arc::new(BuiltinScripts),
                approvals: app_lib::automation_engine::app_approvals(tools.clone()),
                admission: Arc::new(NoLimits),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            })
            .unwrap();
        let err = engine
            .start_run(StartRun {
                automation_id: "review-loop".into(),
                trigger: Trigger::WorkItem,
                item: item(),
                facts: Facts::new(),
                linked_run: None,
                from_source: Default::default(),
            })
            .unwrap_err();
        assert!(matches!(err, CoordError::Forbidden(_)), "{err:?}");
        assert!(engine.runs().unwrap().runs.is_empty());
    }
}

const GATED: &str = r#"
label: Gated
entry: [{ on: work-item, at: intake }]
steps:
  intake:
    kind: script
    run: builtin:classify
    next: [{ otherwise: publish }]
  publish:
    kind: script
    run: builtin:classify
    gate: person
    next: [{ otherwise: push }]
  push:
    kind: script
    run: builtin:classify
    gate: person-key
    next: [{ otherwise: done }]
"#;

#[test]
fn a_person_gate_holds_the_step_until_continued_and_a_key_gate_cannot_be_continued_here() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, GATED);
    drive(&engine, &w.agents, &|_, _| unreachable!(), None);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "waiting-person");
    assert_eq!(run.gates.len(), 1);
    assert!(!run.gates[0].key);
    assert_eq!(
        w.scripts.runs_of("publish"),
        0,
        "nothing ran before the gate"
    );
    // A stale revision is refused.
    let stale = engine
        .act(
            &id,
            run.revision - 1,
            RunAction::Continue {
                gate: run.gates[0].id.clone(),
            },
        )
        .unwrap_err();
    assert!(
        matches!(stale, CoordError::RevisionConflict { .. }),
        "{stale:?}"
    );
    engine
        .act(
            &id,
            run.revision,
            RunAction::Continue {
                gate: run.gates[0].id.clone(),
            },
        )
        .unwrap();
    drive(&engine, &w.agents, &|_, _| unreachable!(), None);
    assert_eq!(w.scripts.runs_of("publish"), 1);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "waiting-person");
    assert!(run.gates[0].key);
    let err = engine
        .act(
            &id,
            run.revision,
            RunAction::Continue {
                gate: run.gates[0].id.clone(),
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("security key"), "{err}");
    assert_eq!(w.scripts.runs_of("push"), 0);
    // Skipping it moves on as its routing says, without running it.
    engine
        .act(
            &id,
            run.revision,
            RunAction::Skip {
                step: "push".into(),
            },
        )
        .unwrap();
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "done");
    assert!(run.gates.is_empty());
    assert!(run.visits[2]
        .routed
        .as_ref()
        .unwrap()
        .why
        .starts_with("skipped by a person"));
    assert_eq!(w.scripts.runs_of("push"), 0);
}

#[test]
fn routing_to_a_person_waits_and_stop_rerun_and_send_back_resume_it() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, REVIEW_LOOP);
    // The reviewer always blocks: after three rounds the run asks a person.
    drive(
        &engine,
        &w.agents,
        &|step, _| match step {
            "review" => blocking(2),
            _ => json!({}),
        },
        None,
    );
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "waiting-person", "{run:?}");
    assert_eq!(
        run.reason.as_deref(),
        Some("Still blocking after three rounds")
    );
    assert_eq!(run.gates.len(), 1);
    assert_eq!(run.gates[0].step, "review");
    assert_eq!(run.gates[0].visit, 3);
    // Send it back to fix: a fourth fix round, then the review passes.
    engine
        .act(
            &id,
            run.revision,
            RunAction::SendBack { step: "fix".into() },
        )
        .unwrap();
    assert!(run_of(&engine, &id).gates.is_empty());
    assert!(engine.step_once().unwrap());
    let (pid, step) = w.agents.waiting().unwrap();
    assert_eq!(step, "fix");
    // Stop it while the fix runs: the agent is stopped, its report refused.
    let run = run_of(&engine, &id);
    engine.act(&id, run.revision, RunAction::Stop).unwrap();
    assert!(w.agents.lock().stopped.contains(&pid));
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "stopped");
    assert!(engine.step_report(&grant(pid), &json!({})).is_err());
    assert!(!engine.step_once().unwrap(), "a stopped run does not move");
    // Rerun resumes it.
    engine
        .act(
            &id,
            run.revision,
            RunAction::Rerun {
                step: "review".into(),
            },
        )
        .unwrap();
    drive(&engine, &w.agents, &|_, _| blocking(0), None);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "done", "{run:?}");
    // Send back to a step it never visited is refused.
    let err = engine
        .act(
            &id,
            run.revision,
            RunAction::SendBack {
                step: "nowhere".into(),
            },
        )
        .unwrap_err();
    assert!(matches!(err, CoordError::Invalid(_)));
}

#[test]
fn the_stop_switch_stops_every_live_run_and_starts_nothing() {
    let w = World::new();
    let engine = w.engine();
    let a = start(&engine, REVIEW_LOOP);
    drive(&engine, &w.agents, &|_, _| unreachable!(), Some(4));
    let (pid, _) = w.agents.waiting().unwrap();
    let b = start(&engine, REVIEW_LOOP);
    engine.set_stopped(true).unwrap();
    let runs = engine.runs().unwrap();
    assert!(runs.stopped);
    for id in [&a, &b] {
        assert_eq!(run_of(&engine, id).state, "stopped");
    }
    assert!(w.agents.lock().stopped.contains(&pid));
    let c = start(&engine, REVIEW_LOOP);
    assert!(!engine.step_once().unwrap(), "no visit starts");
    assert_eq!(run_of(&engine, &c).state, "queued");
    engine.set_stopped(false).unwrap();
    assert!(!engine.runs().unwrap().stopped);
    // Stopped runs stay stopped until resumed one by one; the queued one
    // moves on.
    assert!(engine.step_once().unwrap());
    assert_eq!(run_of(&engine, &a).state, "stopped");
    assert_eq!(run_of(&engine, &c).state, "running");
}

#[test]
fn built_in_actions_that_are_not_built_yet_park_the_run_without_trying_again() {
    let w = World::new();
    let engine = w.engine_with(Arc::new(BuiltinScripts));
    let id = start(&engine, PUBLISH);
    drive(&engine, &w.agents, &|_, _| unreachable!(), None);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    assert!(run.reason.unwrap().contains("not available yet"));
    assert_eq!(run.visits.len(), 1, "not tried again");
    for (run_text, ok) in [
        ("builtin:classify", true),
        ("builtin:ensure-project-and-worktree", false),
        ("builtin:review", false),
        ("builtin:no-such-thing", false),
        ("npm test", false),
    ] {
        let outcome = builtin_outcome(run_text);
        assert_eq!(
            matches!(outcome, ScriptOutcome::Done(Outcome::Pass)),
            ok,
            "{run_text}: {outcome:?}"
        );
    }
}

#[test]
fn the_runs_answer_has_the_shape_the_automation_tab_reads() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, GATED);
    drive(&engine, &w.agents, &|_, _| unreachable!(), None);
    let v = serde_json::to_value(engine.runs().unwrap()).unwrap();
    assert_eq!(v["stopped"], false);
    let run = &v["runs"][0];
    assert_eq!(run["id"], id.as_str());
    for key in [
        "automationId",
        "automationLabel",
        "revision",
        "item",
        "state",
        "reason",
        "steps",
        "currentStep",
        "executor",
        "startedUtc",
        "updatedUtc",
        "endedUtc",
        "visits",
        "gates",
    ] {
        assert!(run.get(key).is_some(), "{key} missing: {run}");
    }
    assert_eq!(run["automationLabel"], "Gated");
    assert_eq!(run["state"], "waiting-person");
    assert_eq!(run["executor"], json!({"kind": "local"}));
    assert_eq!(
        run["item"],
        json!({"kind": "work-item", "sourceId": "tracker", "key": "W-1", "title": "Fix the login", "url": "https://tracker.example/W-1"})
    );
    let steps: Vec<&str> = run["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["intake", "publish", "push"], "in the order met");
    assert_eq!(run["steps"][0]["kind"], "script");
    let visit = &run["visits"][0];
    for key in [
        "step",
        "visit",
        "state",
        "startedUtc",
        "endedUtc",
        "values",
        "result",
        "routed",
        "findings",
        "recordId",
        "agentTool",
        "error",
    ] {
        assert!(visit.get(key).is_some(), "{key} missing: {visit}");
    }
    assert_eq!(visit["result"], "pass");
    assert_eq!(visit["routed"]["row"], 1);
    assert!(visit["startedUtc"].as_str().unwrap().ends_with('Z'));
    let gate = &run["gates"][0];
    for key in ["id", "step", "visit", "ask", "key", "openedUtc"] {
        assert!(gate.get(key).is_some(), "{key} missing: {gate}");
    }
    assert!(gate["id"].is_string());
    // The action shapes the tab sends.
    for (sent, want) in [
        (
            json!({"kind": "rerun", "step": "a"}),
            RunAction::Rerun { step: "a".into() },
        ),
        (
            json!({"kind": "skip", "step": "a"}),
            RunAction::Skip { step: "a".into() },
        ),
        (
            json!({"kind": "send-back", "step": "a"}),
            RunAction::SendBack { step: "a".into() },
        ),
        (json!({"kind": "stop"}), RunAction::Stop),
        (
            json!({"kind": "continue", "gate": "7"}),
            RunAction::Continue { gate: "7".into() },
        ),
    ] {
        assert_eq!(serde_json::from_value::<RunAction>(sent).unwrap(), want);
    }
}

#[test]
fn a_version_4_journal_gains_every_automation_table_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DB_FILE);
    // A journal as the previous version left it: every earlier table, a
    // row in one, and none of the automation tables.
    {
        let store = Coordination::default();
        store.open(path.clone()).unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "DROP TABLE automation_runs; DROP TABLE automation_visits; DROP TABLE automation_gates;
             DROP TABLE automation_drafts; DROP TABLE automation_audit; DROP TABLE automation_engine;
             DROP TABLE automation_gaps;
             INSERT INTO scratchpads (name, created_at, updated_at, updated_by) VALUES ('kept', 1, 1, 'user');
             PRAGMA user_version = 4;",
        )
        .unwrap();
    }
    let store = Coordination::default();
    store.open(path.clone()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 5);
    drop(store);
    let conn = rusqlite::Connection::open(&path).unwrap();
    let kept: i64 = conn
        .query_row(
            "SELECT count(*) FROM scratchpads WHERE name = 'kept'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1);
    let tables: BTreeMap<String, ()> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'automation_%'")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|n| (n.unwrap(), ()))
        .collect();
    let names: Vec<&str> = tables.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "automation_audit",
            "automation_drafts",
            "automation_engine",
            "automation_gaps",
            "automation_gates",
            "automation_runs",
            "automation_visits",
        ]
    );
}
