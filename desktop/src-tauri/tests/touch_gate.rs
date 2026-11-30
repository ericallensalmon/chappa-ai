//! The physical-confirmation gate in the app, driven with the software
//! authenticator: who opens the system dialog, what an approval covers,
//! what a hand-written record is worth.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use app_lib::agent_tools::{AgentTool, ToolType};
use app_lib::sources::store::SourceStore;
use app_lib::touch_gate::{self, Action, Mode, Requester, TouchGate, LOCKED, TOUCH_REQUIRED};
use person_gate::authenticator::{Attachment, Authenticator, SecretAnswer};
use person_gate::grant::ActionKind;
use person_gate::local::PassphraseAuthenticator;
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use stack_core::gate_store::GateStore;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    auth: Arc<SoftAuthenticator>,
    gate: Arc<TouchGate>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("gate-state");
    let auth = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let dyn_auth: Arc<dyn Authenticator> = auth.clone();
    let gate = Arc::new(TouchGate::new(
        Some(dyn_auth),
        test_roots(),
        GateStore::new(&root).app(),
    ));
    Fixture {
        _dir: dir,
        root,
        auth,
        gate,
    }
}

fn set_up(f: &Fixture) {
    f.gate.setup("test key", Attachment::Any).unwrap();
    assert!(matches!(f.gate.mode(), Mode::On(_)));
}

fn once(target: &str) -> Action<'_> {
    Action {
        kind: ActionKind::DestructiveStack,
        target,
        content_hash: "plan-1",
        description: "Remove the data volumes",
    }
}

fn pending_id(err: &str) -> String {
    let json = err
        .strip_prefix(TOUCH_REQUIRED)
        .unwrap_or_else(|| panic!("not a touch request: {err}"));
    let v: serde_json::Value = serde_json::from_str(json).unwrap();
    v["id"].as_str().unwrap().to_owned()
}

fn other() -> Requester {
    Requester::Other {
        who: "agent 7 (claude)".into(),
    }
}

/// A request that does not come from the app's window lands in the
/// waiting list and opens no system dialog by itself; the dialog opens
/// only when the person presses Approve on it.
#[test]
fn an_api_requested_gated_action_does_not_call_the_authenticator_until_approve() {
    let f = fixture();
    set_up(&f);
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s = seen.clone();
    f.gate.set_listener(Box::new(move |p| {
        if let Some(p) = p {
            s.lock().unwrap().push(p.description.clone());
        }
    }));
    let calls = f.auth.calls();
    let err = f.gate.require(&once("stack"), &other()).unwrap_err();
    pending_id(&err);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(f.auth.calls(), calls, "no dialog without Approve");
    let listed = f.gate.pending();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].waits_for_approve);
    assert_eq!(listed[0].requester, "agent 7 (claude)");
    assert_eq!(seen.lock().unwrap().as_slice(), ["Remove the data volumes"]);
    // Asking again does not open it either.
    assert!(f.gate.require(&once("stack"), &other()).is_err());
    assert_eq!(f.auth.calls(), calls);
    // Approve: the dialog opens once, and the action goes ahead once.
    let id = pending_id(&f.gate.require(&once("stack"), &other()).unwrap_err());
    assert_eq!(f.gate.pending().len(), 1);
    f.gate.approve(&id).unwrap();
    assert_eq!(f.auth.calls(), calls + 1);
    f.gate.require(&once("stack"), &other()).unwrap();
    assert!(f.gate.require(&once("stack"), &other()).is_err(), "used up");
}

/// An agent holding a token reaches no gated action without the person's
/// assertion, whatever it asks and however often, and an open touch window
/// does not carry it through either.
#[test]
fn a_gated_control_api_call_by_an_agent_token_without_an_assertion_is_refused() {
    let f = fixture();
    set_up(&f);
    for kind in ActionKind::ALL {
        let action = Action {
            kind,
            target: "t",
            content_hash: "h",
            description: "d",
        };
        let err = f.gate.require(&action, &other()).unwrap_err();
        assert!(err.starts_with(TOUCH_REQUIRED), "{kind:?}: {err}");
    }
    // A window opened by the person's own touch covers only the person.
    f.gate.set_settings(5, false).unwrap();
    let id = pending_id(&f.gate.require(&once("a"), &Requester::Window).unwrap_err());
    f.gate.approve(&id).unwrap();
    f.gate.require(&once("a"), &Requester::Window).unwrap();
    f.gate.require(&once("b"), &Requester::Window).unwrap();
    assert!(f.gate.require(&once("c"), &other()).is_err());
}

#[test]
fn a_touch_window_never_covers_changing_the_gate_or_a_kept_decision() {
    let f = fixture();
    set_up(&f);
    f.gate.set_settings(5, false).unwrap();
    let id = pending_id(&f.gate.require(&once("a"), &Requester::Window).unwrap_err());
    f.gate.approve(&id).unwrap();
    assert!(f.gate.status().window_secs_left.is_some());
    for kind in [
        ActionKind::ChangeGate,
        ActionKind::TrustProject,
        ActionKind::ToolArgs,
    ] {
        let action = Action {
            kind,
            target: "t",
            content_hash: "h",
            description: "d",
        };
        assert!(
            f.gate.require(&action, &Requester::Window).is_err(),
            "{kind:?}"
        );
    }
    // Changing the gate itself asks the authenticator again.
    let calls = f.auth.calls();
    f.gate.set_settings(0, false).unwrap();
    assert_eq!(f.auth.calls(), calls + 1);
    assert!(f.gate.status().window_secs_left.is_none());
}

#[test]
fn wiped_gate_state_locks_every_gated_action_and_is_never_off() {
    let f = fixture();
    set_up(&f);
    std::fs::remove_dir_all(&f.root).unwrap();
    assert!(matches!(f.gate.mode(), Mode::SetupRequired(_)));
    assert_eq!(f.gate.status().state, "setup-required");
    for kind in ActionKind::ALL {
        let action = Action {
            kind,
            target: "t",
            content_hash: "h",
            description: "d",
        };
        assert_eq!(
            f.gate.require(&action, &Requester::Window).unwrap_err(),
            LOCKED
        );
        assert!(!f.gate.granted(kind, "t", "h"));
    }
}

#[test]
fn a_kept_approval_is_a_signed_grant_and_a_hand_edited_one_counts_for_nothing() {
    let f = fixture();
    set_up(&f);
    let trust = Action {
        kind: ActionKind::TrustProject,
        target: "/projects/a",
        content_hash: "hash-a",
        description: "Trust a",
    };
    assert!(!f
        .gate
        .granted(ActionKind::TrustProject, "/projects/a", "hash-a"));
    let id = pending_id(&f.gate.require(&trust, &Requester::Window).unwrap_err());
    f.gate.approve(&id).unwrap();
    assert!(f
        .gate
        .granted(ActionKind::TrustProject, "/projects/a", "hash-a"));
    // Asked again for the same content: covered, no dialog.
    let calls = f.auth.calls();
    f.gate.require(&trust, &Requester::Window).unwrap();
    assert_eq!(f.auth.calls(), calls);
    // Other content or another project: not covered.
    assert!(!f
        .gate
        .granted(ActionKind::TrustProject, "/projects/a", "hash-b"));
    assert!(!f
        .gate
        .granted(ActionKind::TrustProject, "/projects/b", "hash-a"));
    // The grant, edited to cover other content and stored exactly where a
    // grant for that content would be, no longer verifies.
    let store = GateStore::new(&f.root).app();
    let scope = stack_core::gate_store::Scope::Project;
    let original = touch_gate::grant_name(ActionKind::TrustProject, "/projects/a", "hash-a");
    let forged = touch_gate::grant_name(ActionKind::TrustProject, "/projects/a", "hash-b");
    let mut value: serde_json::Value = store.read(scope, &original).unwrap().unwrap();
    value["grant"]["contentHash"] = "hash-b".into();
    store.write(scope, &forged, &value).unwrap();
    assert!(!f
        .gate
        .granted(ActionKind::TrustProject, "/projects/a", "hash-b"));
    // A hand-written plain record in the same place opens nothing either.
    store
        .write(scope, &forged, &serde_json::json!({ "allow": true }))
        .unwrap();
    assert!(!f
        .gate
        .granted(ActionKind::TrustProject, "/projects/a", "hash-b"));
    // The original still holds.
    assert!(f
        .gate
        .granted(ActionKind::TrustProject, "/projects/a", "hash-a"));
}

#[test]
fn disabling_waits_out_the_hold_and_cancel_stops_it() {
    let f = fixture();
    set_up(&f);
    let g = f.gate.clone();
    let t = std::thread::spawn(move || g.disable());
    std::thread::sleep(Duration::from_millis(800));
    f.gate.cancel();
    assert_eq!(t.join().unwrap().unwrap_err(), "cancelled");
    assert!(matches!(f.gate.mode(), Mode::On(_)), "nothing changed");
    let started = Instant::now();
    f.gate.disable().unwrap();
    assert!(started.elapsed() >= touch_gate::HOLD);
    let status = f.gate.status();
    assert_eq!(status.state, "off");
    assert!(status.since.is_some());
    // Off: gated actions behave as before, and nothing asks for a touch.
    f.gate.require(&once("s"), &other()).unwrap();
}

#[test]
fn adding_and_removing_keys_needs_a_registered_key() {
    let f = fixture();
    set_up(&f);
    f.gate.add_key("spare", Attachment::Any).unwrap();
    let keys = f.gate.status().keys;
    assert_eq!(keys.len(), 2);
    // A key nobody registered cannot approve the removal.
    f.auth.force_credential(None);
    let stranger = SoftAuthenticator::new(SoftMode::SecurityKey);
    stranger.make_credential(b"{}");
    stranger.force_credential(Some(0));
    let dyn_stranger: Arc<dyn Authenticator> = Arc::new(stranger);
    let rogue = TouchGate::new(
        Some(dyn_stranger),
        test_roots(),
        GateStore::new(&f.root).app(),
    );
    assert!(rogue.remove_key(&keys[0].id).is_err());
    assert_eq!(f.gate.status().keys.len(), 2);
    // The spare removes the first.
    f.auth.force_credential(Some(1));
    f.gate.remove_key(&keys[0].id).unwrap();
    assert_eq!(f.gate.status().keys.len(), 1);
    // The last key is not removed; the gate is turned off instead.
    assert!(f.gate.remove_key(&keys[1].id).is_err());
}

/// The app's release dependency on the gate crate never names the
/// software authenticator; only the tests' dev-dependency does. With the
/// feature in a non-debug build the crate refuses to compile.
#[test]
fn the_test_authenticator_is_absent_from_the_release_feature_set() {
    let manifest = include_str!("../Cargo.toml");
    let section = |name: &str| -> String {
        let start = manifest
            .find(&format!(
                "
[{name}]
"
            ))
            .map(|i| i + name.len() + 3);
        start
            .map(|s| {
                let rest = &manifest[s..];
                rest[..rest
                    .find(
                        "
[",
                    )
                    .unwrap_or(rest.len())]
                    .to_owned()
            })
            .unwrap_or_default()
    };
    let deps = section("dependencies");
    let line = deps
        .lines()
        .find(|l| l.starts_with("person-gate"))
        .expect("the app depends on the gate crate");
    assert!(
        !line.contains("soft-authenticator"),
        "the app's own dependency enables the software authenticator"
    );
    assert!(!section("features").contains("soft-authenticator"));
    assert!(section("dev-dependencies").contains("soft-authenticator"));
    let gate_lib = include_str!("../../person-gate/src/lib.rs");
    assert!(gate_lib.contains(
        "#[cfg(all(feature = \"soft-authenticator\", not(debug_assertions)))]\ncompile_error!"
    ));
}

fn global() -> Arc<SoftAuthenticator> {
    static AUTH: OnceLock<(tempfile::TempDir, Arc<SoftAuthenticator>)> = OnceLock::new();
    AUTH.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let auth = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
        let dyn_auth: Arc<dyn Authenticator> = auth.clone();
        let gate = Arc::new(TouchGate::new(
            Some(dyn_auth),
            test_roots(),
            GateStore::new(dir.path().join("gate-state")).app(),
        ));
        gate.setup("global", Attachment::Any).unwrap();
        touch_gate::install(gate).unwrap();
        (dir, auth)
    })
    .1
    .clone()
}

/// While the gate is on, a plain record written by hand opens nothing: a
/// source trust line, a tool's "any arguments" switch.
#[test]
fn a_hand_written_plain_allow_flag_is_ignored() {
    global();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sources.json");
    std::fs::write(&path, r#"{"trust":{"k":"h1"}}"#).unwrap();
    let store = SourceStore::new(path);
    assert!(!store.is_trusted("k", "h1"));

    let mut tool = AgentTool::template(ToolType::Claude);
    tool.name = "claude".into();
    tool.program = "claude".into();
    tool.agent_args_any = true;
    let extra = vec!["--dangerously-skip-permissions".to_owned()];
    assert!(tool.agent_args_refusal(&extra).is_some());
    tool.agent_args_any = false;
    tool.agent_args_allowed = extra.clone();
    assert!(tool.agent_args_refusal(&extra).is_some());

    // Approved by the person's key, the same setting counts.
    let gate = touch_gate::installed().unwrap();
    let action = Action {
        kind: ActionKind::ToolArgs,
        target: "claude",
        content_hash: &tool.agent_args_hash(),
        description: "args",
    };
    let id = pending_id(&gate.require(&action, &Requester::Window).unwrap_err());
    gate.approve(&id).unwrap();
    assert!(tool.agent_args_refusal(&extra).is_none());
    // A different program behind the same name is not covered.
    tool.program = "other".into();
    assert!(tool.agent_args_refusal(&extra).is_some());
}

/// Answer the next passphrase prompt (after `seen` earlier ones) with
/// `text`; an answer naming another prompt id is refused first.
fn answer_next(
    bridge: Arc<touch_gate::SecretBridge>,
    asked: Arc<std::sync::Mutex<Vec<u64>>>,
    seen: usize,
    text: &'static str,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let id = loop {
            if let Some(id) = asked.lock().unwrap().get(seen).copied() {
                break id;
            }
            assert!(Instant::now() < deadline, "no prompt was shown");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(bridge
            .answer(id + 1, Some(SecretAnswer::Secret(text.into())))
            .is_err());
        bridge
            .answer(id, Some(SecretAnswer::Secret(text.into())))
            .unwrap();
    })
}

/// Where a typed passphrase is the only built-in option, the gate still
/// fails closed until it is set up, takes the passphrase only as the
/// answer to the prompt that is open, and a wrong passphrase approves
/// nothing.
#[test]
fn the_passphrase_gate_locks_until_set_up_and_a_wrong_passphrase_approves_nothing() {
    const PASS: &str = "correct horse battery staple";
    let dir = tempfile::tempdir().unwrap();
    let bridge = Arc::new(touch_gate::SecretBridge::default());
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let asked = asked.clone();
        bridge.set_emitter(Box::new(move |r| {
            if let Some(r) = r {
                asked.lock().unwrap().push(r.id);
            }
        }));
    }
    let auth: Arc<dyn Authenticator> = Arc::new(PassphraseAuthenticator::new(bridge.clone()));
    let gate = TouchGate::new(
        Some(auth),
        test_roots().with_passphrase(true),
        GateStore::new(dir.path().join("gate-state")).app(),
    );
    assert!(matches!(gate.mode(), Mode::SetupRequired(_)));
    assert_eq!(
        gate.require(&once("p"), &Requester::Window).unwrap_err(),
        LOCKED
    );

    let t = answer_next(bridge.clone(), asked.clone(), 0, PASS);
    gate.setup("passphrase", Attachment::Passphrase).unwrap();
    t.join().unwrap();
    assert!(matches!(gate.mode(), Mode::On(_)));

    let id = pending_id(&gate.require(&once("p"), &Requester::Window).unwrap_err());
    let t = answer_next(
        bridge.clone(),
        asked.clone(),
        1,
        "correct horse battery stapler",
    );
    assert!(gate.approve(&id).is_err());
    t.join().unwrap();
    assert!(gate.require(&once("p"), &Requester::Window).is_err());

    let id = pending_id(&gate.require(&once("p"), &Requester::Window).unwrap_err());
    let t = answer_next(bridge.clone(), asked.clone(), 2, PASS);
    gate.approve(&id).unwrap();
    t.join().unwrap();
    gate.require(&once("p"), &Requester::Window).unwrap();
}
