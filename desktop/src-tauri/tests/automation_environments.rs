//! Automation runs and project environments, over a real journal with
//! stand-in agents, scripts and environments: an exclusive environment is
//! used by one run at a time and goes to the waiting runs in the order they
//! started, a stopped or parked run lets it go, an environment that is not
//! ready holds the visit, one whose use needs the person asks before a run
//! first uses it, and agents are given the description.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use app_lib::automation_engine::{
    builtin_outcome, AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, Engine,
    EnvReady, EnvRequest, EnvSummary, EnvUse, Environments, NoLimits, Parts, RunAction, RunDto,
    RunPlace, ScriptDone, ScriptJob, ScriptOutcome, ScriptRunner, StartRun,
};
use app_lib::automation_runs::ItemRef;
use app_lib::caller::{AgentGrant, Caller};
use app_lib::coordination::Coordination;
use automation::facts::Facts;
use automation::model::Trigger;
use serde_json::json;

/// Prepare the project, then one agent step that works in `local`.
const USES_LOCAL: &str = r#"
label: Uses local
entry: [{ on: work-item, at: prepare }]
steps:
  prepare:
    kind: script
    run: builtin:prepare
    next: [{ otherwise: work }]
  work:
    kind: agent
    role: worker
    values:
      - otherwise: { env: local }
    next: [{ otherwise: done }]
"#;

/// Two steps in `preview`, whose use needs the person; the route between
/// them reads the `env.stale` fact.
const USES_PREVIEW: &str = r#"
label: Uses preview
entry: [{ on: work-item, at: prepare }]
steps:
  prepare:
    kind: script
    run: builtin:prepare
    next: [{ otherwise: first }]
  first:
    kind: agent
    role: worker
    values:
      - otherwise: { env: preview }
    next:
      - when: { env.stale: true }
        goto: second
      - otherwise: done
  second:
    kind: agent
    role: worker
    values:
      - otherwise: { env: preview }
    next: [{ otherwise: done }]
"#;

/// An agent step that names an environment before any step gave the run
/// a project.
const NO_PROJECT: &str = r#"
label: No project
entry: [{ on: work-item, at: work }]
steps:
  work:
    kind: agent
    role: worker
    values:
      - otherwise: { env: local }
    next: [{ otherwise: done }]
"#;

const FIXTURES: [(&str, &str); 3] = [
    ("uses-local", USES_LOCAL),
    ("uses-preview", USES_PREVIEW),
    ("no-project", NO_PROJECT),
];

const WORKER_TOOL: u32 = 8;
const PROJECT: u32 = 3;
const CONTEXT: &str = "- local (local)\n  check: npm test\n";

// ---- stand-ins -------------------------------------------------------------------

#[derive(Default)]
struct AgentsInner {
    next: u32,
    rows: HashMap<u32, (String, bool)>,
    /// (pid, run id, step, prompt) per launch.
    launches: Vec<(u32, String, String, String)>,
}

#[derive(Default)]
struct Agents(Mutex<AgentsInner>);

impl Agents {
    fn lock(&self) -> std::sync::MutexGuard<'_, AgentsInner> {
        self.0.lock().unwrap()
    }

    /// The launches of run `run`: (pid, step).
    fn of(&self, run: &str) -> Vec<(u32, String)> {
        self.lock()
            .launches
            .iter()
            .filter(|(_, r, _, _)| r == run)
            .map(|(p, _, s, _)| (*p, s.clone()))
            .collect()
    }

    fn exit(&self, pid: u32) {
        if let Some(row) = self.lock().rows.get_mut(&pid) {
            row.1 = false;
        }
    }
}

impl AgentLauncher for Agents {
    fn launch(&self, launch: &AgentLaunch) -> Result<AgentBinding, String> {
        let mut inner = self.lock();
        inner.next += 1;
        let pid = inner.next;
        let uuid = format!("row-{pid}");
        inner.rows.insert(pid, (uuid.clone(), true));
        let step = launch.name.rsplit(" · ").next().unwrap_or("").to_owned();
        inner
            .launches
            .push((pid, launch.run_id.clone(), step, launch.prompt.clone()));
        Ok(AgentBinding {
            process_id: pid,
            uuid,
            record_id: None,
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
        self.exit(pid);
    }
}

/// `builtin:prepare` gives the run its project; everything else is the
/// app's own built-in.
struct Scripts;

impl ScriptRunner for Scripts {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        if job.run == "builtin:prepare" {
            done.finish(ScriptOutcome::WorksIn(RunPlace {
                project_id: PROJECT,
                work_dir: "/work/item".into(),
                branch: None,
            }));
        } else {
            done.finish(builtin_outcome(&job.run));
        }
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

/// Environments by name, each with what `ready` answers.
#[derive(Default)]
struct Envs {
    ready: Mutex<HashMap<String, EnvReady>>,
    /// (run, environment, held) per question.
    asked: Mutex<Vec<(String, String, bool)>>,
}

impl Envs {
    fn set(&self, name: &str, ready: EnvReady) {
        self.ready.lock().unwrap().insert(name.into(), ready);
    }
}

impl Environments for Envs {
    fn ready(&self, req: &EnvRequest<'_>) -> EnvReady {
        assert_eq!(req.project_id, PROJECT);
        self.asked
            .lock()
            .unwrap()
            .push((req.run_id.into(), req.name.into(), req.held));
        self.ready
            .lock()
            .unwrap()
            .get(req.name)
            .cloned()
            .unwrap_or_else(|| EnvReady::Refuse(format!("no environment `{}`", req.name)))
    }

    fn summary(&self, project_id: u32) -> Option<EnvSummary> {
        (project_id == PROJECT).then(|| EnvSummary {
            stale: true,
            kinds: vec!["local".into()],
            context: CONTEXT.into(),
        })
    }
}

struct World {
    agents: Arc<Agents>,
    envs: Arc<Envs>,
    engine: Engine,
}

fn world() -> World {
    let agents = Arc::new(Agents::default());
    let envs = Arc::new(Envs::default());
    let engine = Engine::default();
    engine
        .install(Parts {
            store: Coordination::in_memory().unwrap(),
            launcher: agents.clone(),
            scripts: Arc::new(Scripts),
            approvals: Arc::new(Approve),
            admission: Arc::new(NoLimits),
            notify: Arc::new(|| {}),
            retry_backoff_ms: 0,
        })
        .unwrap();
    engine.set_environments(envs.clone()).unwrap();
    World {
        agents,
        envs,
        engine,
    }
}

fn exclusive() -> EnvReady {
    EnvReady::Go(EnvUse {
        exclusive: true,
        ask_person: false,
    })
}

fn start(engine: &Engine, automation: &str, key: &str) -> String {
    engine
        .start_run(StartRun {
            automation_id: automation.into(),
            trigger: Trigger::WorkItem,
            item: ItemRef {
                kind: "work-item".into(),
                source_id: "tracker".into(),
                key: key.into(),
                title: format!("Item {key}"),
                url: None,
                version: Some("v1".into()),
            },
            facts: Facts::new(),
            linked_run: None,
            from_source: Default::default(),
        })
        .unwrap()
}

fn settle(engine: &Engine) {
    for _ in 0..50 {
        if engine.tick().unwrap() == 0 {
            return;
        }
    }
}

fn run_of(engine: &Engine, id: &str) -> RunDto {
    engine.run(id).unwrap()
}

fn stop(engine: &Engine, id: &str) {
    let rev = run_of(engine, id).revision;
    engine.act(id, rev, RunAction::Stop).unwrap();
}

fn report(engine: &Engine, pid: u32) {
    let grant = Caller::Agent(AgentGrant {
        process_id: pid,
        project_id: None,
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: Default::default(),
    });
    engine
        .step_report(&grant, &json!({"result": "pass", "summary": "done"}))
        .unwrap();
}

// ---- exclusive environments ----------------------------------------------------------

#[test]
fn two_automation_runs_never_use_an_exclusive_environment_at_once() {
    let w = world();
    w.envs.set("local", exclusive());
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    assert_eq!(w.agents.of(&a).len(), 1, "the first run works in it");
    let b = start(&w.engine, "uses-local", "W-2");
    settle(&w.engine);
    assert!(w.agents.of(&b).is_empty(), "the second launched nothing");
    let waiting = run_of(&w.engine, &b);
    assert!(
        waiting
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("waits for the environment `local`") && r.contains(&a)),
        "{waiting:?}"
    );
    // The first one finishes: the second goes on.
    let (pid, _) = w.agents.of(&a)[0].clone();
    report(&w.engine, pid);
    settle(&w.engine);
    assert_eq!(run_of(&w.engine, &a).state, "done");
    assert_eq!(w.agents.of(&b).len(), 1);
}

#[test]
fn an_environment_that_is_not_exclusive_is_used_by_runs_at_once() {
    // The negative control of the exclusive hold: the same runs, the same
    // environment not exclusive, both work in it together.
    let w = world();
    w.envs.set("local", EnvReady::Go(EnvUse::default()));
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    let b = start(&w.engine, "uses-local", "W-2");
    settle(&w.engine);
    assert_eq!(w.agents.of(&a).len(), 1);
    assert_eq!(w.agents.of(&b).len(), 1);
}

#[test]
fn a_stopped_run_releases_its_exclusive_environment() {
    let w = world();
    w.envs.set("local", exclusive());
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    let b = start(&w.engine, "uses-local", "W-2");
    settle(&w.engine);
    assert!(w.agents.of(&b).is_empty());
    stop(&w.engine, &a);
    settle(&w.engine);
    assert_eq!(w.agents.of(&b).len(), 1, "the stopped run let it go");
}

#[test]
fn a_parked_run_releases_its_exclusive_environment() {
    let w = world();
    w.envs.set("local", exclusive());
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    let b = start(&w.engine, "uses-local", "W-2");
    settle(&w.engine);
    assert!(w.agents.of(&b).is_empty());
    // The first run's agent ends without reporting, twice: it is tried
    // once more (still holding what it uses), then parked.
    let (first, _) = w.agents.of(&a)[0].clone();
    w.agents.exit(first);
    settle(&w.engine);
    assert!(w.agents.of(&b).is_empty(), "a retry still holds it");
    let launches = w.agents.of(&a);
    assert_eq!(launches.len(), 2, "{launches:?}");
    w.agents.exit(launches[1].0);
    settle(&w.engine);
    assert_eq!(run_of(&w.engine, &a).state, "parked");
    assert_eq!(w.agents.of(&b).len(), 1, "the parked run let it go");
}

#[test]
fn an_exclusive_environment_goes_to_the_waiting_runs_in_the_order_they_started() {
    let w = world();
    w.envs.set("local", exclusive());
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    let b = start(&w.engine, "uses-local", "W-2");
    settle(&w.engine);
    let c = start(&w.engine, "uses-local", "W-3");
    settle(&w.engine);
    assert!(w.agents.of(&b).is_empty() && w.agents.of(&c).is_empty());
    stop(&w.engine, &a);
    settle(&w.engine);
    assert_eq!(w.agents.of(&b).len(), 1, "the one that asked first");
    assert!(w.agents.of(&c).is_empty(), "the later one still waits");
    let reason = run_of(&w.engine, &c).reason.unwrap_or_default();
    assert!(reason.contains(&b), "{reason}");
}

// ---- readiness, the person, context ----------------------------------------------------

#[test]
fn an_environment_that_is_not_ready_holds_the_visit_and_launches_nothing() {
    let w = world();
    w.envs.set(
        "local",
        EnvReady::Wait("the environment `local` is being verified".into()),
    );
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    assert!(w.agents.of(&a).is_empty());
    let run = run_of(&w.engine, &a);
    assert_eq!(run.state, "running");
    assert_eq!(
        run.reason.as_deref(),
        Some("the environment `local` is being verified")
    );
    // Ready now: the same visit goes on.
    w.envs.set("local", exclusive());
    w.engine.wake();
    settle(&w.engine);
    assert_eq!(w.agents.of(&a).len(), 1);
}

#[test]
fn a_step_naming_an_environment_the_project_does_not_describe_fails_and_launches_nothing() {
    let w = world();
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    assert!(w.agents.of(&a).is_empty());
    let run = run_of(&w.engine, &a);
    assert_eq!(run.state, "parked", "{run:?}");
    let a = start(&w.engine, "no-project", "W-2");
    settle(&w.engine);
    assert!(w.agents.of(&a).is_empty());
    assert_eq!(run_of(&w.engine, &a).state, "parked");
}

#[test]
fn using_an_environment_that_needs_the_person_asks_before_the_run_first_uses_it() {
    let w = world();
    w.envs.set(
        "preview",
        EnvReady::Go(EnvUse {
            exclusive: false,
            ask_person: true,
        }),
    );
    let a = start(&w.engine, "uses-preview", "W-1");
    settle(&w.engine);
    assert!(
        w.agents.of(&a).is_empty(),
        "nothing before the person says yes"
    );
    let run = run_of(&w.engine, &a);
    assert_eq!(run.state, "waiting-person");
    assert_eq!(run.gates.len(), 1);
    assert!(run.gates[0].ask.contains("`preview`"));
    let gate = run.gates[0].id.clone();
    w.engine
        .act(&a, run.revision, RunAction::Continue { gate })
        .unwrap();
    settle(&w.engine);
    let launches = w.agents.of(&a);
    assert_eq!(launches.len(), 1);
    // The route reads the app's `env.stale` fact: the second step, in the
    // environment the run already uses, does not ask again.
    report(&w.engine, launches[0].0);
    settle(&w.engine);
    let launches = w.agents.of(&a);
    assert_eq!(launches.len(), 2, "{launches:?}");
    assert_eq!(launches[1].1, "second");
    assert!(run_of(&w.engine, &a).gates.is_empty());
    let asked = w.envs.asked.lock().unwrap().clone();
    assert!(asked.iter().any(|(_, n, held)| n == "preview" && *held));
}

#[test]
fn agents_are_given_the_environment_description() {
    let w = world();
    w.envs.set("local", exclusive());
    let a = start(&w.engine, "uses-local", "W-1");
    settle(&w.engine);
    let inner = w.agents.lock();
    let prompt = &inner.launches.iter().find(|l| l.1 == a).unwrap().3;
    assert!(prompt.contains(CONTEXT.trim_end()), "{prompt}");
    assert!(prompt.contains("This step works in the environment `local`."));
}
