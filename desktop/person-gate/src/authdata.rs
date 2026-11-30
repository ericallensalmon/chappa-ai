//! Authenticator data: the bytes an authenticator signs along with the
//! client data hash (WebAuthn §6.1).

use ciborium::value::Value;

use crate::cose::PublicKey;
use crate::GateError;

/// User present: someone touched the key or passed the platform prompt.
pub const FLAG_UP: u8 = 0x01;
/// User verified: a PIN or biometric, beyond presence.
pub const FLAG_UV: u8 = 0x04;
/// Attested credential data follows the counter.
pub const FLAG_AT: u8 = 0x40;
/// Extension data follows.
pub const FLAG_ED: u8 = 0x80;

/// The credential a registration created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttestedCredential {
    pub aaguid: [u8; 16],
    pub credential_id: Vec<u8>,
    /// The COSE_Key exactly as the authenticator wrote it.
    pub public_key_cose: Vec<u8>,
    pub public_key: PublicKey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthData {
    pub rp_id_hash: [u8; 32],
    pub flags: u8,
    pub sign_count: u32,
    pub attested: Option<AttestedCredential>,
}

impl AuthData {
    pub fn user_present(&self) -> bool {
        self.flags & FLAG_UP != 0
    }

    pub fn user_verified(&self) -> bool {
        self.flags & FLAG_UV != 0
    }

    /// Parse strictly: every byte must belong to a field the flags announce.
    pub fn parse(raw: &[u8]) -> Result<AuthData, GateError> {
        let bad = |why: &str| GateError::malformed("authenticator data", why.to_string());
        if raw.len() < 37 {
            return Err(bad("shorter than 37 bytes"));
        }
        let mut rp_id_hash = [0u8; 32];
        rp_id_hash.copy_from_slice(&raw[..32]);
        let flags = raw[32];
        let sign_count = u32::from_be_bytes([raw[33], raw[34], raw[35], raw[36]]);
        let mut rest = &raw[37..];
        let attested = if flags & FLAG_AT != 0 {
            if rest.len() < 18 {
                return Err(bad("attested credential data is cut short"));
            }
            let mut aaguid = [0u8; 16];
            aaguid.copy_from_slice(&rest[..16]);
            let id_len = u16::from_be_bytes([rest[16], rest[17]]) as usize;
            rest = &rest[18..];
            if id_len == 0 || id_len > 1023 || rest.len() < id_len {
                return Err(bad("the credential id length is out of range"));
            }
            let credential_id = rest[..id_len].to_vec();
            rest = &rest[id_len..];
            let before = rest;
            let value: Value =
                ciborium::from_reader(&mut rest).map_err(|e| bad(&format!("COSE key: {e}")))?;
            let used = before.len() - rest.len();
            let public_key = PublicKey::from_cose(&value)?;
            Some(AttestedCredential {
                aaguid,
                credential_id,
                public_key_cose: before[..used].to_vec(),
                public_key,
            })
        } else {
            None
        };
        if flags & FLAG_ED != 0 {
            let _: Value =
                ciborium::from_reader(&mut rest).map_err(|e| bad(&format!("extensions: {e}")))?;
        }
        if !rest.is_empty() {
            return Err(bad("trailing bytes"));
        }
        Ok(AuthData {
            rp_id_hash,
            flags,
            sign_count,
            attested,
        })
    }
}
