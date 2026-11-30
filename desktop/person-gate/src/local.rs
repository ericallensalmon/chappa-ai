//! Credentials the app makes itself, for platforms whose built-in
//! authenticator is not reached through a WebAuthn API that attests.
//!
//! Both come out in the same shape as any other credential — an
//! attestation object at registration, authenticator data plus a signature
//! over `authenticator data ‖ SHA-256(client data)` at each assertion — so
//! they go through the same checks: the app's own client data with the
//! challenge being approved, the relying party, the flags, the signature.
//! The app writes the authenticator data itself, so its presence flags say
//! only what the backend enforced before signing:
//!
//! - **Secure Enclave** (macOS): a P-256 key created in the Secure Enclave
//!   with an access control that needs Touch ID or the login password for
//!   every signature. The key never leaves the enclave; the credential id
//!   is the enclave's wrapped handle for it, usable on this Mac only. No
//!   attestation exists for such keys, so the registration is self-signed
//!   and accepted only with a live check on this Mac
//!   ([`crate::roots::EnclaveCheck`]): the key is in this enclave and
//!   refuses to sign without a person.
//! - **Passphrase** (Linux, the documented weaker fallback): an Ed25519
//!   key derived from a passphrase with Argon2id. The salt and the cost
//!   parameters are part of the credential id, so they are part of the
//!   signed gate state. Nothing about it is hardware: a same-user program
//!   that reads the app's memory while the passphrase is typed, or
//!   synthesises the typing, defeats it, and one that writes a fresh gate
//!   state can register a passphrase of its own. Accepted only where no
//!   built-in authenticator exists ([`crate::roots::LocalPolicy`]), and
//!   refused whenever a security key is required.

use std::sync::Arc;

use ciborium::value::Value;
use ring::signature::{Ed25519KeyPair, KeyPair};

use crate::attest::{stmt_alg, stmt_bytes};
use crate::authdata::{AttestedCredential, FLAG_AT, FLAG_UP, FLAG_UV};
use crate::authenticator::{
    AssertRequest, Assertion, Attachment, AuthError, Authenticator, RegisterRequest, Registration,
    SecretAnswer, SecretKind, SecretPrompt,
};
use crate::cose::{self, key, PublicKey};
use crate::roots::Roots;
use crate::{sha256, GateError, RP_ID};

/// The attestation format of a Secure Enclave key's registration.
pub const FMT_SECURE_ENCLAVE: &str = "secure-enclave";
/// The attestation format of a passphrase key's registration.
pub const FMT_PASSPHRASE: &str = "passphrase";

/// Authenticator data the app writes for its own credentials: the relying
/// party, the flags, a counter of 0 (these keys keep none), and the new
/// credential at registration.
pub fn auth_data(flags: u8, attested: Option<(&[u8], &[u8])>) -> Vec<u8> {
    let mut out = sha256(RP_ID.as_bytes()).to_vec();
    out.push(if attested.is_some() {
        flags | FLAG_AT
    } else {
        flags
    });
    out.extend_from_slice(&0u32.to_be_bytes());
    if let Some((id, cose_key)) = attested {
        out.extend_from_slice(&[0u8; 16]);
        out.extend_from_slice(&(id.len() as u16).to_be_bytes());
        out.extend_from_slice(id);
        out.extend_from_slice(cose_key);
    }
    out
}

fn cbor(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    ciborium::into_writer(v, &mut out).expect("CBOR writes to memory");
    out
}

/// A P-256 point (`04 ‖ x ‖ y`) as a COSE key.
pub fn es256_cose(point: &[u8]) -> Result<Vec<u8>, GateError> {
    if point.len() != 65 || point[0] != 4 {
        return Err(GateError::malformed(
            "public key",
            "not an uncompressed P-256 point",
        ));
    }
    Ok(cbor(&Value::Map(vec![
        (key(1), key(2)),
        (key(3), key(cose::ES256)),
        (key(-1), key(1)),
        (key(-2), Value::Bytes(point[1..33].to_vec())),
        (key(-3), Value::Bytes(point[33..].to_vec())),
    ])))
}

/// An Ed25519 public key as a COSE key.
pub fn ed25519_cose(x: &[u8]) -> Vec<u8> {
    cbor(&Value::Map(vec![
        (key(1), key(1)),
        (key(3), key(cose::EDDSA)),
        (key(-1), key(6)),
        (key(-2), Value::Bytes(x.to_vec())),
    ]))
}

/// `{fmt, attStmt: {alg, sig}, authData}`.
fn attestation_object(fmt: &str, alg: i64, sig: Vec<u8>, auth: Vec<u8>) -> Vec<u8> {
    let text = |s: &str| Value::Text(s.into());
    cbor(&Value::Map(vec![
        (text("fmt"), text(fmt)),
        (
            text("attStmt"),
            Value::Map(vec![
                (text("alg"), key(alg)),
                (text("sig"), Value::Bytes(sig)),
            ]),
        ),
        (text("authData"), Value::Bytes(auth)),
    ]))
}

fn signed_bytes(auth: &[u8], client_data_json: &[u8]) -> Vec<u8> {
    let mut msg = auth.to_vec();
    msg.extend_from_slice(&sha256(client_data_json));
    msg
}

/// A self-signed statement: only `alg` and `sig`, the credential's own
/// algorithm, and a signature by the credential over `signed`.
fn check_self_signed(
    stmt: &[(Value, Value)],
    signed: &[u8],
    attested: &AttestedCredential,
    alg: i64,
) -> Result<(), GateError> {
    if stmt
        .iter()
        .any(|(k, _)| !matches!(k.as_text(), Some("alg") | Some("sig")))
    {
        return Err(GateError::malformed(
            "attestation statement",
            "an unexpected member",
        ));
    }
    if stmt_alg(stmt)? != alg || attested.public_key.alg() != alg {
        return Err(GateError::refused(
            "the credential's algorithm is not the one this kind of key uses",
        ));
    }
    attested.public_key.verify(signed, stmt_bytes(stmt, "sig")?)
}

// ---- Secure Enclave ---------------------------------------------------------

/// Check a Secure Enclave registration's statement: self-signed with
/// ES256, and confirmed live on this Mac.
pub fn verify_enclave_statement(
    stmt: &[(Value, Value)],
    signed: &[u8],
    attested: &AttestedCredential,
    roots: &Roots,
) -> Result<(), GateError> {
    let check = roots.local().enclave.as_ref().ok_or_else(|| {
        GateError::refused(
            "a Secure Enclave key is accepted only by the app on the Mac that made it",
        )
    })?;
    check_self_signed(stmt, signed, attested, cose::ES256)?;
    let PublicKey::Es256 { point } = &attested.public_key else {
        return Err(GateError::refused("a Secure Enclave key is P-256"));
    };
    check.check(&attested.credential_id, point)
}

/// A Secure Enclave registration over `client_data_json`: `sign` signs
/// with the new key (raising Touch ID) and returns a DER ECDSA signature.
pub fn enclave_registration(
    credential_id: &[u8],
    point: &[u8],
    client_data_json: &[u8],
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, AuthError>,
) -> Result<Registration, AuthError> {
    let cose_key = es256_cose(point).map_err(|e| AuthError::Failed(e.to_string()))?;
    let auth = auth_data(FLAG_UP | FLAG_UV, Some((credential_id, &cose_key)));
    let sig = sign(&signed_bytes(&auth, client_data_json))?;
    Ok(Registration {
        attestation_object: attestation_object(FMT_SECURE_ENCLAVE, cose::ES256, sig, auth),
        client_data_json: client_data_json.to_vec(),
    })
}

/// A Secure Enclave assertion: `sign` signs with the key (raising Touch ID).
pub fn enclave_assertion(
    credential_id: &[u8],
    client_data_json: &[u8],
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, AuthError>,
) -> Result<Assertion, AuthError> {
    let auth = auth_data(FLAG_UP | FLAG_UV, None);
    let signature = sign(&signed_bytes(&auth, client_data_json))?;
    Ok(Assertion {
        credential_id: credential_id.to_vec(),
        authenticator_data: auth,
        client_data_json: client_data_json.to_vec(),
        signature,
    })
}

// ---- Passphrase -------------------------------------------------------------

/// Argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    /// Memory in KiB.
    pub m_kib: u32,
    /// Passes.
    pub t: u32,
    /// Lanes.
    pub p: u32,
}

/// What a new passphrase key uses, and the least a registration may use:
/// RFC 9106's second recommended option (64 MiB, 3 passes, 4 lanes).
pub const KDF: KdfParams = KdfParams {
    m_kib: 64 * 1024,
    t: 3,
    p: 4,
};

/// The shortest passphrase the app accepts.
pub const MIN_PASSPHRASE_CHARS: usize = 12;

const ID_TAG: &[u8] = b"chappa-passphrase/v1";
const SALT_LEN: usize = 32;

/// A passphrase credential's id: a tag, the cost parameters and the salt.
/// Part of the signed gate state, so the salt cannot be swapped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassphraseId {
    pub params: KdfParams,
    pub salt: [u8; SALT_LEN],
}

impl PassphraseId {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = ID_TAG.to_vec();
        out.extend_from_slice(&self.params.m_kib.to_be_bytes());
        out.extend_from_slice(&self.params.t.to_be_bytes());
        out.extend_from_slice(&self.params.p.to_be_bytes());
        out.extend_from_slice(&self.salt);
        out
    }

    pub fn parse(id: &[u8]) -> Result<PassphraseId, GateError> {
        let bad = || GateError::malformed("passphrase credential id", "wrong shape");
        let rest = id.strip_prefix(ID_TAG).ok_or_else(bad)?;
        if rest.len() != 12 + SALT_LEN {
            return Err(bad());
        }
        let n = |i: usize| u32::from_be_bytes([rest[i], rest[i + 1], rest[i + 2], rest[i + 3]]);
        let mut salt = [0u8; SALT_LEN];
        salt.copy_from_slice(&rest[12..]);
        Ok(PassphraseId {
            params: KdfParams {
                m_kib: n(0),
                t: n(4),
                p: n(8),
            },
            salt,
        })
    }
}

/// Whether a credential id is a passphrase key's.
pub fn is_passphrase_id(id: &[u8]) -> bool {
    id.starts_with(ID_TAG)
}

/// Check a passphrase registration's statement: accepted on this platform,
/// at least the app's cost, self-signed with Ed25519.
pub fn verify_passphrase_statement(
    stmt: &[(Value, Value)],
    signed: &[u8],
    attested: &AttestedCredential,
    roots: &Roots,
) -> Result<(), GateError> {
    if !roots.local().passphrase {
        return Err(GateError::refused(
            "a passphrase key is accepted only on a platform without a built-in authenticator",
        ));
    }
    let id = PassphraseId::parse(&attested.credential_id)?;
    if id.params.m_kib < KDF.m_kib || id.params.t < KDF.t || id.params.p < KDF.p {
        return Err(GateError::refused(
            "the passphrase key was derived with less work than the app requires",
        ));
    }
    check_self_signed(stmt, signed, attested, cose::EDDSA)
}

/// The key a passphrase and an id's salt and cost derive.
fn derive(passphrase: &str, id: &PassphraseId) -> Result<Ed25519KeyPair, GateError> {
    let params = argon2::Params::new(id.params.m_kib, id.params.t, id.params.p, Some(32))
        .map_err(|e| GateError::refused(format!("passphrase cost: {e}")))?;
    let kdf = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut seed = zeroize::Zeroizing::new([0u8; 32]);
    kdf.hash_password_into(passphrase.as_bytes(), &id.salt, &mut seed[..])
        .map_err(|e| GateError::refused(format!("passphrase key: {e}")))?;
    Ed25519KeyPair::from_seed_unchecked(&seed[..])
        .map_err(|_| GateError::refused("the passphrase gave no usable key"))
}

/// A new passphrase key's registration over `client_data_json`.
pub fn passphrase_registration(
    passphrase: &str,
    client_data_json: &[u8],
) -> Result<Registration, GateError> {
    if passphrase.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(GateError::refused(format!(
            "a passphrase needs at least {MIN_PASSPHRASE_CHARS} characters"
        )));
    }
    let id = PassphraseId {
        params: KDF,
        salt: crate::random_bytes()?,
    }
    .encode();
    passphrase_registration_with_id(passphrase, &id, client_data_json)
}

/// A registration for a given id (its salt and cost); tests use it to
/// pin the salt.
pub fn passphrase_registration_with_id(
    passphrase: &str,
    id: &[u8],
    client_data_json: &[u8],
) -> Result<Registration, GateError> {
    let pair = derive(passphrase, &PassphraseId::parse(id)?)?;
    let cose_key = ed25519_cose(pair.public_key().as_ref());
    let auth = auth_data(FLAG_UP | FLAG_UV, Some((id, &cose_key)));
    let sig = pair
        .sign(&signed_bytes(&auth, client_data_json))
        .as_ref()
        .to_vec();
    Ok(Registration {
        attestation_object: attestation_object(FMT_PASSPHRASE, cose::EDDSA, sig, auth),
        client_data_json: client_data_json.to_vec(),
    })
}

/// An assertion by the key `passphrase` derives with `credential_id`'s salt
/// and cost. A wrong passphrase gives a key whose signature does not verify.
pub fn passphrase_assertion(
    passphrase: &str,
    credential_id: &[u8],
    client_data_json: &[u8],
) -> Result<Assertion, GateError> {
    let pair = derive(passphrase, &PassphraseId::parse(credential_id)?)?;
    let auth = auth_data(FLAG_UP | FLAG_UV, None);
    let signature = pair
        .sign(&signed_bytes(&auth, client_data_json))
        .as_ref()
        .to_vec();
    Ok(Assertion {
        credential_id: credential_id.to_vec(),
        authenticator_data: auth,
        client_data_json: client_data_json.to_vec(),
        signature,
    })
}

/// The passphrase key as an authenticator: asks the person through
/// `prompt` (in the app's window) and derives the key.
pub struct PassphraseAuthenticator {
    prompt: Arc<dyn SecretPrompt>,
}

impl PassphraseAuthenticator {
    pub fn new(prompt: Arc<dyn SecretPrompt>) -> PassphraseAuthenticator {
        PassphraseAuthenticator { prompt }
    }

    fn secret(&self, kind: SecretKind, message: &str) -> Result<String, AuthError> {
        match self.prompt.ask(kind, message)? {
            SecretAnswer::Secret(s) => Ok(s),
            SecretAnswer::UseKey => Err(AuthError::Failed("no security key was asked for".into())),
        }
    }

    /// Sign with the passphrase the person types (the first allowed
    /// passphrase credential).
    pub fn assert_with(
        &self,
        req: &AssertRequest,
        passphrase: &str,
    ) -> Result<Assertion, AuthError> {
        let id = req
            .allow
            .iter()
            .find(|id| is_passphrase_id(id))
            .ok_or_else(|| AuthError::Failed("no passphrase key may approve this".into()))?;
        passphrase_assertion(passphrase, id, &req.client_data_json)
            .map_err(|e| AuthError::Failed(e.to_string()))
    }
}

impl Authenticator for PassphraseAuthenticator {
    fn name(&self) -> &str {
        "a passphrase"
    }

    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError> {
        if req.attachment != Attachment::Passphrase {
            return Err(AuthError::NotAvailable(
                "only a passphrase key can be made here".into(),
            ));
        }
        if req.exclude.iter().any(|id| is_passphrase_id(id)) {
            return Err(AuthError::Failed(
                "a passphrase key is already registered".into(),
            ));
        }
        let pass = self.secret(
            SecretKind::NewPassphrase,
            "Choose a passphrase for confirming protected actions",
        )?;
        passphrase_registration(&pass, &req.client_data_json)
            .map_err(|e| AuthError::Failed(e.to_string()))
    }

    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError> {
        let pass = self.secret(SecretKind::Passphrase, "Enter your passphrase to approve")?;
        self.assert_with(req, &pass)
    }

    fn cancel(&self) {
        self.prompt.cancel();
    }
}
