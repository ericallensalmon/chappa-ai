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
use std::sync::{Arc, Mutex, OnceLock};

use ciborium::value::Value;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

use crate::authdata::{FLAG_AT, FLAG_UP, FLAG_UV};
use crate::authenticator::{
    AssertRequest, Assertion, AuthError, Authenticator, RegisterRequest, Registration,
};
use crate::cose::{self, key};
use crate::roots::{EnclaveCheck, Family, Roots};
use crate::soft_der as der;
use crate::{sha256, GateError, RP_ID};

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

/// The test TPM's key attestation for a P-256 key, in the shape Windows'
/// key API returns it: the key attestation structure (`KADS`: the
/// TPMS_ATTEST of TPM2_Certify, the AIK's signature, a platform key blob
/// with the key's TPM2B_PUBLIC) and the certificate chain buffer (the AIK
/// certificate, chained to the test TPM root). Each field can be bent for
/// a negative control.
#[derive(Debug, Clone)]
pub struct SoftKeyAttestation {
    /// The key the attestation is about (`04 ‖ x ‖ y`).
    pub point: Vec<u8>,
    /// TPMA_OBJECT of the key's public area.
    pub attributes: u32,
    /// Certify a different public area than the key blob's.
    pub certify_other_name: bool,
    /// The AIK certificate is issued by a root nobody bundled.
    pub unknown_root: bool,
    /// Flip a bit of the AIK's signature.
    pub corrupt_signature: bool,
    /// Also put the issuing root into the chain buffer.
    pub with_root: bool,
}

/// sign, noDA, userWithAuth, sensitiveDataOrigin, fixedParent, fixedTPM: a
/// key the TPM made and never lets out.
pub const KEY_ATTRIBUTES: u32 = 0x0004_0472;

impl SoftKeyAttestation {
    pub fn new(point: &[u8]) -> SoftKeyAttestation {
        SoftKeyAttestation {
            point: point.to_vec(),
            attributes: KEY_ATTRIBUTES,
            certify_other_name: false,
            unknown_root: false,
            corrupt_signature: false,
            with_root: false,
        }
    }

    /// A TPMT_PUBLIC for a P-256 signing key at `point`.
    pub fn pub_area(&self, point: &[u8]) -> Vec<u8> {
        let mut a = Vec::new();
        a.extend_from_slice(&0x0023u16.to_be_bytes());
        a.extend_from_slice(&0x000bu16.to_be_bytes());
        a.extend_from_slice(&self.attributes.to_be_bytes());
        a.extend_from_slice(&0u16.to_be_bytes());
        a.extend_from_slice(&0x0010u16.to_be_bytes());
        // An ECDSA scheme with its hash, as a signing key carries it.
        a.extend_from_slice(&0x0018u16.to_be_bytes());
        a.extend_from_slice(&0x000bu16.to_be_bytes());
        a.extend_from_slice(&0x0003u16.to_be_bytes());
        a.extend_from_slice(&0x0010u16.to_be_bytes());
        a.extend_from_slice(&32u16.to_be_bytes());
        a.extend_from_slice(&point[1..33]);
        a.extend_from_slice(&32u16.to_be_bytes());
        a.extend_from_slice(&point[33..]);
        a
    }

    /// (attestation buffer, certificate chain buffer).
    pub fn build(&self) -> (Vec<u8>, Vec<u8>) {
        let issuer = if self.unknown_root {
            unknown_ca()
        } else {
            ca(Family::Tpm)
        };
        let pub_area = self.pub_area(&self.point);
        let certified = if self.certify_other_name {
            self.pub_area(&public_point(&new_key()))
        } else {
            pub_area.clone()
        };
        let mut name = 0x000bu16.to_be_bytes().to_vec();
        name.extend_from_slice(&sha256(&certified));
        let mut info = Vec::new();
        info.extend_from_slice(&0xff54_4347u32.to_be_bytes());
        info.extend_from_slice(&0x8017u16.to_be_bytes());
        info.extend_from_slice(&0u16.to_be_bytes());
        info.extend_from_slice(&0u16.to_be_bytes());
        info.extend_from_slice(&[0u8; 17]);
        info.extend_from_slice(&[0u8; 8]);
        info.extend_from_slice(&(name.len() as u16).to_be_bytes());
        info.extend_from_slice(&name);
        info.extend_from_slice(&0u16.to_be_bytes());
        let aik = new_key();
        let mut sig = sign(&aik, &info);
        if self.corrupt_signature {
            let last = sig.len() - 1;
            sig[last] ^= 1;
        }
        // The platform key blob: thirteen little-endian 32-bit fields, then
        // the public part (a TPM2B_PUBLIC) and a stand-in private part.
        let private = [0x5au8; 16];
        let mut blob = Vec::new();
        for v in [
            0x4d50_4350u32,
            13 * 4,
            2,
            0,
            pub_area.len() as u32 + 2,
            private.len() as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ] {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        blob.extend_from_slice(&(pub_area.len() as u16).to_be_bytes());
        blob.extend_from_slice(&pub_area);
        blob.extend_from_slice(&private);
        let mut att = Vec::new();
        for v in [
            0x5344_414bu32,
            2,
            6 * 4,
            info.len() as u32,
            sig.len() as u32,
            blob.len() as u32,
        ] {
            att.extend_from_slice(&v.to_le_bytes());
        }
        att.extend_from_slice(&info);
        att.extend_from_slice(&sig);
        att.extend_from_slice(&blob);
        let manufacturer = der::seq(&[der::set(&[der::seq(&[
            der::oid("2.23.133.2.1"),
            der::utf8("id:54455354"),
        ])])]);
        let san = der::seq(&[der::explicit(4, &manufacturer)]);
        let eku = der::seq(&[der::oid("2.23.133.8.3")]);
        let tbs = der::tbs(
            4,
            &issuer.subject,
            &der::seq(&[]),
            &der::spki_p256(&public_point(&aik)),
            &[
                der::ext("2.5.29.19", true, &der::seq(&[])),
                der::ext("2.5.29.17", true, &san),
                der::ext("2.5.29.37", false, &eku),
            ],
        );
        let mut chain = der::cert(&tbs, &sign(&issuer.pkcs8, &tbs));
        if self.with_root {
            chain.extend_from_slice(&issuer.cert);
        }
        (att, chain)
    }
}

/// A new P-256 test key: (PKCS #8, public point). For tests that build a
/// key-API registration by hand.
pub fn test_key() -> (Vec<u8>, Vec<u8>) {
    let pkcs8 = new_key();
    let point = public_point(&pkcs8);
    (pkcs8, point)
}

/// A signature by a [`test_key`].
pub fn test_sign(pkcs8: &[u8], msg: &[u8]) -> Vec<u8> {
    sign(pkcs8, msg)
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
    /// The same, naming a Windows Hello AAGUID: what current Windows
    /// answers for a Hello registration.
    HelloSelfAttestation,
    /// `none`, naming the Windows Hello AAGUID: what Windows answers for a
    /// Hello key kept by virtualization-based security.
    HelloNoAttestation,
    /// `packed`, chained to a root nobody bundled.
    UnknownRoot,
    /// A Secure Enclave key as the macOS backend makes it: self-signed,
    /// accepted only through [`SoftAuthenticator::enclave_check`].
    SecureEnclave,
    /// The same shape, but a key that signs without a person (what an
    /// agent could make for itself): the enclave check refuses it.
    EnclaveWithoutPresence,
    /// Windows Hello through the key API: a key the test TPM attests
    /// ([`SoftKeyAttestation`]), chained to the test TPM root.
    KeyCredential,
}

struct Cred {
    id: Vec<u8>,
    pkcs8: Vec<u8>,
    count: u32,
    /// A Secure Enclave key: whether it needs a person to sign.
    enclave: Option<bool>,
    /// Made through the key API: its assertions carry the app's own
    /// authenticator data.
    key_api: bool,
}

/// The test stand-in for the macOS live check: a credential counts only
/// if this authenticator made it as an enclave key that needs a person.
struct SoftEnclaveCheck {
    creds: Arc<Mutex<Vec<Cred>>>,
}

impl EnclaveCheck for SoftEnclaveCheck {
    fn check(&self, credential_id: &[u8], point: &[u8]) -> Result<(), GateError> {
        let creds = self.creds.lock().unwrap();
        let not_here = || GateError::refused("the key is not in this Mac's Secure Enclave");
        let c = creds
            .iter()
            .find(|c| c.id == credential_id)
            .ok_or_else(not_here)?;
        if public_point(&c.pkcs8) != point {
            return Err(GateError::refused(
                "the Secure Enclave key does not match the registered one",
            ));
        }
        match c.enclave {
            Some(true) => Ok(()),
            Some(false) => Err(GateError::refused(
                "the Secure Enclave key signs without a person",
            )),
            None => Err(not_here()),
        }
    }
}

/// The software authenticator.
pub struct SoftAuthenticator {
    mode: Mutex<Mode>,
    creds: Arc<Mutex<Vec<Cred>>>,
    present: Mutex<bool>,
    verified: Mutex<bool>,
    calls: AtomicUsize,
    /// When set, every assertion signs with this credential whatever the
    /// request allows (a key that is not registered, for negative tests).
    force_cred: Mutex<Option<usize>>,
    /// When set, an assertion reports user verification exactly when the
    /// request required it, as a key with a PIN does (a touch only when the
    /// request discourages it).
    follows_request: Mutex<bool>,
    /// What each assertion request asked for, oldest first.
    asked: Mutex<Vec<crate::verify::Verification>>,
}

impl SoftAuthenticator {
    pub fn new(mode: Mode) -> SoftAuthenticator {
        SoftAuthenticator {
            mode: Mutex::new(mode),
            creds: Arc::new(Mutex::new(Vec::new())),
            present: Mutex::new(true),
            verified: Mutex::new(true),
            calls: AtomicUsize::new(0),
            force_cred: Mutex::new(None),
            follows_request: Mutex::new(false),
            asked: Mutex::new(Vec::new()),
        }
    }

    /// Answer assertions the way a key with a PIN does: user verification
    /// only when the request requires it.
    pub fn set_follows_request(&self, follows: bool) {
        *self.follows_request.lock().unwrap() = follows;
    }

    /// What the assertion requests so far asked for, oldest first.
    pub fn asked(&self) -> Vec<crate::verify::Verification> {
        self.asked.lock().unwrap().clone()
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

    /// The live check that accepts this authenticator's enclave keys.
    pub fn enclave_check(&self) -> Arc<dyn EnclaveCheck> {
        Arc::new(SoftEnclaveCheck {
            creds: self.creds.clone(),
        })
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
        if matches!(mode, Mode::SecureEnclave | Mode::EnclaveWithoutPresence) {
            let pkcs8 = new_key();
            let id = crate::random_bytes().expect("random").to_vec();
            let reg = crate::local::enclave_registration(
                &id,
                &public_point(&pkcs8),
                client_data_json,
                |m| Ok(sign(&pkcs8, m)),
            )
            .expect("an enclave registration");
            self.creds.lock().unwrap().push(Cred {
                id,
                pkcs8,
                count: 0,
                enclave: Some(mode == Mode::SecureEnclave),
                key_api: false,
            });
            return reg;
        }
        if mode == Mode::KeyCredential {
            let pkcs8 = new_key();
            let point = public_point(&pkcs8);
            let name = crate::keycred::new_credential_name().expect("random");
            let (attestation, chain) = SoftKeyAttestation::new(&point).build();
            let cose = crate::local::es256_cose(&point).expect("a P-256 point");
            let reg = crate::keycred::registration(
                name.as_bytes(),
                &cose,
                &attestation,
                &chain,
                client_data_json,
                |m| Ok(sign(&pkcs8, m)),
            )
            .expect("a key-API registration");
            self.creds.lock().unwrap().push(Cred {
                id: name.into_bytes(),
                pkcs8,
                count: 0,
                enclave: None,
                key_api: true,
            });
            return reg;
        }
        Registration {
            attestation_object: self.attestation_for_hash(&sha256(client_data_json), 0),
            client_data_json: client_data_json.to_vec(),
        }
    }

    /// A packed / tpm / none attestation object over a client data hash,
    /// with `extra_flags` (UV after a PIN) added. The CTAP test key uses it.
    pub(crate) fn attestation_for_hash(&self, cdh: &[u8; 32], extra_flags: u8) -> Vec<u8> {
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
        auth.push(self.flags() | extra_flags | FLAG_AT);
        auth.extend_from_slice(&0u32.to_be_bytes());
        auth.extend_from_slice(
            if matches!(mode, Mode::HelloSelfAttestation | Mode::HelloNoAttestation) {
                &crate::attest::WINDOWS_HELLO_AAGUIDS[0]
            } else {
                &TEST_AAGUID
            },
        );
        auth.extend_from_slice(&(id.len() as u16).to_be_bytes());
        auth.extend_from_slice(&id);
        auth.extend_from_slice(&cose_bytes);
        let mut signed = auth.clone();
        signed.extend_from_slice(cdh);

        let text = |s: &str| Value::Text(s.into());
        let (fmt, stmt) = match mode {
            Mode::NoAttestation
            | Mode::HelloNoAttestation
            | Mode::SecureEnclave
            | Mode::EnclaveWithoutPresence
            | Mode::KeyCredential => ("none", vec![]),
            Mode::SelfAttestation | Mode::HelloSelfAttestation => (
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
            enclave: None,
            key_api: false,
        });
        attestation_object
    }

    /// Sign an assertion with the `n`th credential, whatever is allowed.
    pub fn sign_with(&self, n: usize, client_data_json: &[u8]) -> Assertion {
        let (id, pkcs8, enclave, key_api) = {
            let creds = self.creds.lock().unwrap();
            (
                creds[n].id.clone(),
                creds[n].pkcs8.clone(),
                creds[n].enclave,
                creds[n].key_api,
            )
        };
        if key_api {
            return crate::keycred::assertion(&id, client_data_json, |m| Ok(sign(&pkcs8, m)))
                .expect("a key-API assertion");
        }
        if enclave.is_some() {
            return crate::local::enclave_assertion(&id, client_data_json, |m| Ok(sign(&pkcs8, m)))
                .expect("an enclave assertion");
        }
        let (id, auth, signature) = self.sign_hash(n, &sha256(client_data_json), 0);
        Assertion {
            credential_id: id,
            authenticator_data: auth,
            client_data_json: client_data_json.to_vec(),
            signature,
        }
    }

    /// Sign a client data hash with the `n`th credential: (id,
    /// authenticator data, signature). The CTAP test key uses it.
    pub(crate) fn sign_hash(
        &self,
        n: usize,
        cdh: &[u8; 32],
        extra_flags: u8,
    ) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let flags = self.flags() | extra_flags;
        let mut creds = self.creds.lock().unwrap();
        let cred = &mut creds[n];
        cred.count += 1;
        let mut auth = sha256(RP_ID.as_bytes()).to_vec();
        auth.push(flags);
        auth.extend_from_slice(&cred.count.to_be_bytes());
        let mut signed = auth.clone();
        signed.extend_from_slice(cdh);
        (cred.id.clone(), auth, sign(&cred.pkcs8, &signed))
    }

    /// A U2F register response (without the status word) for `app` over
    /// `chal`: a new P-256 credential whose key handle is its id, and an
    /// attestation certificate chained to the test security-key root (in
    /// `UnknownRoot` mode, to a root nobody bundled).
    pub(crate) fn u2f_register(&self, app: &[u8; 32], chal: &[u8; 32]) -> Vec<u8> {
        let mode = *self.mode.lock().unwrap();
        let issuer = if mode == Mode::UnknownRoot {
            unknown_ca()
        } else {
            ca(Family::SecurityKey)
        };
        let pkcs8 = new_key();
        let point = public_point(&pkcs8);
        let kh = crate::random_bytes().expect("random").to_vec();
        let att_key = new_key();
        let tbs = der::tbs(
            3,
            &issuer.subject,
            &der::name(&[("2.5.4.3", "Test U2F Key")]),
            &der::spki_p256(&public_point(&att_key)),
            &[],
        );
        let cert = der::cert(&tbs, &sign(&issuer.pkcs8, &tbs));
        let mut signed = vec![0u8];
        signed.extend_from_slice(app);
        signed.extend_from_slice(chal);
        signed.extend_from_slice(&kh);
        signed.extend_from_slice(&point);
        let sig = sign(&att_key, &signed);
        let mut out = vec![0x05];
        out.extend_from_slice(&point);
        out.push(kh.len() as u8);
        out.extend_from_slice(&kh);
        out.extend_from_slice(&cert);
        out.extend_from_slice(&sig);
        self.creds.lock().unwrap().push(Cred {
            id: kh,
            pkcs8,
            count: 0,
            enclave: None,
            key_api: false,
        });
        out
    }

    /// A U2F authenticate response (presence, counter, signature) by the
    /// credential `kh`, or `None` when it is not this authenticator's.
    pub(crate) fn u2f_sign(&self, kh: &[u8], app: &[u8; 32], chal: &[u8; 32]) -> Option<Vec<u8>> {
        let mut creds = self.creds.lock().unwrap();
        let c = creds.iter_mut().find(|c| c.id == kh)?;
        c.count += 1;
        let mut head = vec![0x01];
        head.extend_from_slice(&c.count.to_be_bytes());
        let mut signed = app.to_vec();
        signed.extend_from_slice(&head);
        signed.extend_from_slice(chal);
        let mut out = head;
        out.extend_from_slice(&sign(&c.pkcs8, &signed));
        Some(out)
    }

    /// The first credential made here among `ids`.
    pub(crate) fn find(&self, ids: &[Vec<u8>]) -> Option<usize> {
        self.creds
            .lock()
            .unwrap()
            .iter()
            .position(|c| ids.contains(&c.id))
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
        self.asked.lock().unwrap().push(req.user_verification);
        if *self.follows_request.lock().unwrap() {
            self.set_verified(req.user_verification == crate::verify::Verification::Required);
        }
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
