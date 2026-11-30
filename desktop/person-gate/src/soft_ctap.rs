//! A software security key behind the CTAPHID framing, for tests only:
//! it answers makeCredential, getAssertion and the PIN exchange the way a
//! real key does, with the software authenticator's credentials, so the
//! CTAP client is tested end to end without hardware.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ciborium::value::{Integer, Value};
use ring::agreement;

use crate::authdata::FLAG_UV;
use crate::authenticator::AuthError;
use crate::ctap::{self, RawHid, REPORT};
use crate::sha256;
use crate::soft::SoftAuthenticator;

const CID: u32 = 0x0102_0304;

#[derive(Default)]
struct Wire {
    /// The message being received: (cid, cmd, length, data).
    incoming: Option<(u32, u8, usize, Vec<u8>)>,
    outgoing: VecDeque<[u8; REPORT]>,
    agreement: Option<agreement::EphemeralPrivateKey>,
    token: Option<Vec<u8>>,
}

/// The software key.
pub struct SoftCtapKey {
    auth: Arc<SoftAuthenticator>,
    pin: Option<String>,
    wire: Mutex<Wire>,
}

fn int(n: i64) -> Value {
    Value::Integer(Integer::from(n))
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

impl SoftCtapKey {
    /// A key with the software authenticator's credentials; with `pin`,
    /// it insists on the PIN for registrations.
    pub fn new(auth: Arc<SoftAuthenticator>, pin: Option<&str>) -> SoftCtapKey {
        SoftCtapKey {
            auth,
            pin: pin.map(str::to_owned),
            wire: Mutex::new(Wire::default()),
        }
    }

    fn reply(wire: &mut Wire, cid: u32, cmd: u8, data: &[u8]) {
        for r in ctap::frames(cid, cmd, data).expect("a reply fits") {
            wire.outgoing.push_back(r);
        }
    }

    /// Check a pinAuth: `None` none given, `Some(Ok)` valid, `Some(Err)` not.
    fn pin_ok(wire: &Wire, m: &[(Value, Value)], key: i64, cdh: &[u8; 32]) -> Option<bool> {
        let given = member(m, key)?.as_bytes()?.clone();
        let token = wire.token.as_ref()?;
        let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, token);
        Some(ring::hmac::sign(&k, cdh).as_ref()[..16] == given[..])
    }

    fn handle_cbor(&self, wire: &mut Wire, req: &[u8]) -> Vec<u8> {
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
            ctap::CTAP2_MAKE_CREDENTIAL => {
                let cdh = cdh_of(1);
                if self.auth.find(&ids(member(&m, 5))).is_some() {
                    return vec![ctap::ERR_CREDENTIAL_EXCLUDED];
                }
                let uv = match (Self::pin_ok(wire, &m, 8, &cdh), &self.pin) {
                    (Some(true), _) => FLAG_UV,
                    (Some(false), _) => return vec![ctap::ERR_PIN_AUTH_INVALID],
                    (None, Some(_)) => return vec![ctap::ERR_PIN_REQUIRED],
                    (None, None) => 0,
                };
                let obj = self.auth.attestation_for_hash(&cdh, uv);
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
                let cdh = cdh_of(2);
                let Some(n) = self.auth.find(&ids(member(&m, 3))) else {
                    return vec![ctap::ERR_NO_CREDENTIALS];
                };
                let uv = match Self::pin_ok(wire, &m, 6, &cdh) {
                    Some(true) => FLAG_UV,
                    Some(false) => return vec![ctap::ERR_PIN_AUTH_INVALID],
                    None => 0,
                };
                let (id, auth, sig) = self.auth.sign_hash(n, &cdh, uv);
                ok(Value::Map(vec![
                    (
                        int(1),
                        Value::Map(vec![
                            (Value::Text("id".into()), Value::Bytes(id)),
                            (Value::Text("type".into()), Value::Text("public-key".into())),
                        ]),
                    ),
                    (int(2), Value::Bytes(auth)),
                    (int(3), Value::Bytes(sig)),
                ]))
            }
            ctap::CTAP2_CLIENT_PIN => match member(&m, 2).and_then(|v| match v {
                Value::Integer(i) => Some(i128::from(*i)),
                _ => None,
            }) {
                Some(2) => {
                    let rng = ring::rand::SystemRandom::new();
                    let k = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
                        .unwrap();
                    let p = k.compute_public_key().unwrap().as_ref().to_vec();
                    wire.agreement = Some(k);
                    ok(Value::Map(vec![(
                        int(1),
                        Value::Map(vec![
                            (int(1), int(2)),
                            (int(3), int(-25)),
                            (int(-1), int(1)),
                            (int(-2), Value::Bytes(p[1..33].to_vec())),
                            (int(-3), Value::Bytes(p[33..].to_vec())),
                        ]),
                    )]))
                }
                Some(5) => {
                    let Some(Value::Map(peer)) = member(&m, 3) else {
                        return vec![0x11];
                    };
                    let mut point = vec![4u8];
                    for k in [-2, -3] {
                        point.extend_from_slice(member(peer, k).unwrap().as_bytes().unwrap());
                    }
                    let shared = agreement::agree_ephemeral(
                        wire.agreement.take().expect("an agreement first"),
                        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &point),
                        sha256,
                    )
                    .unwrap();
                    let enc = member(&m, 6).unwrap().as_bytes().unwrap().clone();
                    let got = ctap::aes_cbc(&shared, &enc, false).unwrap();
                    let want = sha256(self.pin.as_deref().unwrap_or("").as_bytes());
                    if self.pin.is_none() {
                        return vec![ctap::ERR_PIN_NOT_SET];
                    }
                    if got[..] != want[..16] {
                        return vec![ctap::ERR_PIN_INVALID];
                    }
                    let token = crate::random_bytes().unwrap().to_vec();
                    wire.token = Some(token.clone());
                    ok(Value::Map(vec![(
                        int(2),
                        Value::Bytes(ctap::aes_cbc(&shared, &token, true).unwrap()),
                    )]))
                }
                _ => vec![0x11],
            },
            _ => vec![0x01],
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
                out.extend_from_slice(&[2, 1, 0, 0, 0x05]);
                Self::reply(&mut wire, cid, ctap::CMD_INIT, &out);
            }
            ctap::CMD_CBOR => {
                Self::reply(&mut wire, cid, ctap::CMD_KEEPALIVE, &[2]);
                let out = self.handle_cbor(&mut wire, &data);
                Self::reply(&mut wire, cid, ctap::CMD_CBOR, &out);
            }
            _ => {}
        }
        Ok(())
    }

    fn read_report(&self, _timeout: Duration) -> Result<Option<[u8; REPORT]>, AuthError> {
        Ok(self.wire.lock().unwrap().outgoing.pop_front())
    }
}
