//! Security keys spoken to directly over CTAP2 (the FIDO client-to-
//! authenticator protocol), where no system WebAuthn API exists (Linux).
//!
//! Only what the gate needs: `makeCredential` (attestation is always
//! returned; only a `packed` chain to a bundled root is accepted later),
//! `getAssertion` with the app's own client data hash, and the key's PIN
//! (PIN protocol 1) when the key insists on one or the credential was
//! registered with it. Everything a key returns goes through the same
//! checks as on every other platform.
//!
//! The transport is split in two: [`Channel`] frames CTAPHID messages over
//! any 64-byte report device ([`RawHid`]); the OS part only opens devices
//! and moves reports (`linux.rs`). Both the framing and the protocol here
//! are pure and are tested against a software key.

use std::time::{Duration, Instant};

use ciborium::value::{Integer, Value};
use ring::agreement;

use crate::authenticator::AuthError;
use crate::{sha256, RP_ID, RP_NAME};

/// A HID report: 64 bytes.
pub const REPORT: usize = 64;

pub const CMD_INIT: u8 = 0x86;
pub const CMD_CBOR: u8 = 0x90;
pub const CMD_CANCEL: u8 = 0x91;
pub const CMD_KEEPALIVE: u8 = 0xBB;
pub const CMD_ERROR: u8 = 0xBF;
const BROADCAST: u32 = 0xffff_ffff;

pub const CTAP2_MAKE_CREDENTIAL: u8 = 0x01;
pub const CTAP2_GET_ASSERTION: u8 = 0x02;
pub const CTAP2_GET_INFO: u8 = 0x04;
pub const CTAP2_CLIENT_PIN: u8 = 0x06;

pub const ERR_CREDENTIAL_EXCLUDED: u8 = 0x19;
pub const ERR_KEEPALIVE_CANCEL: u8 = 0x2D;
pub const ERR_NO_CREDENTIALS: u8 = 0x2E;
pub const ERR_ACTION_TIMEOUT: u8 = 0x2F;
pub const ERR_PIN_INVALID: u8 = 0x31;
pub const ERR_PIN_BLOCKED: u8 = 0x32;
pub const ERR_PIN_AUTH_INVALID: u8 = 0x33;
pub const ERR_PIN_AUTH_BLOCKED: u8 = 0x34;
pub const ERR_PIN_NOT_SET: u8 = 0x35;
pub const ERR_PIN_REQUIRED: u8 = 0x36;
pub const ERR_UV_INVALID: u8 = 0x3F;

/// Whether a HID report descriptor declares the FIDO usage page (0xF1D0)
/// with the CTAPHID usage (0x01).
pub fn is_fido_descriptor(desc: &[u8]) -> bool {
    let mut page: u32 = 0;
    let mut i = 0;
    while i < desc.len() {
        let prefix = desc[i];
        if prefix == 0xFE {
            // A long item: its data size is the next byte.
            let size = desc.get(i + 1).copied().unwrap_or(0) as usize;
            i += 3 + size;
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            n => n as usize,
        };
        let mut value: u32 = 0;
        for (k, b) in desc.iter().skip(i + 1).take(size).enumerate() {
            value |= (*b as u32) << (8 * k);
        }
        match prefix & 0xFC {
            // Usage Page (global).
            0x04 => page = value,
            // Usage (local); a 4-byte usage carries its own page.
            0x08 => {
                let (p, u) = if size == 4 {
                    (value >> 16, value & 0xffff)
                } else {
                    (page, value)
                };
                if p == 0xF1D0 && u == 0x01 {
                    return true;
                }
            }
            _ => {}
        }
        i += 1 + size;
    }
    false
}

/// A device that moves 64-byte reports.
pub trait RawHid {
    fn write_report(&self, report: &[u8; REPORT]) -> Result<(), AuthError>;
    /// One report, or `None` after `timeout`.
    fn read_report(&self, timeout: Duration) -> Result<Option<[u8; REPORT]>, AuthError>;
}

fn failed(why: impl Into<String>) -> AuthError {
    AuthError::Failed(why.into())
}

/// Split a message into reports.
pub fn frames(cid: u32, cmd: u8, data: &[u8]) -> Result<Vec<[u8; REPORT]>, AuthError> {
    if data.len() > 57 + 128 * 59 {
        return Err(failed("a message too long for the key"));
    }
    let mut out = Vec::new();
    let mut first = [0u8; REPORT];
    first[..4].copy_from_slice(&cid.to_be_bytes());
    first[4] = cmd | 0x80;
    first[5..7].copy_from_slice(&(data.len() as u16).to_be_bytes());
    let n = data.len().min(57);
    first[7..7 + n].copy_from_slice(&data[..n]);
    out.push(first);
    for (seq, chunk) in data[n..].chunks(59).enumerate() {
        let mut r = [0u8; REPORT];
        r[..4].copy_from_slice(&cid.to_be_bytes());
        r[4] = seq as u8;
        r[5..5 + chunk.len()].copy_from_slice(chunk);
        out.push(r);
    }
    Ok(out)
}

/// A CTAPHID channel on a device.
pub struct Channel<'a> {
    dev: &'a dyn RawHid,
    cid: u32,
}

impl<'a> Channel<'a> {
    /// Allocate a channel (CTAPHID_INIT on the broadcast channel).
    pub fn open(dev: &'a dyn RawHid) -> Result<Channel<'a>, AuthError> {
        let random = crate::random_bytes().map_err(|e| failed(e.to_string()))?;
        let nonce: [u8; 8] = random[..8].try_into().expect("8 bytes");
        let mut ch = Channel {
            dev,
            cid: BROADCAST,
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        for r in frames(BROADCAST, CMD_INIT, &nonce)? {
            dev.write_report(&r)?;
        }
        loop {
            let (cmd, data) = ch.read_message(deadline, &|| false)?;
            if cmd == CMD_INIT && data.len() >= 17 && data[..8] == nonce {
                ch.cid = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                if data[16] & 0x04 == 0 {
                    return Err(AuthError::NotAvailable(
                        "this security key does not speak FIDO2 (CTAP2)".into(),
                    ));
                }
                return Ok(ch);
            }
        }
    }

    /// Send CTAPHID_CANCEL: the key stops waiting for a touch.
    pub fn cancel(&self) {
        if let Ok(rs) = frames(self.cid, CMD_CANCEL, &[]) {
            for r in rs {
                let _ = self.dev.write_report(&r);
            }
        }
    }

    fn read_message(
        &mut self,
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<(u8, Vec<u8>), AuthError> {
        let next = |this: &Self| -> Result<[u8; REPORT], AuthError> {
            loop {
                if stop() {
                    return Err(AuthError::Cancelled);
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(failed("the security key did not answer in time"));
                }
                if let Some(r) = this.dev.read_report(left.min(Duration::from_millis(100)))? {
                    if u32::from_be_bytes([r[0], r[1], r[2], r[3]]) == this.cid {
                        return Ok(r);
                    }
                }
            }
        };
        let first = loop {
            let r = next(self)?;
            if r[4] & 0x80 != 0 {
                break r;
            }
        };
        let cmd = first[4];
        let len = u16::from_be_bytes([first[5], first[6]]) as usize;
        let mut data = first[7..7 + len.min(57)].to_vec();
        let mut seq = 0u8;
        while data.len() < len {
            let r = next(self)?;
            if r[4] != seq {
                return Err(failed("the security key's reply is out of order"));
            }
            seq += 1;
            let take = (len - data.len()).min(59);
            data.extend_from_slice(&r[5..5 + take]);
        }
        Ok((cmd, data))
    }

    /// Send a CTAP2 command (`cmd` byte + CBOR) and wait for its reply,
    /// through keep-alives, until `deadline` or `stop()`. On stop, the key
    /// is told to cancel. Returns the CBOR body; a CTAP2 error status is
    /// `Err(Status(n))`.
    pub fn cbor(
        &mut self,
        request: &[u8],
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<Result<Vec<u8>, u8>, AuthError> {
        for r in frames(self.cid, CMD_CBOR, request)? {
            self.dev.write_report(&r)?;
        }
        loop {
            match self.read_message(deadline, stop) {
                Ok((CMD_KEEPALIVE, _)) => continue,
                Ok((CMD_CBOR, data)) => {
                    let Some((&status, body)) = data.split_first() else {
                        return Err(failed("an empty reply from the security key"));
                    };
                    return Ok(if status == 0 {
                        Ok(body.to_vec())
                    } else {
                        Err(status)
                    });
                }
                Ok((CMD_ERROR, data)) => {
                    return Err(failed(format!(
                        "the security key reported transport error {:#04x}",
                        data.first().copied().unwrap_or(0)
                    )))
                }
                Ok((other, _)) => {
                    return Err(failed(format!(
                        "an unexpected reply {other:#04x} from the security key"
                    )))
                }
                Err(e) => {
                    self.cancel();
                    return Err(e);
                }
            }
        }
    }
}

// ---- CBOR -------------------------------------------------------------------

fn int(n: i64) -> Value {
    Value::Integer(Integer::from(n))
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

fn encode(cmd: u8, v: &Value) -> Vec<u8> {
    let mut out = vec![cmd];
    ciborium::into_writer(v, &mut out).expect("CBOR writes to memory");
    out
}

fn decode(body: &[u8]) -> Result<Vec<(Value, Value)>, AuthError> {
    match ciborium::from_reader::<Value, _>(body) {
        Ok(Value::Map(m)) => Ok(m),
        Ok(_) => Err(failed("the security key's reply is not a map")),
        Err(e) => Err(failed(format!("the security key's reply: {e}"))),
    }
}

fn member(m: &[(Value, Value)], k: i64) -> Option<&Value> {
    m.iter()
        .find(|(key, _)| matches!(key, Value::Integer(i) if i128::from(*i) == k as i128))
        .map(|(_, v)| v)
}

fn descriptors(ids: &[Vec<u8>]) -> Value {
    Value::Array(
        ids.iter()
            .map(|id| {
                Value::Map(vec![
                    (text("id"), Value::Bytes(id.clone())),
                    (text("type"), text("public-key")),
                ])
            })
            .collect(),
    )
}

/// A PIN's proof for one request (PIN protocol 1).
#[derive(Clone)]
pub struct PinAuth {
    token: Vec<u8>,
}

impl PinAuth {
    /// `LEFT(HMAC-SHA-256(pinToken, clientDataHash), 16)`.
    pub fn over(&self, cdh: &[u8; 32]) -> Vec<u8> {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &self.token);
        ring::hmac::sign(&key, cdh).as_ref()[..16].to_vec()
    }
}

/// The makeCredential request: ES256 or EdDSA, no resident key, the
/// app's client data hash, the keys already registered excluded.
pub fn make_credential_request(
    cdh: &[u8; 32],
    user_id: &[u8],
    user_name: &str,
    exclude: &[Vec<u8>],
    pin: Option<&PinAuth>,
) -> Vec<u8> {
    let mut m = vec![
        (int(1), Value::Bytes(cdh.to_vec())),
        (
            int(2),
            Value::Map(vec![
                (text("id"), text(RP_ID)),
                (text("name"), text(RP_NAME)),
            ]),
        ),
        (
            int(3),
            Value::Map(vec![
                (text("id"), Value::Bytes(user_id.to_vec())),
                (text("name"), text(user_name)),
                (text("displayName"), text(user_name)),
            ]),
        ),
        (
            int(4),
            Value::Array(
                [crate::cose::ES256, crate::cose::EDDSA]
                    .iter()
                    .map(|alg| {
                        Value::Map(vec![
                            (text("alg"), int(*alg)),
                            (text("type"), text("public-key")),
                        ])
                    })
                    .collect(),
            ),
        ),
    ];
    if !exclude.is_empty() {
        m.push((int(5), descriptors(exclude)));
    }
    if let Some(p) = pin {
        m.push((int(8), Value::Bytes(p.over(cdh))));
        m.push((int(9), int(1)));
    }
    encode(CTAP2_MAKE_CREDENTIAL, &Value::Map(m))
}

/// A makeCredential reply as a WebAuthn attestation object
/// (`{fmt, attStmt, authData}`), for the usual checks.
pub fn attestation_object_from_reply(body: &[u8]) -> Result<Vec<u8>, AuthError> {
    let m = decode(body)?;
    let fmt = match member(&m, 1) {
        Some(Value::Text(t)) => t.clone(),
        _ => return Err(failed("the security key's reply has no format")),
    };
    let auth = match member(&m, 2) {
        Some(Value::Bytes(b)) => b.clone(),
        _ => return Err(failed("the security key's reply has no authenticator data")),
    };
    let stmt = match member(&m, 3) {
        Some(Value::Map(s)) => s.clone(),
        _ => {
            return Err(failed(
                "the security key's reply has no attestation statement",
            ))
        }
    };
    let mut out = Vec::new();
    ciborium::into_writer(
        &Value::Map(vec![
            (text("fmt"), Value::Text(fmt)),
            (text("attStmt"), Value::Map(stmt)),
            (text("authData"), Value::Bytes(auth)),
        ]),
        &mut out,
    )
    .expect("CBOR writes to memory");
    Ok(out)
}

/// The getAssertion request over the app's client data hash, limited to
/// `allow`; presence is always required (the default).
pub fn get_assertion_request(cdh: &[u8; 32], allow: &[Vec<u8>], pin: Option<&PinAuth>) -> Vec<u8> {
    let mut m = vec![
        (int(1), text(RP_ID)),
        (int(2), Value::Bytes(cdh.to_vec())),
        (int(3), descriptors(allow)),
    ];
    if let Some(p) = pin {
        m.push((int(6), Value::Bytes(p.over(cdh))));
        m.push((int(7), int(1)));
    }
    encode(CTAP2_GET_ASSERTION, &Value::Map(m))
}

/// An assertion's parts: (credential id, authenticator data, signature).
pub type AssertionParts = (Vec<u8>, Vec<u8>, Vec<u8>);

/// A getAssertion reply: (credential id, authenticator data, signature).
/// A key may leave out the credential when exactly one was allowed.
pub fn assertion_from_reply(body: &[u8], allow: &[Vec<u8>]) -> Result<AssertionParts, AuthError> {
    let m = decode(body)?;
    let id = match member(&m, 1) {
        Some(Value::Map(c)) => c
            .iter()
            .find(|(k, _)| k.as_text() == Some("id"))
            .and_then(|(_, v)| v.as_bytes().cloned())
            .ok_or_else(|| failed("the security key named no credential"))?,
        None if allow.len() == 1 => allow[0].clone(),
        _ => return Err(failed("the security key named no credential")),
    };
    if !allow.contains(&id) {
        return Err(failed(
            "the security key answered with a key that was not asked",
        ));
    }
    let auth = match member(&m, 2) {
        Some(Value::Bytes(b)) => b.clone(),
        _ => return Err(failed("the security key's reply has no authenticator data")),
    };
    let sig = match member(&m, 3) {
        Some(Value::Bytes(b)) => b.clone(),
        _ => return Err(failed("the security key's reply has no signature")),
    };
    Ok((id, auth, sig))
}

/// The getKeyAgreement request (PIN protocol 1).
pub fn key_agreement_request() -> Vec<u8> {
    encode(
        CTAP2_CLIENT_PIN,
        &Value::Map(vec![(int(1), int(1)), (int(2), int(2))]),
    )
}

/// AES-256-CBC with a zero IV, as PIN protocol 1 uses it.
pub(crate) fn aes_cbc(key: &[u8; 32], data: &[u8], encrypt: bool) -> Result<Vec<u8>, AuthError> {
    use aes::cipher::{generic_array::GenericArray, BlockDecrypt, BlockEncrypt, KeyInit};
    if !data.len().is_multiple_of(16) {
        return Err(failed("PIN data is not whole blocks"));
    }
    let cipher = aes::Aes256::new(GenericArray::from_slice(key));
    let mut prev = [0u8; 16];
    let mut out = Vec::with_capacity(data.len());
    for block in data.chunks(16) {
        let mut b = GenericArray::clone_from_slice(block);
        if encrypt {
            for (x, p) in b.iter_mut().zip(prev) {
                *x ^= p;
            }
            cipher.encrypt_block(&mut b);
            prev.copy_from_slice(&b);
            out.extend_from_slice(&b);
        } else {
            cipher.decrypt_block(&mut b);
            for (x, p) in b.iter_mut().zip(prev) {
                *x ^= p;
            }
            prev.copy_from_slice(block);
            out.extend_from_slice(&b);
        }
    }
    Ok(out)
}

/// The getPinToken request for `pin`, after the key's agreement reply:
/// returns the request and the shared secret its reply is encrypted with.
pub fn pin_token_request(
    agreement_reply: &[u8],
    pin: &str,
) -> Result<(Vec<u8>, [u8; 32]), AuthError> {
    let m = decode(agreement_reply)?;
    let Some(Value::Map(peer)) = member(&m, 1) else {
        return Err(failed("the security key gave no key agreement"));
    };
    let coord = |k: i64| match member(peer, k) {
        Some(Value::Bytes(b)) if b.len() == 32 => Ok(b.clone()),
        _ => Err(failed("the security key's agreement key is malformed")),
    };
    let mut point = vec![4u8];
    point.extend_from_slice(&coord(-2)?);
    point.extend_from_slice(&coord(-3)?);
    let rng = ring::rand::SystemRandom::new();
    let mine = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| failed("no key for the PIN exchange"))?;
    let my_pub = mine
        .compute_public_key()
        .map_err(|_| failed("no key for the PIN exchange"))?;
    let shared = agreement::agree_ephemeral(
        mine,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &point),
        sha256,
    )
    .map_err(|_| failed("the PIN exchange failed"))?;
    let pin_hash = sha256(pin.as_bytes());
    let enc = aes_cbc(&shared, &pin_hash[..16], true)?;
    let p = my_pub.as_ref();
    let cose = Value::Map(vec![
        (int(1), int(2)),
        (int(3), int(-25)),
        (int(-1), int(1)),
        (int(-2), Value::Bytes(p[1..33].to_vec())),
        (int(-3), Value::Bytes(p[33..65].to_vec())),
    ]);
    let req = encode(
        CTAP2_CLIENT_PIN,
        &Value::Map(vec![
            (int(1), int(1)),
            (int(2), int(5)),
            (int(3), cose),
            (int(6), Value::Bytes(enc)),
        ]),
    );
    Ok((req, shared))
}

/// The PIN token out of the getPinToken reply.
pub fn pin_token_from_reply(body: &[u8], shared: &[u8; 32]) -> Result<PinAuth, AuthError> {
    let m = decode(body)?;
    match member(&m, 2) {
        Some(Value::Bytes(enc)) => Ok(PinAuth {
            token: aes_cbc(shared, enc, false)?,
        }),
        _ => Err(failed("the security key gave no PIN token")),
    }
}

/// What a CTAP2 error status means to the person.
pub fn status_message(status: u8) -> String {
    match status {
        ERR_CREDENTIAL_EXCLUDED => "this security key is already registered".into(),
        ERR_NO_CREDENTIALS => "this security key is not one of the registered keys".into(),
        ERR_ACTION_TIMEOUT => "the security key was not touched in time".into(),
        ERR_PIN_INVALID => "the PIN is wrong".into(),
        ERR_PIN_BLOCKED => "the security key's PIN is blocked: reset the key".into(),
        ERR_PIN_AUTH_BLOCKED => {
            "too many wrong PINs: unplug the security key and plug it in again".into()
        }
        ERR_PIN_NOT_SET => "the security key needs a PIN set first".into(),
        ERR_UV_INVALID => "the security key could not verify you".into(),
        n => format!("the security key refused (status {n:#04x})"),
    }
}

// ---- Flows ------------------------------------------------------------------

/// Run the PIN exchange on `ch` with the PIN `ask` returns.
pub fn pin_auth(
    ch: &mut Channel<'_>,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
    ask: &dyn Fn() -> Result<String, AuthError>,
) -> Result<PinAuth, AuthError> {
    let agreement = ch
        .cbor(&key_agreement_request(), deadline, stop)?
        .map_err(|s| failed(status_message(s)))?;
    let pin = ask()?;
    let (req, shared) = pin_token_request(&agreement, &pin)?;
    let reply = ch
        .cbor(&req, deadline, stop)?
        .map_err(|s| failed(status_message(s)))?;
    pin_token_from_reply(&reply, &shared)
}

/// Register on one key: without a PIN first; with one if the key insists.
#[allow(clippy::too_many_arguments)]
pub fn register_on(
    dev: &dyn RawHid,
    client_data_json: &[u8],
    user_id: &[u8],
    user_name: &str,
    exclude: &[Vec<u8>],
    deadline: Instant,
    stop: &dyn Fn() -> bool,
    ask_pin: &dyn Fn() -> Result<String, AuthError>,
) -> Result<Vec<u8>, AuthError> {
    let cdh = sha256(client_data_json);
    let mut ch = Channel::open(dev)?;
    let mut pin = None;
    loop {
        let req = make_credential_request(&cdh, user_id, user_name, exclude, pin.as_ref());
        match ch.cbor(&req, deadline, stop)? {
            Ok(body) => return attestation_object_from_reply(&body),
            Err(ERR_PIN_REQUIRED) | Err(ERR_PIN_AUTH_INVALID) if pin.is_none() => {
                pin = Some(pin_auth(&mut ch, deadline, stop, ask_pin)?);
            }
            Err(ERR_KEEPALIVE_CANCEL) => return Err(AuthError::Cancelled),
            Err(s) => return Err(failed(status_message(s))),
        }
    }
}

/// Assert on one key; with the PIN when the credential needs verification.
pub fn assert_on(
    dev: &dyn RawHid,
    client_data_json: &[u8],
    allow: &[Vec<u8>],
    uv: bool,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
    ask_pin: &dyn Fn() -> Result<String, AuthError>,
) -> Result<AssertionParts, AuthError> {
    let cdh = sha256(client_data_json);
    let mut ch = Channel::open(dev)?;
    let pin = if uv {
        Some(pin_auth(&mut ch, deadline, stop, ask_pin)?)
    } else {
        None
    };
    match ch.cbor(
        &get_assertion_request(&cdh, allow, pin.as_ref()),
        deadline,
        stop,
    )? {
        Ok(body) => assertion_from_reply(&body, allow),
        Err(ERR_KEEPALIVE_CANCEL) => Err(AuthError::Cancelled),
        Err(s) => Err(failed(status_message(s))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fido_report_descriptor_is_told_from_a_keyboard() {
        // Usage Page (0xF1D0), Usage (0x01), Collection ...
        let fido = [0x06, 0xD0, 0xF1, 0x09, 0x01, 0xA1, 0x01, 0x09, 0x20, 0xC0];
        let keyboard = [0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0];
        assert!(is_fido_descriptor(&fido));
        assert!(!is_fido_descriptor(&keyboard));
    }

    #[test]
    fn frames_split_and_number_a_long_message() {
        let data: Vec<u8> = (0..200u8).collect();
        let f = frames(7, CMD_CBOR, &data).unwrap();
        assert_eq!(f.len(), 4);
        assert_eq!(f[0][4], CMD_CBOR);
        assert_eq!(u16::from_be_bytes([f[0][5], f[0][6]]), 200);
        assert_eq!(f[1][4], 0);
        assert_eq!(f[3][4], 2);
    }

    #[test]
    fn aes_cbc_round_trips() {
        let key = [9u8; 32];
        let data = [1u8; 32];
        let enc = aes_cbc(&key, &data, true).unwrap();
        assert_ne!(enc, data);
        assert_eq!(aes_cbc(&key, &enc, false).unwrap(), data);
    }
}
