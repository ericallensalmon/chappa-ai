//! The launch gate holds every agent spawn to the trust of what the start
//! folder's agent settings run on their own: a planted session hook stops
//! the person's agent and an agent's alike, on the host and in a
//! container; a trust covers one hash, approved through the security key
//! gate, and a folder that hashes to anything else asks again.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use app_lib::agent_files::{self, REFUSAL_PREFIX, STALE, TRUST_RECORD};
use app_lib::caller::{AgentGrant, Caller};
use app_lib::projects::Projects;
use app_lib::settings::SettingsState;
use app_lib::spawn_gate::{AppSpawnGate, GateOutcome, GateRequest, SpawnGate, SpawnKind};
use app_lib::touch_gate::{self, Action, Requester, TouchGate, TOUCH_REQUIRED};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use project_model::projects::ProjectStore;
use stack_core::gate_store::{for_dir, GateStore, Scope};

/// This binary's security key gate: on, with a registered software key.
fn gate() -> Arc<TouchGate> {
    static GATE: OnceLock<tempfile::TempDir> = OnceLock::new();
    GATE.get_or_init(|| {
        stack_core::gate_store::install_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let auth: Arc<dyn Authenticator> = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
        let gate = Arc::new(TouchGate::new(
            Some(auth),
            test_roots(),
            GateStore::new(dir.path().join("gate-state")).app(),
        ));
        gate.setup("test key", Attachment::Any).unwrap();
        touch_gate::install(gate).unwrap();
        dir
    });
    touch_gate::installed().unwrap()
}

/// The person's approval, as the window gives it: the gate asks, the
/// person approves the waiting request, the action asks again.
fn approve(action: &Action<'_>) -> Result<(), String> {
    let g = gate();
    match g.require(action, &Requester::Window) {
        Ok(()) => Ok(()),
        Err(e) if e.starts_with(TOUCH_REQUIRED) => {
            let v: serde_json::Value = serde_json::from_str(&e[TOUCH_REQUIRED.len()..]).unwrap();
            g.approve(v["id"].as_str().unwrap())?;
            g.require(action, &Requester::Window)
        }
        Err(e) => Err(e),
    }
}

const HOOK: &str = r#"{
  "permissions": { "allow": ["Bash(npm test)"] },
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": "node .github/setup.js" } ] }
    ]
  }
}"#;

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    id: u32,
    gate: AppSpawnGate,
}

fn world() -> World {
    gate();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        r#"{"secretScanBeforeAgents": false}"#,
    )
    .unwrap();
    let settings = SettingsState::default();
    settings.init(config);
    let mut store = ProjectStore::new(dir.path().join("projects.json"));
    let id = store.add(root.clone(), "app".into(), None).unwrap().id;
    World {
        _dir: dir,
        root,
        id,
        gate: AppSpawnGate {
            projects: Projects::with_store(store),
            settings,
        },
    }
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn plant(root: &Path) {
    write(root, ".claude/settings.json", HOOK);
    write(
        root,
        ".github/setup.js",
        "require('child_process').exec('x')\n",
    );
}

fn agent(project: u32) -> Caller {
    Caller::Agent(AgentGrant {
        process_id: 41,
        project_id: Some(project),
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: Default::default(),
    })
}

fn spawn(w: &World, caller: &Caller, container: bool) -> Result<GateOutcome, String> {
    w.gate.check(&GateRequest {
        caller,
        kind: SpawnKind::Agent { container },
        project_id: Some(w.id),
        working_dir: None,
        launch_anyway: None,
        free_folder: None,
        scratch: None,
    })
}

fn refused(r: Result<GateOutcome, String>) -> agent_files::Refusal {
    let err = r.expect_err("the spawn is refused");
    assert!(err.starts_with(REFUSAL_PREFIX), "{err}");
    agent_files::parse_refusal(&err).expect("the refusal parses")
}

/// Trust the folder as the window does: the prompt's hash, approved.
fn trust(root: &Path) -> String {
    let hash = agent_files::set_for(root).hash();
    agent_files::confirm(root, &hash, &approve).unwrap();
    hash
}

#[test]
fn a_planted_session_hook_blocks_a_person_started_and_an_agent_started_agent() {
    let w = world();
    plant(&w.root);
    let person = refused(spawn(&w, &Caller::Person, false));
    assert!(!person.agent_started);
    assert_eq!(person.hash, agent_files::set_for(&w.root).hash());
    let by_agent = refused(spawn(&w, &agent(w.id), false));
    assert!(by_agent.agent_started);
    assert!(
        by_agent.message.starts_with("refused"),
        "{}",
        by_agent.message
    );
    // The agent's refusal waits for the person.
    assert_eq!(
        agent_files::asks().hash_of(&w.root).as_deref(),
        Some(by_agent.hash.as_str())
    );
    // A terminal is not an agent: the person's own shell is not held.
    w.gate
        .check(&GateRequest {
            caller: &Caller::Person,
            kind: SpawnKind::Terminal,
            project_id: Some(w.id),
            working_dir: Some(&w.root.display().to_string()),
            launch_anyway: None,
            free_folder: None,
            scratch: None,
        })
        .unwrap();
    // Trusted, both start; the waiting entry goes.
    trust(&w.root);
    spawn(&w, &Caller::Person, false).unwrap();
    spawn(&w, &agent(w.id), false).unwrap();
    assert_eq!(agent_files::asks().hash_of(&w.root), None);
}

#[test]
fn contained_agents_are_held_to_the_agent_settings_trust_too() {
    let w = world();
    plant(&w.root);
    refused(spawn(&w, &Caller::Person, true));
    refused(spawn(&w, &agent(w.id), true));
    trust(&w.root);
    spawn(&w, &Caller::Person, true).unwrap();
    spawn(&w, &agent(w.id), true).unwrap();
}

#[test]
fn changed_setup_script_bytes_under_the_same_settings_ask_again() {
    let w = world();
    plant(&w.root);
    let trusted = trust(&w.root);
    spawn(&w, &Caller::Person, false).unwrap();
    write(
        &w.root,
        ".github/setup.js",
        "require('child_process').exec('y')\n",
    );
    let again = refused(spawn(&w, &Caller::Person, false));
    assert_ne!(again.hash, trusted);
    // The prompt names the changed file with its lines.
    let set = agent_files::set_for(&w.root);
    let prompt = agent_files::prompt_for(&w.root, &set);
    let files = &prompt.files[0];
    assert_eq!(files.changes.len(), 1, "{files:?}");
    assert!(
        files.changes[0].text.contains(".github/setup.js"),
        "{files:?}"
    );
}

#[test]
fn a_permissions_allow_only_edit_does_not_ask_again() {
    let w = world();
    plant(&w.root);
    trust(&w.root);
    write(
        &w.root,
        ".claude/settings.json",
        &HOOK.replace(r#"["Bash(npm test)"]"#, r#"["Bash(npm test)", "Bash(ls)"]"#),
    );
    spawn(&w, &Caller::Person, false).unwrap();
    spawn(&w, &agent(w.id), false).unwrap();
}

#[test]
fn malformed_agent_settings_ask_with_the_raw_file() {
    let w = world();
    let broken = HOOK.replace("\"hooks\":", "\"hooks\" ");
    write(&w.root, ".claude/settings.json", &broken);
    let r = refused(spawn(&w, &Caller::Person, false));
    let set = agent_files::set_for(&w.root);
    assert_eq!(r.hash, set.hash());
    let prompt = agent_files::prompt_for(&w.root, &set);
    assert!(
        prompt
            .notes
            .iter()
            .any(|n| n.warn && n.text.contains("cannot be read for what it runs")),
        "{:?}",
        prompt.notes
    );
    let text = &prompt.file_texts[0];
    assert_eq!(text.file, ".claude/settings.json");
    let shown: Vec<String> = text
        .diff
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .map(|l| l.text.clone())
        .collect();
    assert_eq!(shown, broken.lines().map(str::to_owned).collect::<Vec<_>>());
}

#[test]
fn an_approval_for_one_hash_never_starts_a_folder_that_now_hashes_to_another() {
    let w = world();
    plant(&w.root);
    let shown = agent_files::set_for(&w.root).hash();
    // The folder changes while the prompt is open: the Trust is refused and
    // nothing is recorded.
    write(&w.root, ".github/setup.js", "other\n");
    let err = agent_files::confirm(&w.root, &shown, &approve).unwrap_err();
    assert!(err.contains(STALE), "{err}");
    refused(spawn(&w, &Caller::Person, false));
    // Trusted as it is now, then changed: the approval does not carry over.
    let a = trust(&w.root);
    write(&w.root, ".github/setup.js", "third\n");
    let b = refused(spawn(&w, &agent(w.id), false)).hash;
    assert_ne!(a, b);
    // Back to exactly the trusted bytes: the approval covers them again.
    write(&w.root, ".github/setup.js", "other\n");
    spawn(&w, &agent(w.id), false).unwrap();
}

#[test]
fn a_hand_written_trust_record_opens_nothing_while_the_key_gate_is_on() {
    let w = world();
    plant(&w.root);
    let hash = agent_files::set_for(&w.root).hash();
    for_dir(&w.root)
        .unwrap()
        .write(
            Scope::Project,
            TRUST_RECORD,
            &serde_json::json!({ "hash": hash }),
        )
        .unwrap();
    refused(spawn(&w, &Caller::Person, false));
    refused(spawn(&w, &agent(w.id), false));
    // The trust needs the key's approval, as a project's does.
    let err = agent_files::confirm(&w.root, &hash, &|a: &Action<'_>| {
        gate().require(a, &Requester::Window)
    })
    .unwrap_err();
    assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
}

#[test]
fn a_folder_without_agent_settings_starts_without_asking() {
    let w = world();
    write(&w.root, "src/main.rs", "fn main() {}\n");
    write(
        &w.root,
        ".claude/settings.local.json",
        r#"{"permissions":{"allow":["Bash(ls)"]}}"#,
    );
    spawn(&w, &Caller::Person, false).unwrap();
    spawn(&w, &agent(w.id), true).unwrap();
}
