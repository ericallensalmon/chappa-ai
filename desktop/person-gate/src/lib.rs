//! Physical confirmation for the app's highest-impact actions.
//!
//! An agent running unsandboxed as the person can read the app's token,
//! edit its stores and drive its window with synthetic input. What it
//! cannot do is touch a security key or pass a Windows Hello gesture in
//! the system's own dialog. So trusting content, acknowledging findings,
//! destructive stack actions, widening a tool's arguments and changing
//! this gate each need a WebAuthn assertion by an authenticator the person
//! registered, checked here before the app acts.
//!
//! The pieces:
//!
//! - [`authenticator`]: the trait a platform backend implements
//!   (`register`, `assert`, `cancel`) and the client data the app builds
//!   itself for every request;
//! - [`verify`]: pure checks of what a backend returns: the attestation
//!   object at registration ([`attest`], only hardware chains to the
//!   bundled [`roots`]) and each assertion's signature, flags, relying
//!   party and counter;
//! - [`state`]: the gate's own state (keys, on/off, settings) as a chain of
//!   entries, each signed by a key of the entry before it;
//! - [`grant`]: remembered decisions, each signed by a registered key over
//!   its own hash, so no plain allow flag exists to hand-write.
//!
//! Backends: Windows (`webauthn.dll`) in `windows`, Windows Hello through
//! the system's key API with TPM attestation in `windows_hello` (checks in
//! [`keycred`]); macOS (a Secure
//! Enclave key behind Touch ID) in `macos`; Linux (security keys over
//! CTAP2 or U2F on hidraw, touch only, see [`ctap`]) in
//! `linux`. The software authenticator in `soft` exists only under the
//! `soft-authenticator` feature, which a release build cannot carry.

#[cfg(all(feature = "soft-authenticator", not(debug_assertions)))]
compile_error!(
    "the software authenticator signs without a person: it is for tests and must never be in a release build"
);

pub mod attest;
pub mod authdata;
pub mod authenticator;
pub mod b64;
mod chain;
pub mod cose;
pub mod ctap;
pub mod grant;
pub mod keycred;
pub mod local;
pub mod ops;
pub mod proof;
pub mod roots;
pub mod state;
mod tpm;
pub mod verify;

#[cfg(feature = "soft-authenticator")]
pub mod soft;
#[cfg(feature = "soft-authenticator")]
pub mod soft_ctap;
#[cfg(feature = "soft-authenticator")]
mod soft_der;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub mod windows_hello;

use ring::digest;

/// The relying-party id every credential is made for. A reserved name
/// (`.invalid` never resolves) so no web page can be a secure origin for
/// it, and the dialog still names the app.
pub const RP_ID: &str = "chappa-ai.invalid";
/// The relying party's display name in the system dialog.
pub const RP_NAME: &str = "Chappa'Ai";
/// The origin the app writes into its client data. Not a web origin: a
/// browser always writes the page's own `https://…` origin, so an
/// assertion a web page obtained never verifies here.
pub const ORIGIN: &str = "app:chappa-ai";

/// Why something here was refused. Every variant reads as "no": callers
/// treat any error as a closed gate.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GateError {
    #[error("malformed {what}: {why}")]
    Malformed { what: &'static str, why: String },
    #[error("{0}")]
    Refused(String),
    #[error("the signature does not verify")]
    BadSignature,
}

impl GateError {
    pub(crate) fn malformed(what: &'static str, why: impl Into<String>) -> GateError {
        GateError::Malformed {
            what,
            why: why.into(),
        }
    }

    pub(crate) fn refused(why: impl Into<String>) -> GateError {
        GateError::Refused(why.into())
    }
}

/// SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let d = digest::digest(&digest::SHA256, bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

/// A domain-separated hash of several parts: the tag, then each part with
/// its length in front, so no two different part lists hash alike.
pub fn tagged_hash(tag: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut ctx = digest::Context::new(&digest::SHA256);
    ctx.update(b"chappa-person-gate/v1\0");
    ctx.update(&(tag.len() as u64).to_be_bytes());
    ctx.update(tag.as_bytes());
    for p in parts {
        ctx.update(&(p.len() as u64).to_be_bytes());
        ctx.update(p);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(ctx.finish().as_ref());
    out
}

/// Lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 32 bytes from the OS random source.
pub fn random_bytes() -> Result<[u8; 32], GateError> {
    let mut out = [0u8; 32];
    getrandom::fill(&mut out).map_err(|e| GateError::refused(format!("no random bytes: {e}")))?;
    Ok(out)
}

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
