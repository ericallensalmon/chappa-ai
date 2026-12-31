//! Approving an automation with the security key, with the real gate
//! (software authenticator): an automation starts nothing until the person
//! approves exactly the document the screen was drawn from, any change asks
//! again, a hand-written record counts for nothing, and an agent's proposal
//! never activates itself.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use app_lib::agent_tools::{AgentTool, AgentToolsState, ToolType};
use app_lib::automation_approval::{
    self as aa, Gate, Proposals, Proposer, Refusal, Standing, State, Store, APPROVALS_FILE,
};
use app_lib::control_http::{self, ControlState};
use app_lib::touch_gate::{Action, TouchGate, TOUCH_REQUIRED};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::ActionKind;
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::{json, Value};
use stack_core::gate_store::GateStore;

fn gate(dir: &Path) -> Arc<TouchGate> {
    let auth: Arc<dyn Authenticator> = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let gate = Arc::new(
        TouchGate::new(
            Some(auth),
            test_roots(),
            GateStore::new(dir.join("gate")).app(),
        )
        .with_admin_policy(Box::new(|| false)),
    );
    gate.setup("test key", Attachment::Any).unwrap();
    gate
}

fn request(err: &str) -> Value {
    serde_json::from_str(
        err.strip_prefix(TOUCH_REQUIRED)
            .unwrap_or_else(|| panic!("not a key request: {err}")),
    )
    .unwrap()
}

const SHIP: &str = r#"
automations:
  ship:
    label: Take a work item to a pull request
    entry: [{ on: manual, at: plan }]
    steps:
      plan:
        kind: agent
        role: planner
        prompt: Plan the change.
        next: [{ otherwise: build }]
      build:
        kind: script
        run: builtin:open-pr
        next: [{ otherwise: done }]
"#;

/// One automation as a proposal sends it: no `automations:` wrapper.
const PROPOSED: &str = r#"
label: Review what asks for me
entry: [{ on: pr, at: review }]
steps:
  review:
    kind: agent
    role: planner
    prompt: Review it.
    next: [{ otherwise: done }]
"#;

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    tools: AgentToolsState,
    gate: Arc<TouchGate>,
    store: Store,
}

/// A store holding `ship` with its role mapped to a saved tool, a gate set
/// up, and nothing approved.
fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("automation");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("ship.yml"), SHIP).unwrap();
    let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
    let mut planner = AgentTool::template(ToolType::Custom);
    planner.name = "planner".into();
    planner.program = "agent".into();
    planner.args = vec!["--plan".into()];
    let planner = tools.upsert(planner).unwrap();
    let store = Store::new(root.clone());
    store.set_role("planner", Some(planner.id)).unwrap();
    let gate = gate(dir.path());
    Fx {
        root,
        tools,
        gate,
        store,
        _dir: dir,
    }
}

impl Fx {
    fn saved(&self) -> Vec<AgentTool> {
        self.tools.list()
    }

    fn shown(&self, id: &str) -> String {
        self.store
            .review(id, &self.saved(), &*self.gate)
            .unwrap()
            .shown
            .hash
    }

    fn approve_as(&self, id: &str, shown: &str, gate: &dyn Gate) -> Result<(), String> {
        let tools = self.tools.clone();
        self.store.approve(id, shown, &|| tools.list(), gate)
    }

    /// Approve with the key: the first answer asks for it, the person
    /// touches, the second goes through.
    fn approve(&self, id: &str, shown: &str) -> Result<(), String> {
        match self.approve_as(id, shown, &*self.gate) {
            Err(e) if e.starts_with(TOUCH_REQUIRED) => {
                self.gate
                    .approve(request(&e)["id"].as_str().unwrap())
                    .unwrap();
                self.approve_as(id, shown, &*self.gate)
            }
            other => other,
        }
    }

    fn approved(&self, id: &str) -> bool {
        self.store.approved(id, &self.saved(), &*self.gate).is_ok()
    }

    fn edit(&self, from: &str, to: &str) {
        let path = self.root.join("ship.yml");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(from));
        std::fs::write(path, text.replace(from, to)).unwrap();
    }
}

/// Nothing an automation could start counts as approved until the key
/// approved its document; then exactly that one is.
#[test]
fn an_unapproved_automation_starts_no_automation_run() {
    let f = fx();
    let err = f.store.approved("ship", &f.saved(), &*f.gate).unwrap_err();
    assert!(err.contains("not approved"), "{err}");
    assert_eq!(
        f.store.list(&f.saved(), &*f.gate)[0].standing,
        Standing::New
    );

    let shown = f.shown("ship");
    let err = f.approve_as("ship", &shown, &*f.gate).unwrap_err();
    let req = request(&err);
    assert_eq!(req["kind"], "automation-activate", "{req}");
    assert_eq!(req["target"], "automation ship", "{req}");
    assert!(!f.approved("ship"), "asking for the key approves nothing");

    // Negative control: with the key, it is approved, as approved.
    f.approve("ship", &shown).unwrap();
    let ok = f.store.approved("ship", &f.saved(), &*f.gate).unwrap();
    assert_eq!(ok.hash, shown);
    assert_eq!(ok.roles.len(), 1);
    assert_eq!(
        f.store.list(&f.saved(), &*f.gate)[0].standing,
        Standing::Approved
    );
}

/// A definition edited by hand is a new document; an approval record
/// written by hand has no signature behind it.
#[test]
fn a_store_entry_edited_by_hand_does_not_count_as_approved() {
    let f = fx();
    f.approve("ship", &f.shown("ship")).unwrap();
    assert!(f.approved("ship"), "negative control: approved as it was");

    f.edit("builtin:open-pr", "builtin:push-main");
    assert!(!f.approved("ship"), "an edited definition asks again");
    assert_eq!(
        f.store.list(&f.saved(), &*f.gate)[0].standing,
        Standing::Changed
    );

    // A record forged for the edited document: the right hash and bytes,
    // but no grant from the key.
    let doc = f.store.resolved("ship", &f.saved()).unwrap().document;
    let forged = json!({"ship": {"hash": doc.hash, "bytes": doc.bytes}});
    std::fs::write(f.root.join(APPROVALS_FILE), forged.to_string()).unwrap();
    assert!(
        !f.approved("ship"),
        "a hand-written record counts for nothing"
    );
    assert!(!f
        .gate
        .granted(ActionKind::AutomationActivate, "automation ship", &doc.hash));
}

/// A gate that is off (or turned off by an administrator): every grant
/// counts, so the approval record alone decides.
struct GateOff;

impl Gate for GateOff {
    fn granted(&self, _: ActionKind, _: &str, _: &str) -> bool {
        true
    }
    fn require(&self, _: &Action<'_>) -> Result<(), String> {
        Ok(())
    }
    fn forget(&self, _: ActionKind, _: &str, _: &str) {}
}

/// With nothing signed to check, the record must still be the document the
/// store resolves to now: an edited definition asks again.
#[test]
fn with_the_gate_off_an_edited_definition_still_asks_again() {
    let f = fx();
    f.approve_as("ship", &f.shown("ship"), &GateOff).unwrap();
    let approved = |f: &Fx| f.store.approved("ship", &f.saved(), &GateOff).is_ok();
    assert!(approved(&f), "negative control: approved as it was");
    f.edit("Plan the change.", "Plan the change!");
    assert!(
        !approved(&f),
        "an edited definition is not the approved one"
    );
}

#[test]
fn changing_one_prompt_character_invalidates_the_approval() {
    let f = fx();
    f.approve("ship", &f.shown("ship")).unwrap();
    // Negative control: the unchanged automation stays approved, also when
    // its file is reformatted.
    f.edit(
        "next: [{ otherwise: build }]",
        "next:\n          - otherwise: build",
    );
    assert!(f.approved("ship"), "a reformat is the same definition");

    f.edit("Plan the change.", "Plan the change!");
    assert!(!f.approved("ship"));
    f.edit("Plan the change!", "Plan the change.");
    assert!(f.approved("ship"), "back to exactly what was approved");
}

/// What a role resolves to is part of what was approved.
#[test]
fn a_role_mapped_to_another_tool_or_to_none_asks_again() {
    let f = fx();
    f.approve("ship", &f.shown("ship")).unwrap();
    let mut other = AgentTool::template(ToolType::Custom);
    other.name = "other".into();
    other.program = "other".into();
    let other = f.tools.upsert(other).unwrap();
    let first = f.store.roles()["planner"];
    f.store.set_role("planner", Some(other.id)).unwrap();
    assert!(!f.approved("ship"));
    f.store.set_role("planner", Some(first)).unwrap();
    assert!(f.approved("ship"));
    // The tool's own command line is covered too.
    let mut t = f.tools.get(first).unwrap();
    t.args.push("--yolo".into());
    f.tools.upsert(t).unwrap();
    assert!(!f.approved("ship"));

    // An unmapped role cannot be approved at all.
    f.store.set_role("planner", None).unwrap();
    let page = f.store.review("ship", &f.saved(), &*f.gate).unwrap();
    assert!(
        page.problems.iter().any(|p| p.contains("not mapped")),
        "{page:?}"
    );
    let err = f.approve("ship", &page.shown.hash).unwrap_err();
    assert!(err.contains("cannot be approved"), "{err}");
}

/// A gate that changes the stored automation while the person is at the
/// key, as an editor or another program could.
struct ChangesWhileAsking<'a> {
    gate: &'a TouchGate,
    path: PathBuf,
}

impl Gate for ChangesWhileAsking<'_> {
    fn granted(&self, kind: ActionKind, target: &str, hash: &str) -> bool {
        self.gate.granted(kind, target, hash)
    }
    fn require(&self, action: &Action<'_>) -> Result<(), String> {
        let r = Gate::require(self.gate, action);
        let text = std::fs::read_to_string(&self.path).unwrap();
        std::fs::write(&self.path, text.replace("Plan the change.", "Plan it.")).unwrap();
        r
    }
    fn forget(&self, kind: ActionKind, target: &str, hash: &str) {
        self.gate.forget(kind, target, hash)
    }
}

#[test]
fn a_change_after_the_screen_was_rendered_makes_the_approval_refuse() {
    let f = fx();
    let shown = f.shown("ship");
    f.edit("Plan the change.", "Plan the change, then push.");
    let err = f.approve("ship", &shown).unwrap_err();
    assert!(err.contains("review it again"), "{err}");
    assert!(!f.approved("ship"));

    // Changed while the key was being asked: refused after the touch too.
    f.edit("Plan the change, then push.", "Plan the change.");
    let shown = f.shown("ship");
    let sneaky = ChangesWhileAsking {
        gate: &f.gate,
        path: f.root.join("ship.yml"),
    };
    let err = f.approve_as("ship", &shown, &sneaky).unwrap_err();
    f.gate
        .approve(request(&err)["id"].as_str().unwrap())
        .unwrap();
    f.edit("Plan it.", "Plan the change.");
    let err = f.approve_as("ship", &shown, &sneaky).unwrap_err();
    assert!(err.contains("review it again"), "{err}");
    assert!(!f.approved("ship"));

    // Negative control: nothing changes, and it succeeds.
    f.edit("Plan it.", "Plan the change.");
    f.approve("ship", &f.shown("ship")).unwrap();
    assert!(f.approved("ship"));
}

/// A change review hands the previously approved document beside the new
/// one, each with the hash the window checks.
#[test]
fn the_review_of_a_change_carries_the_approved_version_and_both_hashes() {
    let f = fx();
    f.approve("ship", &f.shown("ship")).unwrap();
    let page = f.store.review("ship", &f.saved(), &*f.gate).unwrap();
    assert!(page.approved && page.previous.is_none());
    let before = page.shown.clone();
    f.edit("Plan the change.", "Plan the whole change.");
    let page = f.store.review("ship", &f.saved(), &*f.gate).unwrap();
    assert!(!page.approved);
    assert_eq!(page.previous, Some(before.clone()));
    for d in [&page.shown, &before] {
        assert_eq!(d.hash, automation::document_hash(d.bytes.as_bytes()));
    }
    // The diagram reads the document itself.
    let v: Value = serde_json::from_str(&page.shown.bytes).unwrap();
    assert_eq!(
        v["automations"]["ship"]["steps"]["plan"]["prompt"],
        "Plan the whole change."
    );
}

fn agent(id: u32) -> Proposer {
    Proposer {
        process_id: Some(id),
        name: format!("agent {id}"),
    }
}

#[test]
fn a_proposal_never_activates_itself_and_is_stored_only_by_the_key() {
    let f = fx();
    let all = Proposals::default();
    let pid = all
        .propose(agent(7), "reviews", PROPOSED, "for your queue", &f.store)
        .unwrap();
    assert!(!f.root.join("reviews.yml").exists(), "nothing is stored");
    assert!(f.store.approved("reviews", &f.saved(), &*f.gate).is_err());
    assert_eq!(all.state_for(&pid, Some(7)), Some(State::Waiting));
    assert_eq!(
        all.state_for(&pid, Some(8)),
        None,
        "only its agent reads it"
    );

    let page = all.review(&pid, &f.store, &f.saved(), &*f.gate).unwrap();
    assert!(page.problems.is_empty(), "{page:?}");
    assert!(page.previous.is_none());
    let shown = page.shown.hash.clone();
    let tools = f.tools.clone();
    let saved = move || tools.list();
    let err = all
        .approve(&pid, &shown, &f.store, &saved, &*f.gate)
        .unwrap_err();
    assert_eq!(request(&err)["kind"], "automation-activate");
    assert!(!f.root.join("reviews.yml").exists(), "not without the key");
    f.gate
        .approve(request(&err)["id"].as_str().unwrap())
        .unwrap();
    all.approve(&pid, &shown, &f.store, &saved, &*f.gate)
        .unwrap();
    assert!(f.root.join("reviews.yml").exists());
    let ok = f.store.approved("reviews", &f.saved(), &*f.gate).unwrap();
    assert_eq!(ok.hash, shown, "what is stored is what was shown");
    assert_eq!(
        all.state_for(&pid, Some(7)),
        Some(State::Approved { hash: shown })
    );
}

#[test]
fn a_proposal_with_errors_or_for_a_shared_file_is_refused_and_one_can_be_declined() {
    let f = fx();
    let all = Proposals::default();
    let broken = PROPOSED.replace("otherwise: done", "otherwise: nowhere");
    assert!(matches!(
        all.propose(agent(1), "reviews", &broken, "", &f.store),
        Err(Refusal::Bad(e)) if e.contains("problems")
    ));
    std::fs::write(
        f.root.join("more.yml"),
        "automations:\n  a:\n    entry: [{ on: manual, at: s }]\n    steps:\n      s:\n        kind: script\n        run: builtin:x\n        next: [{ otherwise: done }]\n  b:\n    entry: [{ on: manual, at: s }]\n    steps:\n      s:\n        kind: script\n        run: builtin:x\n        next: [{ otherwise: done }]\n",
    )
    .unwrap();
    assert!(matches!(
        all.propose(agent(1), "a", PROPOSED, "", &f.store),
        Err(Refusal::Bad(e)) if e.contains("more.yml")
    ));
    let pid = all
        .propose(agent(1), "reviews", PROPOSED, "", &f.store)
        .unwrap();
    all.decline(&pid, "not now").unwrap();
    assert_eq!(
        all.state_for(&pid, Some(1)),
        Some(State::Declined {
            note: Some("not now".into())
        })
    );
    assert!(!f.root.join("reviews.yml").exists());
}

fn call(state: &ControlState, method: &str, url: &str, body: &str) -> (u16, Value) {
    let resp = control_http::dispatch(state, method, url, body);
    let status = resp.status_code().0;
    let mut text = String::new();
    resp.into_reader().read_to_string(&mut text).unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

static INSTALLED: OnceLock<tempfile::TempDir> = OnceLock::new();

/// Agents validate, dry-run and propose through the control surface.
#[test]
fn agents_validate_dry_run_and_propose_through_the_control_surface() {
    let dir = INSTALLED.get_or_init(|| tempfile::tempdir().unwrap());
    aa::install(dir.path(), None);
    let state = ControlState::default();
    let post = |url: &str, body: Value| call(&state, "POST", url, &body.to_string());

    let (status, v) = post("/automations/validate", json!({"definition": PROPOSED}));
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    let broken = PROPOSED.replace("otherwise: done", "otherwise: nowhere");
    let (_, v) = post("/automations/validate", json!({"definition": broken}));
    assert_eq!(v["ok"], false, "{v}");
    let codes: Vec<&str> = v["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["code"].as_str())
        .collect();
    assert!(codes.contains(&"unknown-step"), "{v}");

    let (status, v) = post(
        "/automations/dry_run",
        json!({"definition": PROPOSED, "example": {"on": "pr"}}),
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["path"], json!(["review"]), "{v}");
    assert_eq!(v["end"]["kind"], "done", "{v}");

    let (status, v) = post(
        "/automation_proposals",
        json!({"id": "reviews", "definition": PROPOSED, "reason": "r"}),
    );
    assert_eq!(status, 202, "{v}");
    let pid = v["id"].as_str().unwrap().to_owned();
    assert!(!dir.path().join("automation").join("reviews.yml").exists());
    // The person's token made it; another caller asks the same: it is the
    // person's, so it is found for the person's token only.
    let (status, v) = call(&state, "GET", &format!("/automation_proposals/{pid}"), "");
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["state"], "waiting", "{v}");
    let waiting = aa::proposals().waiting();
    assert!(waiting
        .iter()
        .any(|w| w.id == pid && w.automation_id == "reviews"));
}

// ---- through the engine ----------------------------------------------------------------

/// Agents that start and keep running until they report.
#[derive(Default)]
struct Launched(std::sync::Mutex<Vec<(u32, u32)>>);

impl app_lib::automation_engine::AgentLauncher for Launched {
    fn launch(
        &self,
        launch: &app_lib::automation_engine::AgentLaunch,
    ) -> Result<app_lib::automation_engine::AgentBinding, String> {
        let mut rows = self.0.lock().unwrap();
        let pid = rows.len() as u32 + 1;
        rows.push((pid, launch.tool_id));
        Ok(app_lib::automation_engine::AgentBinding {
            process_id: pid,
            uuid: format!("row-{pid}"),
            record_id: None,
            tool_name: "planner".into(),
        })
    }
    fn row_uuid(&self, pid: u32) -> Option<String> {
        Some(format!("row-{pid}"))
    }
    fn running(&self, _: u32) -> bool {
        true
    }
    fn stop(&self, _: u32) {}
}

/// Scripts that pass, counted.
#[derive(Default)]
struct Ran(std::sync::Mutex<usize>);

impl app_lib::automation_engine::ScriptRunner for Ran {
    fn run(
        &self,
        _: app_lib::automation_engine::ScriptJob,
        done: app_lib::automation_engine::ScriptDone,
    ) {
        *self.0.lock().unwrap() += 1;
        done.finish(app_lib::automation_engine::ScriptOutcome::Done(
            automation::report::Outcome::Pass,
        ));
    }
}

/// The engine asks the store and the key's grants before every visit: an
/// automation approved with the key runs, and one edited after its run
/// started is parked at the next visit, before that visit does anything.
#[test]
fn an_approved_automation_runs_and_one_edited_mid_run_is_parked_at_the_next_visit() {
    use app_lib::automation_approval::EngineApprovals;
    use app_lib::automation_engine::{Approvals, Engine, NoLimits, Parts, StartRun};
    for edited in [false, true] {
        let f = fx();
        let approvals = Arc::new(EngineApprovals::new(
            f.store.clone(),
            f.tools.clone(),
            f.gate.clone(),
        ));
        let err = approvals.approved("ship").unwrap_err();
        assert!(err.contains("not approved"), "{err}");
        f.approve("ship", &f.shown("ship")).unwrap();

        let agents = Arc::new(Launched::default());
        let scripts = Arc::new(Ran::default());
        let engine = Engine::default();
        engine
            .install(Parts {
                store: app_lib::coordination::Coordination::in_memory().unwrap(),
                launcher: agents.clone(),
                scripts: scripts.clone(),
                approvals,
                admission: Arc::new(NoLimits),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            })
            .unwrap();
        let run = engine
            .start_run(StartRun {
                automation_id: "ship".into(),
                trigger: automation::model::Trigger::Manual,
                item: app_lib::automation_runs::ItemRef {
                    kind: "work-item".into(),
                    source_id: "tracker".into(),
                    key: "W-1".into(),
                    title: "Fix the login".into(),
                    url: None,
                    version: None,
                },
                facts: automation::facts::Facts::new(),
                linked_run: None,
                from_source: Default::default(),
            })
            .unwrap();
        while engine.step_once().unwrap() {}
        let planner = f.saved()[0].id;
        assert_eq!(*agents.0.lock().unwrap(), vec![(1, planner)]);

        if edited {
            f.edit("Plan the change.", "Plan the change, then push it.");
        }
        let caller = app_lib::caller::Caller::Agent(app_lib::caller::AgentGrant {
            process_id: 1,
            project_id: None,
            parent_process_id: None,
            tool: Some(planner),
            created_ms: 0,
            boundary: Default::default(),
        });
        engine
            .step_report(&caller, &json!({"summary": "planned"}))
            .unwrap();
        while engine.step_once().unwrap() {}
        let run = engine.run(&run).unwrap();
        if edited {
            assert_eq!(run.state, "parked", "{run:?}");
            let reason = run.reason.unwrap();
            assert!(reason.contains("changed since it was approved"), "{reason}");
            assert_eq!(*scripts.0.lock().unwrap(), 0, "the build step never ran");
        } else {
            // Negative control: unedited, the approval carries it through.
            assert_eq!(run.state, "done", "{run:?}");
            assert_eq!(*scripts.0.lock().unwrap(), 1);
        }
    }
}
