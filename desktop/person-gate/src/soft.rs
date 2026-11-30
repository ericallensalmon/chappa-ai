//! A software authenticator, for tests only (the `soft-authenticator`
//! feature, which a release build refuses to compile).
//!
//! It answers like a real one: P-256 credentials, `packed` attestation
//! chained to a test root, or `tpm` attestation with a test AIK chained to
//! a test TPM root. The roots are made once per process and go into the
//! same [`Roots`] list the bundled vendor roots are in ([`test_roots`]). It
//! can also misbehave on purpose (no attestation, self attestation, a chain
//! to an unknown root, no user presence) for the negative controls.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use ciborium::value::Value;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

use crate::authdata::{FLAG_AT, FLAG_UP, FLAG_UV};
use crate::authenticator::{
    AssertRequest, Assertion, AuthError, Authenticator, RegisterRequest, Registration,
};
use crate::cose::{self, key};
use crate::roots::{Family, Roots};
use crate::soft_der as der;
use crate::{sha256, RP_ID};

/// The AAGUID the test authenticator reports.
pub const TEST_AAGUID: [u8; 16] = *b"chappa-soft-auth";

struct Ca {
    pkcs8: Vec<u8>,
    cert: Vec<u8>,
    subject: Vec<u8>,
}

fn rng() -> SystemRandom {
    SystemRandom::new()
}

fn new_key() -> Vec<u8> {
    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng())
        .expect("a test key")
        .as_ref()
        .to_vec()
}

fn pair(pkcs8: &[u8]) -> EcdsaKeyPair {
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8, &rng()).expect("a test key")
}

fn sign(pkcs8: &[u8], msg: &[u8]) -> Vec<u8> {
    pair(pkcs8)
        .sign(&rng(), msg)
        .expect("signing")
        .as_ref()
        .to_vec()
}

fn public_point(pkcs8: &[u8]) -> Vec<u8> {
    pair(pkcs8).public_key().as_ref().to_vec()
}

fn make_ca(cn: &str) -> Ca {
    let pkcs8 = new_key();
    let subject = der::name(&[("2.5.4.3", cn)]);
    let bc = der::seq(&[der::boolean(true)]);
    let tbs = der::tbs(
        1,
        &subject,
        &subject,
        &der::spki_p256(&public_point(&pkcs8)),
        &[der::ext("2.5.29.19", true, &bc)],
    );
    let cert = der::cert(&tbs, &sign(&pkcs8, &tbs));
    Ca {
        pkcs8,
        cert,
        subject,
    }
}

fn ca(which: Family) -> &'static Ca {
    static KEY: OnceLock<Ca> = OnceLock::new();
    static TPM: OnceLock<Ca> = OnceLock::new();
    match which {
        Family::SecurityKey => KEY.get_or_init(|| make_ca("Test Security Key Root")),
        Family::Tpm => TPM.get_or_init(|| make_ca("Test TPM Root")),
    }
}

fn unknown_ca() -> &'static Ca {
    static OTHER: OnceLock<Ca> = OnceLock::new();
    OTHER.get_or_init(|| make_ca("Unknown Root"))
}

/// The bundled roots plus the test roots of both families.
pub fn test_roots() -> Roots {
    Roots::bundled()
        .with_test_root(Family::SecurityKey, &ca(Family::SecurityKey).cert)
        .with_test_root(Family::Tpm, &ca(Family::Tpm).cert)
}

/// How a registration answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A security key: `packed`, chained to the test root.
    SecurityKey,
    /// A platform authenticator: `tpm`, chained to the test TPM root.
    Platform,
    /// `none`: no attestation at all.
    NoAttestation,
    /// `packed` without `x5c`: the credential vouches for itself.
    SelfAttestation,
    /// `packed`, chained to a root nobody bundled.
    UnknownRoot,
}

struct Cred {
    id: Vec<u8>,
    pkcs8: Vec<u8>,
    count: u32,
}

/// The software authenticator.
pub struct SoftAuthenticator {
    mode: Mutex<Mode>,
    creds: Mutex<Vec<Cred>>,
    present: Mutex<bool>,
    verified: Mutex<bool>,
    calls: AtomicUsize,
    /// When set, every assertion signs with this credential whatever the
    /// request allows (a key that is not registered, for negative tests).
    force_cred: Mutex<Option<usize>>,
}

impl SoftAuthenticator {
    pub fn new(mode: Mode) -> SoftAuthenticator {
        SoftAuthenticator {
            mode: Mutex::new(mode),
            creds: Mutex::new(Vec::new()),
            present: Mutex::new(true),
            verified: Mutex::new(true),
            calls: AtomicUsize::new(0),
            force_cred: Mutex::new(None),
        }
    }

    pub fn set_mode(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    /// Whether the next answers report a person present.
    pub fn set_present(&self, present: bool) {
        *self.present.lock().unwrap() = present;
    }

    pub fn set_verified(&self, verified: bool) {
        *self.verified.lock().unwrap() = verified;
    }

    /// How many times `register` or `assert` was called.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Sign every later assertion with the `n`th credential made here.
    pub fn force_credential(&self, n: Option<usize>) {
        *self.force_cred.lock().unwrap() = n;
    }

    /// The `n`th credential's id.
    pub fn credential_id(&self, n: usize) -> Vec<u8> {
        self.creds.lock().unwrap()[n].id.clone()
    }

    fn flags(&self) -> u8 {
        let mut f = 0;
        if *self.present.lock().unwrap() {
            f |= FLAG_UP;
        }
        if *self.verified.lock().unwrap() {
            f |= FLAG_UV;
        }
        f
    }

    /// Register without the trait (tests that want the raw answer).
    pub fn make_credential(&self, client_data_json: &[u8]) -> Registration {
        let mode = *self.mode.lock().unwrap();
        let pkcs8 = new_key();
        let id = crate::random_bytes().expect("random").to_vec();
        let point = public_point(&pkcs8);
        let cose_key = Value::Map(vec![
            (key(1), key(2)),
            (key(3), key(cose::ES256)),
            (key(-1), key(1)),
            (key(-2), Value::Bytes(point[1..33].to_vec())),
            (key(-3), Value::Bytes(point[33..].to_vec())),
        ]);
        let mut cose_bytes = Vec::new();
        ciborium::into_writer(&cose_key, &mut cose_bytes).unwrap();
        let mut auth = sha256(RP_ID.as_bytes()).to_vec();
        auth.push(self.flags() | FLAG_AT);
        auth.extend_from_slice(&0u32.to_be_bytes());
        auth.extend_from_slice(&TEST_AAGUID);
        auth.extend_from_slice(&(id.len() as u16).to_be_bytes());
        auth.extend_from_slice(&id);
        auth.extend_from_slice(&cose_bytes);
        let mut signed = auth.clone();
        signed.extend_from_slice(&sha256(client_data_json));

        let text = |s: &str| Value::Text(s.into());
        let (fmt, stmt) = match mode {
            Mode::NoAttestation => ("none", vec![]),
            Mode::SelfAttestation => (
                "packed",
                vec![
                    (text("alg"), key(cose::ES256)),
                    (text("sig"), Value::Bytes(sign(&pkcs8, &signed))),
                ],
            ),
            Mode::SecurityKey | Mode::UnknownRoot => {
                let issuer = if mode == Mode::SecurityKey {
                    ca(Family::SecurityKey)
                } else {
                    unknown_ca()
                };
                let att_key = new_key();
                let subject = der::name(&[
                    ("2.5.4.6", "US"),
                    ("2.5.4.10", "Test"),
                    ("2.5.4.11", "Authenticator Attestation"),
                    ("2.5.4.3", "Test Key"),
                ]);
                let bc = der::seq(&[]);
                let aaguid = der::octets(&TEST_AAGUID);
                let tbs = der::tbs(
                    2,
                    &issuer.subject,
                    &subject,
                    &der::spki_p256(&public_point(&att_key)),
                    &[
                        der::ext("2.5.29.19", true, &bc),
                        der::ext("1.3.6.1.4.1.45724.1.1.4", false, &aaguid),
                    ],
                );
                let leaf = der::cert(&tbs, &sign(&issuer.pkcs8, &tbs));
                (
                    "packed",
                    vec![
                        (text("alg"), key(cose::ES256)),
                        (text("sig"), Value::Bytes(sign(&att_key, &signed))),
                        (text("x5c"), Value::Array(vec![Value::Bytes(leaf)])),
                    ],
                )
            }
            Mode::Platform => {
                let root = ca(Family::Tpm);
                let aik = new_key();
                let mut pub_area = Vec::new();
                pub_area.extend_from_slice(&0x0023u16.to_be_bytes());
                pub_area.extend_from_slice(&0x000bu16.to_be_bytes());
                pub_area.extend_from_slice(&0x0006_0472u32.to_be_bytes());
                pub_area.extend_from_slice(&0u16.to_be_bytes());
                pub_area.extend_from_slice(&0x0010u16.to_be_bytes());
                pub_area.extend_from_slice(&0x0010u16.to_be_bytes());
                pub_area.extend_from_slice(&0x0003u16.to_be_bytes());
                pub_area.extend_from_slice(&0x0010u16.to_be_bytes());
                pub_area.extend_from_slice(&32u16.to_be_bytes());
                pub_area.extend_from_slice(&point[1..33]);
                pub_area.extend_from_slice(&32u16.to_be_bytes());
                pub_area.extend_from_slice(&point[33..]);
                let mut name = 0x000bu16.to_be_bytes().to_vec();
                name.extend_from_slice(&sha256(&pub_area));
                let mut info = Vec::new();
                info.extend_from_slice(&0xff54_4347u32.to_be_bytes());
                info.extend_from_slice(&0x8017u16.to_be_bytes());
                info.extend_from_slice(&0u16.to_be_bytes());
                info.extend_from_slice(&32u16.to_be_bytes());
                info.extend_from_slice(&sha256(&signed));
                info.extend_from_slice(&[0u8; 17]);
                info.extend_from_slice(&[0u8; 8]);
                info.extend_from_slice(&(name.len() as u16).to_be_bytes());
                info.extend_from_slice(&name);
                info.extend_from_slice(&0u16.to_be_bytes());
                let manufacturer = der::seq(&[der::set(&[der::seq(&[
                    der::oid("2.23.133.2.1"),
                    der::utf8("id:54455354"),
                ])])]);
                let san = der::seq(&[der::explicit(4, &manufacturer)]);
                let eku = der::seq(&[der::oid("2.23.133.8.3")]);
                let bc = der::seq(&[]);
                let tbs = der::tbs(
                    3,
                    &root.subject,
                    &der::seq(&[]),
                    &der::spki_p256(&public_point(&aik)),
                    &[
                        der::ext("2.5.29.19", true, &bc),
                        der::ext("2.5.29.17", true, &san),
                        der::ext("2.5.29.37", false, &eku),
                    ],
                );
                let aik_cert = der::cert(&tbs, &sign(&root.pkcs8, &tbs));
                (
                    "tpm",
                    vec![
                        (text("ver"), text("2.0")),
                        (text("alg"), key(cose::ES256)),
                        (text("x5c"), Value::Array(vec![Value::Bytes(aik_cert)])),
                        (text("sig"), Value::Bytes(sign(&aik, &info))),
                        (text("certInfo"), Value::Bytes(info)),
                        (text("pubArea"), Value::Bytes(pub_area)),
                    ],
                )
            }
        };
        let obj = Value::Map(vec![
            (text("fmt"), text(fmt)),
            (text("attStmt"), Value::Map(stmt)),
            (text("authData"), Value::Bytes(auth)),
        ]);
        let mut attestation_object = Vec::new();
        ciborium::into_writer(&obj, &mut attestation_object).unwrap();
        self.creds.lock().unwrap().push(Cred {
            id,
            pkcs8,
            count: 0,
        });
        Registration {
            attestation_object,
            client_data_json: client_data_json.to_vec(),
        }
    }

    /// Sign an assertion with the `n`th credential, whatever is allowed.
    pub fn sign_with(&self, n: usize, client_data_json: &[u8]) -> Assertion {
        let flags = self.flags();
        let mut creds = self.creds.lock().unwrap();
        let cred = &mut creds[n];
        cred.count += 1;
        let mut auth = sha256(RP_ID.as_bytes()).to_vec();
        auth.push(flags);
        auth.extend_from_slice(&cred.count.to_be_bytes());
        let mut signed = auth.clone();
        signed.extend_from_slice(&sha256(client_data_json));
        Assertion {
            credential_id: cred.id.clone(),
            authenticator_data: auth,
            client_data_json: client_data_json.to_vec(),
            signature: sign(&cred.pkcs8, &signed),
        }
    }
}

impl Authenticator for SoftAuthenticator {
    fn name(&self) -> &str {
        "software test authenticator"
    }

    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.make_credential(&req.client_data_json))
    }

    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let forced = *self.force_cred.lock().unwrap();
        let n = match forced {
            Some(n) => n,
            None => {
                let creds = self.creds.lock().unwrap();
                creds
                    .iter()
                    .position(|c| req.allow.contains(&c.id))
                    .ok_or_else(|| AuthError::Failed("no allowed credential here".into()))?
            }
        };
        Ok(self.sign_with(n, &req.client_data_json))
    }

    fn cancel(&self) {}
}
