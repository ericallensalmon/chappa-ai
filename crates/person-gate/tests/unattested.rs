//! Windows Hello keys without hardware proof: refused with their own
//! message, accepted only under an administrator's policy, and counted
//! only while that policy holds. Driven with the software authenticator.

use person_gate::attest::{
    self, Attestation, KeyKind, UNATTESTED_PLATFORM_MESSAGE, WINDOWS_HELLO_AAGUIDS,
};
use person_gate::authenticator::{client_data, Attachment, Ceremony, Registration};
use person_gate::ops;
use person_gate::roots::Roots;
use person_gate::soft::{test_roots, Mode, SoftAuthenticator};
use person_gate::state::{
    registration_challenge, verify_log, Credential, Entry, GateLog, Settings, StateBody,
    UNCOUNTED_ONLY, VERSION,
};
use person_gate::verify::{verify_registration, verify_registration_as};
use person_gate::{now_secs, random_bytes, GateError};

/// The roots with the administrator's allowance on.
fn allowed() -> Roots {
    test_roots().with_unattested_platform(true)
}

fn refused(msg: &str) -> GateError {
    GateError::Refused(msg.to_owned())
}

/// A first state with one key made by `auth`, marked `mark`, built by hand
/// the way a program writing its own state would.
fn genesis_with(auth: &SoftAuthenticator, mark: Attestation) -> GateLog {
    let now = now_secs();
    let mut body = StateBody {
        enabled: true,
        since: now,
        settings: Settings::default(),
        credentials: vec![Credential {
            label: "k".into(),
            added: now,
            registration: Registration {
                attestation_object: Vec::new(),
                client_data_json: Vec::new(),
            },
            attestation: mark,
            api: Default::default(),
        }],
    };
    let challenge = registration_challenge("", &body, None);
    body.credentials[0].registration =
        auth.make_credential(&client_data(Ceremony::Create, &challenge));
    GateLog {
        version: VERSION,
        entries: vec![Entry {
            body,
            prev: String::new(),
            assertion: None,
        }],
    }
}

#[test]
fn a_self_attested_hello_registration_is_refused_without_the_policy_with_the_specific_message() {
    let auth = SoftAuthenticator::new(Mode::HelloSelfAttestation);
    let challenge = random_bytes().unwrap();
    let reg = auth.make_credential(&client_data(Ceremony::Create, &challenge));
    assert!(attest::is_self_attested_platform(&reg.attestation_object));
    assert_eq!(
        verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap_err(),
        refused(UNATTESTED_PLATFORM_MESSAGE)
    );
    // Asked as unattested, still refused: the allowance is not there.
    assert_eq!(
        verify_registration_as(
            &reg,
            &challenge,
            &test_roots(),
            None,
            Attestation::UnattestedByAdminPolicy
        )
        .unwrap_err(),
        refused(UNATTESTED_PLATFORM_MESSAGE)
    );
    // Setting the gate up with it fails with that message, nothing to store.
    let err = ops::setup(
        &auth,
        &test_roots(),
        "hello",
        Attachment::Platform,
        Settings::default(),
    )
    .unwrap_err();
    assert_eq!(err.to_string(), UNATTESTED_PLATFORM_MESSAGE);
    // No attestation at all says the same.
    let none = SoftAuthenticator::new(Mode::NoAttestation);
    let reg = none.make_credential(&client_data(Ceremony::Create, &challenge));
    assert_eq!(
        verify_registration(&reg, &challenge, &allowed(), None).unwrap_err(),
        refused(UNATTESTED_PLATFORM_MESSAGE)
    );
}

#[test]
fn a_self_attested_hello_registration_is_accepted_under_the_admin_policy_and_marked() {
    let auth = SoftAuthenticator::new(Mode::HelloSelfAttestation);
    let (log, state) = ops::setup(
        &auth,
        &allowed(),
        "hello",
        Attachment::Platform,
        Settings::default(),
    )
    .expect("allowed by the policy");
    assert_eq!(
        log.entries[0].body.credentials[0].attestation,
        Attestation::UnattestedByAdminPolicy
    );
    let text = serde_json::to_string(&log).unwrap();
    assert!(
        text.contains(r#""attestation":"unattested-by-admin-policy""#),
        "{text}"
    );
    assert_eq!(state.keys[0].key.kind, KeyKind::Platform);
    assert!(state.has_unattested_key());
    let read = verify_log(&log, &allowed(), None).unwrap();
    assert!(read.has_unattested_key());
    assert_eq!(read.credential_ids().len(), 1);
    // A hardware key's credential carries no mark at all, so a state
    // written before the mark existed hashes and verifies as it did.
    let hw = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) =
        ops::setup(&hw, &allowed(), "key", Attachment::Any, Settings::default()).unwrap();
    assert!(!serde_json::to_string(&log)
        .unwrap()
        .contains("attestation\""));
    assert!(!state.has_unattested_key());
}

#[test]
fn a_security_key_with_self_attestation_is_refused_even_under_the_admin_policy() {
    let auth = SoftAuthenticator::new(Mode::SelfAttestation);
    // Setup does not mark it (it does not name Windows Hello) and the
    // hardware check refuses it.
    assert!(ops::setup(
        &auth,
        &allowed(),
        "key",
        Attachment::Any,
        Settings::default()
    )
    .is_err());
    // Marked by hand, the policy path refuses it too.
    let forged = genesis_with(&auth, Attestation::UnattestedByAdminPolicy);
    let err = verify_log(&forged, &allowed(), None).unwrap_err();
    assert!(err.to_string().contains("vendor's attestation"), "{err}");
    // A real chain marked as unattested is not let through that way either.
    let chained = SoftAuthenticator::new(Mode::SecurityKey);
    let forged = genesis_with(&chained, Attestation::UnattestedByAdminPolicy);
    assert!(verify_log(&forged, &allowed(), None).is_err());
}

#[test]
fn the_attestation_mark_must_match_the_registration_and_cannot_be_flipped() {
    // A Hello key without proof, its mark removed: refused as hardware.
    let hello = SoftAuthenticator::new(Mode::HelloSelfAttestation);
    let (mut log, _) = ops::setup(
        &hello,
        &allowed(),
        "hello",
        Attachment::Platform,
        Settings::default(),
    )
    .unwrap();
    log.entries[0].body.credentials[0].attestation = Attestation::Hardware;
    assert_eq!(
        verify_log(&log, &allowed(), None).unwrap_err(),
        refused(UNATTESTED_PLATFORM_MESSAGE)
    );
    // A carried-over key cannot change its mark in a later entry.
    let key = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) =
        ops::setup(&key, &allowed(), "k", Attachment::Any, Settings::default()).unwrap();
    let mut body = ops::with_new_key(&state, "spare");
    body.credentials[0].attestation = Attestation::UnattestedByAdminPolicy;
    assert!(ops::change(&key, &allowed(), &log, body, Attachment::Any).is_err());
}

#[test]
fn the_self_attestation_must_be_the_credentials_own_signature() {
    let auth = SoftAuthenticator::new(Mode::HelloSelfAttestation);
    let mut log = genesis_with(&auth, Attestation::UnattestedByAdminPolicy);
    verify_log(&log, &allowed(), None).unwrap();
    // Tamper with one byte of the signed authenticator data's counter.
    let reg = &mut log.entries[0].body.credentials[0].registration;
    let mut obj: ciborium::value::Value =
        ciborium::from_reader(reg.attestation_object.as_slice()).unwrap();
    if let ciborium::value::Value::Map(m) = &mut obj {
        for (k, v) in m.iter_mut() {
            if k.as_text() == Some("authData") {
                if let ciborium::value::Value::Bytes(b) = v {
                    b[36] ^= 1;
                }
            }
        }
    }
    reg.attestation_object.clear();
    ciborium::into_writer(&obj, &mut reg.attestation_object).unwrap();
    assert!(verify_log(&log, &allowed(), None).is_err());
}

#[test]
fn removing_the_admin_policy_uncounts_a_key_without_hardware_proof() {
    // Only that key: the state reads as not set up.
    let hello = SoftAuthenticator::new(Mode::HelloSelfAttestation);
    let (log, _) = ops::setup(
        &hello,
        &allowed(),
        "hello",
        Attachment::Platform,
        Settings::default(),
    )
    .unwrap();
    assert_eq!(
        verify_log(&log, &test_roots(), None).unwrap_err(),
        refused(UNCOUNTED_ONLY)
    );

    // Beside a security key: the security key still counts, the Hello key
    // sits out and cannot approve.
    let auth = SoftAuthenticator::new(Mode::SecurityKey);
    let (log, state) = ops::setup(
        &auth,
        &test_roots(),
        "yubikey",
        Attachment::Any,
        Settings::default(),
    )
    .unwrap();
    auth.set_mode(Mode::HelloSelfAttestation);
    let (log, state_with) = ops::change(
        &auth,
        &allowed(),
        &log,
        ops::with_new_key(&state, "hello"),
        Attachment::Platform,
    )
    .unwrap();
    assert_eq!(state_with.keys.len(), 2);
    assert!(state_with.has_unattested_key());
    let without = verify_log(&log, &test_roots(), None).unwrap();
    assert_eq!(without.keys.len(), 1);
    assert_eq!(without.keys[0].label, "yubikey");
    assert_eq!(without.uncounted, vec!["hello".to_owned()]);
    assert!(!without.has_unattested_key());
    assert_eq!(without.credential_ids(), vec![auth.credential_id(0)]);
    let hello_id = auth.credential_id(1);
    assert!(without.key(&hello_id).is_none());

    // A change the Hello key approved holds only while the policy does.
    auth.force_credential(Some(1));
    let mut body = state_with.body.clone();
    body.settings.touch_window_minutes = 5;
    let (approved_by_hello, _) =
        ops::change(&auth, &allowed(), &log, body, Attachment::Any).unwrap();
    verify_log(&approved_by_hello, &allowed(), None).unwrap();
    assert!(verify_log(&approved_by_hello, &test_roots(), None).is_err());
    // And without the policy it cannot approve a new change at all.
    let mut body = without.body.clone();
    body.settings.touch_window_minutes = 1;
    assert!(ops::change(&auth, &test_roots(), &log, body, Attachment::Any).is_err());
}

#[test]
fn only_windows_hello_aaguids_count_as_a_platform_key_without_proof() {
    assert!(attest::is_windows_hello(&WINDOWS_HELLO_AAGUIDS[0]));
    assert!(!attest::is_windows_hello(&person_gate::soft::TEST_AAGUID));
    assert!(!attest::is_windows_hello(&[0u8; 16]));
    let auth = SoftAuthenticator::new(Mode::SelfAttestation);
    let reg = auth.make_credential(&client_data(Ceremony::Create, &[7u8; 32]));
    assert!(!attest::is_self_attested_platform(&reg.attestation_object));
    let s = attest::summary(&reg.attestation_object).unwrap();
    assert_eq!(s.fmt, "packed");
    assert!(!s.x5c);
    let hello = SoftAuthenticator::new(Mode::HelloSelfAttestation);
    let reg = hello.make_credential(&client_data(Ceremony::Create, &[7u8; 32]));
    assert_eq!(
        attest::summary(&reg.attestation_object)
            .unwrap()
            .to_string(),
        "fmt=packed x5c=false aaguid=08987058-cadc-4b81-b6e1-30de50dcbe96"
    );
}

#[test]
fn a_hello_registration_with_no_attestation_counts_only_under_the_admin_policy() {
    let auth = SoftAuthenticator::new(Mode::HelloNoAttestation);
    let challenge = random_bytes().unwrap();
    let reg = auth.make_credential(&client_data(Ceremony::Create, &challenge));
    assert!(attest::is_self_attested_platform(&reg.attestation_object));
    // Without the policy: the specific message, as for self attestation.
    assert_eq!(
        verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap_err(),
        refused(UNATTESTED_PLATFORM_MESSAGE)
    );
    assert_eq!(
        verify_registration_as(
            &reg,
            &challenge,
            &test_roots(),
            None,
            Attestation::UnattestedByAdminPolicy
        )
        .unwrap_err(),
        refused(UNATTESTED_PLATFORM_MESSAGE)
    );
    // With it: set up, marked, and its approvals verify.
    let (log, state) = ops::setup(
        &auth,
        &allowed(),
        "hello",
        Attachment::Platform,
        Settings::default(),
    )
    .expect("allowed by the policy");
    assert_eq!(
        log.entries[0].body.credentials[0].attestation,
        Attestation::UnattestedByAdminPolicy
    );
    assert!(state.has_unattested_key());
    assert!(verify_log(&log, &allowed(), None)
        .unwrap()
        .has_unattested_key());
    // The policy gone: the key no longer counts.
    assert_eq!(
        verify_log(&log, &test_roots(), None).unwrap_err(),
        refused(UNCOUNTED_ONLY)
    );
    // `none` naming another authenticator stays refused under the policy.
    let other = SoftAuthenticator::new(Mode::NoAttestation);
    let reg = other.make_credential(&client_data(Ceremony::Create, &challenge));
    assert!(!attest::is_self_attested_platform(&reg.attestation_object));
    assert!(verify_registration_as(
        &reg,
        &challenge,
        &allowed(),
        None,
        Attestation::UnattestedByAdminPolicy
    )
    .is_err());
}
