//! Windows Hello through Windows' own key API (`KeyCredentialManager`), with
//! the TPM's proof that the key lives in it.
//!
//! A Windows Hello key made through WebAuthn comes back without hardware
//! proof on current Windows. The key API makes the same kind of key (RSA,
//! in the TPM, every use behind a Hello prompt) and can hand out the TPM's
//! attestation of it: a TPM2_Certify of the key by the TPM's attestation
//! identity key (AIK), plus the AIK's certificate chain up to Microsoft's
//! TPM root. That is the proof checked here, without any platform code, so
//! the stack runner and every test check it the same way.
//!
//! The credential comes out in the same shape as any other: an attestation
//! object at registration (format [`FMT_KEY_CREDENTIAL`]), authenticator
//! data the app writes plus the key's signature at each assertion. The
//! attestation itself carries no challenge, so the registration also
//! carries the key's own signature over the authenticator data and the
//! registration's client data: that binds the challenge (the state being
//! set up) to a key the TPM vouches for.
//!
//! The attestation buffer is the key attestation structure Microsoft
//! documents in [MS-WCCE] 2.2.2.5 (`KeyAttestationStatement`, its
//! `keyAttestation` part): a little-endian header (magic `KADS`, the TPM
//! platform, the header size and three lengths), then the TPMS_ATTEST of
//! TPM2_Certify, the AIK's signature over it, and the key blob of the
//! Platform Crypto Provider (magic `PCPM`, a little-endian header of
//! thirteen sizes, then the key's TPM2B_PUBLIC first). The full statement
//! (magic `KAST`) is accepted too and its key attestation part is used.
//! Every length is checked against the buffer; anything else is refused.
//!
//! What must hold, each its own check (see [`CHECKS`]): the structures
//! parse exactly; the certified key's attributes say it stays in this TPM
//! (fixedTPM, fixedParent) and was made there (sensitiveDataOrigin); its
//! public key is the credential's; the certify names exactly that public
//! area; the chain holds exactly one end certificate, an AIK certificate
//! by the TCG profile, whose key signed the certify; and the chain ends in
//! a bundled TPM root.

use ciborium::value::Value;
use x509_cert::Certificate;

use crate::attest::{stmt, stmt_alg, stmt_bytes};
use crate::authdata::{AttestedCredential, FLAG_UP, FLAG_UV};
use crate::authenticator::{AuthError, Registration};
use crate::chain::{self, Hash, KeyType};
use crate::cose::{self, key, PublicKey};
use crate::roots::{Family, Roots};
use crate::tpm;
use crate::GateError;

/// The attestation format of a key made through Windows' key API.
pub const FMT_KEY_CREDENTIAL: &str = "windows-key-credential";

/// Every key-API credential's name starts with this; its credential id is
/// that name. The app names its own keys, so an assertion request can tell
/// which of the allowed credentials the key API holds.
pub const CREDENTIAL_PREFIX: &str = "chappa-ai-gate-hello-";

/// What a Windows Hello registration says while Windows has not yet got
/// its attestation key certified (it fetches that once, over the network).
pub const STILL_PREPARING_MESSAGE: &str = "Windows is still preparing this machine's hardware key proof; try again in a few minutes, or use a security key";

/// The checks a key attestation goes through, in order.
pub const CHECKS: &[&str] = &[
    "attestation blob",
    "key blob",
    "public area",
    "key attributes",
    "credential key",
    "certify info",
    "certified name",
    "certificate chain",
    "AIK certificate",
    "AIK signature",
    "chain to root",
];

const KEY_ATTESTATION_MAGIC: u32 = 0x5344_414b;
const KEY_ATTESTATION_STATEMENT_MAGIC: u32 = 0x5453_414b;
const PCP_KEY_MAGIC: u32 = 0x4d50_4350;
const TPM_VERSION_20: u32 = 2;
const PCP_TYPE_TPM20: u32 = 2;
/// The Platform Crypto Provider key blob's header: thirteen 32-bit fields.
const PCP_KEY_HEADER_MIN: usize = 13 * 4;
const TPM_ALG_RSASSA: u16 = 0x0014;
const TPM_ALG_SHA1: u16 = 0x0004;
const TPM_ALG_SHA256: u16 = 0x000b;
/// The largest buffer looked at: a real one is a few kilobytes.
const MAX_BUFFER: usize = 64 * 1024;

/// Whether `id` names a credential the app made through the key API.
pub fn is_key_credential_id(id: &[u8]) -> bool {
    id.starts_with(CREDENTIAL_PREFIX.as_bytes()) && std::str::from_utf8(id).is_ok()
}

/// A fresh name for a key-API credential.
pub fn new_credential_name() -> Result<String, GateError> {
    let r = crate::random_bytes()?;
    Ok(format!("{CREDENTIAL_PREFIX}{}", crate::hex(&r[..16])))
}

fn bad(what: &'static str, why: impl Into<String>) -> GateError {
    GateError::malformed(what, why)
}

/// A bounds-checked little-endian reader (the Windows headers).
struct Le<'a> {
    buf: &'a [u8],
    at: usize,
    what: &'static str,
}

impl<'a> Le<'a> {
    fn new(buf: &'a [u8], what: &'static str) -> Self {
        Le { buf, at: 0, what }
    }

    fn u32(&mut self) -> Result<u32, GateError> {
        let b = self
            .buf
            .get(self.at..self.at + 4)
            .ok_or_else(|| bad(self.what, "cut short"))?;
        self.at += 4;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

fn slice<'a>(
    buf: &'a [u8],
    from: usize,
    len: usize,
    what: &'static str,
) -> Result<&'a [u8], GateError> {
    from.checked_add(len)
        .and_then(|end| buf.get(from..end))
        .ok_or_else(|| bad(what, "a part runs past the end"))
}

/// The three parts of a key attestation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyAttestation<'a> {
    /// The TPMS_ATTEST of TPM2_Certify.
    pub certify: &'a [u8],
    /// The AIK's signature over `certify`.
    pub signature: &'a [u8],
    /// The provider's key blob, the key's public area inside.
    pub key_blob: &'a [u8],
}

/// Parse the attestation buffer: a key attestation (`KADS`), or a full
/// key attestation statement (`KAST`) around one. Exact lengths, no
/// trailing bytes, TPM 2.0 only.
pub fn parse_attestation(buf: &[u8]) -> Result<KeyAttestation<'_>, GateError> {
    const WHAT: &str = "key attestation";
    if buf.len() > MAX_BUFFER {
        return Err(bad(WHAT, "too large"));
    }
    let mut r = Le::new(buf, WHAT);
    match r.u32()? {
        KEY_ATTESTATION_MAGIC => parse_key_attestation(buf),
        KEY_ATTESTATION_STATEMENT_MAGIC => {
            let version = r.u32()?;
            let platform = r.u32()?;
            let header = r.u32()? as usize;
            let id_binding = r.u32()? as usize;
            let key_attestation = r.u32()? as usize;
            let aik_opaque = r.u32()? as usize;
            if version != 1 || platform != TPM_VERSION_20 {
                return Err(bad(WHAT, "not a TPM 2.0 statement of version 1"));
            }
            if header < 7 * 4
                || header
                    .checked_add(id_binding)
                    .and_then(|n| n.checked_add(key_attestation))
                    .and_then(|n| n.checked_add(aik_opaque))
                    != Some(buf.len())
            {
                return Err(bad(WHAT, "the lengths do not add up to the buffer"));
            }
            parse_key_attestation(slice(buf, header + id_binding, key_attestation, WHAT)?)
        }
        _ => Err(bad(WHAT, "not a key attestation (unknown magic)")),
    }
}

fn parse_key_attestation(buf: &[u8]) -> Result<KeyAttestation<'_>, GateError> {
    const WHAT: &str = "key attestation";
    let mut r = Le::new(buf, WHAT);
    if r.u32()? != KEY_ATTESTATION_MAGIC {
        return Err(bad(WHAT, "not a key attestation (unknown magic)"));
    }
    let platform = r.u32()?;
    let header = r.u32()? as usize;
    let certify = r.u32()? as usize;
    let signature = r.u32()? as usize;
    let key_blob = r.u32()? as usize;
    if platform != TPM_VERSION_20 {
        return Err(bad(WHAT, "not from a TPM 2.0"));
    }
    if header < 6 * 4
        || header
            .checked_add(certify)
            .and_then(|n| n.checked_add(signature))
            .and_then(|n| n.checked_add(key_blob))
            != Some(buf.len())
    {
        return Err(bad(WHAT, "the lengths do not add up to the buffer"));
    }
    if certify == 0 || signature == 0 || key_blob == 0 {
        return Err(bad(WHAT, "a part is empty"));
    }
    Ok(KeyAttestation {
        certify: slice(buf, header, certify, WHAT)?,
        signature: slice(buf, header + certify, signature, WHAT)?,
        key_blob: slice(buf, header + certify + signature, key_blob, WHAT)?,
    })
}

/// The TPMT_PUBLIC inside a Platform Crypto Provider key blob.
pub fn key_blob_public_area(blob: &[u8]) -> Result<&[u8], GateError> {
    const WHAT: &str = "key blob";
    let mut r = Le::new(blob, WHAT);
    if r.u32()? != PCP_KEY_MAGIC {
        return Err(bad(WHAT, "not a platform key blob (unknown magic)"));
    }
    let header = r.u32()? as usize;
    let pcp_type = r.u32()?;
    let _flags = r.u32()?;
    let mut parts = 0usize;
    let mut public = 0usize;
    for i in 0..9 {
        let n = r.u32()? as usize;
        if i == 0 {
            public = n;
        }
        parts = parts
            .checked_add(n)
            .ok_or_else(|| bad(WHAT, "the sizes overflow"))?;
    }
    if pcp_type != PCP_TYPE_TPM20 {
        return Err(bad(WHAT, "not a TPM 2.0 key"));
    }
    if header < PCP_KEY_HEADER_MIN || header.checked_add(parts).is_none_or(|n| n > blob.len()) {
        return Err(bad(WHAT, "the sizes do not fit the blob"));
    }
    let tpm2b = slice(blob, header, public, WHAT)?;
    if tpm2b.len() < 2 {
        return Err(bad(WHAT, "no public area"));
    }
    let size = u16::from_be_bytes([tpm2b[0], tpm2b[1]]) as usize;
    if size + 2 != tpm2b.len() {
        return Err(bad(WHAT, "the public area's size is not its part's"));
    }
    Ok(&tpm2b[2..])
}

/// One DER element: (whole element, its content).
fn der_element(buf: &[u8]) -> Result<(&[u8], &[u8]), GateError> {
    const WHAT: &str = "certificate chain";
    if buf.len() < 2 {
        return Err(bad(WHAT, "cut short"));
    }
    let first = buf[1];
    let (len, head) = if first < 0x80 {
        (first as usize, 2)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 3 || buf.len() < 2 + n {
            return Err(bad(WHAT, "an unsupported length"));
        }
        let len = buf[2..2 + n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | *b as usize);
        (len, 2 + n)
    };
    let whole = slice(buf, 0, head + len, WHAT)?;
    Ok((whole, &whole[head..]))
}

/// signedData's OID, as its DER element.
const OID_SIGNED_DATA: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02,
];

/// The certificates of the chain buffer: DER certificates one after the
/// other, or a PKCS #7 signedData carrying them (its `certificates`).
/// Each certificate is parsed strictly; nothing else may be in the buffer.
pub fn parse_chain(buf: &[u8]) -> Result<Vec<Certificate>, GateError> {
    const WHAT: &str = "certificate chain";
    if buf.is_empty() {
        return Err(GateError::refused("the attestation has no certificate"));
    }
    if buf.len() > MAX_BUFFER {
        return Err(bad(WHAT, "too large"));
    }
    let (first, content) = der_element(buf)?;
    let mut certs_der: Vec<&[u8]> = Vec::new();
    if buf[0] == 0x30 && content.starts_with(OID_SIGNED_DATA) {
        if first.len() != buf.len() {
            return Err(bad(WHAT, "trailing bytes"));
        }
        // ContentInfo { oid, [0] { SignedData { version, digestAlgorithms,
        // encapContentInfo, [0] certificates, ... } } }
        let (explicit, inner) = der_element(&content[OID_SIGNED_DATA.len()..])?;
        if explicit[0] != 0xa0 {
            return Err(bad(WHAT, "a signedData without content"));
        }
        let (_, mut signed) = der_element(inner)?;
        for _ in 0..3 {
            let (el, _) = der_element(signed)?;
            signed = &signed[el.len()..];
        }
        let (el, mut certs) = der_element(signed)?;
        if el[0] != 0xa0 {
            return Err(bad(WHAT, "a signedData without certificates"));
        }
        while !certs.is_empty() {
            let (c, _) = der_element(certs)?;
            certs_der.push(c);
            certs = &certs[c.len()..];
        }
    } else {
        let mut rest = buf;
        while !rest.is_empty() {
            let (c, _) = der_element(rest)?;
            certs_der.push(c);
            rest = &rest[c.len()..];
        }
    }
    if certs_der.is_empty() || certs_der.len() > 8 {
        return Err(bad(WHAT, "no certificates, or too many"));
    }
    certs_der.into_iter().map(chain::parse).collect()
}

/// A SubjectPublicKeyInfo (what the key API hands out for the key) as a
/// COSE key: RSA (RS256) or P-256 (ES256).
pub fn cose_from_spki(spki: &[u8]) -> Result<Vec<u8>, GateError> {
    use x509_cert::der::asn1::UintRef;
    use x509_cert::der::{Decode, Reader, SliceReader};
    use x509_cert::spki::SubjectPublicKeyInfoOwned;
    let info =
        SubjectPublicKeyInfoOwned::from_der(spki).map_err(|e| bad("public key", e.to_string()))?;
    let bits = info
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| bad("public key", "a key with unused bits"))?;
    if info.algorithm.oid == chain::OID_RSA {
        let mut r = SliceReader::new(bits).map_err(|e| bad("public key", e.to_string()))?;
        let (n, e) = r
            .sequence(|s| Ok((UintRef::decode(s)?, UintRef::decode(s)?)))
            .map_err(|e| bad("public key", e.to_string()))?;
        r.finish(()).map_err(|e| bad("public key", e.to_string()))?;
        let value = Value::Map(vec![
            (key(1), key(3)),
            (key(3), key(cose::RS256)),
            (key(-1), Value::Bytes(n.as_bytes().to_vec())),
            (key(-2), Value::Bytes(e.as_bytes().to_vec())),
        ]);
        return Ok(crate::local::cbor(&value));
    }
    if info.algorithm.oid == chain::OID_EC {
        return crate::local::es256_cose(bits);
    }
    Err(bad("public key", "neither RSA nor P-256"))
}

/// A key-API registration over `client_data_json`: the app's authenticator
/// data naming the credential, the attestation buffers as the key API gave
/// them, and `sign`'s signature (by the new key, behind a Hello prompt)
/// over the authenticator data and the client data hash.
pub fn registration(
    credential_id: &[u8],
    public_key_cose: &[u8],
    attestation: &[u8],
    chain_buffer: &[u8],
    client_data_json: &[u8],
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, AuthError>,
) -> Result<Registration, AuthError> {
    let alg = PublicKey::from_cose_bytes(public_key_cose)
        .map_err(|e| AuthError::Failed(e.to_string()))?
        .alg();
    let auth = crate::local::auth_data(FLAG_UP | FLAG_UV, Some((credential_id, public_key_cose)));
    let sig = sign(&crate::local::signed_bytes(&auth, client_data_json))?;
    let text = |s: &str| Value::Text(s.into());
    let object = Value::Map(vec![
        (text("fmt"), text(FMT_KEY_CREDENTIAL)),
        (
            text("attStmt"),
            Value::Map(vec![
                (text("alg"), key(alg)),
                (text("sig"), Value::Bytes(sig)),
                (text("keyAttestation"), Value::Bytes(attestation.to_vec())),
                (text("certChain"), Value::Bytes(chain_buffer.to_vec())),
            ]),
        ),
        (text("authData"), Value::Bytes(auth)),
    ]);
    Ok(Registration {
        attestation_object: crate::local::cbor(&object),
        client_data_json: client_data_json.to_vec(),
    })
}

/// An assertion by a key-API credential: `sign` signs (behind a Hello
/// prompt) the app's authenticator data and the client data hash.
pub fn assertion(
    credential_id: &[u8],
    client_data_json: &[u8],
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, AuthError>,
) -> Result<crate::authenticator::Assertion, AuthError> {
    crate::local::own_assertion(credential_id, client_data_json, sign)
}

/// What [`examine`] found: the parsed fields (public values only) and
/// each check's outcome, in [`CHECKS`] order, up to the first failure.
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub fields: Vec<(&'static str, String)>,
    pub checks: Vec<(&'static str, Result<(), String>)>,
}

impl Report {
    /// Every check ran and passed.
    pub fn passed(&self) -> bool {
        self.checks.len() == CHECKS.len()
            && self
                .checks
                .iter()
                .zip(CHECKS)
                .all(|((name, r), want)| name == want && r.is_ok())
    }

    /// The first check that failed, and why.
    pub fn failure(&self) -> Option<(&'static str, &str)> {
        self.checks.iter().find_map(|(name, r)| match r {
            Err(why) => Some((*name, why.as_str())),
            Ok(()) => None,
        })
    }

    fn step<T>(&mut self, name: &'static str, r: Result<T, GateError>) -> Option<T> {
        match r {
            Ok(v) => {
                self.checks.push((name, Ok(())));
                Some(v)
            }
            Err(e) => {
                self.checks.push((name, Err(e.to_string())));
                None
            }
        }
    }

    fn field(&mut self, name: &'static str, value: impl Into<String>) {
        self.fields.push((name, value.into()));
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (k, v) in &self.fields {
            writeln!(f, "  {k}: {v}")?;
        }
        for (name, r) in &self.checks {
            match r {
                Ok(()) => writeln!(f, "  check {name}: passed")?,
                Err(why) => writeln!(f, "  check {name}: FAILED: {why}")?,
            }
        }
        for name in CHECKS.iter().skip(self.checks.len()) {
            writeln!(f, "  check {name}: not reached")?;
        }
        write!(
            f,
            "  verdict: {}",
            if self.passed() {
                "the key is proven to be in this machine's TPM"
            } else {
                "refused"
            }
        )
    }
}

/// Check the key API's attestation of `credential` against `roots`; `now`
/// as in [`chain::verify_chain`]. Never panics on any input; stops at the
/// first failed check.
pub fn examine(
    attestation: &[u8],
    chain_buffer: &[u8],
    credential: &PublicKey,
    roots: &Roots,
    now: Option<u64>,
) -> Report {
    let mut r = Report::default();
    r.field("attestation buffer bytes", attestation.len().to_string());
    r.field("certificate chain bytes", chain_buffer.len().to_string());
    let _ = examine_into(&mut r, attestation, chain_buffer, credential, roots, now);
    r
}

fn examine_into(
    r: &mut Report,
    attestation: &[u8],
    chain_buffer: &[u8],
    credential: &PublicKey,
    roots: &Roots,
    now: Option<u64>,
) -> Option<()> {
    if attestation.len() >= 4 {
        r.field("attestation magic", crate::hex(&attestation[..4]));
    }
    let att = r.step("attestation blob", parse_attestation(attestation))?;
    r.field(
        "parts (certify, signature, key blob) bytes",
        format!(
            "{}, {}, {}",
            att.certify.len(),
            att.signature.len(),
            att.key_blob.len()
        ),
    );
    if att.key_blob.len() >= 4 {
        r.field("key blob magic", crate::hex(&att.key_blob[..4]));
    }
    let pub_area_raw = r.step("key blob", key_blob_public_area(att.key_blob))?;
    let pub_area = r.step("public area", tpm::parse_pub_area(pub_area_raw))?;
    r.field("certified key", pub_area.key.to_string());
    r.field("name algorithm", format!("0x{:04x}", pub_area.name_alg));
    r.field(
        "object attributes",
        format!("0x{:08x}", pub_area.attributes),
    );
    let attrs = pub_area.attributes;
    r.step(
        "key attributes",
        if attrs & tpm::ATTR_FIXED_TPM == 0 {
            Err(GateError::refused(
                "the key may leave this TPM (fixedTPM is not set)",
            ))
        } else if attrs & tpm::ATTR_FIXED_PARENT == 0 {
            Err(GateError::refused(
                "the key may be moved under another parent (fixedParent is not set)",
            ))
        } else if attrs & tpm::ATTR_SENSITIVE_DATA_ORIGIN == 0 {
            Err(GateError::refused(
                "the key was not made inside the TPM (sensitiveDataOrigin is not set)",
            ))
        } else {
            Ok(())
        },
    )?;
    r.step(
        "credential key",
        if tpm::matches_credential(&pub_area.key, credential) {
            Ok(())
        } else {
            Err(GateError::refused(
                "the TPM certified a different key than the credential's",
            ))
        },
    )?;
    let certify = r.step("certify info", tpm::parse_certify(att.certify))?;
    r.field(
        "certify extra data bytes",
        certify.extra_data.len().to_string(),
    );
    r.step(
        "certified name",
        tpm::names_pub_area(certify.name, pub_area_raw).and_then(|ok| {
            if ok {
                Ok(())
            } else {
                Err(GateError::refused(
                    "the TPM certified another key than the one in the key blob",
                ))
            }
        }),
    )?;
    let certs = r.step("certificate chain", chain_with_aik_first(chain_buffer))?;
    for (i, c) in certs.iter().enumerate() {
        r.field(
            if i == 0 {
                "AIK certificate subject / issuer"
            } else {
                "chain certificate subject / issuer"
            },
            format!(
                "{} / {}",
                display_name(&c.tbs_certificate.subject),
                display_name(&c.tbs_certificate.issuer)
            ),
        );
    }
    r.step("AIK certificate", tpm::check_aik(&certs[0]))?;
    let how = r.step(
        "AIK signature",
        aik_signature(&certs[0], att.certify, att.signature),
    )?;
    r.field("AIK signature form", how);
    r.step(
        "chain to root",
        chain::verify_chain(&certs, roots, Family::Tpm, now),
    )?;
    Some(())
}

fn display_name(n: &x509_cert::name::Name) -> String {
    if n.0.is_empty() {
        "(empty)".to_owned()
    } else {
        n.to_string()
    }
}

/// The chain's certificates with the AIK certificate first: exactly one of
/// them may be an end certificate (not a CA).
fn chain_with_aik_first(buf: &[u8]) -> Result<Vec<Certificate>, GateError> {
    let mut certs = parse_chain(buf)?;
    let ends: Vec<usize> = certs
        .iter()
        .enumerate()
        .filter(|(_, c)| !chain::is_ca(c))
        .map(|(i, _)| i)
        .collect();
    if ends.len() != 1 {
        return Err(GateError::refused(
            "the chain must hold exactly one end certificate (the AIK's)",
        ));
    }
    let aik = certs.remove(ends[0]);
    certs.insert(0, aik);
    Ok(certs)
}

/// The AIK's signature over the certify: a raw signature (RSA PKCS #1 v1.5
/// with SHA-256 or SHA-1, or ECDSA with SHA-256), or an RSASSA
/// TPMT_SIGNATURE around one. Returns which form verified.
///
/// SHA-1 stays accepted: Windows' attestation key signs with it on current
/// TPMs, so refusing it would refuse Hello there. A collision does not help
/// an attacker here: the TPM writes the signed structure itself (magic,
/// type, clock, firmware, the certified key's name) and the caller adds at
/// most a digest's worth of bytes, far too few for a chosen-prefix
/// collision; and only a caller who can already use the attestation key
/// gets a signature at all, which would need no collision.
fn aik_signature(aik: &Certificate, certify: &[u8], sig: &[u8]) -> Result<String, GateError> {
    let mut tries: Vec<(Hash, &[u8], &str)> = Vec::new();
    match chain::key_type(aik)? {
        KeyType::Rsa => {
            if sig.len() > 6 && u16::from_be_bytes([sig[0], sig[1]]) == TPM_ALG_RSASSA {
                let hash = u16::from_be_bytes([sig[2], sig[3]]);
                let size = u16::from_be_bytes([sig[4], sig[5]]) as usize;
                if size + 6 == sig.len() {
                    match hash {
                        TPM_ALG_SHA256 => tries.push((Hash::Sha256, &sig[6..], "RSASSA SHA-256")),
                        TPM_ALG_SHA1 => tries.push((Hash::Sha1, &sig[6..], "RSASSA SHA-1")),
                        _ => {}
                    }
                }
            }
            tries.push((Hash::Sha256, sig, "raw RSA SHA-256"));
            tries.push((Hash::Sha1, sig, "raw RSA SHA-1"));
        }
        KeyType::P256 => tries.push((Hash::Sha256, sig, "raw ECDSA SHA-256")),
        KeyType::P384 => tries.push((Hash::Sha384, sig, "raw ECDSA SHA-384")),
    }
    for (hash, s, how) in tries {
        if chain::verify_with(aik, hash, certify, s).is_ok() {
            return Ok(how.to_owned());
        }
    }
    Err(GateError::refused("the AIK did not sign this attestation"))
}

/// Check a key-API registration's statement: exactly `alg`, `sig`,
/// `keyAttestation` and `certChain`; `alg` the credential's (RS256 or
/// ES256); `sig` the credential's own signature over `signed`; and the
/// attestation passing every check of [`examine`].
pub fn verify_statement(
    att_stmt: &[(Value, Value)],
    signed: &[u8],
    attested: &AttestedCredential,
    roots: &Roots,
    now: Option<u64>,
) -> Result<(), GateError> {
    if att_stmt.len() != 4
        || att_stmt.iter().any(|(k, _)| {
            !matches!(
                k.as_text(),
                Some("alg") | Some("sig") | Some("keyAttestation") | Some("certChain")
            )
        })
    {
        return Err(GateError::malformed(
            "attestation statement",
            "not exactly alg, sig, keyAttestation and certChain",
        ));
    }
    if !is_key_credential_id(&attested.credential_id) {
        return Err(GateError::refused(
            "a Windows key credential is named by the app",
        ));
    }
    let alg = stmt_alg(att_stmt)?;
    if alg != attested.public_key.alg() || !matches!(alg, cose::RS256 | cose::ES256) {
        return Err(GateError::refused(
            "the statement names another algorithm than the credential's",
        ));
    }
    attested
        .public_key
        .verify(signed, stmt_bytes(att_stmt, "sig")?)?;
    let attestation = stmt_bytes(att_stmt, "keyAttestation")?;
    let chain_buffer = match stmt(att_stmt, "certChain") {
        Some(Value::Bytes(b)) => b.as_slice(),
        _ => {
            return Err(GateError::malformed(
                "attestation statement",
                "no certChain",
            ))
        }
    };
    let report = examine(attestation, chain_buffer, &attested.public_key, roots, now);
    if report.passed() {
        return Ok(());
    }
    let (check, why) = report
        .failure()
        .unwrap_or(("attestation", "not every check ran"));
    Err(GateError::refused(format!(
        "the Windows key attestation is refused at the {check} check: {why}"
    )))
}
