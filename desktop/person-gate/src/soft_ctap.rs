//! A software security key behind the CTAPHID framing, for tests only:
//! it answers getInfo, makeCredential and getAssertion (CTAP2) and U2F
//! register / authenticate the way a real key does, with the software
//! authenticator's credentials, so the client is tested end to end without
//! hardware. It can have a PIN set (then CTAP2 registration refuses
//! without it unless it advertises `makeCredUvNotRqd`), speak U2F only,
//! and it records whether a request ever asked for user verification or
//! carried a PIN proof — the app must never.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ciborium::value::{Integer, Value};

use crate::authenticator::AuthError;
use crate::ctap::{self, RawHid, REPORT};
use crate::soft::SoftAuthenticator;

const CID: u32 = 0x0102_0304;

/// How the software key behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoftKeyOptions {
    /// Speaks CTAP2 (else U2F only).
    pub ctap2: bool,
    /// A PIN is set on the key.
    pub pin_set: bool,
    /// It advertises `makeCredUvNotRqd`.
    pub make_cred_uv_not_rqd: bool,
    /// It demands its PIN for makeCredential whatever its options say.
    pub demands_pin_anyway: bool,
}

#[derive(Default)]
struct Wire {
    /// The message being received: (cid, cmd, length, data).
    incoming: Option<(u32, u8, usize, Vec<u8>)>,
    outgoing: VecDeque<[u8; REPORT]>,
    /// Every U2F request that needs a touch answers "no touch yet" once
    /// first, as a real key does until it is touched.
    touched: bool,
}

/// The software key.
pub struct SoftCtapKey {
    auth: Arc<SoftAuthenticator>,
    opts: SoftKeyOptions,
    wire: Mutex<Wire>,
    asked_for_verification: AtomicBool,
    used_ctap2_register: AtomicBool,
    used_u2f_register: AtomicBool,
}

fn int(n: i64) -> Value {
    Value::Integer(Integer::from(n))
}

fn text(s: &str) -> Value {
    Value::Text(s.into())
}

fn member(m: &[(Value, Value)], k: i64) -> Option<&Value> {
    m.iter()
        .find(|(key, _)| matches!(key, Value::Integer(i) if i128::from(*i) == k as i128))
        .map(|(_, v)| v)
}

fn ids(v: Option<&Value>) -> Vec<Vec<u8>> {
    match v {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|d| match d {
                Value::Map(m) => m
                    .iter()
                    .find(|(k, _)| k.as_text() == Some("id"))
                    .and_then(|(_, v)| v.as_bytes().cloned()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn option(m: &[(Value, Value)], key: i64, name: &str) -> Option<bool> {
    match member(m, key) {
        Some(Value::Map(o)) => o
            .iter()
            .find(|(k, _)| k.as_text() == Some(name))
            .and_then(|(_, v)| v.as_bool()),
        _ => None,
    }
}

fn touch(wire: &mut Wire) -> bool {
    let t = wire.touched;
    wire.touched = !t;
    t
}

impl SoftCtapKey {
    pub fn new(auth: Arc<SoftAuthenticator>, opts: SoftKeyOptions) -> SoftCtapKey {
        SoftCtapKey {
            auth,
            opts,
            wire: Mutex::new(Wire::default()),
            asked_for_verification: AtomicBool::new(false),
            used_ctap2_register: AtomicBool::new(false),
            used_u2f_register: AtomicBool::new(false),
        }
    }

    /// Whether any request asked for user verification or carried a PIN
    /// proof.
    pub fn asked_for_verification(&self) -> bool {
        self.asked_for_verification.load(Ordering::SeqCst)
    }

    /// Whether a registration went through (CTAP2, U2F).
    pub fn registered_over(&self) -> (bool, bool) {
        (
            self.used_ctap2_register.load(Ordering::SeqCst),
            self.used_u2f_register.load(Ordering::SeqCst),
        )
    }

    fn reply(wire: &mut Wire, cid: u32, cmd: u8, data: &[u8]) {
        for r in ctap::frames(cid, cmd, data).expect("a reply fits") {
            wire.outgoing.push_back(r);
        }
    }

    fn handle_cbor(&self, req: &[u8]) -> Vec<u8> {
        let (&cmd, body) = req.split_first().expect("a command byte");
        let m = match ciborium::from_reader::<Value, _>(body) {
            Ok(Value::Map(m)) => m,
            _ => Vec::new(),
        };
        let ok = |v: Value| {
            let mut out = vec![0u8];
            ciborium::into_writer(&v, &mut out).unwrap();
            out
        };
        let cdh_of = |k: i64| -> [u8; 32] {
            member(&m, k)
                .and_then(|v| v.as_bytes())
                .and_then(|b| b.as_slice().try_into().ok())
                .unwrap_or([0u8; 32])
        };
        match cmd {
            ctap::CTAP2_GET_INFO => ok(Value::Map(vec![
                (
                    int(1),
                    Value::Array(vec![text("U2F_V2"), text("FIDO_2_0"), text("FIDO_2_1")]),
                ),
                (
                    int(4),
                    Value::Map(vec![
                        (text("clientPin"), Value::Bool(self.opts.pin_set)),
                        (
                            text("makeCredUvNotRqd"),
                            Value::Bool(self.opts.make_cred_uv_not_rqd),
                        ),
                    ]),
                ),
            ])),
            ctap::CTAP2_MAKE_CREDENTIAL => {
                if member(&m, 8).is_some() || option(&m, 7, "uv") == Some(true) {
                    self.asked_for_verification.store(true, Ordering::SeqCst);
                }
                if self.auth.find(&ids(member(&m, 5))).is_some() {
                    return vec![ctap::ERR_CREDENTIAL_EXCLUDED];
                }
                if self.opts.demands_pin_anyway
                    || (self.opts.pin_set && !self.opts.make_cred_uv_not_rqd)
                {
                    return vec![ctap::ERR_PIN_REQUIRED];
                }
                self.used_ctap2_register.store(true, Ordering::SeqCst);
                let obj = self.auth.attestation_for_hash(&cdh_of(1), 0);
                let Ok(Value::Map(o)) = ciborium::from_reader::<Value, _>(&obj[..]) else {
                    unreachable!("the soft authenticator writes a map")
                };
                let get = |k: &str| {
                    o.iter()
                        .find(|(x, _)| x.as_text() == Some(k))
                        .map(|(_, v)| v.clone())
                        .unwrap()
                };
                ok(Value::Map(vec![
                    (int(1), get("fmt")),
                    (int(2), get("authData")),
                    (int(3), get("attStmt")),
                ]))
            }
            ctap::CTAP2_GET_ASSERTION => {
                if member(&m, 6).is_some() || option(&m, 5, "uv") == Some(true) {
                    self.asked_for_verification.store(true, Ordering::SeqCst);
                }
                if option(&m, 5, "up") != Some(true) {
                    // The app always asks for presence explicitly.
                    return vec![0x2C];
                }
                let Some(n) = self.auth.find(&ids(member(&m, 3))) else {
                    return vec![ctap::ERR_NO_CREDENTIALS];
                };
                let (id, auth, sig) = self.auth.sign_hash(n, &cdh_of(2), 0);
                ok(Value::Map(vec![
                    (
                        int(1),
                        Value::Map(vec![
                            (text("id"), Value::Bytes(id)),
                            (text("type"), text("public-key")),
                        ]),
                    ),
                    (int(2), Value::Bytes(auth)),
                    (int(3), Value::Bytes(sig)),
                ]))
            }
            _ => vec![0x01],
        }
    }

    fn handle_apdu(&self, wire: &mut Wire, apdu: &[u8]) -> Vec<u8> {
        let sw = |w: u16| w.to_be_bytes().to_vec();
        if apdu.len() < 7 {
            return sw(0x6700);
        }
        let (ins, p1) = (apdu[1], apdu[2]);
        let len = u16::from_be_bytes([apdu[5], apdu[6]]) as usize;
        let data = &apdu[7..(7 + len).min(apdu.len())];
        let arr = |b: &[u8]| -> [u8; 32] { b.try_into().unwrap() };
        match ins {
            ctap::U2F_REGISTER if data.len() == 64 => {
                if !touch(wire) {
                    return sw(ctap::SW_NO_TOUCH);
                }
                self.used_u2f_register.store(true, Ordering::SeqCst);
                let mut out = self.auth.u2f_register(&arr(&data[32..]), &arr(&data[..32]));
                out.extend(sw(ctap::SW_OK));
                out
            }
            ctap::U2F_AUTHENTICATE if data.len() > 65 => {
                let (chal, app) = (arr(&data[..32]), arr(&data[32..64]));
                let kh = &data[65..];
                if self.auth.find(&[kh.to_vec()]).is_none() {
                    return sw(ctap::SW_WRONG_DATA);
                }
                if p1 == ctap::U2F_CHECK_ONLY {
                    return sw(ctap::SW_NO_TOUCH);
                }
                if !touch(wire) {
                    return sw(ctap::SW_NO_TOUCH);
                }
                let mut out = self.auth.u2f_sign(kh, &app, &chal).unwrap();
                out.extend(sw(ctap::SW_OK));
                out
            }
            _ => sw(0x6D00),
        }
    }
}

impl RawHid for SoftCtapKey {
    fn write_report(&self, r: &[u8; REPORT]) -> Result<(), AuthError> {
        let mut wire = self.wire.lock().unwrap();
        let cid = u32::from_be_bytes([r[0], r[1], r[2], r[3]]);
        if r[4] & 0x80 != 0 {
            let len = u16::from_be_bytes([r[5], r[6]]) as usize;
            wire.incoming = Some((cid, r[4] & 0x7f, len, r[7..7 + len.min(57)].to_vec()));
        } else if let Some((_, _, len, data)) = wire.incoming.as_mut() {
            let take = (*len - data.len()).min(59);
            data.extend_from_slice(&r[5..5 + take]);
        }
        let complete = matches!(&wire.incoming, Some((_, _, len, data)) if data.len() >= *len);
        if !complete {
            return Ok(());
        }
        let (cid, cmd, _, data) = wire.incoming.take().unwrap();
        match cmd | 0x80 {
            ctap::CMD_INIT => {
                let mut out = data[..8].to_vec();
                out.extend_from_slice(&CID.to_be_bytes());
                let caps = if self.opts.ctap2 { 0x05 } else { 0x01 };
                out.extend_from_slice(&[2, 1, 0, 0, caps]);
                Self::reply(&mut wire, cid, ctap::CMD_INIT, &out);
            }
            ctap::CMD_CBOR if self.opts.ctap2 => {
                Self::reply(&mut wire, cid, ctap::CMD_KEEPALIVE, &[2]);
                let out = self.handle_cbor(&data);
                Self::reply(&mut wire, cid, ctap::CMD_CBOR, &out);
            }
            ctap::CMD_MSG => {
                let out = self.handle_apdu(&mut wire, &data);
                Self::reply(&mut wire, cid, ctap::CMD_MSG, &out);
            }
            _ => Self::reply(&mut wire, cid, ctap::CMD_ERROR, &[0x01]),
        }
        Ok(())
    }

    fn read_report(&self, _timeout: Duration) -> Result<Option<[u8; REPORT]>, AuthError> {
        Ok(self.wire.lock().unwrap().outgoing.pop_front())
    }
}
