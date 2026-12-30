//! `tpm` attestation (WebAuthn §8.3): Windows Hello's credential key lives
//! in the TPM, and the TPM's attestation identity key (certified by the
//! platform vendor) certifies it.
//!
//! The TPM structures are parsed here with bounds on every read; no crate
//! covers them without pulling in a TLS stack.

use ciborium::value::Value;
use ring::digest;
use x509_cert::der::asn1::ObjectIdentifier;
use x509_cert::Certificate;

use crate::attest::{stmt, stmt_alg, stmt_bytes, stmt_x5c};
use crate::authdata::AttestedCredential;
use crate::chain::{self, Hash};
use crate::cose::{self, strip_zeros, PublicKey};
use crate::roots::{Family, Roots};
use crate::GateError;

const TPM_GENERATED_VALUE: u32 = 0xff54_4347;
const TPM_ST_ATTEST_CERTIFY: u16 = 0x8017;
const TPM_ALG_RSA: u16 = 0x0001;
const TPM_ALG_ECC: u16 = 0x0023;
const TPM_ALG_SHA1: u16 = 0x0004;
const TPM_ALG_SHA256: u16 = 0x000b;
const TPM_ALG_SHA384: u16 = 0x000c;
const TPM_ECC_NIST_P256: u16 = 0x0003;
/// tcg-kp-AIKCertificate.
const OID_TCG_KP_AIK: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.23.133.8.3");
const OID_EKU: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37");
const OID_SAN: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.17");
/// tcg-at-tpmManufacturer, inside the SAN's directory name.
const OID_TPM_MANUFACTURER: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.23.133.2.1");

fn bad(what: &'static str, why: &str) -> GateError {
    GateError::malformed(what, why.to_string())
}

/// A bounds-checked big-endian reader.
pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    what: &'static str,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8], what: &'static str) -> Self {
        Reader { buf, what }
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], GateError> {
        if self.buf.len() < n {
            return Err(bad(self.what, "cut short"));
        }
        let (head, rest) = self.buf.split_at(n);
        self.buf = rest;
        Ok(head)
    }

    pub(crate) fn u16(&mut self) -> Result<u16, GateError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, GateError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A TPM2B: a 16-bit size, then that many bytes.
    pub(crate) fn sized(&mut self) -> Result<&'a [u8], GateError> {
        let n = self.u16()? as usize;
        self.take(n)
    }

    pub(crate) fn end(&self) -> Result<(), GateError> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            Err(bad(self.what, "trailing bytes"))
        }
    }
}

/// The key in a TPMT_PUBLIC (`pubArea`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TpmKey {
    Rsa { n: Vec<u8>, e: Vec<u8> },
    EccP256 { x: Vec<u8>, y: Vec<u8> },
}

impl std::fmt::Display for TpmKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TpmKey::Rsa { n, .. } => write!(f, "RSA-{}", n.len() * 8),
            TpmKey::EccP256 { .. } => write!(f, "ECC P-256"),
        }
    }
}

/// TPMA_OBJECT bits: the key stays in this TPM, cannot be moved under
/// another parent, and the TPM made its private part itself.
pub(crate) const ATTR_FIXED_TPM: u32 = 1 << 1;
pub(crate) const ATTR_FIXED_PARENT: u32 = 1 << 4;
pub(crate) const ATTR_SENSITIVE_DATA_ORIGIN: u32 = 1 << 5;

/// A parsed TPMT_PUBLIC.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PubArea {
    pub name_alg: u16,
    pub attributes: u32,
    pub key: TpmKey,
}

const TPM_ALG_NULL: u16 = 0x0010;

/// A TPMT_SYM_DEF_OBJECT: the algorithm, then (unless NULL) key bits and
/// mode.
fn skip_symmetric(r: &mut Reader<'_>) -> Result<(), GateError> {
    if r.u16()? != TPM_ALG_NULL {
        let _bits = r.u16()?;
        let _mode = r.u16()?;
    }
    Ok(())
}

/// A signing, encryption or KDF scheme: the algorithm, then (unless NULL)
/// its hash algorithm.
fn skip_scheme(r: &mut Reader<'_>) -> Result<(), GateError> {
    if r.u16()? != TPM_ALG_NULL {
        let _hash = r.u16()?;
    }
    Ok(())
}

pub(crate) fn parse_pub_area(raw: &[u8]) -> Result<PubArea, GateError> {
    let mut r = Reader::new(raw, "TPM pubArea");
    let ty = r.u16()?;
    let name_alg = r.u16()?;
    let attributes = r.u32()?;
    let _auth_policy = r.sized()?;
    let key = match ty {
        TPM_ALG_RSA => {
            skip_symmetric(&mut r)?;
            skip_scheme(&mut r)?;
            let _bits = r.u16()?;
            let exponent = r.u32()?;
            let n = r.sized()?.to_vec();
            let e = if exponent == 0 { 65537 } else { exponent };
            TpmKey::Rsa {
                n: strip_zeros(&n),
                e: strip_zeros(&e.to_be_bytes()),
            }
        }
        TPM_ALG_ECC => {
            skip_symmetric(&mut r)?;
            skip_scheme(&mut r)?;
            let curve = r.u16()?;
            skip_scheme(&mut r)?;
            if curve != TPM_ECC_NIST_P256 {
                return Err(bad("TPM pubArea", "an unsupported curve"));
            }
            let x = r.sized()?.to_vec();
            let y = r.sized()?.to_vec();
            TpmKey::EccP256 { x, y }
        }
        _ => return Err(bad("TPM pubArea", "an unsupported key type")),
    };
    r.end()?;
    Ok(PubArea {
        name_alg,
        attributes,
        key,
    })
}

pub(crate) fn matches_credential(key: &TpmKey, cred: &PublicKey) -> bool {
    match (key, cred) {
        (TpmKey::Rsa { n, e }, PublicKey::Rs256 { n: cn, e: ce }) => {
            *n == strip_zeros(cn) && *e == strip_zeros(ce)
        }
        (TpmKey::EccP256 { x, y }, PublicKey::Es256 { point }) => {
            point.len() == 65 && point[1..33] == x[..] && point[33..] == y[..]
        }
        _ => false,
    }
}

fn tpm_hash(alg: u16, data: &[u8]) -> Result<Vec<u8>, GateError> {
    let d = match alg {
        TPM_ALG_SHA1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        TPM_ALG_SHA256 => &digest::SHA256,
        TPM_ALG_SHA384 => &digest::SHA384,
        _ => return Err(bad("TPM name", "an unsupported name algorithm")),
    };
    Ok(digest::digest(d, data).as_ref().to_vec())
}

/// What a TPM2_Certify structure (TPMS_ATTEST) says.
pub(crate) struct Certify<'a> {
    pub extra_data: &'a [u8],
    pub name: &'a [u8],
}

/// Parse a TPMS_ATTEST of the certify kind, generated by a TPM, with
/// nothing after it.
pub(crate) fn parse_certify(cert_info: &[u8]) -> Result<Certify<'_>, GateError> {
    let mut r = Reader::new(cert_info, "TPM certInfo");
    if r.u32()? != TPM_GENERATED_VALUE {
        return Err(bad("TPM certInfo", "not generated by a TPM"));
    }
    if r.u16()? != TPM_ST_ATTEST_CERTIFY {
        return Err(bad("TPM certInfo", "not a certify structure"));
    }
    let _qualified_signer = r.sized()?;
    let extra_data = r.sized()?;
    let _clock_info = r.take(17)?;
    let _firmware = r.take(8)?;
    let name = r.sized()?;
    let _qualified_name = r.sized()?;
    r.end()?;
    Ok(Certify { extra_data, name })
}

/// Whether `name` (name algorithm ‖ digest) is the TPM name of `pub_area`.
pub(crate) fn names_pub_area(name: &[u8], pub_area: &[u8]) -> Result<bool, GateError> {
    if name.len() < 2 {
        return Err(bad("TPM certInfo", "a short name"));
    }
    let name_alg = u16::from_be_bytes([name[0], name[1]]);
    Ok(name[2..] == tpm_hash(name_alg, pub_area)?[..])
}

/// Check the TPM statement: the pubArea is the credential's key, certInfo
/// certifies exactly that pubArea over this registration's data, the AIK
/// signed certInfo, and the AIK certificate chains to a bundled TPM root.
pub fn verify(
    att_stmt: &[(Value, Value)],
    signed: &[u8],
    cred: &AttestedCredential,
    roots: &Roots,
    now: Option<u64>,
) -> Result<(), GateError> {
    match stmt(att_stmt, "ver") {
        Some(Value::Text(v)) if v == "2.0" => {}
        _ => return Err(bad("TPM attestation", "not version 2.0")),
    }
    let alg = stmt_alg(att_stmt)?;
    let sig = stmt_bytes(att_stmt, "sig")?;
    let cert_info = stmt_bytes(att_stmt, "certInfo")?;
    let pub_area = stmt_bytes(att_stmt, "pubArea")?;
    let x5c = stmt_x5c(att_stmt)?;

    let key = parse_pub_area(pub_area)?.key;
    if !matches_credential(&key, &cred.public_key) {
        return Err(GateError::refused(
            "the TPM certified a different key than the credential's",
        ));
    }

    let (hash, extra_alg) = match alg {
        cose::RS256 | cose::ES256 => (Hash::Sha256, &digest::SHA256),
        cose::RS1 => (Hash::Sha1, &digest::SHA1_FOR_LEGACY_USE_ONLY),
        _ => {
            return Err(GateError::refused(
                "an unsupported TPM attestation algorithm",
            ))
        }
    };
    let certify = parse_certify(cert_info)?;
    if certify.extra_data != digest::digest(extra_alg, signed).as_ref() {
        return Err(GateError::refused(
            "the TPM attestation is for other registration data",
        ));
    }
    if !names_pub_area(certify.name, pub_area)? {
        return Err(GateError::refused(
            "the TPM attestation certifies another key",
        ));
    }

    let aik = &x5c[0];
    chain::verify_with(aik, hash, cert_info, sig)?;
    check_aik(aik)?;
    chain::verify_chain(&x5c, roots, Family::Tpm, now)
}

/// The AIK certificate's requirements (WebAuthn §8.3.1): version 3, an
/// empty subject, a SAN naming the TPM manufacturer, the AIK key purpose,
/// not a CA.
pub(crate) fn check_aik(aik: &Certificate) -> Result<(), GateError> {
    use x509_cert::der::{Decode, Encode};
    let tbs = &aik.tbs_certificate;
    if tbs.version != x509_cert::certificate::Version::V3 {
        return Err(GateError::refused("the AIK certificate is not version 3"));
    }
    if !tbs.subject.0.is_empty() {
        return Err(GateError::refused("the AIK certificate has a subject"));
    }
    if matches!(chain::basic_constraints(aik)?, Some(bc) if bc.ca) {
        return Err(GateError::refused("the AIK certificate is a CA"));
    }
    let mut eku_ok = false;
    let mut san_ok = false;
    let manufacturer = OID_TPM_MANUFACTURER
        .to_der()
        .map_err(|e| GateError::malformed("certificate", e.to_string()))?;
    for ext in tbs.extensions.iter().flatten() {
        if ext.extn_id == OID_EKU {
            let eku = x509_cert::ext::pkix::ExtendedKeyUsage::from_der(ext.extn_value.as_bytes())
                .map_err(|e| GateError::malformed("certificate", e.to_string()))?;
            eku_ok = eku.0.contains(&OID_TCG_KP_AIK);
        }
        if ext.extn_id == OID_SAN {
            let v = ext.extn_value.as_bytes();
            san_ok = v.windows(manufacturer.len()).any(|w| w == manufacturer);
        }
    }
    if !eku_ok {
        return Err(GateError::refused(
            "the AIK certificate lacks the AIK key purpose",
        ));
    }
    if !san_ok {
        return Err(GateError::refused(
            "the AIK certificate does not name a TPM manufacturer",
        ));
    }
    Ok(())
}
