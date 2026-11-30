//! Security keys spoken to directly over HID, where no system WebAuthn API
//! exists (Linux): CTAP2, and CTAP1/U2F where CTAP2 cannot register
//! without the key's PIN.
//!
//! Touch only, never a PIN. Without a system dialog a PIN would be typed
//! into the app, in the same session as any agent, so it separates
//! nothing; the touch on the key is what a program cannot do. So:
//!
//! - registration: CTAP2 `makeCredential` without user verification when
//!   the key allows it (no PIN set, or `makeCredUvNotRqd`); otherwise U2F
//!   `register` over the same channel, which never involves the PIN. Only
//!   a `packed` or `fido-u2f` chain to a bundled root is accepted later.
//! - assertion: CTAP2 `getAssertion` with `up: true` and no `uv`, or U2F
//!   `authenticate` (enforce presence) for a key without CTAP2 or a
//!   credential CTAP2 does not find.
//!
//! Everything a key returns goes through the same checks as on every other
//! platform. The transport is split in two: [`Channel`] frames CTAPHID
//! messages over any 64-byte report device ([`RawHid`]); the OS part only
//! opens devices and moves reports (`linux.rs`). The framing and the
//! protocol here are pure and are tested against a software key.

use std::time::{Duration, Instant};

use ciborium::value::{Integer, Value};

use crate::authenticator::AuthError;
use crate::{sha256, RP_ID, RP_NAME};

/// A HID report: 64 bytes.
pub const REPORT: usize = 64;

pub const CMD_MSG: u8 = 0x83;
pub const CMD_INIT: u8 = 0x86;
pub const CMD_CBOR: u8 = 0x90;
pub const CMD_CANCEL: u8 = 0x91;
pub const CMD_KEEPALIVE: u8 = 0xBB;
pub const CMD_ERROR: u8 = 0xBF;
const BROADCAST: u32 = 0xffff_ffff;
/// INIT capability flags.
pub const CAP_CBOR: u8 = 0x04;
pub const CAP_NMSG: u8 = 0x08;

pub const CTAP2_MAKE_CREDENTIAL: u8 = 0x01;
pub const CTAP2_GET_ASSERTION: u8 = 0x02;
pub const CTAP2_GET_INFO: u8 = 0x04;

pub const ERR_CREDENTIAL_EXCLUDED: u8 = 0x19;
pub const ERR_KEEPALIVE_CANCEL: u8 = 0x2D;
pub const ERR_NO_CREDENTIALS: u8 = 0x2E;
pub const ERR_ACTION_TIMEOUT: u8 = 0x2F;
/// The key wants its PIN (or built-in verification) for this request.
pub const ERR_PIN_REQUIRED: u8 = 0x36;

pub const U2F_REGISTER: u8 = 0x01;
pub const U2F_AUTHENTICATE: u8 = 0x02;
/// Authenticate: sign, and only after a touch.
pub const U2F_ENFORCE_PRESENCE: u8 = 0x03;
/// Authenticate: only say whether the key handle is this key's.
pub const U2F_CHECK_ONLY: u8 = 0x07;
pub const SW_OK: u16 = 0x9000;
/// "Conditions not satisfied": no touch yet (or, check-only: the handle is
/// this key's).
pub const SW_NO_TOUCH: u16 = 0x6985;
/// The key handle is not this key's.
pub const SW_WRONG_DATA: u16 = 0x6A80;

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
    caps: u8,
}

impl<'a> Channel<'a> {
    /// Allocate a channel (CTAPHID_INIT on the broadcast channel).
    pub fn open(dev: &'a dyn RawHid) -> Result<Channel<'a>, AuthError> {
        let random = crate::random_bytes().map_err(|e| failed(e.to_string()))?;
        let nonce: [u8; 8] = random[..8].try_into().expect("8 bytes");
        let mut ch = Channel {
            dev,
            cid: BROADCAST,
            caps: 0,
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        for r in frames(BROADCAST, CMD_INIT, &nonce)? {
            dev.write_report(&r)?;
        }
        loop {
            let (cmd, data) = ch.read_message(deadline, &|| false)?;
            if cmd == CMD_INIT && data.len() >= 17 && data[..8] == nonce {
                ch.cid = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
                ch.caps = data[16];
                return Ok(ch);
            }
        }
    }

    /// The key speaks CTAP2.
    pub fn ctap2(&self) -> bool {
        self.caps & CAP_CBOR != 0
    }

    /// The key speaks U2F (CTAP1).
    pub fn u2f(&self) -> bool {
        self.caps & CAP_NMSG == 0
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

    /// Send one message and wait for its reply of the same command,
    /// through keep-alives, until `deadline` or `stop()` (then the key is
    /// told to cancel).
    fn exchange(
        &mut self,
        cmd: u8,
        request: &[u8],
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, AuthError> {
        for r in frames(self.cid, cmd, request)? {
            self.dev.write_report(&r)?;
        }
        loop {
            match self.read_message(deadline, stop) {
                Ok((CMD_KEEPALIVE, _)) => continue,
                Ok((c, data)) if c == cmd | 0x80 => return Ok(data),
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

    /// A CTAP2 command (`cmd` byte + CBOR): the CBOR body, or the CTAP2
    /// error status as `Ok(Err(n))`.
    pub fn cbor(
        &mut self,
        request: &[u8],
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<Result<Vec<u8>, u8>, AuthError> {
        let data = self.exchange(CMD_CBOR | 0x80, request, deadline, stop)?;
        let Some((&status, body)) = data.split_first() else {
            return Err(failed("an empty reply from the security key"));
        };
        Ok(if status == 0 {
            Ok(body.to_vec())
        } else {
            Err(status)
        })
    }

    /// A U2F APDU (extended length): the response data and status word.
    pub fn apdu(
        &mut self,
        ins: u8,
        p1: u8,
        data: &[u8],
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<(Vec<u8>, u16), AuthError> {
        let mut req = vec![0, ins, p1, 0, 0];
        req.extend_from_slice(&(data.len() as u16).to_be_bytes());
        req.extend_from_slice(data);
        req.extend_from_slice(&[0, 0]);
        let mut resp = self.exchange(CMD_MSG | 0x80, &req, deadline, stop)?;
        if resp.len() < 2 {
            return Err(failed("a short U2F reply from the security key"));
        }
        let sw = u16::from_be_bytes([resp[resp.len() - 2], resp[resp.len() - 1]]);
        resp.truncate(resp.len() - 2);
        Ok((resp, sw))
    }

    /// A U2F APDU that needs a touch: resent while the key answers "no
    /// touch yet", until it is touched, `deadline` or `stop()`.
    fn apdu_with_touch(
        &mut self,
        ins: u8,
        p1: u8,
        data: &[u8],
        deadline: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<(Vec<u8>, u16), AuthError> {
        loop {
            let (resp, sw) = self.apdu(ins, p1, data, deadline, stop)?;
            if sw != SW_NO_TOUCH {
                return Ok((resp, sw));
            }
            if stop() {
                return Err(AuthError::Cancelled);
            }
            if Instant::now() >= deadline {
                return Err(failed("the security key was not touched in time"));
            }
            std::thread::sleep(Duration::from_millis(150));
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

/// The makeCredential request: ES256 or EdDSA, no resident key, no user
/// verification asked, the app's client data hash, the keys already
/// registered excluded.
pub fn make_credential_request(
    cdh: &[u8; 32],
    user_id: &[u8],
    user_name: &str,
    exclude: &[Vec<u8>],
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
    encode(CTAP2_MAKE_CREDENTIAL, &Value::Map(m))
}

/// The getAssertion request over the app's client data hash, limited to
/// `allow`: presence required (`up: true`), verification not asked.
pub fn get_assertion_request(cdh: &[u8; 32], allow: &[Vec<u8>]) -> Vec<u8> {
    encode(
        CTAP2_GET_ASSERTION,
        &Value::Map(vec![
            (int(1), text(RP_ID)),
            (int(2), Value::Bytes(cdh.to_vec())),
            (int(3), descriptors(allow)),
            (int(5), Value::Map(vec![(text("up"), Value::Bool(true))])),
        ]),
    )
}

/// Whether a getInfo reply lets a credential be made without the PIN:
/// no PIN and no built-in verification set up, or `makeCredUvNotRqd`.
pub fn registers_without_pin(info: &[u8]) -> Result<bool, AuthError> {
    let m = decode(info)?;
    let option = |name: &str| match member(&m, 4) {
        Some(Value::Map(o)) => o
            .iter()
            .find(|(k, _)| k.as_text() == Some(name))
            .and_then(|(_, v)| v.as_bool()),
        _ => None,
    };
    Ok(option("makeCredUvNotRqd") == Some(true)
        || (option("clientPin") != Some(true) && option("uv") != Some(true)))
}

/// What a CTAP2 error status means to the person.
pub fn status_message(status: u8) -> String {
    match status {
        ERR_CREDENTIAL_EXCLUDED => "this security key is already registered".into(),
        ERR_NO_CREDENTIALS => "this security key is not one of the registered keys".into(),
        ERR_ACTION_TIMEOUT => "the security key was not touched in time".into(),
        n => format!("the security key refused (status {n:#04x})"),
    }
}

// ---- U2F --------------------------------------------------------------------

/// A U2F register response as a WebAuthn `fido-u2f` attestation object:
/// the app writes the authenticator data (presence, the credential: the
/// key handle and the P-256 key); the statement is the key's attestation
/// certificate and its signature, checked later against the bundled roots.
pub fn attestation_object_from_u2f(resp: &[u8]) -> Result<Vec<u8>, AuthError> {
    let bad = || failed("a malformed U2F registration from the security key");
    if resp.len() < 67 || resp[0] != 0x05 {
        return Err(bad());
    }
    let point = &resp[1..66];
    let kh_len = resp[66] as usize;
    let rest = resp.get(67..).ok_or_else(bad)?;
    if kh_len == 0 || rest.len() < kh_len + 4 {
        return Err(bad());
    }
    let key_handle = &rest[..kh_len];
    let rest = &rest[kh_len..];
    let cert_len = der_len(rest).ok_or_else(bad)?;
    if rest.len() <= cert_len {
        return Err(bad());
    }
    let (cert, sig) = rest.split_at(cert_len);
    let cose_key = crate::local::es256_cose(point).map_err(|e| failed(e.to_string()))?;
    let auth = crate::local::auth_data(crate::authdata::FLAG_UP, Some((key_handle, &cose_key)));
    let mut out = Vec::new();
    ciborium::into_writer(
        &Value::Map(vec![
            (text("fmt"), text("fido-u2f")),
            (
                text("attStmt"),
                Value::Map(vec![
                    (text("sig"), Value::Bytes(sig.to_vec())),
                    (text("x5c"), Value::Array(vec![Value::Bytes(cert.to_vec())])),
                ]),
            ),
            (text("authData"), Value::Bytes(auth)),
        ]),
        &mut out,
    )
    .expect("CBOR writes to memory");
    Ok(out)
}

/// The length of the DER element at the start of `b` (header included).
fn der_len(b: &[u8]) -> Option<usize> {
    let first = *b.get(1)? as usize;
    if first < 0x80 {
        return Some(2 + first);
    }
    let n = first & 0x7f;
    if n == 0 || n > 3 {
        return None;
    }
    let mut len = 0usize;
    for i in 0..n {
        len = (len << 8) | *b.get(2 + i)? as usize;
    }
    Some(2 + n + len)
}

/// A U2F authenticate response as WebAuthn parts: the authenticator data
/// is exactly what U2F signs before the challenge (application parameter,
/// presence byte, counter), so the signature verifies as any assertion's.
pub fn assertion_from_u2f(key_handle: &[u8], resp: &[u8]) -> Result<AssertionParts, AuthError> {
    if resp.len() < 6 {
        return Err(failed("a malformed U2F signature from the security key"));
    }
    let mut auth = sha256(RP_ID.as_bytes()).to_vec();
    auth.extend_from_slice(&resp[..5]);
    Ok((key_handle.to_vec(), auth, resp[5..].to_vec()))
}

fn u2f_auth_data(cdh: &[u8; 32], key_handle: &[u8]) -> Result<Vec<u8>, AuthError> {
    let len =
        u8::try_from(key_handle.len()).map_err(|_| failed("a key handle too long for U2F"))?;
    let mut data = cdh.to_vec();
    data.extend_from_slice(&sha256(RP_ID.as_bytes()));
    data.push(len);
    data.extend_from_slice(key_handle);
    Ok(data)
}

fn u2f_register(
    ch: &mut Channel<'_>,
    cdh: &[u8; 32],
    exclude: &[Vec<u8>],
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<u8>, AuthError> {
    for kh in exclude {
        let Ok(data) = u2f_auth_data(cdh, kh) else {
            continue;
        };
        let (_, sw) = ch.apdu(U2F_AUTHENTICATE, U2F_CHECK_ONLY, &data, deadline, stop)?;
        if sw == SW_NO_TOUCH {
            return Err(failed(status_message(ERR_CREDENTIAL_EXCLUDED)));
        }
    }
    let mut data = cdh.to_vec();
    data.extend_from_slice(&sha256(RP_ID.as_bytes()));
    let (resp, sw) = ch.apdu_with_touch(U2F_REGISTER, 0x03, &data, deadline, stop)?;
    if sw != SW_OK {
        return Err(failed(format!(
            "the security key refused to register (U2F status {sw:#06x})"
        )));
    }
    attestation_object_from_u2f(&resp)
}

fn u2f_authenticate(
    ch: &mut Channel<'_>,
    cdh: &[u8; 32],
    allow: &[Vec<u8>],
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<AssertionParts, AuthError> {
    for kh in allow {
        let Ok(data) = u2f_auth_data(cdh, kh) else {
            continue;
        };
        let (_, sw) = ch.apdu(U2F_AUTHENTICATE, U2F_CHECK_ONLY, &data, deadline, stop)?;
        if sw != SW_NO_TOUCH {
            continue;
        }
        let (resp, sw) = ch.apdu_with_touch(
            U2F_AUTHENTICATE,
            U2F_ENFORCE_PRESENCE,
            &data,
            deadline,
            stop,
        )?;
        if sw != SW_OK {
            return Err(failed(format!(
                "the security key refused to sign (U2F status {sw:#06x})"
            )));
        }
        return assertion_from_u2f(kh, &resp);
    }
    Err(failed(status_message(ERR_NO_CREDENTIALS)))
}

// ---- Flows ------------------------------------------------------------------

/// Register on one key with a touch and never a PIN: CTAP2 when the key
/// makes credentials without its PIN, U2F otherwise.
pub fn register_on(
    dev: &dyn RawHid,
    client_data_json: &[u8],
    user_id: &[u8],
    user_name: &str,
    exclude: &[Vec<u8>],
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<u8>, AuthError> {
    let cdh = sha256(client_data_json);
    let mut ch = Channel::open(dev)?;
    if ch.ctap2() {
        let info = ch
            .cbor(&[CTAP2_GET_INFO], deadline, stop)?
            .map_err(|s| failed(status_message(s)))?;
        if registers_without_pin(&info)? {
            let req = make_credential_request(&cdh, user_id, user_name, exclude);
            match ch.cbor(&req, deadline, stop)? {
                Ok(body) => return attestation_object_from_reply(&body),
                Err(ERR_PIN_REQUIRED) => {}
                Err(ERR_KEEPALIVE_CANCEL) => return Err(AuthError::Cancelled),
                Err(s) => return Err(failed(status_message(s))),
            }
        }
    }
    if !ch.u2f() {
        return Err(AuthError::NotAvailable(
            "this security key registers only with its PIN, and the app never asks for a PIN: use a key that supports registration without it".into(),
        ));
    }
    u2f_register(&mut ch, &cdh, exclude, deadline, stop)
}

/// Assert on one key with a touch and never a PIN: CTAP2 `getAssertion`
/// (`up: true`, no `uv`), or U2F `authenticate` for a key without CTAP2 or
/// a credential CTAP2 does not find.
pub fn assert_on(
    dev: &dyn RawHid,
    client_data_json: &[u8],
    allow: &[Vec<u8>],
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<AssertionParts, AuthError> {
    let cdh = sha256(client_data_json);
    let mut ch = Channel::open(dev)?;
    if ch.ctap2() {
        match ch.cbor(&get_assertion_request(&cdh, allow), deadline, stop)? {
            Ok(body) => return assertion_from_reply(&body, allow),
            Err(ERR_NO_CREDENTIALS) if ch.u2f() => {}
            Err(ERR_KEEPALIVE_CANCEL) => return Err(AuthError::Cancelled),
            Err(s) => return Err(failed(status_message(s))),
        }
    }
    if !ch.u2f() {
        return Err(failed(status_message(ERR_NO_CREDENTIALS)));
    }
    u2f_authenticate(&mut ch, &cdh, allow, deadline, stop)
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
    fn the_key_options_decide_whether_ctap2_registers_without_a_pin() {
        let info = |opts: Vec<(&str, bool)>| {
            let mut out = Vec::new();
            let o = opts
                .into_iter()
                .map(|(k, v)| (text(k), Value::Bool(v)))
                .collect();
            ciborium::into_writer(&Value::Map(vec![(int(4), Value::Map(o))]), &mut out).unwrap();
            out
        };
        assert!(registers_without_pin(&info(vec![])).unwrap());
        assert!(registers_without_pin(&info(vec![("clientPin", false)])).unwrap());
        assert!(!registers_without_pin(&info(vec![("clientPin", true)])).unwrap());
        assert!(!registers_without_pin(&info(vec![("uv", true)])).unwrap());
        assert!(registers_without_pin(&info(vec![
            ("clientPin", true),
            ("makeCredUvNotRqd", true)
        ]))
        .unwrap());
    }
}
