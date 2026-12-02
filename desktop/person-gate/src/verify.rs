//! The pure checks every backend's output goes through.

use serde::{Deserialize, Serialize};

use crate::attest::{self, Attestation, KeyKind};
use crate::authdata::AuthData;
use crate::authenticator::{Assertion, Ceremony, Registration};
use crate::cose::PublicKey;
use crate::roots::Roots;
use crate::{sha256, GateError, ORIGIN, RP_ID};

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    ty: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: bool,
}

/// The client data is for this ceremony, this challenge and the app's
/// origin.
pub fn check_client_data(
    json: &[u8],
    ceremony: Ceremony,
    challenge: &[u8; 32],
) -> Result<(), GateError> {
    let cd: ClientData = serde_json::from_slice(json)
        .map_err(|e| GateError::malformed("client data", e.to_string()))?;
    if cd.ty != ceremony.type_name() {
        return Err(GateError::refused(format!(
            "the client data is for `{}`, not `{}`",
            cd.ty,
            ceremony.type_name()
        )));
    }
    if cd.origin != ORIGIN || cd.cross_origin {
        return Err(GateError::refused(
            "the client data comes from another origin than the app",
        ));
    }
    if crate::b64::decode(&cd.challenge).ok().as_deref() != Some(&challenge[..]) {
        return Err(GateError::refused(
            "the authenticator signed another challenge than the one asked",
        ));
    }
    Ok(())
}

fn check_rp(auth: &AuthData) -> Result<(), GateError> {
    if auth.rp_id_hash != sha256(RP_ID.as_bytes()) {
        return Err(GateError::refused(
            "the credential is for another relying party",
        ));
    }
    if !auth.user_present() {
        return Err(GateError::refused(
            "the authenticator did not report a person present",
        ));
    }
    Ok(())
}

/// A credential a registration produced and the checks accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct VerifiedKey {
    #[serde(with = "crate::b64")]
    pub credential_id: Vec<u8>,
    #[serde(with = "crate::b64")]
    pub public_key_cose: Vec<u8>,
    pub kind: KeyKind,
    /// The registration was user-verified (PIN or biometric), so its
    /// assertions must be too.
    pub uv: bool,
    pub sign_count: u32,
}

/// Verify a registration made over `challenge` against `roots`. `now`:
/// check certificate validity (at registration); `None` on a later re-check.
pub fn verify_registration(
    reg: &Registration,
    challenge: &[u8; 32],
    roots: &Roots,
    now: Option<u64>,
) -> Result<VerifiedKey, GateError> {
    verify_registration_as(reg, challenge, roots, now, Attestation::Hardware)
}

/// [`verify_registration`] for a credential the signed state marks as
/// `attestation`: a hardware chain, or a Windows Hello key with self
/// attestation that only an administrator's machine policy (in `roots`)
/// lets count. The mark must match the registration: a hardware-marked
/// registration without a chain is refused, and so is an unattested-marked
/// one that carries a chain.
pub fn verify_registration_as(
    reg: &Registration,
    challenge: &[u8; 32],
    roots: &Roots,
    now: Option<u64>,
    attestation: Attestation,
) -> Result<VerifiedKey, GateError> {
    check_client_data(&reg.client_data_json, Ceremony::Create, challenge)?;
    let obj = attest::parse_object(&reg.attestation_object)?;
    let auth = AuthData::parse(&obj.auth_data_raw)?;
    check_rp(&auth)?;
    let cred = auth
        .attested
        .clone()
        .ok_or_else(|| GateError::malformed("authenticator data", "no credential"))?;
    let cdh = sha256(&reg.client_data_json);
    let kind = match attestation {
        Attestation::Hardware => attest::verify_statement(&obj, &auth, &cdh, roots, now)?,
        Attestation::UnattestedByAdminPolicy => {
            attest::verify_self_attested_platform(&obj, &auth, &cdh, roots)?
        }
    };
    Ok(VerifiedKey {
        credential_id: cred.credential_id,
        public_key_cose: cred.public_key_cose,
        kind,
        uv: auth.user_verified(),
        sign_count: auth.sign_count,
    })
}

/// What a verified assertion tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Asserted {
    pub sign_count: u32,
    pub uv: bool,
}

/// Verify `a` as an assertion by `key` over `challenge`. `last_count`: the
/// highest signature counter seen for this key; when either side counts
/// (non-zero), the new count must be higher, or the key may be cloned.
pub fn verify_assertion(
    key: &VerifiedKey,
    a: &Assertion,
    challenge: &[u8; 32],
    last_count: u32,
) -> Result<Asserted, GateError> {
    if a.credential_id != key.credential_id {
        return Err(GateError::refused("the assertion is by another credential"));
    }
    check_client_data(&a.client_data_json, Ceremony::Get, challenge)?;
    let auth = AuthData::parse(&a.authenticator_data)?;
    check_rp(&auth)?;
    if auth.attested.is_some() {
        return Err(GateError::malformed(
            "authenticator data",
            "an assertion carries no new credential",
        ));
    }
    if key.uv && !auth.user_verified() {
        return Err(GateError::refused(
            "the key was registered with verification and this assertion skipped it",
        ));
    }
    if (auth.sign_count != 0 || last_count != 0) && auth.sign_count <= last_count {
        return Err(GateError::refused(
            "the key's signature counter went back: it may have been cloned",
        ));
    }
    let mut signed = a.authenticator_data.clone();
    signed.extend_from_slice(&sha256(&a.client_data_json));
    PublicKey::from_cose_bytes(&key.public_key_cose)?.verify(&signed, &a.signature)?;
    Ok(Asserted {
        sign_count: auth.sign_count,
        uv: auth.user_verified(),
    })
}
