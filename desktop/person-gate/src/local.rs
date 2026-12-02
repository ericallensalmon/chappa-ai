//! The credential the app makes itself on macOS, whose built-in
//! authenticator is not reached through a WebAuthn API that attests.
//!
//! It comes out in the same shape as any other credential — an
//! attestation object at registration, authenticator data plus a signature
//! over `authenticator data ‖ SHA-256(client data)` at each assertion — so
//! it goes through the same checks: the app's own client data with the
//! challenge being approved, the relying party, the flags, the signature.
//! The app writes the authenticator data itself, so its presence flags say
//! only what the backend enforced before signing.
//!
//! **Secure Enclave** (macOS): a P-256 key created in the Secure Enclave
//! with an access control that needs Touch ID or the login password for
//! every signature. The key never leaves the enclave; the credential id
//! is the enclave's wrapped handle for it, usable on this Mac only. No
//! attestation exists for such keys, so the registration is self-signed
//! and accepted only with a live check on this Mac
//! ([`crate::roots::EnclaveCheck`]): the key is in this enclave and
//! refuses to sign without a person.

use ciborium::value::Value;

use crate::attest::{stmt_alg, stmt_bytes};
use crate::authdata::{AttestedCredential, FLAG_AT, FLAG_UP, FLAG_UV};
use crate::authenticator::{Assertion, AuthError, Registration};
use crate::cose::{self, key, PublicKey};
use crate::roots::Roots;
use crate::{sha256, GateError, RP_ID};

/// The attestation format of a Secure Enclave key's registration.
pub const FMT_SECURE_ENCLAVE: &str = "secure-enclave";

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

pub(crate) fn cbor(v: &Value) -> Vec<u8> {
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

pub(crate) fn signed_bytes(auth: &[u8], client_data_json: &[u8]) -> Vec<u8> {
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
    own_assertion(credential_id, client_data_json, sign)
}

/// An assertion by a credential the app made itself: authenticator data
/// the app writes (presence and verification, which the backend enforced
/// by asking the system before signing) and `sign`'s signature over it and
/// the client data hash.
pub(crate) fn own_assertion(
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
