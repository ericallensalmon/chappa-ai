//! COSE public keys (the credential's key inside the authenticator data)
//! and the signature algorithms a credential or an attestation may use.

use ciborium::value::{Integer, Value};
use ring::signature::{self, UnparsedPublicKey};

use crate::GateError;

/// COSE algorithm identifiers this gate accepts.
pub const ES256: i64 = -7;
pub const ES384: i64 = -35;
pub const EDDSA: i64 = -8;
pub const RS256: i64 = -257;
/// RSASSA-PKCS1-v1_5 with SHA-1: only ever as a TPM attestation statement's
/// algorithm (older TPMs sign their quotes with it), never a credential's.
pub const RS1: i64 = -65535;

/// A credential's public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicKey {
    /// P-256, as the uncompressed point `04 ‖ x ‖ y`.
    Es256 { point: Vec<u8> },
    /// RSA with SHA-256: modulus and exponent, big-endian.
    Rs256 { n: Vec<u8>, e: Vec<u8> },
    /// Ed25519's 32-byte key.
    EdDsa { x: Vec<u8> },
}

fn int(v: &Value) -> Option<i128> {
    match v {
        Value::Integer(i) => Some(i128::from(*i)),
        _ => None,
    }
}

fn get(map: &[(Value, Value)], key: i64) -> Option<&Value> {
    map.iter()
        .find(|(k, _)| int(k) == Some(key as i128))
        .map(|(_, v)| v)
}

fn bytes<'a>(map: &'a [(Value, Value)], key: i64, what: &str) -> Result<&'a [u8], GateError> {
    match get(map, key) {
        Some(Value::Bytes(b)) => Ok(b),
        _ => Err(GateError::malformed(
            "COSE key",
            format!("{what} is missing or not bytes"),
        )),
    }
}

impl PublicKey {
    /// Parse a COSE_Key. Only the algorithm/curve pairs above; anything else
    /// is refused rather than guessed.
    pub fn from_cose(value: &Value) -> Result<PublicKey, GateError> {
        let map = match value {
            Value::Map(m) => m,
            _ => return Err(GateError::malformed("COSE key", "not a map")),
        };
        let kty = get(map, 1).and_then(int);
        let alg = get(map, 3).and_then(int);
        match (kty, alg) {
            (Some(2), Some(a)) if a == ES256 as i128 => {
                if get(map, -1).and_then(int) != Some(1) {
                    return Err(GateError::malformed("COSE key", "ES256 needs curve P-256"));
                }
                let x = bytes(map, -2, "x")?;
                let y = bytes(map, -3, "y")?;
                if x.len() != 32 || y.len() != 32 {
                    return Err(GateError::malformed(
                        "COSE key",
                        "P-256 coordinates are 32 bytes",
                    ));
                }
                let mut point = vec![4u8];
                point.extend_from_slice(x);
                point.extend_from_slice(y);
                Ok(PublicKey::Es256 { point })
            }
            (Some(3), Some(a)) if a == RS256 as i128 => {
                let n = strip_zeros(bytes(map, -1, "n")?);
                let e = strip_zeros(bytes(map, -2, "e")?);
                if n.len() < 256 {
                    return Err(GateError::malformed(
                        "COSE key",
                        "RSA keys shorter than 2048 bits are refused",
                    ));
                }
                Ok(PublicKey::Rs256 { n, e })
            }
            (Some(1), Some(a)) if a == EDDSA as i128 => {
                if get(map, -1).and_then(int) != Some(6) {
                    return Err(GateError::malformed(
                        "COSE key",
                        "EdDSA needs curve Ed25519",
                    ));
                }
                let x = bytes(map, -2, "x")?;
                if x.len() != 32 {
                    return Err(GateError::malformed(
                        "COSE key",
                        "an Ed25519 key is 32 bytes",
                    ));
                }
                Ok(PublicKey::EdDsa { x: x.to_vec() })
            }
            _ => Err(GateError::malformed(
                "COSE key",
                format!("unsupported key type {kty:?} / algorithm {alg:?}"),
            )),
        }
    }

    /// Parse COSE_Key bytes (as stored).
    pub fn from_cose_bytes(bytes: &[u8]) -> Result<PublicKey, GateError> {
        let value: Value = ciborium::from_reader(bytes)
            .map_err(|e| GateError::malformed("COSE key", e.to_string()))?;
        PublicKey::from_cose(&value)
    }

    /// The COSE algorithm.
    pub fn alg(&self) -> i64 {
        match self {
            PublicKey::Es256 { .. } => ES256,
            PublicKey::Rs256 { .. } => RS256,
            PublicKey::EdDsa { .. } => EDDSA,
        }
    }

    /// Verify `sig` over `msg` (WebAuthn: authenticator data ‖ client data hash).
    pub fn verify(&self, msg: &[u8], sig: &[u8]) -> Result<(), GateError> {
        match self {
            PublicKey::Es256 { point } => {
                UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, point)
                    .verify(msg, sig)
                    .map_err(|_| GateError::BadSignature)
            }
            PublicKey::Rs256 { n, e } => signature::RsaPublicKeyComponents { n, e }
                .verify(&signature::RSA_PKCS1_2048_8192_SHA256, msg, sig)
                .map_err(|_| GateError::BadSignature),
            PublicKey::EdDsa { x } => UnparsedPublicKey::new(&signature::ED25519, x)
                .verify(msg, sig)
                .map_err(|_| GateError::BadSignature),
        }
    }
}

/// Big-endian integers compare without their leading zero bytes.
pub(crate) fn strip_zeros(b: &[u8]) -> Vec<u8> {
    let start = b.iter().position(|&x| x != 0).unwrap_or(b.len());
    b[start..].to_vec()
}

/// A COSE map key as a CBOR integer (for writers, the software authenticator).
#[cfg(feature = "soft-authenticator")]
pub(crate) fn key(k: i64) -> Value {
    Value::Integer(Integer::from(k))
}
