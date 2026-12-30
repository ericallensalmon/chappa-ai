//! The physical-confirmation gate in the app, driven with the software
//! authenticator: who opens the system dialog, what an approval covers,
//! what a hand-written record is worth.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use app_lib::agent_tools::{AgentTool, ToolType};
use app_lib::sources::store::SourceStore;
use app_lib::touch_gate::{
    self, Action, Mode, Requester, TouchGate, LOCKED, NO_AUTHENTICATOR, TOUCH_REQUIRED,
    UNATTESTED_ALLOWED, UNPROTECTED,
};
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::ActionKind;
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
    f.gate.set_settings(5, false, false).unwrap();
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
    f.gate.set_settings(5, false, false).unwrap();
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
    f.gate.set_settings(0, false, false).unwrap();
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
    let gate_lib = include_str!("../../../crates/person-gate/src/lib.rs");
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

fn every_action() -> Vec<Action<'static>> {
    ActionKind::ALL
        .iter()
        .map(|&kind| Action {
            kind,
            target: "t",
            content_hash: "h",
            description: "d",
        })
        .collect()
}

/// A machine with no authenticator (no key at setup, no Secure Enclave,
/// no WebAuthn API) and no administrator's policy stays locked.
#[test]
fn no_authenticator_and_no_policy_locks_every_gated_action() {
    let dir = tempfile::tempdir().unwrap();
    let gate = TouchGate::new(None, test_roots(), GateStore::new(dir.path()).app())
        .with_admin_policy(Box::new(|| false));
    assert!(matches!(gate.mode(), Mode::SetupRequired(_)));
    let status = gate.status();
    assert_eq!(status.state, "setup-required");
    assert_eq!(status.detail.as_deref(), Some(NO_AUTHENTICATOR));
    for action in every_action() {
        assert_eq!(
            gate.require(&action, &Requester::Window).unwrap_err(),
            LOCKED
        );
        assert!(!gate.granted(action.kind, "t", "h"));
    }
    assert!(gate.setup("key", Attachment::Any).is_err());
}

/// What a same-user process can write into the app's own storage never
/// reads as "unprotected" or "off": a hand-written state that says so,
/// unsigned, is setup-required.
#[test]
fn a_hand_written_unprotected_or_off_gate_state_without_the_policy_reads_as_setup_required() {
    let f = fixture();
    let store = GateStore::new(&f.root).app();
    let forged = [
        serde_json::json!({"unprotected": true}),
        serde_json::json!({"version": 1, "entries": [], "unprotected": true}),
        serde_json::json!({"version": 1, "entries": [{
            "body": {"enabled": false, "since": 1, "settings": {"touchWindowMinutes": 0, "requireSecurityKey": false}, "credentials": []},
            "prev": ""
        }]}),
    ];
    for value in forged {
        store
            .write(stack_core::gate_store::Scope::Project, "touch-gate", &value)
            .unwrap();
        assert!(matches!(f.gate.mode(), Mode::SetupRequired(_)), "{value}");
        assert_eq!(
            f.gate.require(&once("p"), &Requester::Window).unwrap_err(),
            LOCKED
        );
    }
}

/// Only the administrator's policy reads as unprotected; it is asked on
/// every read, so it takes effect and ends without a restart.
#[test]
fn the_admin_policy_opens_the_gate_as_unprotected_and_says_so() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let on = Arc::new(AtomicBool::new(true));
    let flag = on.clone();
    let gate = TouchGate::new(None, test_roots(), GateStore::new(dir.path()).app())
        .with_admin_policy(Box::new(move || flag.load(Ordering::SeqCst)));
    assert!(matches!(gate.mode(), Mode::Unprotected));
    let status = gate.status();
    assert_eq!(status.state, "unprotected");
    assert_eq!(status.detail.as_deref(), Some(UNPROTECTED));
    for action in every_action() {
        gate.require(&action, &Requester::Window).unwrap();
    }
    on.store(false, Ordering::SeqCst);
    assert!(matches!(gate.mode(), Mode::SetupRequired(_)));
    assert_eq!(
        gate.require(&once("p"), &Requester::Window).unwrap_err(),
        LOCKED
    );
}

/// What a gated stack-runner call carries is the person's signed grant,
/// handed out only after the gate approved exactly that call: an agent's
/// request yields nothing until the person presses Approve (and then once),
/// an open touch window never carries an agent's request or an
/// acknowledgement, and with the gate off nothing is signed at all.
#[test]
fn an_agent_request_for_a_gated_runner_action_never_yields_a_proof_without_the_persons_approval() {
    let f = fixture();
    set_up(&f);
    let calls = f.auth.calls();
    for _ in 0..3 {
        let err = f
            .gate
            .require_signed(&once("stack"), &other(), false)
            .unwrap_err();
        assert!(err.starts_with(TOUCH_REQUIRED), "{err}");
    }
    assert_eq!(f.auth.calls(), calls, "no dialog, no signature");
    let id = pending_id(
        &f.gate
            .require_signed(&once("stack"), &other(), false)
            .unwrap_err(),
    );
    f.gate.approve(&id).unwrap();
    let (grant, window) = f
        .gate
        .require_signed(&once("stack"), &other(), false)
        .unwrap()
        .expect("signed once approved");
    assert!(!window);
    assert!(grant
        .grant
        .covers(ActionKind::DestructiveStack, "stack", "plan-1"));
    assert_eq!(grant.grant.scope, person_gate::grant::SCOPE_ONCE);
    assert!(grant.grant.expiry.is_some());
    assert!(
        f.gate
            .require_signed(&once("stack"), &other(), false)
            .is_err(),
        "used up"
    );

    // A window the person opened covers the person's own one-off actions,
    // with the touch that opened it; never an agent's, never an
    // acknowledgement.
    f.gate.set_settings(5, false, false).unwrap();
    let id = pending_id(
        &f.gate
            .require_signed(&once("a"), &Requester::Window, false)
            .unwrap_err(),
    );
    f.gate.approve(&id).unwrap();
    f.gate
        .require_signed(&once("a"), &Requester::Window, false)
        .unwrap()
        .unwrap();
    let (_, window) = f
        .gate
        .require_signed(&once("b"), &Requester::Window, false)
        .unwrap()
        .expect("the window covers it");
    assert!(window);
    assert!(f.gate.require_signed(&once("c"), &other(), false).is_err());
    let ack = Action {
        kind: ActionKind::AckDataSafety,
        target: "stack",
        content_hash: "findings-1",
        description: "Acknowledge",
    };
    assert!(f
        .gate
        .require_signed(&ack, &Requester::Window, false)
        .is_err());

    // Off: nothing is signed (the runner then asks for its launch MAC).
    f.gate.disable().unwrap();
    assert!(f
        .gate
        .require_signed(&once("d"), &other(), false)
        .unwrap()
        .is_none());
}

/// A Windows Hello key that comes with self attestation only: refused with
/// its own message unless the administrator's policy allows it; while it
/// counts, Settings says so; once the policy is gone it counts for nothing
/// and the gate reads as not set up again (it is the only key).
#[test]
fn a_hello_key_without_hardware_proof_counts_only_under_the_admin_policy_and_says_so() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let auth = Arc::new(SoftAuthenticator::new(SoftMode::HelloSelfAttestation));
    let dyn_auth: Arc<dyn Authenticator> = auth.clone();
    let allowed = Arc::new(AtomicBool::new(false));
    let flag = allowed.clone();
    let gate = TouchGate::new(
        Some(dyn_auth),
        test_roots(),
        GateStore::new(dir.path()).app(),
    )
    .with_admin_policy(Box::new(|| false))
    .with_unattested_policy(Box::new(move || flag.load(Ordering::SeqCst)));

    let err = gate
        .setup("Windows Hello", Attachment::Platform)
        .unwrap_err();
    assert_eq!(err, person_gate::attest::UNATTESTED_PLATFORM_MESSAGE);
    assert!(matches!(gate.mode(), Mode::SetupRequired(_)));
    assert_eq!(gate.status().unattested_notice, None);

    allowed.store(true, Ordering::SeqCst);
    gate.setup("Windows Hello", Attachment::Platform).unwrap();
    assert!(matches!(gate.mode(), Mode::On(_)));
    let status = gate.status();
    assert_eq!(status.state, "on");
    assert_eq!(status.unattested_notice, Some(UNATTESTED_ALLOWED));
    assert!(status.keys[0].unattested);
    let id = pending_id(&gate.require(&once("p"), &Requester::Window).unwrap_err());
    gate.approve(&id).unwrap();
    gate.require(&once("p"), &Requester::Window).unwrap();

    // The policy line removed: read fresh, the cached state does not survive.
    allowed.store(false, Ordering::SeqCst);
    assert!(matches!(gate.mode(), Mode::SetupRequired(_)));
    let status = gate.status();
    assert_eq!(status.state, "setup-required");
    assert_eq!(status.unattested_notice, None);
    assert_eq!(
        gate.require(&once("p"), &Requester::Window).unwrap_err(),
        LOCKED
    );
    allowed.store(true, Ordering::SeqCst);
    assert!(matches!(gate.mode(), Mode::On(_)));
}

/// Beside a security key, a Hello key without proof that loses the policy
/// is listed as not counting and cannot approve; the gate stays on.
#[test]
fn a_hello_key_without_the_policy_sits_out_beside_a_security_key() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let auth = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let dyn_auth: Arc<dyn Authenticator> = auth.clone();
    let allowed = Arc::new(AtomicBool::new(true));
    let flag = allowed.clone();
    let gate = TouchGate::new(
        Some(dyn_auth),
        test_roots(),
        GateStore::new(dir.path()).app(),
    )
    .with_admin_policy(Box::new(|| false))
    .with_unattested_policy(Box::new(move || flag.load(Ordering::SeqCst)));
    gate.setup("YubiKey", Attachment::Any).unwrap();
    auth.set_mode(SoftMode::HelloSelfAttestation);
    gate.add_key("Windows Hello", Attachment::Platform).unwrap();
    let status = gate.status();
    assert_eq!(status.keys.len(), 2);
    assert_eq!(status.unattested_notice, Some(UNATTESTED_ALLOWED));

    allowed.store(false, Ordering::SeqCst);
    let status = gate.status();
    assert_eq!(status.state, "on");
    assert_eq!(status.keys.len(), 1);
    assert_eq!(status.keys[0].label, "YubiKey");
    assert_eq!(status.uncounted_keys, vec!["Windows Hello".to_owned()]);
    assert_eq!(status.unattested_notice, None);
    // The Hello key's signature approves nothing now.
    auth.force_credential(Some(1));
    let id = pending_id(&gate.require(&once("p"), &Requester::Window).unwrap_err());
    assert!(gate.approve(&id).is_err());
    auth.force_credential(None);
    gate.approve(&id).unwrap();
}

fn kept_action(kind: ActionKind) -> Action<'static> {
    Action {
        kind,
        target: "t",
        content_hash: "h",
        description: "d",
    }
}

/// A key with a PIN, touched: the app asks for a touch only on everyday
/// approvals and for the PIN on security changes, and with "ask for the PIN
/// always" on everything. Turning "always" on takes a touch; turning it off
/// takes the PIN.
#[test]
fn the_gate_asks_a_touch_for_everyday_approvals_and_the_pin_for_security_changes() {
    use person_gate::verify::Verification;
    let f = fixture();
    set_up(&f);
    f.auth.set_follows_request(true);
    let approve = |kind: ActionKind| {
        let id = pending_id(
            &f.gate
                .require(&kept_action(kind), &Requester::Window)
                .unwrap_err(),
        );
        f.gate.approve(&id).unwrap();
        *f.auth.asked().last().unwrap()
    };
    assert_eq!(approve(ActionKind::TrustProject), Verification::Presence);
    assert_eq!(approve(ActionKind::HostJob), Verification::Presence);
    assert_eq!(approve(ActionKind::BrokerLoosen), Verification::Required);
    assert_eq!(approve(ActionKind::JobMounts), Verification::Required);
    assert!(f.gate.granted(ActionKind::TrustProject, "t", "h"));

    f.gate.set_settings(0, false, true).unwrap();
    assert_eq!(*f.auth.asked().last().unwrap(), Verification::Presence);
    assert!(f.gate.status().pin_always);
    // A decision approved with a touch only no longer counts under
    // "always": it is asked again, with the PIN.
    assert!(!f.gate.granted(ActionKind::TrustProject, "t", "h"));
    assert_eq!(approve(ActionKind::TrustProject), Verification::Required);
    assert!(f.gate.granted(ActionKind::TrustProject, "t", "h"));

    f.gate.set_settings(0, false, false).unwrap();
    assert_eq!(*f.auth.asked().last().unwrap(), Verification::Required);
    assert!(!f.gate.status().pin_always);
}

/// The negative control of the PIN requirement in the app: a key that
/// answers every request with a touch only cannot approve a security
/// change, nor relax "ask for the PIN always".
#[test]
fn a_touch_only_answer_is_refused_for_a_security_change_and_for_relaxing_the_pin_setting() {
    let f = fixture();
    set_up(&f);
    f.gate.set_settings(0, false, true).unwrap();
    f.auth.set_verified(false);
    let id = pending_id(
        &f.gate
            .require(&kept_action(ActionKind::ModelEndpoints), &Requester::Window)
            .unwrap_err(),
    );
    let err = f.gate.approve(&id).unwrap_err();
    assert!(err.contains("PIN"), "{err}");
    assert!(!f.gate.granted(ActionKind::ModelEndpoints, "t", "h"));
    let err = f.gate.set_settings(0, false, false).unwrap_err();
    assert!(err.contains("PIN"), "{err}");
    assert!(f.gate.status().pin_always, "still asks for the PIN always");
}

/// What a waiting request says while the system dialog is open follows the
/// registered keys that can answer it and whether it asks for the PIN: an
/// everyday approval asks a touch, a security change the PIN as well, and a
/// built-in authenticator stops being named once only security keys count.
#[test]
fn each_request_names_the_keys_that_can_answer_it_and_the_pin_only_when_asked() {
    use touch_gate::{prompt_for, Answerers, PLATFORM};
    let prompt_of = |err: &str| -> String {
        let v: serde_json::Value =
            serde_json::from_str(err.strip_prefix(TOUCH_REQUIRED).unwrap()).unwrap();
        v["prompt"].as_str().unwrap().to_owned()
    };
    let asked = |gate: &TouchGate, kind: ActionKind| {
        prompt_of(
            &gate
                .require(&kept_action(kind), &Requester::Window)
                .unwrap_err(),
        )
    };
    let keys = Answerers {
        security_key: true,
        platform: false,
    };
    let both = Answerers {
        security_key: true,
        platform: true,
    };

    let f = fixture();
    // Not set up: the general wording.
    assert_eq!(f.gate.status().prompt, touch_gate::TOUCH_PROMPT);
    set_up(&f);
    assert_eq!(
        asked(&f.gate, ActionKind::TrustSource),
        prompt_for(PLATFORM, keys, false)
    );
    assert_eq!(
        asked(&f.gate, ActionKind::ModelEndpoints),
        prompt_for(PLATFORM, keys, true)
    );
    let status = f.gate.status();
    assert_eq!(status.prompt, prompt_for(PLATFORM, keys, false));
    assert_eq!(status.change_prompt, prompt_for(PLATFORM, keys, true));

    // A Windows Hello key beside it: either may answer.
    f.auth.set_mode(SoftMode::Platform);
    f.gate
        .add_key("Windows Hello", Attachment::Platform)
        .unwrap();
    assert_eq!(
        asked(&f.gate, ActionKind::TrustSource),
        prompt_for(PLATFORM, both, false)
    );
    assert_eq!(
        asked(&f.gate, ActionKind::ModelEndpoints),
        prompt_for(PLATFORM, both, true)
    );

    // Only security keys accepted: Hello is not named again.
    f.auth.set_mode(SoftMode::SecurityKey);
    f.gate.set_settings(0, true, false).unwrap();
    assert_eq!(
        asked(&f.gate, ActionKind::TrustSource),
        prompt_for(PLATFORM, keys, false)
    );

    // "Ask for the PIN always": every approval says so.
    f.gate.set_settings(0, true, true).unwrap();
    assert_eq!(
        asked(&f.gate, ActionKind::TrustSource),
        prompt_for(PLATFORM, keys, true)
    );
    assert_eq!(f.gate.status().prompt, prompt_for(PLATFORM, keys, true));
}
