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
use std::sync::Mutex;

/// The keychain service name entries are kept under.
pub const KEYCHAIN_SERVICE: &str = "chappa-ai credential broker";

/// The longest token accepted.
pub const MAX_TOKEN_BYTES: usize = 8 * 1024;

pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn clear(&self, account: &str) -> Result<(), String>;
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
pub struct Keychain;

impl SecretStore for Keychain {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("the keychain did not answer: {e}")),
        }
    }

    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(|e| e.to_string())?;
        entry
            .set_password(secret)
            .map_err(|e| format!("the keychain did not keep the token: {e}"))
    }

    fn clear(&self, account: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("the keychain did not clear the token: {e}")),
        }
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
