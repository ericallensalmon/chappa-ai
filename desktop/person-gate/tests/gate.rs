//! The negative controls of the physical-confirmation gate, driven with the
//! software authenticator.

use person_gate::authenticator::{client_data, Attachment, Ceremony};
use person_gate::grant::{verify_grant, ActionKind, Grant, SignedGrant, SCOPE_KEPT, SCOPE_ONCE};
use person_gate::ops;
use person_gate::roots::Roots;
use person_gate::soft::{test_roots, Mode, SoftAuthenticator};
use person_gate::state::{read_log, verify_log, GateLog, Settings, VerifiedState};
use person_gate::verify::{verify_assertion, verify_registration};
use person_gate::{now_secs, random_bytes};

fn setup(auth: &SoftAuthenticator) -> (GateLog, VerifiedState) {
    ops::setup(
        auth,
        &test_roots(),
        "first key",
        Attachment::Any,
        Settings::default(),
    )
    .expect("setup with a test-attested key")
}

fn grant(kind: ActionKind, target: &str, hash: &str) -> Grant {
    Grant::new(kind, target, hash, SCOPE_KEPT, None).unwrap()
}

fn zero(_: &[u8]) -> u32 {
    0
}

#[test]
fn a_registration_from_the_injected_test_roots_is_accepted_for_both_kinds() {
    for mode in [Mode::SecurityKey, Mode::Platform] {
        let auth = SoftAuthenticator::new(mode);
        let challenge = random_bytes().unwrap();
        let reg = auth.make_credential(&client_data(Ceremony::Create, &challenge));
        let key = verify_registration(&reg, &challenge, &test_roots(), Some(now_secs()))
            .unwrap_or_else(|e| panic!("{mode:?}: {e}"));
        assert_eq!(
            key.kind,
            match mode {
                Mode::Platform => person_gate::attest::KeyKind::Platform,
                _ => person_gate::attest::KeyKind::SecurityKey,
            }
        );
    }
}

/// The software authenticator's attestation is trusted only because a test
/// injected its root: with the roots every build bundles it is refused.
#[test]
fn a_software_attested_registration_is_refused_by_the_bundled_roots() {
    for mode in [Mode::SecurityKey, Mode::Platform] {
        let auth = SoftAuthenticator::new(mode);
        let challenge = random_bytes().unwrap();
        let reg = auth.make_credential(&client_data(Ceremony::Create, &challenge));
        let err =
            verify_registration(&reg, &challenge, &Roots::bundled(), Some(now_secs())).unwrap_err();
        assert!(err.to_string().contains("trusted hardware root"), "{err}");
    }
}

#[test]
fn a_registration_without_hardware_attestation_is_refused() {
    for (mode, why) in [
        (
            Mode::NoAttestation,
            "doesn't prove its key is kept in hardware",
        ),
        (Mode::SelfAttestation, "self attestation"),
        (Mode::UnknownRoot, "trusted hardware root"),
    ] {
        let auth = SoftAuthenticator::new(mode);
        let challenge = random_bytes().unwrap();
        let reg = auth.make_credential(&client_data(Ceremony::Create, &challenge));
        let err =
            verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap_err();
        assert!(err.to_string().contains(why), "{mode:?}: {err}");
        // And the setup that would store it fails without writing anything.
        let auth = SoftAuthenticator::new(mode);
        assert!(ops::setup(
            &auth,
            &test_roots(),
            "k",
            Attachment::Any,
            Settings::default()
        )
        .is_err());
    }
}

#[test]
fn a_registration_for_another_challenge_or_without_presence_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let asked = random_bytes().unwrap();
    let other = random_bytes().unwrap();
    let reg = auth.make_credential(&client_data(Ceremony::Create, &other));
    assert!(verify_registration(&reg, &asked, &test_roots(), None).is_err());
    auth.set_present(false);
    let reg = auth.make_credential(&client_data(Ceremony::Create, &asked));
    assert!(verify_registration(&reg, &asked, &test_roots(), None).is_err());
}

#[test]
fn an_assertion_verifies_only_for_its_own_challenge_ceremony_and_origin() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let rc = random_bytes().unwrap();
    let reg = auth.make_credential(&client_data(Ceremony::Create, &rc));
    let key = verify_registration(&reg, &rc, &test_roots(), None).unwrap();
    let challenge = random_bytes().unwrap();
    let a = auth.sign_with(0, &client_data(Ceremony::Get, &challenge));
    verify_assertion(&key, &a, &challenge, 0).unwrap();
    // Replayed for another challenge.
    let other = random_bytes().unwrap();
    assert!(verify_assertion(&key, &a, &other, 0).is_err());
    // A create ceremony's client data does not count as an assertion.
    let wrong = auth.sign_with(0, &client_data(Ceremony::Create, &challenge));
    assert!(verify_assertion(&key, &wrong, &challenge, 0).is_err());
    // A web page's origin does not either.
    let web = format!(
        r#"{{"type":"webauthn.get","challenge":"{}","origin":"https://chappa-ai.invalid"}}"#,
        person_gate::b64::encode(&challenge)
    );
    let from_web = auth.sign_with(0, web.as_bytes());
    assert!(verify_assertion(&key, &from_web, &challenge, 0).is_err());
    // A tampered signature.
    let mut bad = auth.sign_with(0, &client_data(Ceremony::Get, &challenge));
    let n = bad.signature.len();
    bad.signature[n - 1] ^= 1;
    assert!(verify_assertion(&key, &bad, &challenge, 0).is_err());
}

#[test]
fn an_assertion_without_presence_a_skipped_verification_or_a_counter_going_back_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let rc = random_bytes().unwrap();
    let reg = auth.make_credential(&client_data(Ceremony::Create, &rc));
    let key = verify_registration(&reg, &rc, &test_roots(), None).unwrap();
    assert!(key.uv);
    let c = random_bytes().unwrap();
    let a = auth.sign_with(0, &client_data(Ceremony::Get, &c));
    let seen = verify_assertion(&key, &a, &c, 0).unwrap();
    assert!(
        verify_assertion(&key, &a, &c, seen.sign_count).is_err(),
        "counter"
    );
    auth.set_verified(false);
    let a = auth.sign_with(0, &client_data(Ceremony::Get, &c));
    assert!(verify_assertion(&key, &a, &c, 0).is_err(), "uv");
    auth.set_verified(true);
    auth.set_present(false);
    let a = auth.sign_with(0, &client_data(Ceremony::Get, &c));
    assert!(verify_assertion(&key, &a, &c, 0).is_err(), "up");
}

#[test]
fn a_gated_action_without_a_valid_assertion_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (_, state) = setup(&auth);
    let g = grant(ActionKind::TrustProject, "/p", "h1");
    let (signed, _) = ops::approve(&auth, &state, g.clone(), zero).unwrap();
    verify_grant(&state, &signed, now_secs()).unwrap();
    // A key that is not registered signs the same grant.
    let stranger = SoftAuthenticator::new(Mode::SecurityKey);
    stranger.make_credential(&client_data(Ceremony::Create, &random_bytes().unwrap()));
    let forged = SignedGrant {
        grant: g.clone(),
        assertion: stranger.sign_with(0, &client_data(Ceremony::Get, &g.challenge())),
    };
    assert!(verify_grant(&state, &forged, now_secs()).is_err());
    // The authenticator answered for a key outside the allowed list.
    stranger.force_credential(Some(0));
    assert!(ops::approve(&stranger, &state, g, zero).is_err());
}

#[test]
fn a_replayed_assertion_for_a_different_grant_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (_, state) = setup(&auth);
    let (signed, _) = ops::approve(
        &auth,
        &state,
        grant(ActionKind::TrustProject, "/p", "h1"),
        zero,
    )
    .unwrap();
    let other = SignedGrant {
        grant: grant(ActionKind::TrustProject, "/q", "h1"),
        assertion: signed.assertion.clone(),
    };
    assert!(verify_grant(&state, &other, now_secs()).is_err());
}

#[test]
fn a_remembered_grant_with_a_hand_edited_target_or_hash_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (_, state) = setup(&auth);
    let (signed, _) = ops::approve(
        &auth,
        &state,
        grant(ActionKind::ToolArgs, "tool:1", "args-a"),
        zero,
    )
    .unwrap();
    let mut text: serde_json::Value = serde_json::to_value(&signed).unwrap();
    for (field, value) in [
        ("target", "tool:2"),
        ("contentHash", "args-any"),
        ("kind", "trust-project"),
        ("scope", "once"),
    ] {
        let mut edited = text.clone();
        edited["grant"][field] = value.into();
        let edited: SignedGrant = serde_json::from_value(edited).unwrap();
        assert!(
            verify_grant(&state, &edited, now_secs()).is_err(),
            "{field}"
        );
    }
    // A field the grant does not have does not parse at all.
    text["grant"]["allow"] = true.into();
    assert!(serde_json::from_value::<SignedGrant>(text).is_err());
}

#[test]
fn an_expired_grant_or_one_by_a_removed_key_no_longer_counts() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup(&auth);
    let g = Grant::new(
        ActionKind::DestructiveStack,
        "s",
        "f",
        SCOPE_ONCE,
        Some(now_secs() + 60),
    )
    .unwrap();
    let (signed, _) = ops::approve(&auth, &state, g, zero).unwrap();
    assert!(verify_grant(&state, &signed, now_secs() + 61).is_err());
    let (kept, _) = ops::approve(
        &auth,
        &state,
        grant(ActionKind::TrustSource, "s", "h"),
        zero,
    )
    .unwrap();
    // Add a second key with the first, then remove the first with the second.
    let (log, state) = ops::change(
        &auth,
        &test_roots(),
        &log,
        ops::with_new_key(&state, "spare"),
        Attachment::Any,
    )
    .unwrap();
    assert_eq!(state.keys.len(), 2);
    let first = state.keys[0].key.credential_id.clone();
    auth.force_credential(Some(1));
    let (_, state) = ops::change(
        &auth,
        &test_roots(),
        &log,
        ops::without_key(&state, &first),
        Attachment::Any,
    )
    .unwrap();
    assert_eq!(state.keys.len(), 1);
    assert!(verify_grant(&state, &kept, now_secs()).is_err());
}

#[test]
fn adding_or_removing_a_key_without_a_touch_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup(&auth);
    // A key added by hand: the next entry has no assertion.
    let (grown, _) = ops::change(
        &auth,
        &test_roots(),
        &log,
        ops::with_new_key(&state, "spare"),
        Attachment::Any,
    )
    .unwrap();
    let mut unsigned = grown.clone();
    unsigned.entries[1].assertion = None;
    assert!(verify_log(&unsigned, &test_roots(), None).is_err());
    // A key removed by editing the last entry after it was signed.
    let mut shrunk = grown.clone();
    shrunk.entries[1].body.credentials.remove(0);
    assert!(verify_log(&shrunk, &test_roots(), None).is_err());
    // An assertion carried over from another change does not approve this one.
    let (other, _) = ops::change(
        &auth,
        &test_roots(),
        &log,
        ops::turned_off(&state),
        Attachment::Any,
    )
    .unwrap();
    let mut swapped = grown;
    swapped.entries[1].assertion = other.entries[1].assertion.clone();
    assert!(verify_log(&swapped, &test_roots(), None).is_err());
    // Removing the last key of an enabled gate is not a state at all.
    let mut empty = other.clone();
    empty.entries[1].body.enabled = true;
    empty.entries[1].body.credentials.clear();
    assert!(verify_log(&empty, &test_roots(), None).is_err());
}

#[test]
fn every_field_of_the_gate_state_is_signed() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup(&auth);
    let (log, _) = ops::change(
        &auth,
        &test_roots(),
        &log,
        ops::with_new_key(&state, "spare"),
        Attachment::Any,
    )
    .unwrap();
    verify_log(&log, &test_roots(), None).unwrap();
    for i in 0..2 {
        let edits: [fn(&mut GateLog, usize); 5] = [
            |l, i| l.entries[i].body.since += 1,
            |l, i| l.entries[i].body.settings.touch_window_minutes = 5,
            |l, i| l.entries[i].body.settings.require_security_key = true,
            |l, i| l.entries[i].body.credentials[0].label.push('!'),
            |l, i| l.entries[i].body.credentials[0].added += 1,
        ];
        for (n, edit) in edits.iter().enumerate() {
            let mut edited = log.clone();
            edit(&mut edited, i);
            assert!(
                verify_log(&edited, &test_roots(), None).is_err(),
                "entry {i}, edit {n}"
            );
        }
    }
}

#[test]
fn wiped_or_unsigned_gate_state_gives_no_state_never_off() {
    let roots = test_roots();
    assert!(read_log("", &roots).is_err());
    assert!(read_log("{}", &roots).is_err());
    assert!(read_log(r#"{"version":1,"entries":[]}"#, &roots).is_err());
    let off = r#"{"version":1,"entries":[{"body":{"enabled":false,"since":1,"settings":{"touchWindowMinutes":0,"requireSecurityKey":false},"credentials":[]},"prev":""}]}"#;
    assert!(read_log(off, &roots).is_err());
}

#[test]
fn a_hand_written_off_is_ignored() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup(&auth);
    // Flipped in place.
    let mut flipped = log.clone();
    flipped.entries[0].body.enabled = false;
    assert!(verify_log(&flipped, &test_roots(), None).is_err());
    // Appended without a touch.
    let mut appended = log.clone();
    appended.entries.push(person_gate::state::Entry {
        body: ops::turned_off(&state),
        prev: state.head.clone(),
        assertion: None,
    });
    assert!(verify_log(&appended, &test_roots(), None).is_err());
    // With a touch it is a real "off".
    let (signed, off) = ops::change(
        &auth,
        &test_roots(),
        &log,
        ops::turned_off(&state),
        Attachment::Any,
    )
    .unwrap();
    assert!(!off.body.enabled);
    verify_log(&signed, &test_roots(), None).unwrap();
}

#[test]
fn an_off_signed_by_a_dropped_key_is_ignored() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let roots = test_roots();
    let (log, state) = setup(&auth);
    let (log, state) = ops::change(
        &auth,
        &roots,
        &log,
        ops::with_new_key(&state, "spare"),
        Attachment::Any,
    )
    .unwrap();
    let first = state.keys[0].key.credential_id.clone();
    auth.force_credential(Some(1));
    let (log, state) = ops::change(
        &auth,
        &roots,
        &log,
        ops::without_key(&state, &first),
        Attachment::Any,
    )
    .unwrap();
    // The dropped first key signs an "off" on top of the current state.
    auth.force_credential(Some(0));
    assert!(ops::change(
        &auth,
        &roots,
        &log,
        ops::turned_off(&state),
        Attachment::Any
    )
    .is_err());
    let body = ops::turned_off(&state);
    let challenge = person_gate::state::change_challenge(&state.head, &body);
    let mut forged = log.clone();
    forged.entries.push(person_gate::state::Entry {
        body,
        prev: state.head.clone(),
        assertion: Some(auth.sign_with(0, &client_data(Ceremony::Get, &challenge))),
    });
    assert!(verify_log(&forged, &roots, None).is_err());
}

#[test]
fn turning_the_gate_on_again_starts_afresh_and_nothing_follows_an_off() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let roots = test_roots();
    let (log, state) = setup(&auth);
    let (off_log, off) = ops::change(
        &auth,
        &roots,
        &log,
        ops::turned_off(&state),
        Attachment::Any,
    )
    .unwrap();
    let mut on_again = off.body.clone();
    on_again.enabled = true;
    on_again.since += 1;
    assert!(ops::change(&auth, &roots, &off_log, on_again, Attachment::Any).is_err());
    // Re-enabling is a new genesis with a new key; the old key is gone.
    let (_, fresh) = setup(&auth);
    assert_eq!(fresh.keys.len(), 1);
    assert_ne!(
        fresh.keys[0].key.credential_id,
        state.keys[0].key.credential_id
    );
}

#[test]
fn a_platform_assertion_is_refused_while_a_security_key_is_required() {
    let roots = test_roots();
    let hello = SoftAuthenticator::new(Mode::Platform);
    let (log, state) = setup(&hello);
    let g = grant(ActionKind::TrustProject, "/p", "h");
    // Off by default: Windows Hello approves.
    let (signed, _) = ops::approve(&hello, &state, g.clone(), zero).unwrap();
    verify_grant(&state, &signed, now_secs()).unwrap();
    // Requiring a security key needs one registered first.
    let mut require = state.body.clone();
    require.settings.require_security_key = true;
    assert!(ops::change(&hello, &roots, &log, require.clone(), Attachment::Any).is_err());
    hello.set_mode(Mode::SecurityKey);
    let (log, state) = ops::change(
        &hello,
        &roots,
        &log,
        ops::with_new_key(&state, "key"),
        Attachment::CrossPlatform,
    )
    .unwrap();
    let mut require = state.body.clone();
    require.settings.require_security_key = true;
    let (log, state) = ops::change(&hello, &roots, &log, require, Attachment::Any).unwrap();
    // Now the Hello credential's approvals do not count, old or new.
    assert!(verify_grant(&state, &signed, now_secs()).is_err());
    hello.force_credential(Some(0));
    assert!(ops::approve(&hello, &state, g.clone(), zero).is_err());
    // And Hello cannot turn the requirement off again.
    let mut relax = state.body.clone();
    relax.settings.require_security_key = false;
    assert!(ops::change(&hello, &roots, &log, relax.clone(), Attachment::Any).is_err());
    // The security key can.
    hello.force_credential(Some(1));
    ops::approve(&hello, &state, g, zero).unwrap();
    ops::change(&hello, &roots, &log, relax, Attachment::Any).unwrap();
}

#[test]
fn changing_the_security_key_setting_without_an_assertion_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup(&auth);
    let mut edited = log.clone();
    edited.entries[0].body.settings.require_security_key = true;
    assert!(verify_log(&edited, &test_roots(), None).is_err());
    let mut body = state.body.clone();
    body.settings.require_security_key = true;
    let mut appended = log;
    appended.entries.push(person_gate::state::Entry {
        body,
        prev: state.head.clone(),
        assertion: None,
    });
    assert!(verify_log(&appended, &test_roots(), None).is_err());
}

#[test]
fn the_touch_window_is_capped() {
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = setup(&auth);
    let mut body = state.body.clone();
    body.settings.touch_window_minutes = 16;
    assert!(ops::change(&auth, &test_roots(), &log, body, Attachment::Any).is_err());
}

#[test]
fn the_bundled_roots_parse_and_cover_both_families() {
    let roots = Roots::bundled();
    use person_gate::roots::Family;
    assert!(roots.anchors(Family::SecurityKey).count() >= 3);
    assert_eq!(roots.anchors(Family::Tpm).count(), 1);
}
