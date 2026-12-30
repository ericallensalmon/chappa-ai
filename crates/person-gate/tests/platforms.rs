//! The negative controls of the macOS and Linux credential paths: the
//! Secure Enclave key (checked live; a software stand-in here) and
//! security keys spoken to over HID, touch only (a software key behind the
//! real framing and protocol code: CTAP2 and U2F).

use std::sync::Arc;
use std::time::{Duration, Instant};

use person_gate::attest::KeyKind;
use person_gate::authenticator::{
    client_data, AssertRequest, Assertion, Attachment, AuthError, Authenticator, Ceremony,
    RegisterRequest, Registration,
};
use person_gate::ctap;
use person_gate::ops;
use person_gate::roots::Roots;
use person_gate::soft::{test_roots, Mode, SoftAuthenticator};
use person_gate::soft_ctap::{SoftCtapKey, SoftKeyOptions};
use person_gate::state::Settings;
use person_gate::verify::{verify_assertion, verify_registration};
use person_gate::{now_secs, random_bytes};

// ---- Secure Enclave ---------------------------------------------------------

#[test]
fn a_secure_enclave_key_is_accepted_only_with_the_live_check_of_this_mac() {
    let auth = SoftAuthenticator::new(Mode::SecureEnclave);
    let challenge = random_bytes().unwrap();
    let reg = auth.make_credential(&client_data(Ceremony::Create, &challenge));
    let here = test_roots().with_enclave(auth.enclave_check());
    let key = verify_registration(&reg, &challenge, &here, Some(now_secs())).unwrap();
    assert_eq!(key.kind, KeyKind::Platform);
    let a = auth.sign_with(0, &client_data(Ceremony::Get, &challenge));
    verify_assertion(&key, &a, &challenge, 0).unwrap();

    // Without the live check (any build but the Mac's), and with the check
    // of another Mac, the same registration is refused.
    let err = verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("Mac that made it"), "{err}");
    let other = SoftAuthenticator::new(Mode::SecureEnclave);
    let elsewhere = test_roots().with_enclave(other.enclave_check());
    let err = verify_registration(&reg, &challenge, &elsewhere, Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("not in this Mac"), "{err}");
}

#[test]
fn a_secure_enclave_key_that_signs_without_a_person_is_refused() {
    let auth = SoftAuthenticator::new(Mode::EnclaveWithoutPresence);
    let challenge = random_bytes().unwrap();
    let reg = auth.make_credential(&client_data(Ceremony::Create, &challenge));
    let roots = test_roots().with_enclave(auth.enclave_check());
    let err = verify_registration(&reg, &challenge, &roots, Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("without a person"), "{err}");
}

/// Swap the `sig` of an attestation object's statement.
fn with_sig(obj: &[u8], sig: Vec<u8>) -> Vec<u8> {
    use ciborium::value::Value;
    let mut v: Value = ciborium::from_reader(obj).unwrap();
    for (k, stmt) in v.as_map_mut().unwrap() {
        if k.as_text() == Some("attStmt") {
            for (sk, sv) in stmt.as_map_mut().unwrap() {
                if sk.as_text() == Some("sig") {
                    *sv = Value::Bytes(sig.clone());
                }
            }
        }
    }
    let mut out = Vec::new();
    ciborium::into_writer(&v, &mut out).unwrap();
    out
}

fn sig_of(obj: &[u8]) -> Vec<u8> {
    let v: ciborium::value::Value = ciborium::from_reader(obj).unwrap();
    let stmt = v
        .as_map()
        .unwrap()
        .iter()
        .find(|(k, _)| k.as_text() == Some("attStmt"))
        .unwrap()
        .1
        .as_map()
        .unwrap()
        .clone();
    stmt.iter()
        .find(|(k, _)| k.as_text() == Some("sig"))
        .unwrap()
        .1
        .as_bytes()
        .unwrap()
        .clone()
}

#[test]
fn a_secure_enclave_registration_not_signed_by_its_own_key_is_refused() {
    let auth = SoftAuthenticator::new(Mode::SecureEnclave);
    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Create, &challenge);
    let mut reg = auth.make_credential(&cd);
    let roots = test_roots().with_enclave(auth.enclave_check());
    verify_registration(&reg, &challenge, &roots, Some(now_secs())).unwrap();
    // The statement signed by another key over the same bytes.
    let other = SoftAuthenticator::new(Mode::SecureEnclave);
    let forged = other.make_credential(&cd);
    reg.attestation_object = with_sig(&reg.attestation_object, sig_of(&forged.attestation_object));
    let err = verify_registration(&reg, &challenge, &roots, Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("does not verify"), "{err}");
}

#[test]
fn a_secure_enclave_assertion_is_refused_while_a_security_key_is_required() {
    // A security key first, then a Secure Enclave key added with it, then
    // the requirement turned on: the enclave key no longer approves.
    let key = Arc::new(SoftAuthenticator::new(Mode::SecurityKey));
    let mac = Arc::new(SoftAuthenticator::new(Mode::SecureEnclave));
    let roots = test_roots().with_enclave(mac.enclave_check());
    let (log, state) = ops::setup(
        key.as_ref(),
        &roots,
        "key",
        Attachment::Any,
        Settings::default(),
    )
    .unwrap();
    let both = Split {
        register: mac.clone(),
        assert: key.clone(),
    };
    let (log, state) = ops::change(
        &both,
        &roots,
        &log,
        ops::with_new_key(&state, "Touch ID"),
        Attachment::Any,
    )
    .unwrap();
    assert!(state.keys.iter().any(|k| k.key.kind == KeyKind::Platform));
    let mut body = state.body.clone();
    body.settings.require_security_key = true;
    let (_, state) = ops::change(key.as_ref(), &roots, &log, body, Attachment::Any).unwrap();
    let challenge = random_bytes().unwrap();
    let a = mac.sign_with(0, &client_data(Ceremony::Get, &challenge));
    let err = state
        .verify_assertion(
            &a,
            &challenge,
            0,
            person_gate::verify::Verification::Presence,
        )
        .unwrap_err();
    assert!(err.to_string().contains("only a security key"), "{err}");
}

/// Registers with one authenticator, asserts with another.
struct Split {
    register: Arc<dyn Authenticator>,
    assert: Arc<dyn Authenticator>,
}

impl Authenticator for Split {
    fn name(&self) -> &str {
        "split"
    }
    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError> {
        self.register.register(req)
    }
    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError> {
        self.assert.assert(req)
    }
    fn cancel(&self) {}
}

// ---- Security keys over HID: touch only, never a PIN -------------------------

fn never() -> bool {
    false
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}

/// The roots the Linux app uses, with the test roots injected.
fn linux_roots() -> Roots {
    test_roots().with_fido_u2f(true)
}

fn key(opts: SoftKeyOptions) -> (Arc<SoftAuthenticator>, SoftCtapKey) {
    let soft = Arc::new(SoftAuthenticator::new(Mode::SecurityKey));
    // A real key reports no verification when none was asked for.
    soft.set_verified(false);
    let dev = SoftCtapKey::new(soft.clone(), opts);
    (soft, dev)
}

/// Register on `dev` and check the result with `roots`.
fn register(dev: &SoftCtapKey, exclude: &[Vec<u8>]) -> ([u8; 32], Registration) {
    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Create, &challenge);
    let obj = ctap::register_on(dev, &cd, &[7; 16], "gate", exclude, deadline(), &never).unwrap();
    (
        challenge,
        Registration {
            attestation_object: obj,
            client_data_json: cd,
        },
    )
}

fn assert_with(dev: &SoftCtapKey, allow: &[Vec<u8>]) -> ([u8; 32], Assertion) {
    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Get, &challenge);
    let (id, auth, sig) = ctap::assert_on(dev, &cd, allow, deadline(), &never).unwrap();
    (
        challenge,
        Assertion {
            credential_id: id,
            authenticator_data: auth,
            client_data_json: cd,
            signature: sig,
        },
    )
}

fn fmt_of(obj: &[u8]) -> String {
    let v: ciborium::value::Value = ciborium::from_reader(obj).unwrap();
    v.as_map()
        .unwrap()
        .iter()
        .find(|(k, _)| k.as_text() == Some("fmt"))
        .unwrap()
        .1
        .as_text()
        .unwrap()
        .to_owned()
}

#[test]
fn a_security_key_over_ctap_registers_and_approves_with_a_touch_and_no_verification() {
    let (_, dev) = key(SoftKeyOptions {
        ctap2: true,
        pin_set: false,
        make_cred_uv_not_rqd: false,
        demands_pin_anyway: false,
    });
    let (challenge, reg) = register(&dev, &[]);
    assert_eq!(fmt_of(&reg.attestation_object), "packed");
    let key = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap();
    assert_eq!(key.kind, KeyKind::SecurityKey);
    assert!(!key.uv, "no verification was asked, none is expected later");
    // The same key from the bundled roots only: refused (software root).
    assert!(verify_registration(&reg, &challenge, &Roots::bundled(), Some(now_secs())).is_err());

    let allow = vec![key.credential_id.clone()];
    let (challenge, a) = assert_with(&dev, &allow);
    verify_assertion(&key, &a, &challenge, 0).unwrap();
    assert!(!dev.asked_for_verification());

    // Excluded when already registered.
    let cd = client_data(Ceremony::Create, &random_bytes().unwrap());
    let err =
        ctap::register_on(&dev, &cd, &[7; 16], "gate", &allow, deadline(), &never).unwrap_err();
    assert!(err.to_string().contains("already registered"), "{err}");
}

#[test]
fn a_security_key_with_a_pin_set_registers_and_approves_without_the_pin() {
    let (_, dev) = key(SoftKeyOptions {
        ctap2: true,
        pin_set: true,
        make_cred_uv_not_rqd: true,
        demands_pin_anyway: false,
    });
    let (challenge, reg) = register(&dev, &[]);
    assert_eq!(dev.registered_over(), (true, false));
    let key = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap();
    assert!(!key.uv);
    let (challenge, a) = assert_with(&dev, std::slice::from_ref(&key.credential_id));
    verify_assertion(&key, &a, &challenge, 0).unwrap();
    assert!(
        !dev.asked_for_verification(),
        "the app asked the key for its PIN or for verification"
    );
}

#[test]
fn a_key_that_needs_its_pin_for_ctap2_registers_over_u2f_and_approves_with_a_touch() {
    let (_, dev) = key(SoftKeyOptions {
        ctap2: true,
        pin_set: true,
        make_cred_uv_not_rqd: false,
        demands_pin_anyway: false,
    });
    let (challenge, reg) = register(&dev, &[]);
    assert_eq!(dev.registered_over(), (false, true));
    assert_eq!(fmt_of(&reg.attestation_object), "fido-u2f");
    let key = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap();
    assert_eq!(key.kind, KeyKind::SecurityKey);
    assert!(!key.uv);
    let allow = vec![key.credential_id.clone()];
    let (challenge, a) = assert_with(&dev, &allow);
    verify_assertion(&key, &a, &challenge, 0).unwrap();
    assert!(!dev.asked_for_verification());
    // Already registered: the U2F path refuses it too.
    let cd = client_data(Ceremony::Create, &random_bytes().unwrap());
    let err =
        ctap::register_on(&dev, &cd, &[7; 16], "gate", &allow, deadline(), &never).unwrap_err();
    assert!(err.to_string().contains("already registered"), "{err}");
}

#[test]
fn a_key_that_demands_its_pin_despite_its_options_falls_back_to_u2f() {
    let (_, dev) = key(SoftKeyOptions {
        ctap2: true,
        pin_set: false,
        make_cred_uv_not_rqd: false,
        demands_pin_anyway: true,
    });
    let (challenge, reg) = register(&dev, &[]);
    assert_eq!(dev.registered_over(), (false, true));
    let key = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap();
    assert!(!key.uv);
    assert!(!dev.asked_for_verification());
}

#[test]
fn a_u2f_only_key_registers_and_approves_over_u2f() {
    let (_, dev) = key(SoftKeyOptions {
        ctap2: false,
        pin_set: false,
        make_cred_uv_not_rqd: false,
        demands_pin_anyway: false,
    });
    let (challenge, reg) = register(&dev, &[]);
    let key = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap();
    let (challenge, a) = assert_with(&dev, std::slice::from_ref(&key.credential_id));
    verify_assertion(&key, &a, &challenge, 0).unwrap();
    // A second assertion: the counter moves on.
    let (challenge, b) = assert_with(&dev, std::slice::from_ref(&key.credential_id));
    verify_assertion(&key, &b, &challenge, 1).unwrap();
    // Assertions are bound to their own challenge.
    assert!(verify_assertion(&key, &a, &challenge, 0).is_err());
}

#[test]
fn a_fido_u2f_attestation_chaining_to_an_unknown_root_is_refused() {
    let (soft, dev) = key(SoftKeyOptions {
        ctap2: false,
        pin_set: false,
        make_cred_uv_not_rqd: false,
        demands_pin_anyway: false,
    });
    soft.set_mode(Mode::UnknownRoot);
    let (challenge, reg) = register(&dev, &[]);
    let err = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("trusted hardware root"), "{err}");
    // Chained to the test root but checked against the bundled roots only.
    soft.set_mode(Mode::SecurityKey);
    let (challenge, reg) = register(&dev, &[]);
    let bundled = Roots::bundled().with_fido_u2f(true);
    assert!(verify_registration(&reg, &challenge, &bundled, Some(now_secs())).is_err());
}

#[test]
fn a_fido_u2f_attestation_is_refused_outside_the_linux_security_key_path() {
    let (_, dev) = key(SoftKeyOptions {
        ctap2: false,
        pin_set: false,
        make_cred_uv_not_rqd: false,
        demands_pin_anyway: false,
    });
    let (challenge, reg) = register(&dev, &[]);
    let err = verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("fido-u2f"), "{err}");
}

#[test]
fn a_fido_u2f_registration_whose_signature_does_not_cover_it_is_refused() {
    let (_, dev) = key(SoftKeyOptions {
        ctap2: false,
        pin_set: false,
        make_cred_uv_not_rqd: false,
        demands_pin_anyway: false,
    });
    let (challenge, reg) = register(&dev, &[]);
    // The same registration presented for another challenge.
    let other = random_bytes().unwrap();
    let moved = Registration {
        attestation_object: reg.attestation_object.clone(),
        client_data_json: client_data(Ceremony::Create, &other),
    };
    assert!(verify_registration(&moved, &other, &linux_roots(), Some(now_secs())).is_err());
    // Another registration's signature.
    let (_, second) = register(&dev, &[]);
    let mut forged = reg.clone();
    forged.attestation_object =
        with_sig(&reg.attestation_object, sig_of(&second.attestation_object));
    let err =
        verify_registration(&forged, &challenge, &linux_roots(), Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("does not verify"), "{err}");
}

/// What each platform's app accepts beyond the vendor-attested formats:
/// `fido-u2f` (security keys the app registers over U2F) only on Linux, a
/// Secure Enclave key only on macOS (live-checked), neither on Windows.
#[test]
fn the_platform_roots_accept_u2f_only_on_linux_and_an_enclave_key_only_on_macos() {
    let roots = Roots::for_this_platform();
    assert_eq!(roots.local().fido_u2f, cfg!(target_os = "linux"));
    assert_eq!(roots.local().enclave.is_some(), cfg!(target_os = "macos"));
    assert!(!Roots::bundled().local().fido_u2f);
    assert!(Roots::bundled().local().enclave.is_none());
}
