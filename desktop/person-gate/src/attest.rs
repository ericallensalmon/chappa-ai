//! Registration attestation: only a hardware chain is accepted.
//!
//! A same-user agent that could register a software key of its own could
//! then "touch" freely, so a registration counts only when its attestation
//! statement chains to a bundled vendor root: `packed` with an `x5c` chain
//! for security keys, `tpm` for Windows Hello. `none`, self attestation
//! (`packed` without `x5c`) and every other format are refused.
//!
//! Two formats are accepted only where [`crate::roots::LocalPolicy`] says
//! so: a Secure Enclave key the app makes itself (macOS, no vendor chain,
//! checked live on this machine; see [`crate::local`]) and `fido-u2f`
//! (Linux, security keys the app registers over U2F so it never needs the
//! key's PIN; chained to the same bundled roots).

use ciborium::value::Value;
use x509_cert::der::asn1::ObjectIdentifier;
use x509_cert::Certificate;

use crate::authdata::AuthData;
use crate::chain::{self, Hash};
use crate::cose;
use crate::roots::{Family, Roots};
use crate::GateError;

/// The FIDO extension that names an attestation certificate's AAGUID.
const OID_FIDO_AAGUID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.4.1.45724.1.1.4");
/// organizationalUnitName.
const OID_OU: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.11");

/// What kind of authenticator the attestation proves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyKind {
    /// A removable security key (`packed`).
    SecurityKey,
    /// The machine's own authenticator: the TPM behind Windows Hello
    /// (`tpm`) or a Secure Enclave key behind Touch ID.
    Platform,
}

/// The parts of an attestation object.
pub struct AttestationObject {
    pub fmt: String,
    pub att_stmt: Vec<(Value, Value)>,
    pub auth_data_raw: Vec<u8>,
}

pub fn parse_object(bytes: &[u8]) -> Result<AttestationObject, GateError> {
    let bad = |why: &str| GateError::malformed("attestation object", why.to_string());
    let value: Value = ciborium::from_reader(bytes).map_err(|e| bad(&e.to_string()))?;
    let Value::Map(map) = value else {
        return Err(bad("not a map"));
    };
    let mut fmt = None;
    let mut att_stmt = None;
    let mut auth_data = None;
    for (k, v) in map {
        match (k.as_text(), v) {
            (Some("fmt"), Value::Text(t)) => fmt = Some(t),
            (Some("attStmt"), Value::Map(m)) => att_stmt = Some(m),
            (Some("authData"), Value::Bytes(b)) => auth_data = Some(b),
            _ => return Err(bad("an unexpected member")),
        }
    }
    Ok(AttestationObject {
        fmt: fmt.ok_or_else(|| bad("no fmt"))?,
        att_stmt: att_stmt.ok_or_else(|| bad("no attStmt"))?,
        auth_data_raw: auth_data.ok_or_else(|| bad("no authData"))?,
    })
}

pub(crate) fn stmt<'a>(m: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
    m.iter()
        .find(|(k, _)| k.as_text() == Some(key))
        .map(|(_, v)| v)
}

pub(crate) fn stmt_bytes<'a>(m: &'a [(Value, Value)], key: &str) -> Result<&'a [u8], GateError> {
    match stmt(m, key) {
        Some(Value::Bytes(b)) => Ok(b),
        _ => Err(GateError::malformed(
            "attestation statement",
            format!("`{key}` is missing or not bytes"),
        )),
    }
}

pub(crate) fn stmt_alg(m: &[(Value, Value)]) -> Result<i64, GateError> {
    match stmt(m, "alg") {
        Some(Value::Integer(i)) => i64::try_from(*i)
            .map_err(|_| GateError::malformed("attestation statement", "alg out of range")),
        _ => Err(GateError::malformed("attestation statement", "no alg")),
    }
}

pub(crate) fn stmt_x5c(m: &[(Value, Value)]) -> Result<Vec<Certificate>, GateError> {
    match stmt(m, "x5c") {
        Some(Value::Array(certs)) if !certs.is_empty() => certs
            .iter()
            .map(|c| match c {
                Value::Bytes(b) => chain::parse(b),
                _ => Err(GateError::malformed(
                    "attestation statement",
                    "x5c holds a non-certificate",
                )),
            })
            .collect(),
        Some(_) => Err(GateError::malformed(
            "attestation statement",
            "x5c is empty",
        )),
        None => Err(GateError::refused(
            "self attestation proves nothing about the hardware; it is refused",
        )),
    }
}

/// Verify the attestation statement over `auth_data ‖ client_data_hash`
/// and its chain. `now` as in [`chain::verify_chain`].
pub fn verify_statement(
    obj: &AttestationObject,
    auth: &AuthData,
    client_data_hash: &[u8; 32],
    roots: &Roots,
    now: Option<u64>,
) -> Result<KeyKind, GateError> {
    let attested = auth
        .attested
        .as_ref()
        .ok_or_else(|| GateError::malformed("authenticator data", "no attested credential"))?;
    let mut signed = obj.auth_data_raw.clone();
    signed.extend_from_slice(client_data_hash);
    match obj.fmt.as_str() {
        "packed" => {
            let x5c = stmt_x5c(&obj.att_stmt)?;
            let alg = stmt_alg(&obj.att_stmt)?;
            let sig = stmt_bytes(&obj.att_stmt, "sig")?;
            let leaf = &x5c[0];
            let hash = match alg {
                cose::ES256 | cose::RS256 => Hash::Sha256,
                cose::ES384 => Hash::Sha384,
                _ => return Err(GateError::refused("an unsupported attestation algorithm")),
            };
            chain::verify_with(leaf, hash, &signed, sig)?;
            check_packed_leaf(leaf, &attested.aaguid)?;
            chain::verify_chain(&x5c, roots, Family::SecurityKey, now)?;
            Ok(KeyKind::SecurityKey)
        }
        "tpm" => {
            crate::tpm::verify(&obj.att_stmt, &signed, attested, roots, now)?;
            Ok(KeyKind::Platform)
        }
        "fido-u2f" => {
            verify_fido_u2f(obj, auth, attested, client_data_hash, roots, now)?;
            Ok(KeyKind::SecurityKey)
        }
        crate::local::FMT_SECURE_ENCLAVE => {
            crate::local::verify_enclave_statement(&obj.att_stmt, &signed, attested, roots)?;
            Ok(KeyKind::Platform)
        }
        "none" => Err(GateError::refused(
            "the authenticator gave no attestation, so it cannot be told from software; use a security key or Windows Hello with a TPM",
        )),
        other => Err(GateError::refused(format!(
            "attestation format `{other}` is not accepted; only security keys (packed) and TPM-backed Windows Hello (tpm) are"
        ))),
    }
}

/// `fido-u2f` (WebAuthn §8.6): accepted only where the app registers
/// security keys over U2F itself (Linux, where CTAP2 would need the key's
/// PIN). One P-256 attestation certificate, its signature over
/// `00 ‖ rpIdHash ‖ clientDataHash ‖ credentialId ‖ publicKey`, and that
/// certificate chained to the bundled security-key roots.
fn verify_fido_u2f(
    obj: &AttestationObject,
    auth: &AuthData,
    attested: &crate::authdata::AttestedCredential,
    client_data_hash: &[u8; 32],
    roots: &Roots,
    now: Option<u64>,
) -> Result<(), GateError> {
    if !roots.local().fido_u2f {
        return Err(GateError::refused(
            "attestation format `fido-u2f` is accepted only from the app's own security-key client",
        ));
    }
    if obj
        .att_stmt
        .iter()
        .any(|(k, _)| !matches!(k.as_text(), Some("sig") | Some("x5c")))
    {
        return Err(GateError::malformed(
            "attestation statement",
            "an unexpected member",
        ));
    }
    let x5c = stmt_x5c(&obj.att_stmt)?;
    if x5c.len() != 1 {
        return Err(GateError::refused(
            "a U2F attestation carries exactly one certificate",
        ));
    }
    if chain::key_type(&x5c[0])? != chain::KeyType::P256 {
        return Err(GateError::refused("a U2F attestation certificate is P-256"));
    }
    let cose::PublicKey::Es256 { point } = &attested.public_key else {
        return Err(GateError::refused("a U2F credential is P-256"));
    };
    if attested.aaguid != [0u8; 16] {
        return Err(GateError::refused("a U2F credential names no model"));
    }
    let mut data = vec![0u8];
    data.extend_from_slice(&auth.rp_id_hash);
    data.extend_from_slice(client_data_hash);
    data.extend_from_slice(&attested.credential_id);
    data.extend_from_slice(point);
    chain::verify_with(
        &x5c[0],
        Hash::Sha256,
        &data,
        stmt_bytes(&obj.att_stmt, "sig")?,
    )?;
    chain::verify_chain(&x5c, roots, Family::SecurityKey, now)
}

/// The packed leaf's requirements (WebAuthn §8.2.1): version 3, OU
/// "Authenticator Attestation", not a CA, and the AAGUID extension, when
/// present, naming the authenticator data's AAGUID.
fn check_packed_leaf(leaf: &Certificate, aaguid: &[u8; 16]) -> Result<(), GateError> {
    use x509_cert::der::Decode;
    if leaf.tbs_certificate.version != x509_cert::certificate::Version::V3 {
        return Err(GateError::refused(
            "the attestation certificate is not version 3",
        ));
    }
    let ou_ok = leaf.tbs_certificate.subject.0.iter().any(|rdn| {
        rdn.0
            .iter()
            .any(|atv| atv.oid == OID_OU && atv.value.value() == b"Authenticator Attestation")
    });
    if !ou_ok {
        return Err(GateError::refused(
            "the attestation certificate is not an authenticator attestation certificate",
        ));
    }
    if matches!(chain::basic_constraints(leaf)?, Some(bc) if bc.ca) {
        return Err(GateError::refused("the attestation certificate is a CA"));
    }
    for ext in leaf.tbs_certificate.extensions.iter().flatten() {
        if ext.extn_id == OID_FIDO_AAGUID {
            let inner = x509_cert::der::asn1::OctetString::from_der(ext.extn_value.as_bytes())
                .map_err(|e| GateError::malformed("certificate", e.to_string()))?;
            if ext.critical || inner.as_bytes() != aaguid {
                return Err(GateError::refused(
                    "the attestation certificate names another authenticator model",
                ));
            }
        }
    }
    Ok(())
}
