//! The gate's own state: which keys are registered, on or off and since
//! when, and its settings, as a chain of signed entries.
//!
//! Every entry carries its whole state and the hash of the entry before
//! it. The first entry (genesis) is authorised by the registration of its
//! keys: each registration's challenge is the hash of that entry with the
//! new registrations left out, so every other field of it (on, since,
//! settings, labels) is bound into a hardware-attested signature. Every
//! later entry is authorised by an assertion of a key registered in the
//! entry before it, over this entry's hash and the previous one: a field
//! cannot be swapped on its own, a key cannot be added or removed, and the
//! gate cannot be turned off, without a touch of a key already registered.
//! A key that appears in a later entry must also come with its own
//! attested registration.
//!
//! Reading: a log that is missing, does not parse, or fails any of these
//! checks gives no state at all, and the app reads that as "setup
//! required" (every gated action locked), never as "off". An "off" entry
//! ends its log; turning the gate on again starts a fresh genesis with
//! fresh keys, so an "off" signed by a key of an older log is not part of
//! the new one.
//!
//! Not closed (documented): a whole older log, keys included, restored by
//! someone who kept a copy, reads as valid. Settings shows "off since
//! <date>" so such a roll-back is visible.

use serde::{Deserialize, Serialize};

use crate::attest::{Attestation, KeyKind};
use crate::authenticator::{Assertion, Registration};
use crate::grant::ActionKind;
use crate::roots::Roots;
use crate::verify::{self, Asserted, Verification, VerifiedKey};
use crate::{hex, tagged_hash, GateError};

/// The log's format version.
pub const VERSION: u32 = 1;
/// The longest touch window a person can set, in minutes.
pub const MAX_TOUCH_WINDOW_MINUTES: u32 = 15;
/// Why an enabled state reads as not set up when none of its keys counts.
pub const UNCOUNTED_ONLY: &str = "no registered key counts: a Windows Hello key without hardware proof counts only while an administrator's policy on this machine allows it";

/// The gate's settings; every one is part of the signed state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Settings {
    /// Minutes one touch covers further one-off actions (0: off). Held in
    /// the app's memory only; never covers changing the gate.
    pub touch_window_minutes: u32,
    /// Only security keys approve gated actions: a platform authenticator
    /// (Windows Hello) does not. Face recognition needs no deliberate act.
    pub require_security_key: bool,
    /// When an approval needs the key's PIN or fingerprint as well as a
    /// touch. Left out at its default, so every state written before this
    /// field existed hashes and verifies as it did.
    #[serde(default, skip_serializing_if = "PinPolicy::is_default")]
    pub pin: PinPolicy,
}

/// When an approval needs user verification (the security key's PIN or
/// fingerprint, Windows Hello, Touch ID) rather than a touch alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PinPolicy {
    /// Only for security changes ([`ActionKind::is_security_change`]).
    #[default]
    SecurityChanges,
    /// For every approval.
    Always,
}

impl PinPolicy {
    pub fn is_default(&self) -> bool {
        *self == PinPolicy::SecurityChanges
    }

    /// What an approval of `kind` needs under this policy.
    pub fn verification_for(self, kind: ActionKind) -> Verification {
        if self == PinPolicy::Always || kind.is_security_change() {
            Verification::Required
        } else {
            Verification::Presence
        }
    }
}

/// What the approval of a change of the gate from `current` to `next`
/// needs. Every change of the gate is a security change, with one
/// exception: a change that only turns "ask for the PIN always" on
/// tightens the gate and takes a touch, so a person is never kept from
/// making their own gate stricter.
pub fn change_verification(current: &StateBody, next: &StateBody) -> Verification {
    let mut tightened = current.clone();
    tightened.settings.pin = PinPolicy::Always;
    if current.settings.pin == PinPolicy::SecurityChanges && *next == tightened {
        Verification::Presence
    } else {
        Verification::Required
    }
}

/// Which system interface made a credential, so the app asks the same
/// one for its assertions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CredentialApi {
    /// The platform's authenticator interface: WebAuthn on Windows, CTAP
    /// on Linux, the Secure Enclave key on macOS.
    #[default]
    Standard,
    /// Windows' own key API (`KeyCredentialManager`), with the TPM's
    /// attestation of the key ([`crate::keycred`]).
    WindowsKeyCredential,
}

impl CredentialApi {
    pub fn is_standard(&self) -> bool {
        *self == CredentialApi::Standard
    }

    /// The interface a registration's attestation format comes from.
    pub fn of_registration(reg: &Registration) -> CredentialApi {
        match crate::attest::summary(&reg.attestation_object) {
            Some(s) if s.fmt == crate::keycred::FMT_KEY_CREDENTIAL => {
                CredentialApi::WindowsKeyCredential
            }
            _ => CredentialApi::Standard,
        }
    }
}

/// A registered key: its label, when it was added, and the registration
/// that proves it is hardware.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Credential {
    pub label: String,
    pub added: u64,
    pub registration: Registration,
    /// How the registration proves hardware. Left out when it is a vendor
    /// chain, so every state written before this field existed hashes and
    /// verifies as it did. `unattested-by-admin-policy`: a Windows Hello key
    /// with self attestation, which counts only while an administrator's
    /// machine policy allows it.
    #[serde(default, skip_serializing_if = "Attestation::is_hardware")]
    pub attestation: Attestation,
    /// Which interface made the key. Left out for the standard one, so
    /// every state written before this field existed hashes and verifies
    /// as it did. Must match the registration's format.
    #[serde(default, skip_serializing_if = "CredentialApi::is_standard")]
    pub api: CredentialApi,
}

/// The whole state at one point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct StateBody {
    pub enabled: bool,
    /// When `enabled` last changed (seconds since the epoch).
    pub since: u64,
    pub settings: Settings,
    pub credentials: Vec<Credential>,
}

/// One entry of the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Entry {
    pub body: StateBody,
    /// The previous entry's hash; empty for the genesis.
    pub prev: String,
    /// The approval by a key of the previous entry; none for the genesis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assertion: Option<Assertion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GateLog {
    pub version: u32,
    pub entries: Vec<Entry>,
}

fn json<T: Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).expect("state serializes")
}

/// An entry's hash, as the next entry's `prev`.
pub fn entry_hash(e: &Entry) -> String {
    hex(&tagged_hash("state-entry", &[&json(e)]))
}

/// The challenge the registrations new in `body` are made over: `body`
/// with every registration not in `previous` blanked, after `prev`. A new
/// credential's attestation and interface marks are blanked too: they are
/// decided from what the authenticator answers, so they cannot be known
/// before the challenge. It is no weaker for it: each mark must match the
/// registration (checked in [`verify_entry`]), and every later entry's
/// approval signs it.
pub fn registration_challenge(
    prev: &str,
    body: &StateBody,
    previous: Option<&StateBody>,
) -> [u8; 32] {
    let mut template = body.clone();
    for c in &mut template.credentials {
        if !is_known(previous, &c.registration) {
            c.registration = Registration {
                attestation_object: Vec::new(),
                client_data_json: Vec::new(),
            };
            c.attestation = Attestation::Hardware;
            c.api = CredentialApi::Standard;
        }
    }
    tagged_hash("state-register", &[prev.as_bytes(), &json(&template)])
}

/// The challenge an assertion approving `body` after `prev` signs.
pub fn change_challenge(prev: &str, body: &StateBody) -> [u8; 32] {
    tagged_hash("state-change", &[prev.as_bytes(), &json(body)])
}

fn is_known(previous: Option<&StateBody>, reg: &Registration) -> bool {
    previous.is_some_and(|p| p.credentials.iter().any(|c| c.registration == *reg))
}

/// A registered key, verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub label: String,
    pub added: u64,
    pub key: VerifiedKey,
    pub attestation: Attestation,
    /// Which interface made it.
    pub api: CredentialApi,
    /// Its credential's position in the state's `credentials`.
    pub credential: usize,
}

/// A log that passed every check: its current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedState {
    pub body: StateBody,
    /// The keys that count now. A credential that does not count (a Windows
    /// Hello key without hardware proof, once the administrator's policy
    /// that allowed it is gone) is in `body` but not here.
    pub keys: Vec<Key>,
    /// The labels of the credentials that do not count now.
    pub uncounted: Vec<String>,
    /// The hash of the last entry (what a next entry's `prev` must be).
    pub head: String,
}

impl VerifiedState {
    /// Whether a key that counts has no hardware proof (allowed by an
    /// administrator's policy): the app then says so permanently.
    pub fn has_unattested_key(&self) -> bool {
        self.keys
            .iter()
            .any(|k| k.attestation == Attestation::UnattestedByAdminPolicy)
    }

    pub fn key(&self, credential_id: &[u8]) -> Option<&Key> {
        self.keys
            .iter()
            .find(|k| k.key.credential_id == credential_id)
    }

    pub fn credential_ids(&self) -> Vec<Vec<u8>> {
        self.keys
            .iter()
            .filter(|k| self.accepts(&k.key))
            .map(|k| k.key.credential_id.clone())
            .collect()
    }

    /// Whether a key may approve under the current settings.
    pub fn accepts(&self, key: &VerifiedKey) -> bool {
        !(self.body.settings.require_security_key && key.kind != KeyKind::SecurityKey)
    }

    /// What an approval of `kind` needs under the person's signed settings.
    pub fn verification_for(&self, kind: ActionKind) -> Verification {
        self.body.settings.pin.verification_for(kind)
    }

    /// Verify an assertion by one of the keys over `challenge`, with user
    /// verification when `need` says so.
    pub fn verify_assertion(
        &self,
        a: &Assertion,
        challenge: &[u8; 32],
        last_count: u32,
        need: Verification,
    ) -> Result<Asserted, GateError> {
        let key = self
            .key(&a.credential_id)
            .ok_or_else(|| GateError::refused("the approval is by a key that is not registered"))?;
        if !self.accepts(&key.key) {
            return Err(GateError::refused(
                "only a security key approves this: a built-in authenticator is not accepted under the current setting",
            ));
        }
        verify::verify_assertion_with(&key.key, a, challenge, last_count, need)
    }
}

/// Check a whole log; `now`: check certificate validity of the newest
/// entry's new registrations at that time (when it is being made).
pub fn verify_log(
    log: &GateLog,
    roots: &Roots,
    now: Option<u64>,
) -> Result<VerifiedState, GateError> {
    if log.version != VERSION {
        return Err(GateError::refused("an unknown gate state version"));
    }
    if log.entries.is_empty() {
        return Err(GateError::refused("the gate state has no entries"));
    }
    let mut current: Option<VerifiedState> = None;
    let last = log.entries.len() - 1;
    for (i, entry) in log.entries.iter().enumerate() {
        let at = if i == last { now } else { None };
        current = Some(verify_entry(current.as_ref(), entry, roots, at)?);
    }
    Ok(current.expect("a non-empty log has a state"))
}

/// Check one entry on top of `previous` (None: the genesis).
pub fn verify_entry(
    previous: Option<&VerifiedState>,
    entry: &Entry,
    roots: &Roots,
    now: Option<u64>,
) -> Result<VerifiedState, GateError> {
    let body = &entry.body;
    let prev_hash = previous.map(|p| p.head.as_str()).unwrap_or("");
    if entry.prev != prev_hash {
        return Err(GateError::refused("the gate state's chain is broken"));
    }
    if body.settings.touch_window_minutes > MAX_TOUCH_WINDOW_MINUTES {
        return Err(GateError::refused(
            "the touch window is longer than allowed",
        ));
    }
    match previous {
        None => {
            if entry.assertion.is_some() || !body.enabled || body.credentials.is_empty() {
                return Err(GateError::refused(
                    "the first gate state must turn the gate on with a new key",
                ));
            }
        }
        Some(p) => {
            if !p.body.enabled {
                return Err(GateError::refused(
                    "nothing follows an off state: turning the gate on again starts afresh",
                ));
            }
            let a = entry
                .assertion
                .as_ref()
                .ok_or_else(|| GateError::refused("a change of the gate needs a touch"))?;
            p.verify_assertion(
                a,
                &change_challenge(prev_hash, body),
                0,
                change_verification(&p.body, body),
            )?;
            if body.enabled && body.credentials.is_empty() {
                return Err(GateError::refused("an enabled gate needs a key"));
            }
            if body.enabled != p.body.enabled && body.since == p.body.since {
                return Err(GateError::refused("turning the gate off records when"));
            }
        }
    }
    let reg_challenge = registration_challenge(prev_hash, body, previous.map(|p| &p.body));
    let mut keys: Vec<Key> = Vec::new();
    let mut uncounted = Vec::new();
    for (slot, c) in body.credentials.iter().enumerate() {
        // Without the administrator's policy a key without hardware proof
        // cannot be told from one a program made: it does not count, so it
        // approves nothing (an entry it approved does not verify either).
        if c.attestation == Attestation::UnattestedByAdminPolicy
            && !roots.local().unattested_platform
        {
            uncounted.push(c.label.clone());
            continue;
        }
        // The interface mark decides which system the app asks for this
        // key's approvals: it must be the one the registration came from.
        if c.api != CredentialApi::of_registration(&c.registration) {
            return Err(GateError::refused(
                "a key's interface mark does not match its registration",
            ));
        }
        let known = previous.and_then(|p| {
            p.keys.iter().find(|k| {
                let pc = &p.body.credentials[k.credential];
                pc.registration == c.registration
                    && pc.attestation == c.attestation
                    && pc.api == c.api
            })
        });
        let key = match known {
            Some(k) => k.key.clone(),
            None => verify::verify_registration_as(
                &c.registration,
                &reg_challenge,
                roots,
                now,
                c.attestation,
            )?,
        };
        if keys
            .iter()
            .any(|k| k.key.credential_id == key.credential_id)
        {
            return Err(GateError::refused("a key is registered twice"));
        }
        keys.push(Key {
            label: c.label.clone(),
            added: c.added,
            key,
            attestation: c.attestation,
            api: c.api,
            credential: slot,
        });
    }
    if body.enabled && keys.is_empty() {
        return Err(GateError::refused(UNCOUNTED_ONLY));
    }
    if body.settings.require_security_key
        && body.enabled
        && !keys.iter().any(|k| k.key.kind == KeyKind::SecurityKey)
    {
        return Err(GateError::refused(
            "requiring a security key needs a security key registered",
        ));
    }
    Ok(VerifiedState {
        body: body.clone(),
        keys,
        uncounted,
        head: entry_hash(entry),
    })
}

/// Parse and check a stored log's text.
pub fn read_log(text: &str, roots: &Roots) -> Result<VerifiedState, GateError> {
    let log: GateLog = serde_json::from_str(text)
        .map_err(|e| GateError::malformed("gate state", e.to_string()))?;
    verify_log(&log, roots, None)
}
