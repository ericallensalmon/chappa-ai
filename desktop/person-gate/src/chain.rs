//! Certificate chains: from an attestation's `x5c` up to a bundled root.
//!
//! Parsing is `x509-cert`'s strict DER; every signature is checked with
//! `ring`. The chain is the `x5c` certificates plus the bundled
//! intermediates of the same family; it must end in a bundled root of that
//! family, every certificate on the way up must be a CA, and (when a time
//! is given) every certificate must be valid at that time.

use ring::signature::{self, UnparsedPublicKey, VerificationAlgorithm};
use x509_cert::der::asn1::ObjectIdentifier;
use x509_cert::der::{Decode, Encode};
use x509_cert::ext::pkix::BasicConstraints;
use x509_cert::Certificate;

use crate::roots::{Family, Role, Roots};
use crate::GateError;

pub const OID_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
pub const OID_EC: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
pub const OID_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
pub const OID_P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");
const OID_SHA256_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
const OID_SHA384_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12");
const OID_SHA512_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13");
const OID_ECDSA_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
const OID_ECDSA_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.3");
pub const OID_BASIC_CONSTRAINTS: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.19");

/// The longest chain looked for (leaf + intermediates).
const MAX_DEPTH: usize = 6;

pub fn parse(der: &[u8]) -> Result<Certificate, GateError> {
    Certificate::from_der(der).map_err(|e| GateError::malformed("certificate", e.to_string()))
}

fn der_of<T: Encode>(v: &T) -> Result<Vec<u8>, GateError> {
    v.to_der()
        .map_err(|e| GateError::malformed("certificate", e.to_string()))
}

/// The certificate's key type: RSA, or EC with its curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyType {
    Rsa,
    P256,
    P384,
}

pub fn key_type(cert: &Certificate) -> Result<KeyType, GateError> {
    let spki = &cert.tbs_certificate.subject_public_key_info;
    if spki.algorithm.oid == OID_RSA {
        return Ok(KeyType::Rsa);
    }
    if spki.algorithm.oid == OID_EC {
        let curve: ObjectIdentifier = spki
            .algorithm
            .parameters
            .as_ref()
            .ok_or_else(|| GateError::malformed("certificate", "an EC key without a curve"))?
            .decode_as()
            .map_err(|e| GateError::malformed("certificate", e.to_string()))?;
        return match curve {
            c if c == OID_P256 => Ok(KeyType::P256),
            c if c == OID_P384 => Ok(KeyType::P384),
            _ => Err(GateError::malformed("certificate", "an unsupported curve")),
        };
    }
    Err(GateError::malformed(
        "certificate",
        "an unsupported key type",
    ))
}

/// The key's raw bits: the uncompressed point for EC, the DER
/// RSAPublicKey for RSA (what `ring` takes for each).
pub fn key_bits(cert: &Certificate) -> Result<&[u8], GateError> {
    cert.tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| GateError::malformed("certificate", "a key with unused bits"))
}

/// Verify `sig` over `msg` with `cert`'s key, by a `ring` algorithm chosen
/// from the key type and the hash.
pub fn verify_with(
    cert: &Certificate,
    hash: Hash,
    msg: &[u8],
    sig: &[u8],
) -> Result<(), GateError> {
    let alg: &dyn VerificationAlgorithm = match (key_type(cert)?, hash) {
        (KeyType::Rsa, Hash::Sha1) => &signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY,
        (KeyType::Rsa, Hash::Sha256) => &signature::RSA_PKCS1_2048_8192_SHA256,
        (KeyType::Rsa, Hash::Sha384) => &signature::RSA_PKCS1_2048_8192_SHA384,
        (KeyType::Rsa, Hash::Sha512) => &signature::RSA_PKCS1_2048_8192_SHA512,
        (KeyType::P256, Hash::Sha256) => &signature::ECDSA_P256_SHA256_ASN1,
        (KeyType::P256, Hash::Sha384) => &signature::ECDSA_P256_SHA384_ASN1,
        (KeyType::P384, Hash::Sha256) => &signature::ECDSA_P384_SHA256_ASN1,
        (KeyType::P384, Hash::Sha384) => &signature::ECDSA_P384_SHA384_ASN1,
        _ => return Err(GateError::refused("an unsupported signature algorithm")),
    };
    UnparsedPublicKey::new(alg, key_bits(cert)?)
        .verify(msg, sig)
        .map_err(|_| GateError::BadSignature)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

/// Whether `issuer` signed `child`.
fn signed_by(child: &Certificate, issuer: &Certificate) -> Result<(), GateError> {
    if der_of(&child.tbs_certificate.issuer)? != der_of(&issuer.tbs_certificate.subject)? {
        return Err(GateError::refused("issuer name differs"));
    }
    let oid = child.signature_algorithm.oid;
    let hash = match oid {
        o if o == OID_SHA256_RSA || o == OID_ECDSA_SHA256 => Hash::Sha256,
        o if o == OID_SHA384_RSA || o == OID_ECDSA_SHA384 => Hash::Sha384,
        o if o == OID_SHA512_RSA => Hash::Sha512,
        _ => return Err(GateError::refused("an unsupported certificate signature")),
    };
    let rsa_sig = oid == OID_SHA256_RSA || oid == OID_SHA384_RSA || oid == OID_SHA512_RSA;
    if rsa_sig != (key_type(issuer)? == KeyType::Rsa) {
        return Err(GateError::refused(
            "the signature does not match the issuer's key",
        ));
    }
    let sig = child
        .signature
        .as_bytes()
        .ok_or_else(|| GateError::malformed("certificate", "a signature with unused bits"))?;
    verify_with(issuer, hash, &der_of(&child.tbs_certificate)?, sig)
}

/// The basic constraints extension, when there is one.
pub fn basic_constraints(cert: &Certificate) -> Result<Option<BasicConstraints>, GateError> {
    for ext in cert.tbs_certificate.extensions.iter().flatten() {
        if ext.extn_id == OID_BASIC_CONSTRAINTS {
            return BasicConstraints::from_der(ext.extn_value.as_bytes())
                .map(Some)
                .map_err(|e| GateError::malformed("certificate", e.to_string()));
        }
    }
    Ok(None)
}

pub(crate) fn is_ca(cert: &Certificate) -> bool {
    matches!(basic_constraints(cert), Ok(Some(bc)) if bc.ca)
}

fn valid_at(cert: &Certificate, now: u64) -> bool {
    let v = &cert.tbs_certificate.validity;
    let from = v.not_before.to_unix_duration().as_secs();
    let to = v.not_after.to_unix_duration().as_secs();
    from <= now && now <= to
}

/// Check that `x5c` (leaf first) chains to a root of `family`. `now`:
/// check validity periods at that time (a registration); `None` when an
/// already accepted registration is re-checked later, so a certificate
/// that expires after it was accepted does not lock the person out.
pub fn verify_chain(
    x5c: &[Certificate],
    roots: &Roots,
    family: Family,
    now: Option<u64>,
) -> Result<(), GateError> {
    let leaf = x5c
        .first()
        .ok_or_else(|| GateError::refused("the attestation has no certificate"))?;
    let mut pool: Vec<&Certificate> = x5c[1..].iter().collect();
    pool.extend(
        roots
            .anchors(family)
            .filter(|a| a.role == Role::Intermediate)
            .map(|a| &a.cert),
    );
    let mut current = leaf;
    for _ in 0..MAX_DEPTH {
        if let Some(n) = now {
            if !valid_at(current, n) {
                return Err(GateError::refused(
                    "an attestation certificate is outside its validity period",
                ));
            }
        }
        for root in roots.anchors(family).filter(|a| a.role == Role::Root) {
            if signed_by(current, &root.cert).is_ok() {
                return Ok(());
            }
        }
        let next = pool
            .iter()
            .copied()
            .find(|c| is_ca(c) && signed_by(current, c).is_ok());
        match next {
            Some(c) => current = c,
            None => break,
        }
    }
    Err(GateError::refused(
        "the attestation does not chain to a trusted hardware root",
    ))
}
