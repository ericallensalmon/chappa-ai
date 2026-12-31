//! The automation conformance suite on the app's engine: every scenario
//! replayed over a real journal, with the world's answers scripted through
//! the engine's seams and every decision watched through its trace.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use app_lib::automation_engine::{
    Admission, Admit, AdmitRequest, AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved,
    Budgets, Checks, Engine, EnvReady, EnvRequest, EnvSummary, EnvUse, Environments, Parts,
    RunAction, ScriptDone, ScriptJob, ScriptRunner, StartRun, Usage, LEVEL,
};
use app_lib::automation_runs::ItemRef;
use app_lib::caller::{AgentGrant, Caller};
use app_lib::coordination::{Coordination, DB_FILE};
use automation::conformance::{
    agent_handle, agent_record, agent_uuid, render, replay, scenarios, Answers, Decided, Fed, Feed,
    Replay, Scenario, AGENT_TOOL_NAME,
};
use automation::level::Level;
use automation::machine::{EnvAnswer, PersonAction};
use serde_json::Value;

type Shared = Arc<Mutex<Answers>>;

struct World {
    answers: Shared,
    /// Successful launches so far.
    launched: Mutex<u32>,
    /// The next report's handle names another row.
    reused: Mutex<bool>,
    /// The outcome sender of the script started last.
    script: Mutex<Option<ScriptDone>>,
}

impl World {
    fn answers(&self) -> Answers {
        self.answers.lock().unwrap().clone()
    }
}

struct Launcher(Arc<World>);

impl AgentLauncher for Launcher {
    fn launch(&self, _: &AgentLaunch) -> Result<AgentBinding, String> {
        self.0.answers().launch?;
        let mut n = self.0.launched.lock().unwrap();
        *n += 1;
        let pid = agent_handle(*n);
        Ok(AgentBinding {
            process_id: pid,
            uuid: agent_uuid(pid),
            record_id: Some(agent_record(pid)),
            tool_name: AGENT_TOOL_NAME.into(),
        })
    }

    fn row_uuid(&self, pid: u32) -> Option<String> {
        if *self.0.reused.lock().unwrap() {
            return Some(format!("{}-reused", agent_uuid(pid)));
        }
        Some(agent_uuid(pid))
    }

    fn running(&self, _: u32) -> bool {
        true
    }

    fn stop(&self, _: u32) {}

    fn usage(&self, _: u32) -> Option<Usage> {
        self.0.answers().usage
    }

    fn model_refusal(&self, _: u32, _: &str) -> Option<String> {
        self.0.answers().model_refusal
    }
}

struct Scripts(Arc<World>);

impl ScriptRunner for Scripts {
    fn run(&self, _: ScriptJob, done: ScriptDone) {
        *self.0.script.lock().unwrap() = Some(done);
    }

    fn checks(&self, _: &str, _: Option<&str>) -> Option<Checks> {
        self.0.answers().checks
    }
}

struct Approving {
    world: Arc<World>,
    id: String,
    text: String,
}

impl Approvals for Approving {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        if id != self.id {
            return Err("no such automation".into());
        }
        let a = self.world.answers().approval?;
        let automation = automation::parse_automation(&self.text).map_err(|e| e.to_string())?;
        Ok(Approved {
            id: id.to_owned(),
            hash: if a.changed {
                "changed".into()
            } else {
                automation::content_hash(&automation)
            },
            bytes: self.text.clone().into_bytes(),
            automation,
            roles: a.roles,
            tools: a.tools,
        })
    }
}

struct Limits(Arc<World>);

impl Admission for Limits {
    fn admit(&self, _: &AdmitRequest<'_>) -> Admit {
        self.0.answers().admit
    }

    fn budgets(&self) -> Budgets {
        self.0.answers().budgets
    }
}

struct Envs(Arc<World>);

impl Environments for Envs {
    fn ready(&self, _: &EnvRequest<'_>) -> EnvReady {
        match self.0.answers().environment {
            EnvAnswer::Go { ask_person } => EnvReady::Go(EnvUse {
                exclusive: false,
                ask_person,
            }),
            EnvAnswer::Wait(why) => EnvReady::Wait(why),
            EnvAnswer::Refuse(why) => EnvReady::Refuse(why),
        }
    }

    fn summary(&self, _: u32) -> Option<EnvSummary> {
        self.0.answers().env_summary.map(|s| EnvSummary {
            stale: s.stale,
            kinds: s.kinds,
            context: String::new(),
        })
    }
}

/// The app's engine, over a journal of its own per scenario.
struct AppEngine {
    level: Option<Level>,
    dir: Option<tempfile::TempDir>,
    world: Option<Arc<World>>,
    engine: Option<Engine>,
    run_id: String,
    decided: Arc<Mutex<Vec<Decided>>>,
    shift: i64,
}

impl AppEngine {
    fn new() -> AppEngine {
        AppEngine {
            level: None,
            dir: None,
            world: None,
            engine: None,
            run_id: String::new(),
            decided: Arc::new(Mutex::new(Vec::new())),
            shift: 0,
        }
    }

    fn engine(&self) -> Result<&Engine, String> {
        self.engine.as_ref().ok_or_else(|| "not started".into())
    }

    fn world(&self) -> Result<&Arc<World>, String> {
        self.world.as_ref().ok_or_else(|| "not started".into())
    }

    fn db(&self) -> Result<PathBuf, String> {
        Ok(self.dir.as_ref().ok_or("not started")?.path().join(DB_FILE))
    }

    /// The run's pull request as posted: what a `ci` gate reads.
    fn post_pr(&self, pr: &str, source: Option<&str>) -> Result<(), String> {
        let conn = rusqlite::Connection::open(self.db()?).map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO automation_drafts (run_id, kind, status, target, posted_ref, created_at, \
             updated_at) VALUES (?1, 'pr', 'posted', ?2, ?3, 0, 0)",
            rusqlite::params![self.run_id, source, pr],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn act(&self, action: RunAction) -> Result<Option<String>, String> {
        let engine = self.engine()?;
        let revision = engine
            .run(&self.run_id)
            .map_err(|e| e.to_string())?
            .revision;
        Ok(engine
            .act(&self.run_id, revision, action)
            .err()
            .map(|e| e.to_string()))
    }

    fn report(&self, body: &Value, reused: bool) -> Result<Option<String>, String> {
        let world = self.world()?;
        let pid = agent_handle(*world.launched.lock().unwrap());
        *world.reused.lock().unwrap() = reused;
        let got = self.engine()?.step_report(&grant(pid), body);
        *world.reused.lock().unwrap() = false;
        Ok(got.err().map(|e| e.to_string()))
    }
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

fn item() -> ItemRef {
    ItemRef {
        kind: "work-item".into(),
        source_id: "tracker".into(),
        key: "W-1".into(),
        title: "Fix the login".into(),
        url: None,
        version: Some("v1".into()),
    }
}

fn action(a: &PersonAction) -> RunAction {
    match a.clone() {
        PersonAction::Rerun { step } => RunAction::Rerun { step },
        PersonAction::Skip { step } => RunAction::Skip { step },
        PersonAction::SendBack { step } => RunAction::SendBack { step },
        PersonAction::Stop => RunAction::Stop,
        PersonAction::Continue { gate } => RunAction::Continue { gate },
    }
}

impl automation::conformance::Engine for AppEngine {
    fn level(&self) -> Level {
        self.level.unwrap_or(LEVEL)
    }

    fn start(&mut self, s: &Scenario) -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let store = Coordination::default();
        store
            .open(dir.path().join(DB_FILE))
            .map_err(|e| e.to_string())?;
        let world = Arc::new(World {
            answers: Arc::new(Mutex::new(s.answers.clone())),
            launched: Mutex::new(0),
            reused: Mutex::new(false),
            script: Mutex::new(None),
        });
        let engine = Engine::default();
        engine
            .install(Parts {
                store,
                launcher: Arc::new(Launcher(Arc::clone(&world))),
                scripts: Arc::new(Scripts(Arc::clone(&world))),
                approvals: Arc::new(Approving {
                    world: Arc::clone(&world),
                    id: s.name.into(),
                    text: s.definition.into(),
                }),
                admission: Arc::new(Limits(Arc::clone(&world))),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            })
            .map_err(|e| e.to_string())?;
        engine
            .set_environments(Arc::new(Envs(Arc::clone(&world))))
            .map_err(|e| e.to_string())?;
        let decided = Arc::clone(&self.decided);
        engine
            .trace(Arc::new(move |t, asked| {
                decided.lock().unwrap().push(Decided {
                    lines: render(t),
                    observed: asked.to_vec(),
                });
            }))
            .map_err(|e| e.to_string())?;
        self.run_id = engine
            .start_run(StartRun {
                automation_id: s.name.into(),
                trigger: s.trigger,
                item: item(),
                facts: s.item_facts(),
                linked_run: None,
            })
            .map_err(|e| e.to_string())?;
        self.dir = Some(dir);
        self.world = Some(world);
        self.engine = Some(engine);
        if let Some(pr) = &s.answers.posted_pr {
            self.post_pr(&pr.pr, pr.source.as_deref())?;
        }
        Ok(())
    }

    fn feed(&mut self, feed: &Feed, answers: &Answers) -> Result<Fed, String> {
        *self.world()?.answers.lock().unwrap() = answers.clone();
        self.decided.lock().unwrap().clear();
        let mut fed = Fed::default();
        match feed {
            Feed::Tick => {
                fed.moved = Some(self.engine()?.step_once().map_err(|e| e.to_string())?);
            }
            Feed::Script(outcome) => {
                let done = self
                    .world()?
                    .script
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or("no script was started")?;
                done.finish(outcome.clone());
                self.engine()?.step_once().map_err(|e| e.to_string())?;
            }
            Feed::Report(body) => fed.refused = self.report(body, false)?,
            Feed::ReportFromReusedHandle(body) => fed.refused = self.report(body, true)?,
            Feed::Person(a) => fed.refused = self.act(action(a))?,
            Feed::ContinueOpenGate => {
                let run = self
                    .engine()?
                    .run(&self.run_id)
                    .map_err(|e| e.to_string())?;
                let gate = run.gates.first().map(|g| g.id.clone()).unwrap_or_default();
                fed.refused = self.act(RunAction::Continue { gate })?;
            }
            Feed::Clock(ms) => {
                self.shift += ms;
                self.engine()?.pin_clock(self.shift, 0);
            }
        }
        fed.decided = std::mem::take(&mut *self.decided.lock().unwrap());
        Ok(fed)
    }
}

#[test]
fn every_scenario_replays_on_the_app_engine() {
    let mut failed = Vec::new();
    let all = scenarios();
    for s in &all {
        match replay(s, &mut AppEngine::new()) {
            Ok(Replay::Passed) => {}
            Ok(Replay::Refused(why)) => failed.push(format!("refused: {why}")),
            Err(e) => failed.push(e),
        }
    }
    assert!(
        failed.is_empty(),
        "{} of {} scenarios went otherwise:\n\n{}",
        failed.len(),
        all.len(),
        failed.join("\n\n")
    );
}

#[test]
fn the_app_engine_refuses_a_scenario_above_its_level() {
    let s = &scenarios()[0];
    let mut low = AppEngine::new();
    low.level = Some(Level(0));
    assert!(matches!(replay(s, &mut low), Ok(Replay::Refused(_))));
}
