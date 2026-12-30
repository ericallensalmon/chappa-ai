//! The gate's operations, as the app runs them: each asks the authenticator
//! for what it needs and checks the answer before returning anything to
//! store. A step that fails returns an error and nothing to write.

use crate::attest::Attestation;
use crate::authenticator::{
    client_data, AssertRequest, Attachment, AuthError, Authenticator, Ceremony, RegisterRequest,
};
use crate::grant::{verify_grant, Grant, SignedGrant};
use crate::roots::Roots;
use crate::state::{
    change_challenge, change_verification, entry_hash, registration_challenge, verify_entry,
    verify_log, Credential, CredentialApi, Entry, GateLog, Settings, StateBody, VerifiedState,
    VERSION,
};
use crate::verify::Asserted;
use crate::{now_secs, GateError};

/// How long the system dialog waits for a touch.
pub const DIALOG_TIMEOUT_MS: u32 = 120_000;

/// Why an operation did not complete.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpError {
    #[error("{0}")]
    Authenticator(#[from] AuthError),
    #[error("{0}")]
    Gate(#[from] GateError),
}

fn empty_registration() -> crate::authenticator::Registration {
    crate::authenticator::Registration {
        attestation_object: Vec::new(),
        client_data_json: Vec::new(),
    }
}

/// Register every credential of `body` whose registration is still empty,
/// over the challenge for `body` after `previous`. A Windows Hello key
/// that answers with self attestation is marked as such when `roots`
/// carries the administrator's allowance (and is then checked that way);
/// otherwise it stays marked as hardware and is refused by the checks.
fn register_new(
    auth: &dyn Authenticator,
    roots: &Roots,
    prev: &str,
    body: &mut StateBody,
    previous: Option<&StateBody>,
    attachment: Attachment,
    exclude: Vec<Vec<u8>>,
) -> Result<(), OpError> {
    let challenge = registration_challenge(prev, body, previous);
    for c in body.credentials.iter_mut() {
        if c.registration.attestation_object.is_empty() {
            let req = RegisterRequest {
                client_data_json: client_data(Ceremony::Create, &challenge),
                user_id: crate::random_bytes()?.to_vec(),
                user_name: format!("{} gate", crate::RP_NAME),
                exclude: exclude.clone(),
                attachment,
                timeout_ms: DIALOG_TIMEOUT_MS,
            };
            c.registration = auth.register(&req)?;
            c.api = CredentialApi::of_registration(&c.registration);
            if roots.local().unattested_platform
                && crate::attest::is_self_attested_platform(&c.registration.attestation_object)
            {
                c.attestation = Attestation::UnattestedByAdminPolicy;
            }
        }
    }
    Ok(())
}

/// First setup, or turning the gate on again after "off": a fresh log
/// with one new key. One system prompt.
pub fn setup(
    auth: &dyn Authenticator,
    roots: &Roots,
    label: &str,
    attachment: Attachment,
    settings: Settings,
) -> Result<(GateLog, VerifiedState), OpError> {
    let now = now_secs();
    let mut body = StateBody {
        enabled: true,
        since: now,
        settings,
        credentials: vec![Credential {
            label: label.to_owned(),
            added: now,
            registration: empty_registration(),
            attestation: Attestation::Hardware,
            api: CredentialApi::Standard,
        }],
    };
    register_new(auth, roots, "", &mut body, None, attachment, Vec::new())?;
    let entry = Entry {
        body,
        prev: String::new(),
        assertion: None,
    };
    let state = verify_entry(None, &entry, roots, Some(now))?;
    Ok((
        GateLog {
            version: VERSION,
            entries: vec![entry],
        },
        state,
    ))
}

/// Append a change to `log`: register any new key in `body`, then ask a
/// registered key to approve the whole new state.
pub fn change(
    auth: &dyn Authenticator,
    roots: &Roots,
    log: &GateLog,
    mut body: StateBody,
    attachment: Attachment,
) -> Result<(GateLog, VerifiedState), OpError> {
    let current = verify_log(log, roots, None)?;
    let prev = current.head.clone();
    let existing: Vec<Vec<u8>> = current
        .keys
        .iter()
        .map(|k| k.key.credential_id.clone())
        .collect();
    register_new(
        auth,
        roots,
        &prev,
        &mut body,
        Some(&current.body),
        attachment,
        existing,
    )?;
    let challenge = change_challenge(&prev, &body);
    let assertion = auth.assert(&AssertRequest {
        client_data_json: client_data(Ceremony::Get, &challenge),
        allow: current.credential_ids(),
        timeout_ms: DIALOG_TIMEOUT_MS,
        user_verification: change_verification(&current.body, &body),
    })?;
    let entry = Entry {
        body,
        prev,
        assertion: Some(assertion),
    };
    let state = verify_entry(Some(&current), &entry, roots, Some(now_secs()))?;
    debug_assert_eq!(state.head, entry_hash(&entry));
    let mut next = log.clone();
    next.entries.push(entry);
    Ok((next, state))
}

/// `state`'s body with one more key (registered by [`change`]).
pub fn with_new_key(state: &VerifiedState, label: &str) -> StateBody {
    let mut body = state.body.clone();
    body.credentials.push(Credential {
        label: label.to_owned(),
        added: now_secs(),
        registration: empty_registration(),
        attestation: Attestation::Hardware,
        api: CredentialApi::Standard,
    });
    body
}

/// `state`'s body without the key `credential_id`.
pub fn without_key(state: &VerifiedState, credential_id: &[u8]) -> StateBody {
    let mut body = state.body.clone();
    if let Some(k) = state.key(credential_id) {
        body.credentials.remove(k.credential);
    }
    body
}

/// `state`'s body turned off now.
pub fn turned_off(state: &VerifiedState) -> StateBody {
    let mut body = state.body.clone();
    body.enabled = false;
    body.since = now_secs().max(state.body.since + 1);
    body
}

/// Ask a registered key to approve `grant`, and check the answer.
pub fn approve(
    auth: &dyn Authenticator,
    state: &VerifiedState,
    grant: Grant,
    last_count: impl Fn(&[u8]) -> u32,
) -> Result<(SignedGrant, Asserted), OpError> {
    let allow = state.credential_ids();
    if allow.is_empty() {
        return Err(GateError::refused("no registered key may approve this").into());
    }
    let need = state.verification_for(grant.kind);
    let assertion = auth.assert(&AssertRequest {
        client_data_json: client_data(Ceremony::Get, &grant.challenge()),
        allow,
        timeout_ms: DIALOG_TIMEOUT_MS,
        user_verification: need,
    })?;
    let last = last_count(&assertion.credential_id);
    let signed = SignedGrant { grant, assertion };
    verify_grant(state, &signed, now_secs())?;
    let asserted =
        state.verify_assertion(&signed.assertion, &signed.grant.challenge(), last, need)?;
    Ok((signed, asserted))
}
