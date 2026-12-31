//! The limits automation runs go under, over a real journal with stand-in
//! agents: the agent cap under a burst, the memory floor, the time and
//! spend budgets, the daily spend, the stop switch and resuming from the
//! journal, keep-awake against a fake platform hold, the model a step asks
//! for, the request budget, and the audit trail of a sample run.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use app_lib::agent_tools::{AgentTool, ToolType};
use app_lib::automation_engine::intake::{parse_intake, IntakeConfig, Prefs, Rule};
use app_lib::automation_engine::{
    builtin_outcome, AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, Engine, Parts,
    RunAction, RunDto, ScriptDone, ScriptJob, ScriptRunner, StartRun, Usage,
};
use app_lib::automation_limits::{
    admit_under, model_args, model_word_refusal, AppLimits, RequestBudget,
};
use app_lib::automation_runs::ItemRef;
use app_lib::caller::{AgentGrant, Caller};
use app_lib::coordination::Coordination;
use app_lib::keep_awake::{FakeHold, KeepAwake, PowerHold};
use automation::facts::Facts;
use automation::model::Trigger;
use project_model::automation_limits::AutomationLimits;
use serde_json::json;

/// One agent step, from a work item or by hand.
const AGENT_FIRST: &str = r#"
label: Agent first
entry:
  - on: work-item
    at: work
  - on: manual
    at: work
steps:
  work:
    kind: agent
    role: worker
    next: [{ otherwise: done }]
"#;

/// A script, then an agent, then a script.
const THREE_STEPS: &str = r#"
label: Three steps
entry: [{ on: work-item, at: intake }]
steps:
  intake:
    kind: script
    run: builtin:classify
    next: [{ otherwise: work }]
  work:
    kind: agent
    role: worker
    values:
      - otherwise: { model: opus-x }
    next: [{ otherwise: publish }]
  publish:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
"#;

/// An agent step whose values table names a model that is a switch.
const BAD_MODEL: &str = r#"
label: Bad model
entry: [{ on: work-item, at: work }]
steps:
  work:
    kind: agent
    role: worker
    values:
      - otherwise: { model: "--dangerously-skip-permissions" }
    next: [{ otherwise: done }]
"#;

const FIXTURES: [(&str, &str); 3] = [
    ("agent-first", AGENT_FIRST),
    ("three-steps", THREE_STEPS),
    ("bad-model", BAD_MODEL),
];

const WORKER_TOOL: u32 = 8;
const MIN: i64 = 60_000;

// ---- stand-ins -------------------------------------------------------------------

#[derive(Default)]
struct AgentsInner {
    next: u32,
    /// pid -> (row uuid, running)
    rows: HashMap<u32, (String, bool)>,
    /// (pid, the row's name, model) per launch, in order.
    launches: Vec<(u32, String, Option<String>)>,
    stopped: Vec<u32>,
    usage: HashMap<u32, Usage>,
}

#[derive(Default)]
struct Agents(Mutex<AgentsInner>);

impl Agents {
    fn lock(&self) -> std::sync::MutexGuard<'_, AgentsInner> {
        self.0.lock().unwrap()
    }

    fn running(&self) -> Vec<u32> {
        let inner = self.lock();
        let mut live: Vec<u32> = inner
            .rows
            .iter()
            .filter(|(_, r)| r.1)
            .map(|(p, _)| *p)
            .collect();
        live.sort_unstable();
        live
    }

    fn launched(&self) -> usize {
        self.lock().launches.len()
    }

    fn set_usage(&self, pid: u32, cost_micros: Option<i64>) {
        self.lock().usage.insert(
            pid,
            Usage {
                input_tokens: 1000,
                output_tokens: 200,
                cost_micros,
                model: Some("cli-model".into()),
                ..Usage::default()
            },
        );
    }
}

impl AgentLauncher for Agents {
    fn launch(&self, launch: &AgentLaunch) -> Result<AgentBinding, String> {
        let mut inner = self.lock();
        inner.next += 1;
        let pid = inner.next;
        let uuid = format!("row-{pid}");
        inner.rows.insert(pid, (uuid.clone(), true));
        inner
            .launches
            .push((pid, launch.name.clone(), launch.model.clone()));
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

    fn usage(&self, pid: u32) -> Option<Usage> {
        self.lock().usage.get(&pid).cloned()
    }
}

#[derive(Default)]
struct Scripts(Mutex<Vec<String>>);

impl Scripts {
    fn runs_of(&self, step: &str) -> usize {
        self.0.lock().unwrap().iter().filter(|s| *s == step).count()
    }
}

impl ScriptRunner for Scripts {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        self.0.lock().unwrap().push(job.step.clone());
        done.finish(builtin_outcome(&job.run));
    }
}

struct Approve;

impl Approvals for Approve {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        let text = FIXTURES
            .iter()
            .find(|(i, _)| *i == id)
            .ok_or("not approved")?
            .1;
        let a = automation::parse_automation(text).unwrap();
        Ok(Approved {
            id: id.into(),
            hash: automation::content_hash(&a),
            bytes: text.as_bytes().to_vec(),
            automation: a,
            roles: BTreeMap::from([("worker".to_owned(), WORKER_TOOL)]),
            tools: BTreeMap::new(),
        })
    }
}

struct World {
    store: Coordination,
    agents: Arc<Agents>,
    scripts: Arc<Scripts>,
    limits: Arc<Mutex<AutomationLimits>>,
    free_mb: Arc<Mutex<Option<u64>>>,
}

impl World {
    fn new() -> World {
        let limits = AutomationLimits {
            max_agents: 2,
            min_free_memory_mb: 1024,
            ..AutomationLimits::default()
        };
        World {
            store: Coordination::in_memory().unwrap(),
            agents: Arc::new(Agents::default()),
            scripts: Arc::new(Scripts::default()),
            limits: Arc::new(Mutex::new(limits)),
            free_mb: Arc::new(Mutex::new(Some(64 * 1024))),
        }
    }

    fn set(&self, f: impl FnOnce(&mut AutomationLimits)) {
        f(&mut self.limits.lock().unwrap());
    }

    fn engine(&self) -> Engine {
        let limits = self.limits.clone();
        let free = self.free_mb.clone();
        let engine = Engine::default();
        engine.pin_clock(0, 0);
        engine
            .install(Parts {
                store: self.store.clone(),
                launcher: self.agents.clone(),
                scripts: self.scripts.clone(),
                approvals: Arc::new(Approve),
                admission: Arc::new(AppLimits {
                    limits: Arc::new(move || limits.lock().unwrap().clone()),
                    free_memory_mb: Arc::new(move || *free.lock().unwrap()),
                }),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            })
            .unwrap();
        engine
    }
}

fn item(key: &str) -> ItemRef {
    ItemRef {
        kind: "work-item".into(),
        source_id: "tracker".into(),
        key: key.into(),
        title: format!("Item {key}"),
        url: None,
        version: Some("v1".into()),
    }
}

fn start(engine: &Engine, automation: &str, key: &str) -> String {
    engine
        .start_run(StartRun {
            automation_id: automation.into(),
            trigger: Trigger::WorkItem,
            item: item(key),
            facts: Facts::new(),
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

fn report(engine: &Engine, agents: &Agents, pid: u32) {
    engine
        .step_report(&grant(pid), &json!({"result": "pass", "summary": "done"}))
        .unwrap();
    // The agent ends once it reported.
    if let Some(row) = agents.lock().rows.get_mut(&pid) {
        row.1 = false;
    }
}

fn run_of(engine: &Engine, id: &str) -> RunDto {
    engine.run(id).unwrap()
}

/// Tick until nothing moves.
fn settle(engine: &Engine) {
    for _ in 0..50 {
        if engine.tick().unwrap() == 0 {
            return;
        }
    }
}

// ---- the agent cap and the memory floor ---------------------------------------------

#[test]
fn the_automation_agent_cap_holds_under_a_burst() {
    let w = World::new();
    let engine = w.engine();
    let runs: Vec<String> = (1..=6)
        .map(|i| start(&engine, "agent-first", &format!("W-{i}")))
        .collect();
    settle(&engine);
    assert_eq!(w.agents.launched(), 2, "two agents at once, no more");
    let waiting = runs
        .iter()
        .map(|id| run_of(&engine, id))
        .filter(|r| {
            r.reason
                .as_deref()
                .is_some_and(|r| r.contains("agent slot"))
        })
        .count();
    assert_eq!(waiting, 4, "the others say why they wait");
    // As each finishes, one more starts, and never more than two run.
    for _ in 0..10 {
        let live = w.agents.running();
        assert!(live.len() <= 2, "{live:?}");
        let Some(pid) = live.first().copied() else {
            break;
        };
        report(&engine, &w.agents, pid);
        settle(&engine);
    }
    assert_eq!(w.agents.launched(), 6);
    for id in &runs {
        assert_eq!(run_of(&engine, id).state, "done");
    }
    // Raising the cap is a plain setting: the next visits use it at once.
    w.set(|l| l.max_agents = 4);
    let more: Vec<String> = (7..=10)
        .map(|i| start(&engine, "agent-first", &format!("W-{i}")))
        .collect();
    settle(&engine);
    assert_eq!(w.agents.running().len(), 4);
    assert_eq!(more.len(), 4);
}

#[test]
fn intake_started_runs_go_under_the_same_agent_cap() {
    let w = World::new();
    w.set(|l| l.max_agents = 1);
    let engine = w.engine();
    engine.set_intake(IntakeConfig {
        rules: vec![Rule {
            automation: "agent-first".into(),
            on: Trigger::WorkItem,
            source: None,
            when: Vec::new(),
        }],
        prefs: BTreeMap::from([("agent-first".to_owned(), Prefs::default())]),
    });
    let payload = json!({"items": [
        {"key": "W-1", "title": "One", "status": {"label": "Todo"}},
        {"key": "W-2", "title": "Two", "status": {"label": "Todo"}},
        {"key": "W-3", "title": "Three", "status": {"label": "Todo"}},
    ]});
    let started = engine
        .intake_payload("tracker-1", "tracker", "work", &payload)
        .unwrap();
    assert_eq!(started.len(), 3);
    settle(&engine);
    assert_eq!(
        w.agents.launched(),
        1,
        "intake starts runs, the cap starts agents"
    );
}

#[test]
fn the_intake_rules_cannot_name_a_limit() {
    for key in ["maxAgents", "max_agents", "limits", "keepAwake", "budget"] {
        let text = format!("automations:\n  agent-first:\n    {key}: 99\n");
        let err = parse_intake(&text).unwrap_err();
        assert!(err.contains("unknown key"), "{key}: {err}");
    }
    assert!(parse_intake("limits: { maxAgents: 99 }\n").is_err());
}

#[test]
fn below_the_memory_floor_nothing_starts() {
    let w = World::new();
    *w.free_mb.lock().unwrap() = Some(512);
    let engine = w.engine();
    let agent = start(&engine, "agent-first", "W-1");
    let script = start(&engine, "three-steps", "W-2");
    settle(&engine);
    assert_eq!(w.agents.launched(), 0, "no agent under the floor");
    assert_eq!(w.scripts.runs_of("intake"), 0, "no script either");
    let reason = run_of(&engine, &agent).reason.unwrap_or_default();
    assert!(reason.contains("512 MB free"), "{reason}");
    // Memory that cannot be read counts as under the floor.
    *w.free_mb.lock().unwrap() = None;
    settle(&engine);
    assert_eq!(w.agents.launched(), 0);
    // Once memory is free again, they start.
    *w.free_mb.lock().unwrap() = Some(4096);
    settle(&engine);
    assert_eq!(w.agents.launched(), 2);
    assert_eq!(w.scripts.runs_of("intake"), 1);
    assert_eq!(
        run_of(&engine, &script).current_step.as_deref(),
        Some("work")
    );
}

#[test]
fn the_limits_alone_decide_admission() {
    // The pure decision, as the engine asks it.
    let l = AutomationLimits {
        max_agents: 2,
        min_free_memory_mb: 0,
        ..AutomationLimits::default()
    };
    let req = |running_agents, spent_today_micros| app_lib::automation_engine::AdmitRequest {
        run_id: "r",
        automation_id: "a",
        step: "s",
        kind: automation::model::StepKind::Agent,
        running_agents,
        spent_today_micros,
    };
    use app_lib::automation_engine::Admit;
    assert_eq!(admit_under(&l, &req(1, 0), || None), Admit::Go);
    assert!(matches!(
        admit_under(&l, &req(2, 0), || None),
        Admit::Wait(_)
    ));
    let day = i64::from(l.day_spend_cents) * 10_000;
    assert!(
        matches!(admit_under(&l, &req(0, day), || None), Admit::Wait(w) if w.contains("daily budget"))
    );
    // A script step is not an agent: the agent cap does not hold it.
    let mut script = req(5, 0);
    script.kind = automation::model::StepKind::Script;
    assert_eq!(admit_under(&l, &script, || None), Admit::Go);
}

// ---- time and spend budgets ------------------------------------------------------------

#[test]
fn a_visit_over_its_time_budget_is_stopped_and_its_run_parked() {
    let w = World::new();
    w.set(|l| l.visit_minutes = 10);
    let engine = w.engine();
    let id = start(&engine, "agent-first", "W-1");
    settle(&engine);
    let pid = w.agents.running()[0];
    engine.pin_clock(9 * MIN, 0);
    settle(&engine);
    assert_eq!(
        run_of(&engine, &id).state,
        "running",
        "still inside its budget"
    );
    engine.pin_clock(11 * MIN, 0);
    settle(&engine);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    assert!(
        run.reason
            .as_deref()
            .unwrap_or("")
            .contains("time budget of 10 minutes"),
        "{:?}",
        run.reason
    );
    assert!(
        w.agents.lock().stopped.contains(&pid),
        "the agent is stopped"
    );
    // What it reports now is refused: its visit is over.
    assert!(engine
        .step_report(&grant(pid), &json!({"result": "pass"}))
        .is_err());
}

#[test]
fn a_run_over_its_spend_budget_is_stopped_and_parked_and_its_usage_kept() {
    let w = World::new();
    w.set(|l| l.run_spend_cents = 100);
    let engine = w.engine();
    let id = start(&engine, "agent-first", "W-1");
    settle(&engine);
    let pid = w.agents.running()[0];
    w.agents.set_usage(pid, Some(400_000));
    settle(&engine);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "running");
    assert_eq!(
        run.visits[0].cost_micros,
        Some(400_000),
        "usage is written as it arrives"
    );
    assert_eq!(run.visits[0].model.as_deref(), Some("cli-model"));
    w.agents.set_usage(pid, Some(1_200_000));
    settle(&engine);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    assert!(
        run.reason.as_deref().unwrap_or("").contains("spend budget"),
        "{:?}",
        run.reason
    );
    assert_eq!(run.visits[0].cost_micros, Some(1_200_000));
    assert!(w.agents.lock().stopped.contains(&pid));
}

#[test]
fn todays_spend_holds_new_agent_steps_until_tomorrow() {
    let w = World::new();
    w.set(|l| l.day_spend_cents = 100);
    let engine = w.engine();
    let first = start(&engine, "agent-first", "W-1");
    settle(&engine);
    let pid = w.agents.running()[0];
    w.agents.set_usage(pid, Some(1_000_000));
    report(&engine, &w.agents, pid);
    settle(&engine);
    assert_eq!(run_of(&engine, &first).state, "done");
    let second = start(&engine, "agent-first", "W-2");
    settle(&engine);
    assert_eq!(w.agents.launched(), 1, "the day's budget is spent");
    assert!(run_of(&engine, &second)
        .reason
        .unwrap_or_default()
        .contains("daily budget"));
    // The next local day.
    engine.pin_clock(24 * 60 * MIN, 0);
    settle(&engine);
    assert_eq!(w.agents.launched(), 2);
}

// ---- the stop switch ---------------------------------------------------------------------

#[test]
fn the_stop_switch_halts_within_one_visit_and_resume_continues_from_the_journal() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, "three-steps", "W-1");
    settle(&engine);
    assert_eq!(w.scripts.runs_of("intake"), 1);
    let pid = w.agents.running()[0];
    engine.set_stopped(true).unwrap();
    // The running agent is stopped at once, nothing new starts.
    assert!(w.agents.lock().stopped.contains(&pid));
    let other = start(&engine, "agent-first", "W-2");
    settle(&engine);
    assert_eq!(w.agents.launched(), 1);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "stopped");
    assert_eq!(run_of(&engine, &other).visits[0].state, "pending");
    // Its late report changes nothing.
    assert!(engine
        .step_report(&grant(pid), &json!({"result": "pass"}))
        .is_err());
    // Off again, and the run resumed at the step it was stopped in: what
    // was recorded before is not done again.
    engine.set_stopped(false).unwrap();
    let rev = run_of(&engine, &id).revision;
    engine
        .act(
            &id,
            rev,
            RunAction::Rerun {
                step: "work".into(),
            },
        )
        .unwrap();
    settle(&engine);
    let pid2 = w
        .agents
        .lock()
        .launches
        .iter()
        .rev()
        .find(|(_, name, _)| name.starts_with("Three steps"))
        .map(|(p, _, _)| *p)
        .unwrap();
    report(&engine, &w.agents, pid2);
    settle(&engine);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "done");
    assert_eq!(w.scripts.runs_of("intake"), 1, "the first step ran once");
    assert_eq!(w.scripts.runs_of("publish"), 1);
}

// ---- keep-awake ------------------------------------------------------------------------

fn with_hold(engine: &Engine, fake: &FakeHold) {
    let f = fake.clone();
    let hold = KeepAwake::spawn(move || Box::new(f) as Box<dyn PowerHold>).unwrap();
    engine.set_keep_awake(Arc::new(hold)).unwrap();
}

#[test]
fn the_keep_awake_hold_is_taken_only_while_work_exists() {
    let w = World::new();
    w.set(|l| l.keep_awake = true);
    let engine = w.engine();
    let fake = FakeHold::default();
    with_hold(&engine, &fake);
    engine.tick().unwrap();
    assert!(!fake.is_held_now(), "no work, no hold");
    let id = start(&engine, "agent-first", "W-1");
    settle(&engine);
    assert!(fake.is_held_now(), "a running run holds it");
    assert!(engine.runs().unwrap().keep_awake.held);
    let pid = w.agents.running()[0];
    report(&engine, &w.agents, pid);
    settle(&engine);
    assert_eq!(run_of(&engine, &id).state, "done");
    assert!(!fake.is_held_now(), "released when the queue empties");
    assert_eq!(fake.events(), ["take", "release"]);
}

#[test]
fn the_keep_awake_hold_is_released_on_stop_and_on_exit_and_off_by_default() {
    let w = World::new();
    let engine = w.engine();
    let fake = FakeHold::default();
    with_hold(&engine, &fake);
    start(&engine, "agent-first", "W-1");
    settle(&engine);
    assert!(!fake.is_held_now(), "the setting is off by default");
    w.set(|l| l.keep_awake = true);
    settle(&engine);
    engine.tick().unwrap();
    assert!(fake.is_held_now());
    engine.set_stopped(true).unwrap();
    assert!(!fake.is_held_now(), "the stop switch releases it");
    engine.set_stopped(false).unwrap();
    start(&engine, "agent-first", "W-2");
    settle(&engine);
    assert!(fake.is_held_now());
    engine.release_keep_awake();
    assert!(!fake.is_held_now(), "released on exit");
    settle(&engine);
    engine.tick().unwrap();
    assert!(!fake.is_held_now(), "and never taken again after it");
}

#[test]
fn a_hold_the_system_refuses_is_reported_not_assumed() {
    let w = World::new();
    w.set(|l| l.keep_awake = true);
    let engine = w.engine();
    let fake = FakeHold::default();
    *fake.refuse.lock().unwrap() = Some("no power manager answers".into());
    with_hold(&engine, &fake);
    start(&engine, "agent-first", "W-1");
    settle(&engine);
    let k = engine.runs().unwrap().keep_awake;
    assert!(k.on && k.wanted && !k.held);
    assert_eq!(k.problem.as_deref(), Some("no power manager answers"));
}

#[test]
fn a_run_queued_outside_its_window_does_not_hold_the_machine_awake() {
    let w = World::new();
    w.set(|l| l.keep_awake = true);
    let engine = w.engine();
    let fake = FakeHold::default();
    with_hold(&engine, &fake);
    // A window that is closed now (the clock is pinned to UTC midnight
    // plus the wall clock; pick the hour after the current one).
    let now = engine.now();
    let minute = |t: i64| u32::try_from(t.rem_euclid(86_400_000) / MIN).unwrap();
    let window = app_lib::automation_engine::intake::Window {
        from: minute(now + 60 * MIN),
        to: minute(now + 120 * MIN),
    };
    engine.set_intake(IntakeConfig {
        rules: vec![Rule {
            automation: "agent-first".into(),
            on: Trigger::WorkItem,
            source: None,
            when: Vec::new(),
        }],
        prefs: BTreeMap::from([(
            "agent-first".to_owned(),
            Prefs {
                window: Some(window),
                rerun: false,
            },
        )]),
    });
    let payload = json!({"items": [{"key": "W-1", "title": "One", "status": {"label": "Todo"}}]});
    engine
        .intake_payload("tracker-1", "tracker", "work", &payload)
        .unwrap();
    settle(&engine);
    assert_eq!(w.agents.launched(), 0);
    assert!(
        !fake.is_held_now(),
        "a run waiting for its window is not work yet"
    );
}

#[test]
fn the_hold_owner_takes_once_releases_once_and_retries_a_refusal() {
    let fake = FakeHold::default();
    let f = fake.clone();
    let hold = KeepAwake::spawn(move || Box::new(f) as Box<dyn PowerHold>).unwrap();
    hold.want(true);
    hold.want(true);
    assert!(hold.status().held);
    hold.want(false);
    hold.want(false);
    assert_eq!(fake.events(), ["take", "release"]);
    *fake.refuse.lock().unwrap() = Some("refused".into());
    hold.want(true);
    let s = hold.status();
    assert!(s.wanted && !s.held && s.problem.as_deref() == Some("refused"));
    hold.shutdown();
    hold.want(true);
    assert!(!hold.status().held, "nothing is taken after shutdown");
}

// ---- the model a step asks for ------------------------------------------------------------

#[test]
fn a_step_model_is_passed_as_one_word_to_a_tool_that_can_choose_one() {
    let w = World::new();
    let engine = w.engine();
    start(&engine, "three-steps", "W-1");
    settle(&engine);
    let launches = w.agents.lock().launches.clone();
    assert_eq!(launches[0].2.as_deref(), Some("opus-x"));
    let claude = AgentTool::template(ToolType::Claude);
    assert_eq!(
        model_args(&claude, "opus-x").unwrap(),
        ["--model", "opus-x"]
    );
    let opencode = AgentTool::template(ToolType::Opencode);
    assert_eq!(model_args(&opencode, "gw/fast").unwrap(), ["-m", "gw/fast"]);
    let custom = AgentTool::template(ToolType::Custom);
    assert!(model_args(&custom, "opus-x").is_err());
    let mut pinned = AgentTool::template(ToolType::Claude);
    pinned.args = vec!["--model".into(), "haiku".into()];
    assert!(model_args(&pinned, "haiku").unwrap().is_empty());
    assert!(model_args(&pinned, "opus-x").is_err());
}

#[test]
fn a_model_that_is_not_one_plain_word_never_reaches_the_command_line() {
    for bad in [
        "--dangerously-skip-permissions",
        "-p",
        "two words",
        "a;b",
        "$(x)",
        "line\nbreak",
        "",
    ] {
        assert!(model_word_refusal(bad).is_some(), "{bad:?}");
        let claude = AgentTool::template(ToolType::Claude);
        assert!(model_args(&claude, bad).is_err(), "{bad:?}");
    }
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, "bad-model", "W-1");
    settle(&engine);
    assert_eq!(w.agents.launched(), 0, "nothing launched");
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "parked");
    assert!(run.reason.unwrap_or_default().contains("not a model name"));
}

// ---- the request budget ------------------------------------------------------------------

#[test]
fn automation_calls_to_a_service_stop_at_its_hourly_request_budget() {
    let budget = RequestBudget::new(Arc::new(|| 3));
    let t0 = 1_000_000;
    for i in 0..3 {
        budget.take("github", t0 + i).unwrap();
    }
    let err = budget.take("github", t0 + 10).unwrap_err();
    assert!(err.contains("request budget"), "{err}");
    // Another service has its own.
    budget.take("forgejo", t0 + 10).unwrap();
    // An hour after the first call, one more is allowed, and then no more.
    budget.take("github", t0 + 3_600_000).unwrap();
    assert!(budget.take("github", t0 + 3_600_000).is_err());
}

// ---- the audit trail --------------------------------------------------------------------

#[test]
fn every_automatic_action_in_a_sample_run_has_an_audit_record() {
    let w = World::new();
    let engine = w.engine();
    let id = start(&engine, "three-steps", "W-1");
    settle(&engine);
    let pid = w.agents.running()[0];
    w.agents.set_usage(pid, Some(250_000));
    report(&engine, &w.agents, pid);
    settle(&engine);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "done");
    let audit = engine.audit_records(&id).unwrap();
    let actions: Vec<&str> = audit.iter().map(|a| a.action.as_str()).collect();
    assert_eq!(actions.first(), Some(&"run-started"));
    // Every visit: started, its effect, and where routing sent it.
    for step in ["intake", "work", "publish"] {
        let of = |action: &str| {
            audit
                .iter()
                .filter(|a| a.step.as_deref() == Some(step) && a.action == action)
                .count()
        };
        assert_eq!(of("visit-started"), 1, "{step}");
        assert_eq!(of("routed"), 1, "{step}");
        let routed = audit
            .iter()
            .find(|a| a.step.as_deref() == Some(step) && a.action == "routed")
            .unwrap();
        assert_eq!(routed.matched_row, Some(1), "{step}: the matched row");
        assert_eq!(routed.run_id.as_deref(), Some(id.as_str()));
    }
    assert_eq!(
        actions.iter().filter(|a| **a == "script-finished").count(),
        2
    );
    let launched = audit.iter().find(|a| a.action == "agent-launched").unwrap();
    assert_eq!(launched.agent_tool.as_deref(), Some("fake"));
    assert_eq!(launched.model.as_deref(), Some("opus-x"));
    assert_eq!(
        launched.output_ref.as_deref(),
        Some(format!("record-{pid}").as_str())
    );
    let reported = audit
        .iter()
        .find(|a| a.action == "report-accepted")
        .unwrap();
    assert_eq!(reported.agent_tool.as_deref(), Some("fake"));
    assert_eq!(reported.model.as_deref(), Some("opus-x"));
    assert_eq!(reported.cost_micros, Some(250_000));
    assert_eq!(reported.usage.as_ref().unwrap()["inputTokens"], 1000);
    assert_eq!(
        reported.output_ref.as_deref(),
        Some(format!("record-{pid}").as_str())
    );
    // The visit keeps what the agent used, for the spend caps.
    let work = run.visits.iter().find(|v| v.step == "work").unwrap();
    assert_eq!(work.cost_micros, Some(250_000));
    assert_eq!(work.model.as_deref(), Some("opus-x"));
}
