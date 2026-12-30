//! Windows Hello through Windows' key API: the TPM's attestation of the
//! key is checked against the bundled TPM roots, every requirement with a
//! negative control.

use person_gate::attest::{Attestation, KeyKind};
use person_gate::authenticator::{client_data, Attachment, Ceremony, Registration};
use person_gate::cose::PublicKey;
use person_gate::grant::{ActionKind, Grant};
use person_gate::keycred::{self, examine, CHECKS};
use person_gate::ops;
use person_gate::roots::Roots;
use person_gate::soft::{
    test_key, test_roots, test_sign, Mode, SoftAuthenticator, SoftKeyAttestation,
};
use person_gate::state::{CredentialApi, Settings};
use person_gate::verify::verify_registration;
use person_gate::{now_secs, GateError};

fn es256(point: &[u8]) -> PublicKey {
    PublicKey::Es256 {
        point: point.to_vec(),
    }
}

/// The check that refused, and its reason.
fn refused_at(att: &[u8], chain: &[u8], key: &PublicKey, roots: &Roots) -> (String, String) {
    let report = examine(att, chain, key, roots, Some(now_secs()));
    assert!(!report.passed(), "accepted: {report}");
    let (check, why) = report.failure().expect("a failed check");
    (check.to_owned(), why.to_owned())
}

/// A key-API registration over `challenge` by a fresh test key, with the
/// attestation `bend` shapes.
fn registration(
    challenge: &[u8; 32],
    bend: impl FnOnce(&mut SoftKeyAttestation),
) -> (Registration, Vec<u8>) {
    let (pkcs8, point) = test_key();
    let mut a = SoftKeyAttestation::new(&point);
    bend(&mut a);
    let (att, chain) = a.build();
    let cose = person_gate::local::es256_cose(&point).unwrap();
    let name = keycred::new_credential_name().unwrap();
    let reg = keycred::registration(
        name.as_bytes(),
        &cose,
        &att,
        &chain,
        &client_data(Ceremony::Create, challenge),
        |m| Ok(test_sign(&pkcs8, m)),
    )
    .unwrap();
    (reg, pkcs8)
}

#[test]
fn a_hello_key_from_the_key_api_with_tpm_attestation_registers_as_a_hardware_platform_key() {
    let auth = SoftAuthenticator::new(Mode::KeyCredential);
    let roots = test_roots();
    let (log, state) = ops::setup(
        &auth,
        &roots,
        "Windows Hello",
        Attachment::Platform,
        Settings::default(),
    )
    .expect("a key-API Hello key with TPM attestation registers");
    assert_eq!(state.keys.len(), 1);
    let key = &state.keys[0];
    assert_eq!(key.key.kind, KeyKind::Platform);
    assert_eq!(key.attestation, Attestation::Hardware);
    assert_eq!(key.api, CredentialApi::WindowsKeyCredential);
    assert!(keycred::is_key_credential_id(&key.key.credential_id));
    // The interface is part of the signed state.
    let text = serde_json::to_string(&log).unwrap();
    assert!(text.contains("\"api\":\"windows-key-credential\""));
    let again = person_gate::state::read_log(&text, &roots).expect("the stored state verifies");
    assert_eq!(again.keys[0].api, CredentialApi::WindowsKeyCredential);
    // Its approvals verify against the stored key.
    let grant = Grant::new(
        ActionKind::TrustProject,
        "p",
        "h",
        person_gate::grant::SCOPE_KEPT,
        None,
    )
    .unwrap();
    let (signed, _) = ops::approve(&auth, &state, grant, |_| 0).expect("an approval");
    assert_eq!(signed.assertion.credential_id, key.key.credential_id);
}

#[test]
fn every_check_of_a_good_key_api_attestation_passes() {
    let (_, point) = test_key();
    let (att, chain) = SoftKeyAttestation::new(&point).build();
    let report = examine(
        &att,
        &chain,
        &es256(&point),
        &test_roots(),
        Some(now_secs()),
    );
    assert!(report.passed(), "{report}");
    assert_eq!(report.checks.len(), CHECKS.len());
    // The report names what it parsed, without secrets.
    let text = report.to_string();
    assert!(text.contains("certified key: ECC P-256"), "{text}");
    assert!(text.contains("verdict: the key is proven"), "{text}");
}

#[test]
fn a_key_api_attestation_chained_to_an_unknown_root_is_refused() {
    let (_, point) = test_key();
    let mut a = SoftKeyAttestation::new(&point);
    a.unknown_root = true;
    let (att, chain) = a.build();
    let (check, _) = refused_at(&att, &chain, &es256(&point), &test_roots());
    assert_eq!(check, "chain to root");
    // The bundled roots alone (no test root) refuse the good one too.
    let (att, chain) = SoftKeyAttestation::new(&point).build();
    let (check, _) = refused_at(&att, &chain, &es256(&point), &Roots::bundled());
    assert_eq!(check, "chain to root");
    // A root carried in the chain buffer itself adds no trust.
    let mut a = SoftKeyAttestation::new(&point);
    a.unknown_root = true;
    a.with_root = true;
    let (att, chain) = a.build();
    let (check, _) = refused_at(&att, &chain, &es256(&point), &test_roots());
    assert_eq!(check, "chain to root");
}

#[test]
fn a_key_api_attestation_with_a_bad_aik_signature_is_refused() {
    let (_, point) = test_key();
    let mut a = SoftKeyAttestation::new(&point);
    a.corrupt_signature = true;
    let (att, chain) = a.build();
    let (check, why) = refused_at(&att, &chain, &es256(&point), &test_roots());
    assert_eq!(check, "AIK signature");
    assert!(why.contains("did not sign"), "{why}");
}

#[test]
fn a_key_api_attestation_certifying_another_key_than_its_key_blob_is_refused() {
    let (_, point) = test_key();
    let mut a = SoftKeyAttestation::new(&point);
    a.certify_other_name = true;
    let (att, chain) = a.build();
    let (check, _) = refused_at(&att, &chain, &es256(&point), &test_roots());
    assert_eq!(check, "certified name");
}

#[test]
fn a_key_api_attestation_of_another_public_key_than_the_credentials_is_refused() {
    let (_, point) = test_key();
    let (_, other) = test_key();
    let (att, chain) = SoftKeyAttestation::new(&point).build();
    let (check, _) = refused_at(&att, &chain, &es256(&other), &test_roots());
    assert_eq!(check, "credential key");
}

#[test]
fn a_key_api_attestation_of_a_key_that_can_leave_the_tpm_is_refused() {
    let (_, point) = test_key();
    for (bit, says) in [
        (1u32 << 1, "fixedTPM"),
        (1 << 4, "fixedParent"),
        (1 << 5, "sensitiveDataOrigin"),
    ] {
        let mut a = SoftKeyAttestation::new(&point);
        a.attributes &= !bit;
        let (att, chain) = a.build();
        let (check, why) = refused_at(&att, &chain, &es256(&point), &test_roots());
        assert_eq!(check, "key attributes");
        assert!(why.contains(says), "{why}");
    }
}

#[test]
fn a_truncated_key_api_attestation_is_refused_at_every_length() {
    let (_, point) = test_key();
    let (att, chain) = SoftKeyAttestation::new(&point).build();
    for n in 0..att.len() {
        let report = examine(&att[..n], &chain, &es256(&point), &test_roots(), None);
        assert!(!report.passed(), "accepted at {n} bytes");
    }
    for n in 0..chain.len() {
        let report = examine(&att, &chain[..n], &es256(&point), &test_roots(), None);
        assert!(!report.passed(), "accepted a chain cut at {n} bytes");
    }
}

#[test]
fn a_key_api_attestation_with_trailing_bytes_is_refused() {
    let (_, point) = test_key();
    let (mut att, chain) = SoftKeyAttestation::new(&point).build();
    att.push(0);
    let (check, why) = refused_at(&att, &chain, &es256(&point), &test_roots());
    assert_eq!(check, "attestation blob");
    assert!(why.contains("do not add up"), "{why}");
    let (att, mut chain) = SoftKeyAttestation::new(&point).build();
    chain.push(0);
    let (check, _) = refused_at(&att, &chain, &es256(&point), &test_roots());
    assert_eq!(check, "certificate chain");
}

#[test]
fn the_chain_buffer_may_carry_its_certificates_one_after_another_or_in_a_pkcs7_bundle() {
    let (_, point) = test_key();
    let mut a = SoftKeyAttestation::new(&point);
    a.with_root = true;
    let (att, chain) = a.build();
    assert!(examine(&att, &chain, &es256(&point), &test_roots(), None).passed());
    // The same certificates as a PKCS #7 signedData.
    let certs = keycred::parse_chain(&chain).unwrap();
    assert_eq!(certs.len(), 2);
    let bundle = pkcs7(&chain);
    assert_eq!(keycred::parse_chain(&bundle).unwrap(), certs);
    assert!(examine(&att, &bundle, &es256(&point), &test_roots(), None).passed());
    // The full key attestation statement around the same key attestation.
    let wrapped = statement(&att);
    assert!(examine(&wrapped, &chain, &es256(&point), &test_roots(), None).passed());
}

#[test]
fn a_key_api_registration_needs_the_keys_own_signature_over_its_challenge() {
    let roots = test_roots();
    let challenge = [7u8; 32];
    let (reg, _) = registration(&challenge, |_| {});
    let key = verify_registration(&reg, &challenge, &roots, Some(now_secs())).unwrap();
    assert_eq!(key.kind, KeyKind::Platform);
    // Over another challenge: refused.
    assert!(verify_registration(&reg, &[8u8; 32], &roots, Some(now_secs())).is_err());
    // Signed by another key than the attested one: refused.
    let (pkcs8, point) = test_key();
    let (other, _) = test_key();
    let (att, chain) = SoftKeyAttestation::new(&point).build();
    let reg = keycred::registration(
        keycred::new_credential_name().unwrap().as_bytes(),
        &person_gate::local::es256_cose(&point).unwrap(),
        &att,
        &chain,
        &client_data(Ceremony::Create, &challenge),
        |m| Ok(test_sign(&other, m)),
    )
    .unwrap();
    assert_eq!(
        verify_registration(&reg, &challenge, &roots, Some(now_secs())),
        Err(GateError::BadSignature)
    );
    let _ = pkcs8;
    // A registration whose attestation is bent is refused with the check
    // that failed named.
    let (reg, _) = registration(&challenge, |a| a.corrupt_signature = true);
    match verify_registration(&reg, &challenge, &roots, Some(now_secs())) {
        Err(GateError::Refused(why)) => assert!(why.contains("AIK signature"), "{why}"),
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn the_key_api_mark_must_match_the_registration() {
    let roots = test_roots();
    for (mode, flip_to) in [
        (Mode::KeyCredential, CredentialApi::Standard),
        (Mode::Platform, CredentialApi::WindowsKeyCredential),
    ] {
        let auth = SoftAuthenticator::new(mode);
        let (mut log, _) = ops::setup(
            &auth,
            &roots,
            "k",
            Attachment::Platform,
            Settings::default(),
        )
        .unwrap();
        log.entries[0].body.credentials[0].api = flip_to;
        let text = serde_json::to_string(&log).unwrap();
        assert!(
            person_gate::state::read_log(&text, &roots).is_err(),
            "a {mode:?} key marked {flip_to:?} was accepted"
        );
    }
}

#[test]
fn a_state_without_the_interface_mark_reads_as_before() {
    let auth = SoftAuthenticator::new(Mode::Platform);
    let roots = test_roots();
    let (log, _) = ops::setup(
        &auth,
        &roots,
        "k",
        Attachment::Platform,
        Settings::default(),
    )
    .unwrap();
    let text = serde_json::to_string(&log).unwrap();
    assert!(!text.contains("\"api\""), "{text}");
    let state = person_gate::state::read_log(&text, &roots).unwrap();
    assert_eq!(state.keys[0].api, CredentialApi::Standard);
}

/// DER: one element.
fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend_from_slice(&[0x81, n as u8]);
    } else {
        out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]);
    }
    out.extend_from_slice(body);
    out
}

/// `certs` (DER, one after another) as a PKCS #7 signedData.
fn pkcs7(certs: &[u8]) -> Vec<u8> {
    let oid_signed = [
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02,
    ];
    let oid_data = [
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01,
    ];
    let mut signed = tlv(0x02, &[1]);
    signed.extend(tlv(0x31, &[]));
    signed.extend(tlv(0x30, &oid_data));
    signed.extend(tlv(0xa0, certs));
    signed.extend(tlv(0x31, &[]));
    let mut content = oid_signed.to_vec();
    content.extend(tlv(0xa0, &tlv(0x30, &signed)));
    tlv(0x30, &content)
}

/// A key attestation statement (`KAST`) around `key_attestation`.
fn statement(key_attestation: &[u8]) -> Vec<u8> {
    let id_binding = [1u8, 2, 3];
    let aik_opaque = [4u8; 5];
    let mut out = Vec::new();
    for v in [
        0x5453_414bu32,
        1,
        2,
        7 * 4,
        id_binding.len() as u32,
        key_attestation.len() as u32,
        aik_opaque.len() as u32,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&id_binding);
    out.extend_from_slice(key_attestation);
    out.extend_from_slice(&aik_opaque);
    out
}
