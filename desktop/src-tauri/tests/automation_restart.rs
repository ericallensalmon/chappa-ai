//! An agent the engine launched and never bound to its visit: the app went
//! away between the launch and the write of its binding. Starting again
//! finds the agent by the identity written on the visit before the launch,
//! stops it, and only then tries the visit again with an agent of its own.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app_lib::automation_engine::{
    AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, Engine, Hooks, NoLimits, Parts,
    ScriptDone, ScriptJob, ScriptRunner, StartRun,
};
use app_lib::automation_runs::ItemRef;
use app_lib::coordination::Coordination;
use automation::facts::Facts;
use automation::machine::{VisitState, INTERRUPTED};
use automation::model::Trigger;

const ONE_AGENT: &str = r#"
label: One agent
entry: [{ on: work-item, at: work }]
steps:
  work:
    kind: agent
    role: worker
    next: [{ otherwise: done }]
"#;

const WORKER_TOOL: u32 = 8;

/// What happened to the agents, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Launched(u32, String),
    Stopped(u32),
}

#[derive(Default)]
struct Agents {
    /// handle -> (uuid it was launched under, running)
    rows: Mutex<BTreeMap<u32, (String, bool)>>,
    log: Mutex<Vec<Seen>>,
}

impl AgentLauncher for Agents {
    fn launch(&self, launch: &AgentLaunch) -> Result<AgentBinding, String> {
        let mut rows = self.rows.lock().unwrap();
        let pid = 100 + rows.len() as u32 + 1;
        rows.insert(pid, (launch.uuid.clone(), true));
        self.log
            .lock()
            .unwrap()
            .push(Seen::Launched(pid, launch.uuid.clone()));
        Ok(AgentBinding {
            process_id: pid,
            uuid: launch.uuid.clone(),
            record_id: None,
            tool_name: "fake".into(),
        })
    }

    fn row_uuid(&self, pid: u32) -> Option<String> {
        self.rows.lock().unwrap().get(&pid).map(|r| r.0.clone())
    }

    fn running(&self, pid: u32) -> bool {
        self.rows.lock().unwrap().get(&pid).is_some_and(|r| r.1)
    }

    fn stop(&self, pid: u32) {
        if let Some(r) = self.rows.lock().unwrap().get_mut(&pid) {
            r.1 = false;
        }
        self.log.lock().unwrap().push(Seen::Stopped(pid));
    }

    fn running_uuid(&self, uuid: &str) -> Option<u32> {
        self.rows
            .lock()
            .unwrap()
            .iter()
            .find(|(_, r)| r.0 == uuid && r.1)
            .map(|(pid, _)| *pid)
    }
}

struct NoScripts;

impl ScriptRunner for NoScripts {
    fn run(&self, _: ScriptJob, _: ScriptDone) {}
}

struct Approving;

impl Approvals for Approving {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        let automation = automation::parse_automation(ONE_AGENT).map_err(|e| e.to_string())?;
        Ok(Approved {
            id: id.to_owned(),
            hash: automation::content_hash(&automation),
            bytes: ONE_AGENT.as_bytes().to_vec(),
            automation,
            roles: BTreeMap::from([("worker".to_owned(), WORKER_TOOL)]),
            tools: BTreeMap::new(),
        })
    }
}

fn engine(store: &Coordination, agents: &Arc<Agents>, hooks: Hooks) -> Engine {
    let engine = Engine::default();
    engine
        .install_with(
            Parts {
                store: store.clone(),
                launcher: agents.clone(),
                scripts: Arc::new(NoScripts),
                approvals: Arc::new(Approving),
                admission: Arc::new(NoLimits),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            },
            hooks,
        )
        .unwrap();
    engine
}

#[test]
fn an_agent_launched_but_never_bound_is_stopped_before_its_visit_is_tried_again() {
    let store = Coordination::in_memory().unwrap();
    let agents = Arc::new(Agents::default());
    // The app goes away at the first point after the launcher answered:
    // the agent runs, and its binding is never written.
    let watched = Arc::clone(&agents);
    let first = engine(
        &store,
        &agents,
        Hooks {
            crash: Some(Arc::new(move || !watched.log.lock().unwrap().is_empty())),
            ..Hooks::default()
        },
    );
    let id = first
        .start_run(StartRun {
            automation_id: "one-agent".into(),
            trigger: Trigger::WorkItem,
            item: ItemRef {
                kind: "work-item".into(),
                source_id: "tracker".into(),
                key: "W-1".into(),
                title: "Fix the login".into(),
                url: None,
                version: Some("v1".into()),
            },
            facts: Facts::new(),
            linked_run: None,
            from_source: Default::default(),
        })
        .unwrap();
    assert!(first.step_once().is_err(), "the app went away mid-launch");
    let j = first.journal(&id).unwrap();
    let v = &j.visits[0];
    assert_eq!(v.state, VisitState::Started);
    assert_eq!(v.binding, None, "the binding was never written");
    let (pid, uuid) = match agents.log.lock().unwrap().as_slice() {
        [Seen::Launched(pid, uuid)] => (*pid, uuid.clone()),
        other => panic!("{other:?}"),
    };
    assert_eq!(v.launched_as.as_deref(), Some(uuid.as_str()));
    assert!(agents.running(pid));
    drop(first);

    // The app starts again: the orphan is found by its identity and
    // stopped; the visit is interrupted and tried again.
    let second = engine(&store, &agents, Hooks::default());
    assert!(!agents.running(pid), "the orphan is stopped");
    let j = second.journal(&id).unwrap();
    assert_eq!(j.visits[0].state, VisitState::Failed);
    assert_eq!(j.visits[0].error.as_deref(), Some(INTERRUPTED));
    assert_eq!(j.visits[1].state, VisitState::Pending);
    assert_eq!(j.visits[1].attempt, 2);
    assert!(second.step_once().unwrap());
    let log = agents.log.lock().unwrap().clone();
    assert_eq!(log.len(), 3, "{log:?}");
    assert_eq!(log[1], Seen::Stopped(pid), "stopped before the retry");
    let Seen::Launched(again, other) = &log[2] else {
        panic!("{log:?}");
    };
    assert_ne!(*again, pid);
    assert_ne!(
        *other, uuid,
        "the retry launches under an identity of its own"
    );
    let j = second.journal(&id).unwrap();
    assert_eq!(
        j.visits[1].binding.as_ref().map(|b| b.process_id),
        Some(*again)
    );
}
