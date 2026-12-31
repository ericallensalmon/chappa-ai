//! The built-in step that prepares an item's project and worktree, inside
//! the real engine over a real journal, with the project's folder trust
//! checked by the real project registry against a temp project folder.
//! The stack (which creates workspaces and worktrees) is a stand-in that
//! counts what it was asked to do.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::automation_engine::{
    AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, BuiltinScripts, Engine,
    NoLimits, Parts, RunAction, RunDto, RunPlace, ScriptOutcome, StartRun,
};
use app_lib::automation_project::{
    prepare, Added, ItemWorkspaces, ProjectStep, StackRef, Workspace, Worktree,
};
use app_lib::automation_runs::ItemRef;
use app_lib::coordination::Coordination;
use app_lib::projects::Projects;
use app_lib::sources::CallActor;
use app_lib::stack_trust::trust_hash_on_disk;
use automation::facts::{FactValue, Facts};
use automation::model::Trigger;
use project_model::projects::ProjectStore;
use project_model::yml::CHAPPA_YML_NAME;

const PREPARE: &str = r#"
label: Prepare and plan
entry: [{ on: work-item, at: project }]
steps:
  project:
    kind: script
    run: builtin:ensure-project-and-worktree
    next: [{ otherwise: plan }]
  plan:
    kind: agent
    role: planner
    next: [{ otherwise: done }]
"#;

const PLANNER_TOOL: u32 = 5;

const PROJECT_FILE: &str = "processes:\n  web:\n    command: npm run dev\n    auto_start: false\n";

struct Approve;

impl Approvals for Approve {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        let a = automation::parse_automation(PREPARE).unwrap();
        Ok(Approved {
            id: id.to_owned(),
            hash: automation::content_hash(&a),
            bytes: PREPARE.as_bytes().to_vec(),
            automation: a,
            roles: BTreeMap::from([("planner".to_owned(), PLANNER_TOOL)]),
            tools: BTreeMap::new(),
        })
    }
}

/// Launches nothing real; keeps where each launch was to start.
#[derive(Default)]
struct Agents {
    launches: Mutex<Vec<(Option<u32>, Option<String>)>>,
    rows: Mutex<HashMap<u32, bool>>,
}

impl AgentLauncher for Agents {
    fn launch(&self, launch: &AgentLaunch) -> Result<AgentBinding, String> {
        let mut launches = self.launches.lock().unwrap();
        launches.push((launch.project_id, launch.working_dir.clone()));
        let pid = launches.len() as u32;
        self.rows.lock().unwrap().insert(pid, true);
        Ok(AgentBinding {
            process_id: pid,
            uuid: format!("row-{pid}"),
            record_id: None,
            tool_name: "planner".into(),
        })
    }

    fn row_uuid(&self, pid: u32) -> Option<String> {
        self.rows
            .lock()
            .unwrap()
            .contains_key(&pid)
            .then(|| format!("row-{pid}"))
    }

    fn running(&self, pid: u32) -> bool {
        self.rows
            .lock()
            .unwrap()
            .get(&pid)
            .copied()
            .unwrap_or(false)
    }

    fn stop(&self, pid: u32) {
        if let Some(r) = self.rows.lock().unwrap().get_mut(&pid) {
            *r = false;
        }
    }
}

#[derive(Default)]
struct StackState {
    workspace: Option<Workspace>,
    starts: usize,
    /// Who each Start work and Add said it was, in order.
    actors: Vec<CallActor>,
    adds: usize,
}

/// A stack whose project is a real one: its trust is the registry's.
struct Stack {
    projects: Projects,
    project_id: u32,
    root: PathBuf,
    state: Mutex<StackState>,
}

impl Stack {
    fn counts(&self) -> (usize, usize) {
        let s = self.state.lock().unwrap();
        (s.starts, s.adds)
    }

    fn worktree(&self) -> String {
        self.root.join(".work/W-1/src/api").display().to_string()
    }
}

impl ItemWorkspaces for Stack {
    fn stacks_for(&self, _: &ItemRef) -> Result<Vec<StackRef>, String> {
        Ok(vec![StackRef {
            source_id: "stack".into(),
            project_id: self.project_id,
            project: "app".into(),
        }])
    }

    fn trust_refusal(&self, stack: &StackRef) -> Option<String> {
        self.projects.content_trust_refusal(stack.project_id)
    }

    fn workspace(&self, _: &StackRef, _: &ItemRef) -> Result<Option<Workspace>, String> {
        Ok(self.state.lock().unwrap().workspace.clone())
    }

    fn start_work(&self, _: &StackRef, _: &ItemRef, actor: &CallActor) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        s.starts += 1;
        s.actors.push(actor.clone());
        s.workspace.get_or_insert_with(|| Workspace {
            worktrees: Vec::new(),
            addable: vec!["api".into()],
        });
        Ok(())
    }

    fn add_repo(
        &self,
        _: &StackRef,
        _: &ItemRef,
        repo: &str,
        actor: &CallActor,
    ) -> Result<Added, String> {
        let path = self.worktree();
        let mut s = self.state.lock().unwrap();
        s.adds += 1;
        s.actors.push(actor.clone());
        let ws = s.workspace.as_mut().ok_or("no workspace")?;
        ws.addable.retain(|r| r != repo);
        ws.worktrees.push(Worktree {
            repo: repo.into(),
            path,
            branch: Some("task/W-1-fix-the-login".into()),
            identity: Some("acme/api".into()),
        });
        Ok(Added::Done)
    }
}

struct Stage {
    _dir: tempfile::TempDir,
    root: PathBuf,
    projects: Projects,
    project_id: u32,
    stack: Arc<Stack>,
    agents: Arc<Agents>,
    engine: Engine,
}

fn stage(trusted: bool) -> Stage {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("app");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(CHAPPA_YML_NAME), PROJECT_FILE).unwrap();
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let project_id = store.add(root.clone(), "app".into(), None).unwrap().id;
    if trusted {
        trust(&mut store, project_id, &root);
    }
    let projects = Projects::with_store(store);
    let stack = Arc::new(Stack {
        projects: projects.clone(),
        project_id,
        root: root.clone(),
        state: Mutex::new(StackState::default()),
    });
    let agents = Arc::new(Agents::default());
    let journal = Coordination::in_memory().unwrap();
    let engine = Engine::default();
    engine
        .install(Parts {
            store: journal.clone(),
            launcher: agents.clone(),
            scripts: Arc::new(ProjectStep {
                store: journal,
                workspaces: stack.clone(),
                other: Arc::new(BuiltinScripts),
            }),
            approvals: Arc::new(Approve),
            admission: Arc::new(NoLimits),
            notify: Arc::new(|| {}),
            retry_backoff_ms: 0,
        })
        .unwrap();
    Stage {
        _dir: dir,
        root,
        projects,
        project_id,
        stack,
        agents,
        engine,
    }
}

fn trust(store: &mut ProjectStore, id: u32, root: &Path) {
    store
        .mark_trusted(id, trust_hash_on_disk(root).unwrap())
        .unwrap();
}

fn item() -> ItemRef {
    ItemRef {
        kind: "work-item".into(),
        source_id: "tracker".into(),
        key: "W-1".into(),
        title: "Fix the login".into(),
        url: None,
        version: None,
    }
}

impl Stage {
    fn start(&self) -> String {
        let mut facts = Facts::new();
        facts.set("item.repo", FactValue::text("acme/api")).unwrap();
        self.engine
            .start_run(StartRun {
                automation_id: "prepare".into(),
                trigger: Trigger::WorkItem,
                item: item(),
                facts,
                linked_run: None,
                from_source: Default::default(),
            })
            .unwrap()
    }

    fn run(&self, id: &str) -> RunDto {
        self.engine.run(id).unwrap()
    }

    /// Move the run until `done` holds of it (the step answers from its
    /// own thread, so this waits for it).
    fn until(&self, id: &str, done: impl Fn(&RunDto) -> bool) -> RunDto {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            while self.engine.step_once().unwrap() {}
            let run = self.run(id);
            if done(&run) {
                return run;
            }
            assert!(
                Instant::now() < deadline,
                "the run did not get there: {run:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn launches(&self) -> Vec<(Option<u32>, Option<String>)> {
        self.agents.launches.lock().unwrap().clone()
    }

    fn continue_gate(&self, id: &str) {
        let run = self.run(id);
        let gate = run.gates.first().expect("an open gate").id.clone();
        self.engine
            .act(id, run.revision, RunAction::Continue { gate })
            .unwrap();
    }
}

fn planning(run: &RunDto) -> bool {
    run.current_step.as_deref() == Some("plan") && run.state == "running"
}

#[test]
fn preparing_an_item_again_creates_nothing_and_lands_in_the_same_worktree() {
    let s = stage(true);
    let id = s.start();
    s.until(&id, |r| planning(r) && !s.launches().is_empty());
    assert_eq!(s.stack.counts(), (1, 1), "one Start work, one Add");
    let first = s.launches();
    assert_eq!(first, vec![(Some(s.project_id), Some(s.stack.worktree()))]);

    // The person sends the run back to the project step: it finds
    // everything there and asks for nothing.
    let run = s.run(&id);
    s.engine.act(&id, run.revision, RunAction::Stop).unwrap();
    let run = s.run(&id);
    s.engine
        .act(
            &id,
            run.revision,
            RunAction::Rerun {
                step: "project".into(),
            },
        )
        .unwrap();
    s.until(&id, |_| s.launches().len() == 2);
    assert_eq!(s.stack.counts(), (1, 1), "nothing created twice");
    assert_eq!(s.launches()[1], first[0], "the same project and worktree");

    // And the step on its own, straight over the prepared item.
    let again = prepare(
        &*s.stack,
        &CallActor::Automation("direct".into()),
        &item(),
        Some("acme/api"),
        &BTreeMap::new(),
    );
    assert_eq!(
        again,
        ScriptOutcome::WorksIn(RunPlace {
            project_id: s.project_id,
            work_dir: s.stack.worktree(),
            branch: Some("task/W-1-fix-the-login".into()),
        })
    );
    assert_eq!(s.stack.counts(), (1, 1));
}

#[test]
fn an_untrusted_project_folder_holds_the_step_in_needs_you_and_asks_nothing_of_its_stack() {
    let s = stage(false);
    let id = s.start();
    let run = s.until(&id, |r| r.state == "waiting-person");
    assert_eq!(run.gates.len(), 1, "{run:?}");
    assert!(!run.gates[0].key);
    assert!(
        run.gates[0].ask.contains("not trusted"),
        "{}",
        run.gates[0].ask
    );
    assert_eq!(s.stack.counts(), (0, 0), "nothing was asked of the stack");
    assert!(s.launches().is_empty(), "no agent started");

    // Continuing without trusting it asks again; nothing moves.
    s.continue_gate(&id);
    let run = s.until(&id, |r| r.state == "waiting-person" && r.gates.len() == 1);
    assert!(run.gates[0].ask.contains("not trusted"));
    assert_eq!(s.stack.counts(), (0, 0));

    // Once the person trusts the folder (the trust prompt's record), the
    // same visit runs again and goes on.
    s.projects
        .store_access(|store| trust(store, s.project_id, &s.root))
        .unwrap();
    s.continue_gate(&id);
    s.until(&id, |r| planning(r) && !s.launches().is_empty());
    assert_eq!(s.stack.counts(), (1, 1));
    assert_eq!(
        s.launches(),
        vec![(Some(s.project_id), Some(s.stack.worktree()))]
    );
}

#[test]
fn a_trusted_project_folder_goes_on_to_its_workspace_without_asking() {
    // The negative control of the untrusted case: the same project,
    // trusted, never waits.
    let s = stage(true);
    let id = s.start();
    let run = s.until(&id, |r| planning(r) && !s.launches().is_empty());
    assert!(run.gates.is_empty(), "{run:?}");
    assert_eq!(s.stack.counts(), (1, 1));
}

#[test]
fn a_project_folder_changed_after_it_was_trusted_holds_the_step_again() {
    let s = stage(true);
    std::fs::write(
        s.root.join(CHAPPA_YML_NAME),
        format!("{PROJECT_FILE}  worker:\n    command: node worker.js\n    auto_start: false\n"),
    )
    .unwrap();
    let id = s.start();
    let run = s.until(&id, |r| r.state == "waiting-person");
    assert!(run.gates[0].ask.contains("not trusted"), "{run:?}");
    assert_eq!(s.stack.counts(), (0, 0));
}

/// A stack stand-in with fixed answers, for the cases the step must ask
/// the person about.
struct Fixed {
    stacks: Vec<StackRef>,
    workspace: Option<Workspace>,
    add: Added,
}

impl ItemWorkspaces for Fixed {
    fn stacks_for(&self, _: &ItemRef) -> Result<Vec<StackRef>, String> {
        Ok(self.stacks.clone())
    }
    fn trust_refusal(&self, _: &StackRef) -> Option<String> {
        None
    }
    fn workspace(&self, _: &StackRef, _: &ItemRef) -> Result<Option<Workspace>, String> {
        Ok(self.workspace.clone())
    }
    fn start_work(&self, _: &StackRef, _: &ItemRef, _: &CallActor) -> Result<(), String> {
        Err("not here".into())
    }
    fn add_repo(&self, _: &StackRef, _: &ItemRef, _: &str, _: &CallActor) -> Result<Added, String> {
        Ok(self.add.clone())
    }
}

fn bot() -> CallActor {
    CallActor::Automation("run".into())
}

fn stack(name: &str, id: u32) -> StackRef {
    StackRef {
        source_id: format!("stack-{id}"),
        project_id: id,
        project: name.into(),
    }
}

#[test]
fn the_step_asks_the_person_when_it_cannot_tell_where_to_work() {
    let none = BTreeMap::new();
    let ws = Workspace {
        worktrees: Vec::new(),
        addable: vec!["api".into(), "web".into()],
    };
    let ask = |f: &Fixed, values: &BTreeMap<String, String>| match prepare(
        f,
        &bot(),
        &item(),
        None,
        values,
    ) {
        ScriptOutcome::NeedsPerson(a) => a,
        other => panic!("{other:?}"),
    };
    // No project offers one.
    let f = Fixed {
        stacks: Vec::new(),
        workspace: None,
        add: Added::Done,
    };
    assert!(ask(&f, &none).contains("no open project"));
    // Two do: the `project` value picks one.
    let f = Fixed {
        stacks: vec![stack("a", 1), stack("b", 2)],
        workspace: Some(ws.clone()),
        add: Added::NeedsChoice("choose a branch".into()),
    };
    assert!(ask(&f, &none).contains("several projects"));
    let pick_b = BTreeMap::from([("project".to_owned(), "b".to_owned())]);
    // Two repositories: the `repo` value picks one.
    assert!(ask(&f, &pick_b).contains("several repositories"));
    let pick_web = BTreeMap::from([
        ("project".to_owned(), "b".to_owned()),
        ("repo".to_owned(), "web".to_owned()),
    ]);
    // Several branches: the person chooses on the row.
    assert_eq!(ask(&f, &pick_web), "choose a branch");
    // A repository the stack does not have is not asked about again.
    let pick_nope = BTreeMap::from([
        ("project".to_owned(), "b".to_owned()),
        ("repo".to_owned(), "nope".to_owned()),
    ]);
    assert!(matches!(
        prepare(&f, &bot(), &item(), None, &pick_nope),
        ScriptOutcome::Unavailable(_)
    ));
}

#[test]
fn the_stack_is_asked_as_the_automation_run_never_as_the_person() {
    let s = stage(true);
    let id = s.start();
    s.until(&id, |r| planning(r) && !s.launches().is_empty());
    // Start work and Add, each told it was this run.
    let seen = s.stack.state.lock().unwrap().actors.clone();
    let me = CallActor::Automation(id.clone());
    assert_eq!(seen, vec![me.clone(), me.clone()]);
    assert!(seen.iter().all(|a| !matches!(a, CallActor::Human(_))));
    assert_eq!(me.header_value(), format!("automation:{id}"));
    // And the run's audit holds each call, before and after, as the run,
    // on the step that made it.
    let audit = s.engine.audit_of(&id).unwrap();
    let calls: Vec<_> = audit
        .iter()
        .filter(|(action, _, _)| action.starts_with("stack-call"))
        .collect();
    assert_eq!(calls.len(), 4, "{audit:?}");
    for (_, actor, step) in calls {
        assert_eq!(actor, &format!("automation:{id}"));
        assert_eq!(step.as_deref(), Some("project"));
    }
}
