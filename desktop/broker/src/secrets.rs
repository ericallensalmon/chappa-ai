//! Where service tokens are kept: the OS keychain (Windows Credential
//! Manager, macOS Keychain, the Secret Service on Linux).
//!
//! A token is kept under its service's name AND the origin of the base it
//! was set for, and read only for that pair. A project file that declares a
//! service of the same name with another base therefore never receives the
//! token: the lookup for its origin finds nothing.
//!
//! Tokens are write-only from the app's side: set, cleared, and read only
//! by the HTTP transport to put on one request. No route, command, log line
//! or audit entry carries one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use keyring_core::{CredentialStore, Entry, Error as KeyError};

/// The keychain service name entries are kept under.
pub const KEYCHAIN_SERVICE: &str = "chappa-ai credential broker";

/// The longest token accepted.
pub const MAX_TOKEN_BYTES: usize = 8 * 1024;

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn clear(&self, account: &str) -> Result<(), String>;
    /// A binary secret (a private key). Kept as bytes where the store can:
    /// Credential Manager holds at most 2560 bytes per entry and would keep
    /// text as UTF-16, which a key in text form would not fit.
    fn get_bytes(&self, account: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.get(account)?.and_then(|h| from_hex(&h)))
    }
    fn set_bytes(&self, account: &str, secret: &[u8]) -> Result<(), String> {
        self.set(account, &to_hex(secret))
    }
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(h: &str) -> Option<Vec<u8>> {
    if !h.len().is_multiple_of(2) {
        return None;
    }
    (0..h.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(h.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The keychain account a GitHub App's private key is kept under: the
/// service's name and the app's host, so a same-named service on another
/// host never signs with it.
pub fn app_key_account(service: &str, host: &str) -> String {
    format!("{service}@github-app:{host}")
}

/// The keychain account a token is kept under.
pub fn account(service: &str, origin: &str) -> String {
    format!("{service}@{origin}")
}

/// Check a token as entered: one line of visible text.
pub fn check_token(token: &str) -> Result<&str, String> {
    let t = token.trim();
    if t.is_empty() {
        return Err("the token is empty".to_owned());
    }
    if t.len() > MAX_TOKEN_BYTES {
        return Err("the token is too long".to_owned());
    }
    if t.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("a token is one word without spaces or line breaks".to_owned());
    }
    Ok(t)
}

/// The OS keychain.
///
/// Entries are where earlier builds put them, so a token set before an
/// update is still found: on Windows a generic credential named
/// `{account}.{service}` holding the account as its user name (text as
/// UTF-16, keys as raw bytes); on macOS a generic password in the login
/// keychain with the service and the account as its attributes; on Linux a
/// Secret Service item found by its `service` and `username` attributes in
/// any collection, new ones going to the default collection.
pub struct Keychain;

/// The keychain store, opened on first use. A failed open is not kept, so a
/// keychain that comes up after the app (a Secret Service started late) is
/// still found on the next call.
static STORE: Mutex<Option<Arc<CredentialStore>>> = Mutex::new(None);

/// Windows: the plain configuration. It names an entry `{account}.{service}`,
/// as earlier builds did; the configurable one defaults to another prefix
/// and divider and would find none of the tokens already kept.
#[cfg(windows)]
fn open_store() -> keyring_core::Result<Arc<CredentialStore>> {
    let s: Arc<CredentialStore> = windows_native_keyring_store::Store::new()?;
    Ok(s)
}

/// macOS: the login keychain.
#[cfg(target_os = "macos")]
fn open_store() -> keyring_core::Result<Arc<CredentialStore>> {
    let s: Arc<CredentialStore> = apple_native_keyring_store::keychain::Store::new()?;
    Ok(s)
}

/// Linux and the other Unixes: the Secret Service over the session bus,
/// with the secrets encrypted on the bus. A bus that accepts the connection
/// but never answers is given up on instead of hanging the caller.
#[cfg(all(unix, not(target_os = "macos")))]
fn open_store() -> keyring_core::Result<Arc<CredentialStore>> {
    let config = HashMap::from([("connect-timeout", "10")]);
    let s: Arc<CredentialStore> =
        dbus_secret_service_keyring_store::Store::new_with_configuration(&config)?;
    Ok(s)
}

#[cfg(not(any(windows, unix)))]
fn open_store() -> keyring_core::Result<Arc<CredentialStore>> {
    Err(KeyError::NotSupportedByStore(
        "this system has no keychain the app can use".to_owned(),
    ))
}

fn store() -> Result<Arc<CredentialStore>, String> {
    let mut kept = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = kept.as_ref() {
        return Ok(s.clone());
    }
    let s = open_store().map_err(|e| format!("the keychain is not available: {}", describe(&e)))?;
    *kept = Some(s.clone());
    Ok(s)
}

/// After a failure of the keychain itself (the bus went away), the next
/// call opens the store again.
fn note_failure(e: &KeyError) {
    if matches!(e, KeyError::PlatformFailure(_)) {
        *STORE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn entry(account: &str) -> Result<Entry, String> {
    Entry::new_in_store(&store()?, KEYCHAIN_SERVICE, account)
        .map_err(|e| format!("the keychain refused the entry: {}", describe(&e)))
}

/// A keychain error in words. Some errors carry the stored value (one that
/// is not text, one in an unexpected form); those words never include it,
/// so no error message, log line or reply can carry a token.
pub fn describe(e: &KeyError) -> String {
    match e {
        KeyError::NoEntry => "no entry".to_owned(),
        KeyError::PlatformFailure(p) => p.to_string(),
        KeyError::NoStorageAccess(p) => format!("the keychain is locked or refused access ({p})"),
        KeyError::BadEncoding(_) | KeyError::BadDataFormat(..) => {
            "the kept value is not in the expected form".to_owned()
        }
        KeyError::BadStoreFormat(_) => "the keychain's own data is malformed".to_owned(),
        KeyError::TooLong(what, max) => {
            format!("the {what} is longer than the keychain allows ({max})")
        }
        KeyError::Invalid(what, why) => format!("the {what} is not accepted: {why}"),
        KeyError::Ambiguous(found) => format!("{} keychain entries match", found.len()),
        KeyError::NoDefaultStore => "no keychain is set up".to_owned(),
        KeyError::NotSupportedByStore(why) => format!("not supported: {why}"),
        _ => "the keychain failed".to_owned(),
    }
}

impl SecretStore for Keychain {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match entry(account)?.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(KeyError::NoEntry) => Ok(None),
            Err(e) => {
                note_failure(&e);
                Err(format!("the keychain did not answer: {}", describe(&e)))
            }
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        entry(account)?.set_password(secret).map_err(|e| {
            note_failure(&e);
            format!("the keychain did not keep the token: {}", describe(&e))
        })
    }

    fn clear(&self, account: &str) -> Result<(), String> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(KeyError::NoEntry) => Ok(()),
            Err(e) => {
                note_failure(&e);
                Err(format!(
                    "the keychain did not clear the token: {}",
                    describe(&e)
                ))
            }
        }
    }

    fn get_bytes(&self, account: &str) -> Result<Option<Vec<u8>>, String> {
        match entry(account)?.get_secret() {
            Ok(b) => Ok(Some(b)),
            Err(KeyError::NoEntry) => Ok(None),
            Err(e) => {
                note_failure(&e);
                Err(format!("the keychain did not answer: {}", describe(&e)))
            }
        }
    }

    fn set_bytes(&self, account: &str, secret: &[u8]) -> Result<(), String> {
        entry(account)?.set_secret(secret).map_err(|e| {
            note_failure(&e);
            format!("the keychain did not keep the key: {}", describe(&e))
        })
    }
}

/// A store in memory, for tests and for machines without a keychain.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, String>>);

impl SecretStore for MemoryStore {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account)
            .cloned())
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(account.to_owned(), secret.to_owned());
        Ok(())
    }

    fn clear(&self, account: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keychain_error_never_carries_the_stored_value() {
        let kept = "kept-value-7f3a9c";
        let io = || -> keyring_core::error::PlatformError {
            Box::new(std::io::Error::other(format!("could not decode {kept}")))
        };
        for e in [
            KeyError::BadEncoding(kept.as_bytes().to_vec()),
            KeyError::BadDataFormat(kept.as_bytes().to_vec(), io()),
        ] {
            let words = describe(&e);
            assert!(!words.contains(kept), "{words}");
            assert!(!words.contains("7f3a9c"), "{words}");
            assert!(!words.is_empty());
        }
    }
}
