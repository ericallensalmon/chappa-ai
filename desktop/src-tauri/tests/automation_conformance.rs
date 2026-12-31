//! The automation conformance suite on the app's engine: every scenario
//! replayed over a real journal, with the world's answers scripted through
//! the engine's seams and every decision watched through its trace; with
//! the same times as the suite's own engine; and with a restart at every
//! point a crash can stop the engine.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use app_lib::automation_engine::{
    Admission, Admit, AdmitRequest, AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved,
    Budgets, Checks, Engine, EnvReady, EnvRequest, EnvSummary, EnvUse, Environments, Hooks, Parts,
    RunAction, ScriptDone, ScriptJob, ScriptRunner, StartRun, Usage, LEVEL,
};
use app_lib::automation_runs::ItemRef;
use app_lib::caller::{AgentGrant, Caller};
use app_lib::coordination::{Coordination, DB_FILE};
use automation::conformance::{
    agent_handle, agent_record, render, replay, replay_limits_with_restarts, replay_recorded,
    replay_with_restarts, restart_cases, same_as, scenarios, times_of, Answers, Cases, Decided,
    Engine as SuiteEngine, Fed, Feed, InMemory, LiveAgent, Origin, Replay, Scenario, Seen,
    AGENT_TOOL_NAME, START,
};
use automation::level::Level;
use automation::machine::{EnvAnswer, PersonAction, Transition, VisitState};
use serde_json::Value;

type Shared = Arc<Mutex<Answers>>;

/// Where the next crash stops the engine: the point (from 1), how many
/// points went by, and whether it stopped there.
#[derive(Default)]
struct Crash {
    at: Option<usize>,
    points: usize,
    fired: bool,
}

struct World {
    answers: Shared,
    /// Successful launches so far.
    launched: Mutex<u32>,
    /// The next report's handle names another row.
    reused: Mutex<bool>,
    /// The outcome sender of the script started last.
    script: Mutex<Option<ScriptDone>>,
    /// Every agent launched: handle to the uuid it was launched under.
    rows: Mutex<BTreeMap<u32, String>>,
    /// The handles of the agents that run.
    live: Mutex<BTreeSet<u32>>,
    /// Every script started: its visit and effect key.
    scripts: Mutex<Vec<(i64, String)>>,
    crash: Mutex<Crash>,
}

impl World {
    fn answers(&self) -> Answers {
        self.answers.lock().unwrap().clone()
    }

    fn uuid_of(&self, pid: u32) -> Option<String> {
        self.rows.lock().unwrap().get(&pid).cloned()
    }

    /// A world of its own with the same agents, scripts and answers. A
    /// script outcome on its way is not copied: its sender belongs to the
    /// engine it was started by.
    fn copy(&self) -> World {
        World {
            answers: Arc::new(Mutex::new(self.answers())),
            launched: Mutex::new(*self.launched.lock().unwrap()),
            reused: Mutex::new(*self.reused.lock().unwrap()),
            script: Mutex::new(None),
            rows: Mutex::new(self.rows.lock().unwrap().clone()),
            live: Mutex::new(self.live.lock().unwrap().clone()),
            scripts: Mutex::new(self.scripts.lock().unwrap().clone()),
            crash: Mutex::new(Crash::default()),
        }
    }
}

struct Launcher(Arc<World>);

impl AgentLauncher for Launcher {
    fn launch(&self, launch: &AgentLaunch) -> Result<AgentBinding, String> {
        self.0.answers().launch?;
        let mut n = self.0.launched.lock().unwrap();
        *n += 1;
        let pid = agent_handle(*n);
        self.0.rows.lock().unwrap().insert(pid, launch.uuid.clone());
        self.0.live.lock().unwrap().insert(pid);
        Ok(AgentBinding {
            process_id: pid,
            uuid: launch.uuid.clone(),
            record_id: Some(agent_record(pid)),
            tool_name: AGENT_TOOL_NAME.into(),
        })
    }

    fn row_uuid(&self, pid: u32) -> Option<String> {
        let uuid = self.0.uuid_of(pid)?;
        if *self.0.reused.lock().unwrap() {
            return Some(format!("{uuid}-reused"));
        }
        Some(uuid)
    }

    fn running(&self, pid: u32) -> bool {
        self.0.live.lock().unwrap().contains(&pid)
    }

    fn stop(&self, pid: u32) {
        self.0.live.lock().unwrap().remove(&pid);
    }

    fn running_uuid(&self, uuid: &str) -> Option<u32> {
        let live = self.0.live.lock().unwrap();
        self.0
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|(pid, u)| u.as_str() == uuid && live.contains(pid))
            .map(|(pid, _)| *pid)
    }

    fn usage(&self, _: u32) -> Option<Usage> {
        self.0.answers().usage
    }

    fn model_refusal(&self, _: u32, _: &str) -> Option<String> {
        self.0.answers().model_refusal
    }
}

struct Scripts(Arc<World>);

impl ScriptRunner for Scripts {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        self.0
            .scripts
            .lock()
            .unwrap()
            .push((job.visit_id, job.effect_key));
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
    world: Option<Arc<World>>,
    engine: Option<Engine>,
    run_id: String,
    decided: Arc<Mutex<Vec<Decided>>>,
    shift: i64,
    /// Where the clock stood when the engine last started.
    started: i64,
    /// It stopped as a crash would since it last started.
    crashed: bool,
    name: &'static str,
    definition: &'static str,
    backoff_ms: i64,
    /// Last, so the engine closes its journal before the folder goes.
    dir: Option<tempfile::TempDir>,
}

impl AppEngine {
    fn new() -> AppEngine {
        AppEngine {
            level: None,
            world: None,
            engine: None,
            run_id: String::new(),
            decided: Arc::new(Mutex::new(Vec::new())),
            shift: 0,
            started: 0,
            crashed: false,
            name: "",
            definition: "",
            backoff_ms: 0,
            dir: None,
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

    /// An engine over the scenario's journal, as the app builds one when it
    /// starts: it recovers what it finds there, traced. It starts with the
    /// clock at `started`, then the clock stands where the scenario's does.
    fn install(&self, started: i64) -> Result<Engine, String> {
        let world = Arc::clone(self.world()?);
        let store = Coordination::default();
        store.open(self.db()?).map_err(|e| e.to_string())?;
        let engine = Engine::default();
        engine.hold_clock(START);
        engine.pin_clock(started, 0);
        let decided = Arc::clone(&self.decided);
        let crash = Arc::clone(&world);
        engine
            .install_with(
                Parts {
                    store,
                    launcher: Arc::new(Launcher(Arc::clone(&world))),
                    scripts: Arc::new(Scripts(Arc::clone(&world))),
                    approvals: Arc::new(Approving {
                        world: Arc::clone(&world),
                        id: self.name.into(),
                        text: self.definition.into(),
                    }),
                    admission: Arc::new(Limits(Arc::clone(&world))),
                    notify: Arc::new(|| {}),
                    retry_backoff_ms: self.backoff_ms,
                },
                Hooks {
                    trace: Some(Arc::new(move |t: &Transition, asked: &[String]| {
                        decided.lock().unwrap().push(Decided {
                            lines: render(t),
                            observed: asked.to_vec(),
                            times: times_of(t),
                        });
                    })),
                    crash: Some(Arc::new(move || {
                        let mut c = crash.crash.lock().unwrap();
                        c.points += 1;
                        if c.at == Some(c.points) {
                            c.fired = true;
                        }
                        c.fired
                    })),
                },
            )
            .map_err(|e| e.to_string())?;
        engine.pin_clock(self.shift, 0);
        engine
            .set_environments(Arc::new(Envs(Arc::clone(&world))))
            .map_err(|e| e.to_string())?;
        Ok(engine)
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

    /// A copy of the journal file, a copy of the world, and a new engine
    /// over them: what the app builds when it starts again. That is the
    /// same engine only when starting again changes nothing, so there is
    /// no copy while a visit is started (recovery would fail it), an agent
    /// runs (recovery would stop it), a script outcome is on its way (its
    /// sender belongs to this engine), or the engine stopped as a crash
    /// would (a copy would run on). The copy starts at the time this engine
    /// started, so it writes the same start and heartbeat and records no
    /// gap; then its clock stands where this one's does.
    fn copy(&self) -> Result<Option<AppEngine>, String> {
        let world = self.world()?;
        let journal = self
            .engine()?
            .journal(&self.run_id)
            .map_err(|e| e.to_string())?;
        if self.crashed
            || world.script.lock().unwrap().is_some()
            || !world.live.lock().unwrap().is_empty()
            || journal
                .visits
                .iter()
                .any(|v| v.state == VisitState::Started)
        {
            return Ok(None);
        }
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        copy_db(&self.db()?, &dir.path().join(DB_FILE))?;
        let mut copy = AppEngine {
            level: self.level,
            world: Some(Arc::new(world.copy())),
            engine: None,
            run_id: self.run_id.clone(),
            decided: Arc::new(Mutex::new(Vec::new())),
            shift: self.shift,
            started: self.started,
            crashed: false,
            name: self.name,
            definition: self.definition,
            backoff_ms: self.backoff_ms,
            dir: Some(dir),
        };
        copy.engine = Some(copy.install(copy.started)?);
        Ok(Some(copy))
    }

    fn fired(&self) -> bool {
        self.world
            .as_ref()
            .is_some_and(|w| w.crash.lock().unwrap().fired)
    }

    /// Feed `feed`; an error the engine answers because it stopped as a
    /// crash would is the crash, not a failure.
    fn feed_into(&mut self, feed: &Feed, fed: &mut Fed) -> Result<(), String> {
        match feed {
            Feed::Tick => match self.engine()?.step_once() {
                Ok(moved) => fed.moved = Some(moved),
                Err(e) if !self.fired() => return Err(e.to_string()),
                Err(_) => {}
            },
            Feed::Script(outcome) => {
                let done = self
                    .world()?
                    .script
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or("no script was started")?;
                done.finish(outcome.clone());
                if let Err(e) = self.engine()?.step_once() {
                    if !self.fired() {
                        return Err(e.to_string());
                    }
                }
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
            Feed::Restart => {
                // The app goes away: what it held in memory with it (a
                // script's outcome on its way); its agents run on.
                *self.world()?.script.lock().unwrap() = None;
                self.engine = None;
                self.started = self.shift;
                self.crashed = false;
                self.engine = Some(self.install(self.started)?);
            }
            Feed::StopSwitch(on) => {
                if let Err(e) = self.engine()?.set_stopped(*on) {
                    if !self.fired() {
                        return Err(e.to_string());
                    }
                }
            }
            Feed::AgentExits => {
                let world = self.world()?;
                let pid = agent_handle(*world.launched.lock().unwrap());
                world.live.lock().unwrap().remove(&pid);
            }
        }
        Ok(())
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

impl SuiteEngine for AppEngine {
    fn level(&self) -> Level {
        self.level.unwrap_or(LEVEL)
    }

    fn start(&mut self, s: &Scenario) -> Result<(), String> {
        self.dir = Some(tempfile::tempdir().map_err(|e| e.to_string())?);
        self.world = Some(Arc::new(World {
            answers: Arc::new(Mutex::new(s.answers.clone())),
            launched: Mutex::new(0),
            reused: Mutex::new(false),
            script: Mutex::new(None),
            rows: Mutex::new(BTreeMap::new()),
            live: Mutex::new(BTreeSet::new()),
            scripts: Mutex::new(Vec::new()),
            crash: Mutex::new(Crash::default()),
        }));
        self.name = s.name;
        self.definition = s.definition;
        self.backoff_ms = s.backoff_ms;
        self.started = self.shift;
        let engine = self.install(self.started)?;
        self.decided.lock().unwrap().clear();
        self.run_id = engine
            .start_run(StartRun {
                automation_id: s.name.into(),
                trigger: s.trigger,
                item: item(),
                facts: s.item_facts(),
                linked_run: None,
            })
            .map_err(|e| e.to_string())?;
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
        self.feed_into(feed, &mut fed)?;
        if self.fired() {
            self.crashed = true;
            fed.crashed = true;
            fed.moved = None;
            fed.refused = None;
            *self.world()?.crash.lock().unwrap() = Crash::default();
        }
        fed.decided = std::mem::take(&mut *self.decided.lock().unwrap());
        Ok(fed)
    }

    fn crash_at(&mut self, point: Option<usize>) {
        if let Some(w) = &self.world {
            *w.crash.lock().unwrap() = Crash {
                at: point,
                ..Crash::default()
            };
        }
    }

    fn seen(&self) -> Result<Seen, String> {
        let world = self.world()?;
        let journal = self
            .engine()?
            .journal(&self.run_id)
            .map_err(|e| e.to_string())?;
        let rows = world.rows.lock().unwrap().clone();
        let agents = world
            .live
            .lock()
            .unwrap()
            .iter()
            .map(|pid| LiveAgent {
                process_id: *pid,
                uuid: rows.get(pid).cloned().unwrap_or_default(),
            })
            .collect();
        Ok(Seen {
            journal,
            agents,
            scripts: world.scripts.lock().unwrap().clone(),
        })
    }

    fn snapshot(&self) -> Result<Option<Box<dyn SuiteEngine>>, String> {
        Ok(self.copy()?.map(|c| Box::new(c) as Box<dyn SuiteEngine>))
    }
}

/// A consistent copy of the database at `from`, written to `to`.
fn copy_db(from: &Path, to: &Path) -> Result<(), String> {
    let conn = rusqlite::Connection::open(from).map_err(|e| e.to_string())?;
    let to = to.to_str().ok_or("the copy's path is not text")?;
    conn.execute("VACUUM INTO ?1", [to])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Every row of every table of the database at `db`, as text, sorted.
fn dump(db: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let mut out = Vec::new();
    for t in tables {
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
        let n = stmt.column_count();
        let mut rows: Vec<String> = stmt
            .query_map([], |r| {
                (0..n)
                    .map(|i| r.get_ref(i).map(|v| format!("{v:?}")))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap()
            .map(|row| format!("{t}: {}", row.unwrap().join(" | ")))
            .collect();
        rows.sort();
        out.extend(rows);
    }
    out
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

/// Both engines stamp every write with the same time: one clock, read once
/// per decision, from where the scenario's clock stands.
#[test]
fn the_app_engine_stamps_every_write_at_the_suites_times() {
    let mut failed = Vec::new();
    for s in &scenarios() {
        let ours = replay_recorded(s, &mut InMemory::new());
        let app = replay_recorded(s, &mut AppEngine::new());
        match (ours, app) {
            (Ok((_, a)), Ok((_, b))) => {
                if let Err(e) = same_as(s.name, &a, &b) {
                    failed.push(e);
                }
            }
            (a, b) => failed.push(format!("{}: {a:?}\n{b:?}", s.name)),
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
}

/// Every scenario with the app stopping as a crash would at each point in
/// turn and starting again: it holds the suite's invariants, and decides
/// every restart as the suite's own engine does.
#[test]
fn every_scenario_holds_its_invariants_across_restarts_on_the_app_engine() {
    let mut failed = Vec::new();
    let mut cases = 0;
    for s in &scenarios() {
        let mut ours = || Box::new(InMemory::new()) as Box<dyn SuiteEngine>;
        let mut app = || Box::new(AppEngine::new()) as Box<dyn SuiteEngine>;
        let want = match replay_with_restarts(s, &mut ours) {
            Ok(c) => c,
            Err(e) => {
                failed.push(format!("in memory: {e}"));
                continue;
            }
        };
        let got = match replay_with_restarts(s, &mut app) {
            Ok(c) => c,
            Err(e) => {
                failed.push(e);
                continue;
            }
        };
        cases += got.len();
        if want.len() != got.len() {
            failed.push(format!(
                "{}: {} restarts against {}",
                s.name,
                got.len(),
                want.len()
            ));
            continue;
        }
        for (w, g) in want.iter().zip(&got) {
            let name = format!("{} step {} crash at {}", s.name, g.step, g.point);
            if (w.step, w.point) != (g.step, g.point) {
                failed.push(format!("{name}: against step {} point {}", w.step, w.point));
            } else if let Err(e) = same_as(&name, &w.fed, &g.fed) {
                failed.push(e);
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
    assert!(cases >= 100, "{cases} restarts");
}

/// The visit and round limits with the app stopping as a crash would at
/// every point near each limit and starting again: the run never writes
/// more visits or rounds than the limit and ends parked at it, on both
/// engines, and the app decides every case as the suite's own engine does.
#[test]
fn the_limits_hold_across_restarts_at_their_boundary_on_both_engines() {
    let mut failed = Vec::new();
    let mut scenarios_run = 0;
    for s in &scenarios() {
        let mut ours = || Box::new(InMemory::new()) as Box<dyn SuiteEngine>;
        let mut app = || Box::new(AppEngine::new()) as Box<dyn SuiteEngine>;
        let want = match replay_limits_with_restarts(s, &mut ours) {
            Ok(c) => c,
            Err(e) => {
                failed.push(format!("in memory: {e}"));
                continue;
            }
        };
        if want.is_empty() {
            continue;
        }
        scenarios_run += 1;
        let got = match replay_limits_with_restarts(s, &mut app) {
            Ok(c) => c,
            Err(e) => {
                failed.push(format!("app: {e}"));
                continue;
            }
        };
        if want.len() != got.len() {
            failed.push(format!(
                "{}: {} restarts against {}",
                s.name,
                got.len(),
                want.len()
            ));
            continue;
        }
        for (w, g) in want.iter().zip(&got) {
            let name = format!("{} step {} crash at {}", s.name, g.step, g.point);
            if (w.step, w.point) != (g.step, g.point) {
                failed.push(format!("{name}: against step {} point {}", w.step, w.point));
            } else if let Err(e) = same_as(&name, &w.fed, &g.fed) {
                failed.push(e);
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
    assert_eq!(scenarios_run, 2, "the visit and round limits");
}

/// `seen` as text, with the names the app draws at random put aside: the
/// run's id (in the run and in every script's effect key) and the identity
/// each agent is launched under, each replaced by its place in order of
/// first use. Two engines started apart draw different names; a copy keeps
/// the names of the engine it was taken from.
fn names_aside(seen: &Seen) -> String {
    let mut text = format!("{seen:?}");
    text = text.replace(seen.journal.run.id.as_str(), "run");
    let uuids = seen
        .journal
        .visits
        .iter()
        .flat_map(|v| {
            v.launched_as
                .iter()
                .chain(v.binding.iter().map(|b| &b.uuid))
        })
        .chain(seen.agents.iter().map(|a| &a.uuid));
    let mut n = 0;
    for uuid in uuids {
        if !uuid.is_empty() && text.contains(uuid.as_str()) {
            n += 1;
            text = text.replace(uuid.as_str(), &format!("agent-{n}"));
        }
    }
    text
}

/// Each restart case started from a copy of the app's engine taken before
/// its step (or before the nearest earlier step it can be copied at) is the
/// case replayed from the start: the same cases, each with the same
/// decisions, lines, times and questions, ending with the same run and
/// world. Replaying every case from the start takes minutes, so this runs
/// on request: `cargo test --test automation_conformance -- --ignored`.
#[test]
#[ignore = "replays every restart case from the start too; run on request"]
fn restart_cases_from_a_copy_are_the_cases_from_the_start_on_the_app_engine() {
    let mut failed = Vec::new();
    let mut cases = 0;
    // How long each way takes, for every scenario and for the long ones.
    let mut took: BTreeMap<(&str, &str), std::time::Duration> = BTreeMap::new();
    for s in &scenarios() {
        for which in [Cases::Every, Cases::Limits] {
            let mut make = || Box::new(AppEngine::new()) as Box<dyn SuiteEngine>;
            let kind = if which == Cases::Every {
                "every"
            } else {
                "limits"
            };
            let t = std::time::Instant::now();
            let from_start = restart_cases(s, &mut make, which, Origin::Start);
            *took.entry((kind, "from the start")).or_default() += t.elapsed();
            let t = std::time::Instant::now();
            let from_copy = restart_cases(s, &mut make, which, Origin::Snapshot);
            *took.entry((kind, "from a copy")).or_default() += t.elapsed();
            match (from_start, from_copy) {
                (Ok(a), Ok(b)) => {
                    cases += a.len();
                    if a.len() != b.len() {
                        failed.push(format!("{}: {} cases against {}", s.name, b.len(), a.len()));
                        continue;
                    }
                    for ((x, xs), (y, ys)) in a.iter().zip(&b) {
                        let name = format!("{} step {} crash at {}", s.name, x.step, x.point);
                        if (x.step, x.point) != (y.step, y.point) {
                            failed
                                .push(format!("{name}: against step {} point {}", y.step, y.point));
                        } else if x.fed != y.fed {
                            failed.push(format!("{name}: decided otherwise from a copy"));
                        } else if names_aside(xs) != names_aside(ys) {
                            failed.push(format!("{name}: ended otherwise from a copy"));
                        }
                    }
                }
                (a, b) => failed.push(format!(
                    "{}: from the start {:?}, from a copy {:?}",
                    s.name,
                    a.err(),
                    b.err()
                )),
            }
        }
    }
    for ((kind, origin), d) in &took {
        eprintln!("{kind} cases {origin}: {:.1} s", d.as_secs_f64());
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    assert!(cases >= 100, "{cases} restarts");
    eprintln!("{cases} restart cases, the same from a copy");
}

/// A copy of the app's engine shares nothing with the engine it was taken
/// from: the same rows in a journal of its own, and feeding the original
/// leaves the copy's journal and world as they were, and the other way
/// round.
#[test]
fn an_app_engine_copy_shares_nothing_with_the_original() {
    let s = scenarios()
        .into_iter()
        .find(|s| s.name == "visit-limit-parks")
        .unwrap();
    let answers = s.answers.clone();
    let mut original = AppEngine::new();
    original.start(&s).unwrap();
    // One turn of the loop: a visit started, its script passed, routed on.
    for step in &s.steps[..3] {
        original.feed(&step.feed, &answers).unwrap();
    }
    let mut copy = original.copy().unwrap().expect("a copy");
    let then = original.seen().unwrap();
    let rows = dump(&original.db().unwrap());
    assert_eq!(dump(&copy.db().unwrap()), rows, "the same rows");
    assert_eq!(copy.seen().unwrap(), then);
    for step in &s.steps[3..9] {
        original.feed(&step.feed, &answers).unwrap();
    }
    let moved = original.seen().unwrap();
    let moved_rows = dump(&original.db().unwrap());
    assert_ne!(moved, then, "the original went on");
    assert_eq!(copy.seen().unwrap(), then, "the copy stayed");
    assert_eq!(dump(&copy.db().unwrap()), rows, "the copy's rows stayed");
    for step in &s.steps[3..6] {
        copy.feed(&step.feed, &answers).unwrap();
    }
    assert_ne!(copy.seen().unwrap(), then, "the copy went on");
    assert_eq!(original.seen().unwrap(), moved, "the original stayed");
    assert_eq!(dump(&original.db().unwrap()), moved_rows, "its rows stayed");
}
