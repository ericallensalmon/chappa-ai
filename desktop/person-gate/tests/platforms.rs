//! The negative controls of the macOS and Linux credential kinds: the
//! Secure Enclave key (checked live; a software stand-in here), the
//! passphrase key, and security keys spoken to over CTAP2 (a software key
//! behind the real framing and protocol code).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use person_gate::attest::KeyKind;
use person_gate::authenticator::{
    client_data, AssertRequest, Assertion, Attachment, AuthError, Authenticator, Ceremony,
    RegisterRequest, Registration, SecretAnswer, SecretKind, SecretPrompt,
};
use person_gate::ctap;
use person_gate::local::{self, KdfParams, PassphraseAuthenticator, PassphraseId, KDF};
use person_gate::ops;
use person_gate::roots::Roots;
use person_gate::soft::{test_roots, Mode, SoftAuthenticator};
use person_gate::soft_ctap::SoftCtapKey;
use person_gate::state::{verify_log, Settings};
use person_gate::verify::{verify_assertion, verify_registration};
use person_gate::{now_secs, random_bytes};

const PASS: &str = "correct horse battery staple";

/// Answers every prompt with the next queued answer.
struct Answers(Mutex<Vec<SecretAnswer>>);

impl Answers {
    fn new(a: &[&str]) -> Arc<Answers> {
        Arc::new(Answers(Mutex::new(
            a.iter()
                .rev()
                .map(|s| SecretAnswer::Secret((*s).to_owned()))
                .collect(),
        )))
    }
}

impl SecretPrompt for Answers {
    fn ask(&self, _: SecretKind, _: &str) -> Result<SecretAnswer, AuthError> {
        self.0.lock().unwrap().pop().ok_or(AuthError::Cancelled)
    }
}

fn linux_roots() -> Roots {
    test_roots().with_passphrase(true)
}

fn register_over(auth: &dyn Authenticator, attachment: Attachment) -> ([u8; 32], Registration) {
    let challenge = random_bytes().unwrap();
    let reg = auth
        .register(&RegisterRequest {
            client_data_json: client_data(Ceremony::Create, &challenge),
            user_id: vec![1; 16],
            user_name: "gate".into(),
            exclude: vec![],
            attachment,
            timeout_ms: 1000,
        })
        .expect("registration");
    (challenge, reg)
}

fn assert_over(auth: &dyn Authenticator, allow: Vec<Vec<u8>>) -> ([u8; 32], Assertion) {
    let challenge = random_bytes().unwrap();
    let a = auth
        .assert(&AssertRequest {
            client_data_json: client_data(Ceremony::Get, &challenge),
            allow,
            uv: false,
            timeout_ms: 1000,
        })
        .expect("assertion");
    (challenge, a)
}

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
    let err = state.verify_assertion(&a, &challenge, 0).unwrap_err();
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

// ---- Passphrase -------------------------------------------------------------

#[test]
fn a_passphrase_key_registers_and_approves_where_no_built_in_authenticator_exists() {
    let auth = PassphraseAuthenticator::new(Answers::new(&[PASS, PASS]));
    let (challenge, reg) = register_over(&auth, Attachment::Passphrase);
    let key = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap();
    assert_eq!(key.kind, KeyKind::Passphrase);
    let (challenge, a) = assert_over(&auth, vec![key.credential_id.clone()]);
    verify_assertion(&key, &a, &challenge, 0).unwrap();
}

#[test]
fn a_passphrase_key_is_refused_where_a_built_in_authenticator_exists() {
    let auth = PassphraseAuthenticator::new(Answers::new(&[PASS]));
    let (challenge, reg) = register_over(&auth, Attachment::Passphrase);
    let err = verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap_err();
    assert!(
        err.to_string().contains("without a built-in authenticator"),
        "{err}"
    );
}

#[test]
fn a_wrong_passphrase_is_refused() {
    let auth = PassphraseAuthenticator::new(Answers::new(&[PASS, "correct horse battery stapler"]));
    let (challenge, reg) = register_over(&auth, Attachment::Passphrase);
    let key = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap();
    let (challenge, a) = assert_over(&auth, vec![key.credential_id.clone()]);
    assert!(verify_assertion(&key, &a, &challenge, 0).is_err());
}

#[test]
fn a_short_passphrase_or_a_cheap_derivation_is_refused() {
    let cd = client_data(Ceremony::Create, &random_bytes().unwrap());
    assert!(local::passphrase_registration("short", &cd).is_err());
    let cheap = PassphraseId {
        params: KdfParams {
            m_kib: 8 * 1024,
            t: 1,
            p: 1,
        },
        salt: random_bytes().unwrap(),
    };
    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Create, &challenge);
    let reg = local::passphrase_registration_with_id(PASS, &cheap.encode(), &cd).unwrap();
    let err = verify_registration(&reg, &challenge, &linux_roots(), Some(now_secs())).unwrap_err();
    assert!(err.to_string().contains("less work"), "{err}");
}

#[test]
fn a_passphrase_state_signed_with_a_different_salt_is_refused() {
    let auth = PassphraseAuthenticator::new(Answers::new(&[PASS]));
    let roots = linux_roots();
    let (log, state) = ops::setup(
        &auth,
        &roots,
        "passphrase",
        Attachment::Passphrase,
        Settings::default(),
    )
    .unwrap();
    let registered = state.keys[0].key.credential_id.clone();
    let other_salt = PassphraseId {
        params: KDF,
        salt: random_bytes().unwrap(),
    }
    .encode();
    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Get, &challenge);

    // The same passphrase with another salt is another key: as itself it
    // is not registered, and under the registered id it does not verify.
    let a = local::passphrase_assertion(PASS, &other_salt, &cd).unwrap();
    assert!(state.verify_assertion(&a, &challenge, 0).is_err());
    let mut swapped = a.clone();
    swapped.credential_id = registered.clone();
    assert!(state.verify_assertion(&swapped, &challenge, 0).is_err());
    // The right salt verifies (the control).
    let good = local::passphrase_assertion(PASS, &registered, &cd).unwrap();
    state.verify_assertion(&good, &challenge, 0).unwrap();

    // A change of the stored state approved by the passphrase with another
    // salt: the whole state stops verifying (read as setup required).
    let mut body = state.body.clone();
    body.settings.touch_window_minutes = 5;
    let change = person_gate::state::change_challenge(&state.head, &body);
    let forged =
        local::passphrase_assertion(PASS, &other_salt, &client_data(Ceremony::Get, &change))
            .unwrap();
    let mut forged_under_registered = forged.clone();
    forged_under_registered.credential_id = registered.clone();
    for a in [forged, forged_under_registered] {
        let mut edited = log.clone();
        edited.entries.push(person_gate::state::Entry {
            body: body.clone(),
            prev: state.head.clone(),
            assertion: Some(a),
        });
        assert!(verify_log(&edited, &roots, None).is_err());
    }
    // The control: the same change approved with the registered salt.
    let mut edited = log.clone();
    edited.entries.push(person_gate::state::Entry {
        body,
        prev: state.head.clone(),
        assertion: Some(
            local::passphrase_assertion(PASS, &registered, &client_data(Ceremony::Get, &change))
                .unwrap(),
        ),
    });
    verify_log(&edited, &roots, None).unwrap();
}

#[test]
fn a_passphrase_key_is_refused_while_a_security_key_is_required() {
    let key = Arc::new(SoftAuthenticator::new(Mode::SecurityKey));
    let pass = Arc::new(PassphraseAuthenticator::new(Answers::new(&[PASS])));
    let roots = linux_roots();
    let (log, state) = ops::setup(
        key.as_ref(),
        &roots,
        "key",
        Attachment::Any,
        Settings::default(),
    )
    .unwrap();
    let both = Split {
        register: pass.clone(),
        assert: key.clone(),
    };
    let (log, state) = ops::change(
        &both,
        &roots,
        &log,
        ops::with_new_key(&state, "passphrase"),
        Attachment::Passphrase,
    )
    .unwrap();
    let pp = state
        .keys
        .iter()
        .find(|k| k.key.kind == KeyKind::Passphrase)
        .unwrap()
        .key
        .credential_id
        .clone();
    let challenge = random_bytes().unwrap();
    let a =
        local::passphrase_assertion(PASS, &pp, &client_data(Ceremony::Get, &challenge)).unwrap();
    state.verify_assertion(&a, &challenge, 0).unwrap();

    let mut body = state.body.clone();
    body.settings.require_security_key = true;
    let (_, state) = ops::change(key.as_ref(), &roots, &log, body, Attachment::Any).unwrap();
    let err = state.verify_assertion(&a, &challenge, 0).unwrap_err();
    assert!(err.to_string().contains("only a security key"), "{err}");
    assert!(!state.credential_ids().contains(&pp));
}

// ---- Security keys over CTAP2 ---------------------------------------------

fn never() -> bool {
    false
}

#[test]
fn a_security_key_over_ctap_registers_and_approves_through_the_same_checks() {
    let soft = Arc::new(SoftAuthenticator::new(Mode::SecurityKey));
    soft.set_verified(false);
    let dev = SoftCtapKey::new(soft.clone(), None);
    let deadline = Instant::now() + Duration::from_secs(5);
    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Create, &challenge);
    let no_pin = || -> Result<String, AuthError> { panic!("no PIN is needed") };
    let obj =
        ctap::register_on(&dev, &cd, &[7; 16], "gate", &[], deadline, &never, &no_pin).unwrap();
    let reg = Registration {
        attestation_object: obj,
        client_data_json: cd,
    };
    let key = verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap();
    assert_eq!(key.kind, KeyKind::SecurityKey);
    assert!(!key.uv);
    // The same key from the bundled roots only: refused (software root).
    assert!(verify_registration(&reg, &challenge, &Roots::bundled(), Some(now_secs())).is_err());

    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Get, &challenge);
    let allow = vec![key.credential_id.clone()];
    let (id, auth, sig) =
        ctap::assert_on(&dev, &cd, &allow, false, deadline, &never, &no_pin).unwrap();
    let a = Assertion {
        credential_id: id,
        authenticator_data: auth,
        client_data_json: cd,
        signature: sig,
    };
    verify_assertion(&key, &a, &challenge, 0).unwrap();
    // Excluded when already registered.
    let cd = client_data(Ceremony::Create, &random_bytes().unwrap());
    let err = ctap::register_on(
        &dev, &cd, &[7; 16], "gate", &allow, deadline, &never, &no_pin,
    )
    .unwrap_err();
    assert!(err.to_string().contains("already registered"), "{err}");
}

#[test]
fn a_security_key_with_a_pin_needs_the_right_pin_and_its_assertions_must_be_verified() {
    let soft = Arc::new(SoftAuthenticator::new(Mode::SecurityKey));
    soft.set_verified(false);
    let dev = SoftCtapKey::new(soft.clone(), Some("4826"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let pin = |p: &'static str| move || -> Result<String, AuthError> { Ok(p.to_owned()) };

    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Create, &challenge);
    let err = ctap::register_on(
        &dev,
        &cd,
        &[7; 16],
        "gate",
        &[],
        deadline,
        &never,
        &pin("1111"),
    )
    .unwrap_err();
    assert!(err.to_string().contains("PIN is wrong"), "{err}");
    let obj = ctap::register_on(
        &dev,
        &cd,
        &[7; 16],
        "gate",
        &[],
        deadline,
        &never,
        &pin("4826"),
    )
    .unwrap();
    let reg = Registration {
        attestation_object: obj,
        client_data_json: cd,
    };
    let key = verify_registration(&reg, &challenge, &test_roots(), Some(now_secs())).unwrap();
    assert!(key.uv, "a PIN registration is user-verified");

    let allow = vec![key.credential_id.clone()];
    let challenge = random_bytes().unwrap();
    let cd = client_data(Ceremony::Get, &challenge);
    // Without the PIN the assertion is not verified: refused for this key.
    let (id, auth, sig) =
        ctap::assert_on(&dev, &cd, &allow, false, deadline, &never, &pin("4826")).unwrap();
    let a = Assertion {
        credential_id: id,
        authenticator_data: auth,
        client_data_json: cd.clone(),
        signature: sig,
    };
    assert!(verify_assertion(&key, &a, &challenge, 0).is_err());
    // A wrong PIN: refused by the key.
    assert!(ctap::assert_on(&dev, &cd, &allow, true, deadline, &never, &pin("0000")).is_err());
    // The right PIN: verified.
    let (id, auth, sig) =
        ctap::assert_on(&dev, &cd, &allow, true, deadline, &never, &pin("4826")).unwrap();
    let a = Assertion {
        credential_id: id,
        authenticator_data: auth,
        client_data_json: cd,
        signature: sig,
    };
    let last = 1;
    verify_assertion(&key, &a, &challenge, last).unwrap();
}

/// What each platform's app accepts without a vendor chain: a passphrase
/// key only on Linux, a Secure Enclave key only on macOS (live-checked),
/// neither on Windows, where Windows Hello and security keys attest.
#[test]
fn the_platform_roots_accept_a_passphrase_only_on_linux_and_an_enclave_key_only_on_macos() {
    let roots = Roots::for_this_platform();
    assert_eq!(roots.local().passphrase, cfg!(target_os = "linux"));
    assert_eq!(roots.local().enclave.is_some(), cfg!(target_os = "macos"));
    assert!(!Roots::bundled().local().passphrase);
    assert!(Roots::bundled().local().enclave.is_none());
}
