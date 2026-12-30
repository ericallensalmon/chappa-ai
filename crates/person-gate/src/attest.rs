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
//!
//! Windows Hello through Windows' own key API (see [`crate::keycred`])
//! comes with the TPM's attestation of the key and is checked against the
//! same bundled TPM root as `tpm`.
//!
//! Current Windows answers a Windows Hello registration with self
//! attestation, even on a machine whose TPM could attest. That is refused
//! with its own message ([`UNATTESTED_PLATFORM_MESSAGE`]), and accepted
//! only through [`verify_self_attested_platform`], where an administrator's
//! machine policy allows it: such a key is marked
//! [`Attestation::UnattestedByAdminPolicy`] in the signed state and counts
//! only while that policy holds. Security keys never take that path.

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

/// What a refused Windows Hello registration says when Windows gave no
/// proof that the key is in hardware (self attestation, or none at all).
pub const UNATTESTED_PLATFORM_MESSAGE: &str = "Windows Hello on this version of Windows doesn't prove its key is kept in hardware, so it can't be used to protect this app. Use a security key (for example a YubiKey), or ask an administrator.";

/// The AAGUIDs Windows Hello reports (its hardware, VBS and software
/// authenticators). Only a self-attested registration naming one of these
/// can be accepted under the administrator's policy; it is the
/// authenticator's own claim, which is exactly what that policy accepts.
pub const WINDOWS_HELLO_AAGUIDS: [[u8; 16]; 3] = [
    // 08987058-cadc-4b81-b6e1-30de50dcbe96
    [
        0x08, 0x98, 0x70, 0x58, 0xca, 0xdc, 0x4b, 0x81, 0xb6, 0xe1, 0x30, 0xde, 0x50, 0xdc, 0xbe,
        0x96,
    ],
    // 9ddd1817-af5a-4672-a2b9-3e3dd95000a9
    [
        0x9d, 0xdd, 0x18, 0x17, 0xaf, 0x5a, 0x46, 0x72, 0xa2, 0xb9, 0x3e, 0x3d, 0xd9, 0x50, 0x00,
        0xa9,
    ],
    // 6028b017-b1d4-4c02-b4b3-afcdafc96bb2
    [
        0x60, 0x28, 0xb0, 0x17, 0xb1, 0xd4, 0x4c, 0x02, 0xb4, 0xb3, 0xaf, 0xcd, 0xaf, 0xc9, 0x6b,
        0xb2,
    ],
];

/// Whether `aaguid` names Windows Hello.
pub fn is_windows_hello(aaguid: &[u8; 16]) -> bool {
    WINDOWS_HELLO_AAGUIDS.contains(aaguid)
}

/// How a registered key's hardware was established, as the signed state
/// records it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attestation {
    /// A vendor chain (or, on macOS, the live Secure Enclave check).
    #[default]
    Hardware,
    /// A Windows Hello key with self attestation only, accepted because an
    /// administrator's machine policy allows it. Counts only while that
    /// policy holds.
    UnattestedByAdminPolicy,
}

impl Attestation {
    pub fn is_hardware(&self) -> bool {
        *self == Attestation::Hardware
    }
}

/// What an attestation object says about itself, for the log: its
/// format, whether it carries a certificate chain, and the AAGUID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub fmt: String,
    pub x5c: bool,
    pub aaguid: Option<[u8; 16]>,
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "fmt={} x5c={} aaguid=", self.fmt, self.x5c)?;
        match &self.aaguid {
            Some(a) => {
                let h = crate::hex(a);
                write!(
                    f,
                    "{}-{}-{}-{}-{}",
                    &h[..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..]
                )
            }
            None => write!(f, "none"),
        }
    }
}

/// The [`Summary`] of a registration's attestation object, or `None` when
/// it does not parse.
pub fn summary(attestation_object: &[u8]) -> Option<Summary> {
    let obj = parse_object(attestation_object).ok()?;
    let aaguid = AuthData::parse(&obj.auth_data_raw)
        .ok()
        .and_then(|a| a.attested.map(|c| c.aaguid));
    Some(Summary {
        x5c: stmt(&obj.att_stmt, "x5c").is_some(),
        fmt: obj.fmt,
        aaguid,
    })
}

/// Whether a registration is a Windows Hello key without hardware proof:
/// self attestation (`packed` without a chain) or no attestation (`none`,
/// what Windows answers for a Hello key kept by virtualization-based
/// security), naming a Windows Hello AAGUID. The only kind an
/// administrator's policy can let in. Decides only the shape; the rest is
/// checked by [`verify_self_attested_platform`].
pub fn is_self_attested_platform(attestation_object: &[u8]) -> bool {
    let Ok(obj) = parse_object(attestation_object) else {
        return false;
    };
    summary(attestation_object).is_some_and(|s| {
        let shape = match s.fmt.as_str() {
            "packed" => !s.x5c,
            "none" => obj.att_stmt.is_empty(),
            _ => false,
        };
        shape && s.aaguid.is_some_and(|a| is_windows_hello(&a))
    })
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
            if stmt(&obj.att_stmt, "x5c").is_none() && is_windows_hello(&attested.aaguid) {
                return Err(GateError::refused(UNATTESTED_PLATFORM_MESSAGE));
            }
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
        crate::keycred::FMT_KEY_CREDENTIAL => {
            crate::keycred::verify_statement(&obj.att_stmt, &signed, attested, roots, now)?;
            Ok(KeyKind::Platform)
        }
        crate::local::FMT_SECURE_ENCLAVE => {
            crate::local::verify_enclave_statement(&obj.att_stmt, &signed, attested, roots)?;
            Ok(KeyKind::Platform)
        }
        "none" => Err(GateError::refused(UNATTESTED_PLATFORM_MESSAGE)),
        other => Err(GateError::refused(format!(
            "attestation format `{other}` is not accepted; only security keys (packed) and TPM-backed Windows Hello (tpm) are"
        ))),
    }
}

/// A Windows Hello registration without hardware proof, accepted only
/// while an administrator's machine policy allows it
/// ([`crate::roots::LocalPolicy::unattested_platform`]). Either self
/// attestation (WebAuthn §8.2, `packed` without `x5c`): only `alg` and
/// `sig` in the statement, `alg` the credential's own algorithm, and the
/// signature by the credential's own key over `authData ‖ clientDataHash`;
/// or no attestation (`none` with an empty statement), which Windows
/// answers for a Hello key kept by virtualization-based security. Both
/// prove the same about the hardware, which is nothing: a program can make
/// either for a key of its own, and that is what the policy waives. Either
/// way the AAGUID must be a Windows Hello one (a security key keeps needing
/// its vendor's chain).
pub fn verify_self_attested_platform(
    obj: &AttestationObject,
    auth: &AuthData,
    client_data_hash: &[u8; 32],
    roots: &Roots,
) -> Result<KeyKind, GateError> {
    if !roots.local().unattested_platform {
        return Err(GateError::refused(UNATTESTED_PLATFORM_MESSAGE));
    }
    let attested = auth
        .attested
        .as_ref()
        .ok_or_else(|| GateError::malformed("authenticator data", "no attested credential"))?;
    if obj.fmt == "none" {
        if !obj.att_stmt.is_empty() {
            return Err(GateError::malformed(
                "attestation statement",
                "`none` carries an empty statement",
            ));
        }
        if !is_windows_hello(&attested.aaguid) {
            return Err(GateError::refused(
                "a security key needs its vendor's attestation; only Windows Hello keys can be allowed without it",
            ));
        }
        return Ok(KeyKind::Platform);
    }
    if obj.fmt != "packed" {
        return Err(GateError::refused(
            "only a Windows Hello key without a chain (packed or none) can be allowed without hardware proof",
        ));
    }
    if obj
        .att_stmt
        .iter()
        .any(|(k, _)| !matches!(k.as_text(), Some("alg") | Some("sig")))
    {
        return Err(GateError::refused(
            "a key with an attestation chain is checked against it, never accepted without one",
        ));
    }
    if !is_windows_hello(&attested.aaguid) {
        return Err(GateError::refused(
            "a security key needs its vendor's attestation; only Windows Hello keys can be allowed without it",
        ));
    }
    if stmt_alg(&obj.att_stmt)? != attested.public_key.alg() {
        return Err(GateError::refused(
            "the self attestation names another algorithm than the credential's",
        ));
    }
    let mut signed = obj.auth_data_raw.clone();
    signed.extend_from_slice(client_data_hash);
    attested
        .public_key
        .verify(&signed, stmt_bytes(&obj.att_stmt, "sig")?)?;
    Ok(KeyKind::Platform)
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
