//! When an approval needs the key's PIN or fingerprint and when a touch is
//! enough: everyday approvals take a touch, security changes need user
//! verification, and "ask for the PIN always" makes every approval need it.
//! The checks read the flag the authenticator signed, never the request.

use person_gate::authenticator::{client_data, Attachment, Ceremony};
use person_gate::grant::{verify_grant, ActionKind, Grant, SignedGrant, SCOPE_KEPT, SCOPE_ONCE};
use person_gate::now_secs;
use person_gate::ops;
use person_gate::proof::{check_record_grant, check_window_grant};
use person_gate::soft::{test_roots, Mode, SoftAuthenticator};
use person_gate::state::{
    change_challenge, change_verification, verify_entry, Entry, GateLog, PinPolicy, Settings,
    VerifiedState,
};
use person_gate::verify::Verification;

const SECURITY_CHANGES: [ActionKind; 18] = [
    ActionKind::ToolArgs,
    ActionKind::ChangeGate,
    ActionKind::BrokerLoosen,
    ActionKind::AgentJobs,
    ActionKind::JobMounts,
    ActionKind::JobRegistries,
    ActionKind::ModelEndpoints,
    ActionKind::BrokerCredential,
    ActionKind::AgentFilesSettings,
    ActionKind::ReviewerEndpoint,
    ActionKind::ReviewerPolicy,
    ActionKind::AgentToolProposal,
    ActionKind::LanLinks,
    ActionKind::BrokerPlainHttp,
    ActionKind::McpRegistration,
    ActionKind::AutomationActivate,
    ActionKind::AutomationAutoPost,
    ActionKind::DelegateRegister,
];

fn everyday() -> Vec<ActionKind> {
    ActionKind::ALL
        .into_iter()
        .filter(|k| !SECURITY_CHANGES.contains(k))
        .collect()
}

fn setup_with(auth: &SoftAuthenticator, settings: Settings) -> (GateLog, VerifiedState) {
    ops::setup(auth, &test_roots(), "key", Attachment::Any, settings).expect("setup")
}

fn kept(kind: ActionKind) -> Grant {
    Grant::new(kind, "target", "hash", SCOPE_KEPT, None).unwrap()
}

/// The registered key's signature over `grant`, with or without user
/// verification (a key with a PIN, touched without entering it).
fn sign(auth: &SoftAuthenticator, grant: Grant, uv: bool) -> SignedGrant {
    auth.set_verified(uv);
    let assertion = auth.sign_with(0, &client_data(Ceremony::Get, &grant.challenge()));
    auth.set_verified(true);
    SignedGrant { grant, assertion }
}

/// `state` with the PIN asked for every approval (a tightening: a touch).
fn pin_always(auth: &SoftAuthenticator, log: &GateLog, state: &VerifiedState) -> VerifiedState {
    let mut body = state.body.clone();
    body.settings.pin = PinPolicy::Always;
    ops::change(auth, &test_roots(), log, body, Attachment::Any)
        .expect("tightening the PIN setting")
        .1
}

#[test]
fn the_security_change_kinds_are_exactly_these() {
    for kind in ActionKind::ALL {
        assert_eq!(
            kind.is_security_change(),
            SECURITY_CHANGES.contains(&kind),
            "{kind:?}"
        );
    }
}

#[test]
fn an_everyday_approval_with_a_touch_only_passes_and_is_asked_as_a_touch() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (_, state) = setup_with(&auth, Settings::default());
    assert!(state.keys[0].key.uv, "the key verifies (it has a PIN)");
    auth.set_follows_request(true);
    for kind in everyday() {
        let (signed, asserted) = ops::approve(&auth, &state, kept(kind), |_| 0)
            .unwrap_or_else(|e| panic!("{kind:?}: {e}"));
        assert!(!asserted.uv, "{kind:?} was asked as a touch only");
        verify_grant(&state, &signed, now_secs()).unwrap();
        // The same without the helper: a touch-only signature verifies.
        verify_grant(&state, &sign(&auth, kept(kind), false), now_secs())
            .unwrap_or_else(|e| panic!("{kind:?}: {e}"));
    }
    assert!(auth.asked().iter().all(|v| *v == Verification::Presence));
}

#[test]
fn a_security_change_approval_without_user_verification_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (_, state) = setup_with(&auth, Settings::default());
    for kind in SECURITY_CHANGES {
        let err = verify_grant(&state, &sign(&auth, kept(kind), false), now_secs())
            .expect_err("a touch only does not approve a security change");
        assert!(err.to_string().contains("PIN"), "{kind:?}: {err}");
        verify_grant(&state, &sign(&auth, kept(kind), true), now_secs())
            .unwrap_or_else(|e| panic!("{kind:?} with the PIN: {e}"));
    }
    // The app asks the dialog for the PIN, and a key that answers with a
    // touch anyway (whatever it was asked) is refused.
    auth.set_follows_request(true);
    let (_, asserted) = ops::approve(&auth, &state, kept(ActionKind::BrokerLoosen), |_| 0).unwrap();
    assert!(asserted.uv);
    assert_eq!(auth.asked(), [Verification::Required]);
    auth.set_follows_request(false);
    auth.set_verified(false);
    assert!(ops::approve(&auth, &state, kept(ActionKind::ModelEndpoints), |_| 0).is_err());
}

#[test]
fn with_the_pin_always_asked_every_approval_needs_it() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup_with(&auth, Settings::default());
    let state = pin_always(&auth, &log, &state);
    for kind in ActionKind::ALL {
        assert_eq!(state.verification_for(kind), Verification::Required);
        assert!(
            verify_grant(&state, &sign(&auth, kept(kind), false), now_secs()).is_err(),
            "{kind:?} without the PIN"
        );
        verify_grant(&state, &sign(&auth, kept(kind), true), now_secs()).unwrap();
    }
    // Acknowledgements kept in records follow the same setting.
    let ack = sign(&auth, kept(ActionKind::AckSecretScan), false);
    assert!(check_record_grant(&state, &ack, ActionKind::AckSecretScan, "hash").is_err());
}

#[test]
fn a_record_grant_takes_a_touch_by_default() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (_, state) = setup_with(&auth, Settings::default());
    let ack = sign(&auth, kept(ActionKind::AckDataSafety), false);
    check_record_grant(&state, &ack, ActionKind::AckDataSafety, "hash").unwrap();
}

#[test]
fn a_touch_window_opened_by_a_touch_covers_everyday_actions_only_while_the_pin_is_not_always_asked()
{
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let settings = Settings {
        touch_window_minutes: 5,
        ..Settings::default()
    };
    let (log, state) = setup_with(&auth, settings);
    let once = Grant::new(
        ActionKind::DestructiveStack,
        "stack",
        "plan",
        SCOPE_ONCE,
        Some(now_secs() + 60),
    )
    .unwrap();
    let touched = sign(&auth, once, false);
    check_window_grant(&state, &touched, ActionKind::PersonMove, now_secs()).unwrap();
    let state = pin_always(&auth, &log, &state);
    assert!(
        check_window_grant(&state, &touched, ActionKind::PersonMove, now_secs()).is_err(),
        "under PIN always a touch-only window covers nothing"
    );
}

#[test]
fn relaxing_the_pin_setting_needs_the_pin_and_tightening_it_takes_a_touch() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup_with(&auth, Settings::default());

    // Tightening alone: a touch is enough.
    let mut tighter = state.body.clone();
    tighter.settings.pin = PinPolicy::Always;
    assert_eq!(
        change_verification(&state.body, &tighter),
        Verification::Presence
    );
    let entry = |prev: &VerifiedState, body: &person_gate::state::StateBody, uv: bool| {
        auth.set_verified(uv);
        let a = auth.sign_with(
            0,
            &client_data(Ceremony::Get, &change_challenge(&prev.head, body)),
        );
        auth.set_verified(true);
        Entry {
            body: body.clone(),
            prev: prev.head.clone(),
            assertion: Some(a),
        }
    };
    let always = verify_entry(
        Some(&state),
        &entry(&state, &tighter, false),
        &test_roots(),
        None,
    )
    .expect("tightening with a touch");

    // Tightening together with anything else is a security change.
    let mut tighter_and_wider = tighter.clone();
    tighter_and_wider.settings.touch_window_minutes = 15;
    assert!(verify_entry(
        Some(&state),
        &entry(&state, &tighter_and_wider, false),
        &test_roots(),
        None
    )
    .is_err());

    // Relaxing back needs the PIN.
    let mut relaxed = always.body.clone();
    relaxed.settings.pin = PinPolicy::SecurityChanges;
    let err = verify_entry(
        Some(&always),
        &entry(&always, &relaxed, false),
        &test_roots(),
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains("PIN"), "{err}");
    verify_entry(
        Some(&always),
        &entry(&always, &relaxed, true),
        &test_roots(),
        None,
    )
    .unwrap();

    // Any other change of the gate (here: a key's removal) needs it too.
    let (_, state) = ops::change(
        &auth,
        &test_roots(),
        &log,
        ops::with_new_key(&state, "spare"),
        Attachment::Any,
    )
    .unwrap();
    let removed = ops::without_key(&state, &state.keys[1].key.credential_id);
    assert!(verify_entry(
        Some(&state),
        &entry(&state, &removed, false),
        &test_roots(),
        None
    )
    .is_err());
}

#[test]
fn a_key_registered_without_verification_keeps_approving_with_a_touch() {
    // A key with no PIN (or a backend that only asks for a touch) has no
    // verification to give: it approves everything with a touch, as it did.
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    auth.set_verified(false);
    let (_, state) = setup_with(&auth, Settings::default());
    assert!(!state.keys[0].key.uv);
    for kind in ActionKind::ALL {
        let a = sign(&auth, kept(kind), false);
        verify_grant(&state, &a, now_secs()).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
    }
}

#[test]
fn a_touch_without_presence_is_refused_even_for_everyday_approvals() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (_, state) = setup_with(&auth, Settings::default());
    auth.set_present(false);
    let a = sign(&auth, kept(ActionKind::TrustProject), false);
    assert!(verify_grant(&state, &a, now_secs()).is_err());
}

#[test]
fn a_state_written_before_the_pin_setting_existed_reads_as_security_changes_only() {
    let settings: Settings =
        serde_json::from_str(r#"{"touchWindowMinutes":0,"requireSecurityKey":false}"#).unwrap();
    assert_eq!(settings.pin, PinPolicy::SecurityChanges);
    assert_eq!(
        serde_json::to_string(&settings).unwrap(),
        r#"{"touchWindowMinutes":0,"requireSecurityKey":false}"#,
        "the default is left out, so older states hash as before"
    );
    let always = Settings {
        pin: PinPolicy::Always,
        ..Settings::default()
    };
    assert!(serde_json::to_string(&always)
        .unwrap()
        .contains(r#""pin":"always""#));
}
