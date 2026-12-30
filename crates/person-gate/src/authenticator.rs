//! What a platform backend does, and the data it hands back.
//!
//! A backend only talks to the system: it opens the system's dialog,
//! passes the app's own client data through and returns the bytes the
//! authenticator produced. It decides nothing. Everything it returns goes
//! through [`crate::verify`] before the app acts on it, so a backend that
//! cannot run in a test (it needs a real key) stays thin.
//!
//! Backends: Windows (`webauthn.dll`, and Windows Hello through the
//! system's key API), macOS (a Secure Enclave key the app
//! creates, every use behind Touch ID or the login password), Linux
//! (security keys over HID, touch only). The app never takes a secret
//! typed into its own window: a machine without an authenticator stays
//! locked unless an administrator turns the gate off for it.

use serde::{Deserialize, Serialize};

/// Which kind of authenticator a registration should use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attachment {
    /// Whatever the person picks in the system dialog.
    Any,
    /// The machine's own (Windows Hello).
    Platform,
    /// A removable security key.
    CrossPlatform,
}

/// A registration request. `client_data_json` is built by the app
/// ([`client_data`]) and passed through unchanged.
#[derive(Debug, Clone)]
pub struct RegisterRequest {
    pub client_data_json: Vec<u8>,
    /// The user handle written into the credential (random, not a name).
    pub user_id: Vec<u8>,
    pub user_name: String,
    /// Credentials already registered, so the same key is not added twice.
    pub exclude: Vec<Vec<u8>>,
    pub attachment: Attachment,
    pub timeout_ms: u32,
}

/// What a registration returns: the attestation object (CBOR) and the
/// client data it was made over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Registration {
    #[serde(with = "crate::b64")]
    pub attestation_object: Vec<u8>,
    #[serde(with = "crate::b64")]
    pub client_data_json: Vec<u8>,
}

/// An assertion request over the app's client data, limited to `allow`.
#[derive(Debug, Clone)]
pub struct AssertRequest {
    pub client_data_json: Vec<u8>,
    pub allow: Vec<Vec<u8>>,
    pub timeout_ms: u32,
    /// What the dialog asks for: a touch only (user verification
    /// discouraged) or the PIN or fingerprint too (required). Only a hint
    /// to the system: the checks read the answer's own flags.
    pub user_verification: crate::verify::Verification,
}

/// What an assertion returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Assertion {
    #[serde(with = "crate::b64")]
    pub credential_id: Vec<u8>,
    #[serde(with = "crate::b64")]
    pub authenticator_data: Vec<u8>,
    #[serde(with = "crate::b64")]
    pub client_data_json: Vec<u8>,
    #[serde(with = "crate::b64")]
    pub signature: Vec<u8>,
}

/// Why a backend returned nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    #[error("cancelled")]
    Cancelled,
    #[error("not available: {0}")]
    NotAvailable(String),
    #[error("{0}")]
    Failed(String),
}

/// A platform's authenticator.
pub trait Authenticator: Send + Sync {
    /// A short name for Settings ("Windows Hello or a security key").
    fn name(&self) -> &str;
    /// Make a credential. Blocks while the system dialog is open.
    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError>;
    /// Get an assertion. Blocks while the system dialog is open.
    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError>;
    /// Cancel the dialog that is open, if any.
    fn cancel(&self);
    /// What the backend noted about its last calls (which interface it
    /// used, why it fell back to another), for the app's log; taken once.
    /// Public facts only: no key material, no names beyond the app's own.
    fn take_notes(&self) -> Vec<String> {
        Vec::new()
    }
}

/// `webauthn.create` (a registration) or `webauthn.get` (an assertion).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ceremony {
    Create,
    Get,
}

impl Ceremony {
    pub fn type_name(self) -> &'static str {
        match self {
            Ceremony::Create => "webauthn.create",
            Ceremony::Get => "webauthn.get",
        }
    }
}

/// The client data the app sends with every request: the ceremony, the
/// challenge (base64url) and the app's own origin. The authenticator signs
/// its hash, so the challenge — what the person is approving — is bound
/// into the signature.
pub fn client_data(ceremony: Ceremony, challenge: &[u8; 32]) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "type": ceremony.type_name(),
        "challenge": crate::b64::encode(challenge),
        "origin": crate::ORIGIN,
        "crossOrigin": false,
    }))
    .expect("a JSON object serializes")
}
