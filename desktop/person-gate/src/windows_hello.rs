//! Windows Hello through Windows' own key API (`KeyCredentialManager`),
//! with the TPM's attestation of the key; WebAuthn (`webauthn.dll`) for
//! everything else.
//!
//! A Windows Hello registration first tries the key API: a new RSA key in
//! the TPM behind a Hello prompt, the TPM's attestation of it, then (only
//! when that attestation passes the same checks the gate applies later,
//! [`crate::keycred::examine`]) a second Hello prompt to sign the
//! registration's challenge with the new key. Where the key API has no
//! hardware proof to give (no TPM attestation on this machine, Hello not
//! set up, an attestation the checks refuse) the key is deleted again and
//! the registration goes through WebAuthn as before, whose answer the gate
//! checks in turn. While Windows has not yet got its attestation key
//! certified, the registration stops with
//! [`crate::keycred::STILL_PREPARING_MESSAGE`] instead.
//!
//! Approvals by a key-API credential sign the gate's challenge through
//! `RequestSignAsync`: a Hello prompt every time. When security keys are
//! allowed too and the person cancels that prompt, the WebAuthn dialog
//! follows for them.
//!
//! The key API's prompt has no owner window in a desktop app and can open
//! behind it, so while one is expected the system's credential dialog is
//! brought to the front (by its window class), as long as the request
//! lasts.
//!
//! Nothing here decides anything: every answer goes through
//! [`crate::verify`] before the app acts on it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::HSTRING;
use windows::Security::Credentials::{
    KeyCredential, KeyCredentialAttestationStatus, KeyCredentialCreationOption,
    KeyCredentialManager, KeyCredentialStatus,
};
use windows::Security::Cryptography::Core::CryptographicPublicKeyBlobType;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Storage::Streams::IBuffer;

use crate::authenticator::{
    AssertRequest, Assertion, Attachment, AuthError, Authenticator, RegisterRequest, Registration,
};
use crate::cose::PublicKey;
use crate::keycred;
use crate::roots::Roots;
use crate::windows::WindowsAuthenticator;

/// The window class of the system's credential dialog.
const DIALOG_CLASS: &str = "Credential Dialog Xaml Host";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Brings the system's credential dialog to the front while it lives:
/// every 100 ms until it first shows (up to 4 s), then every 500 ms (it can
/// come back for a retry), until dropped.
struct Foreground {
    stop: Arc<AtomicBool>,
}

impl Foreground {
    fn start() -> Foreground {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let _ = std::thread::Builder::new()
            .name("hello-dialog-front".into())
            .spawn(move || {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    FindWindowW, SetForegroundWindow,
                };
                let class = wide(DIALOG_CLASS);
                let mut seen = false;
                let mut waited = Duration::ZERO;
                while !flag.load(Ordering::SeqCst) {
                    // SAFETY: a null-terminated class name and no title.
                    let hwnd = unsafe { FindWindowW(class.as_ptr(), std::ptr::null()) };
                    if !hwnd.is_null() {
                        // SAFETY: a window handle the system just returned.
                        unsafe { SetForegroundWindow(hwnd) };
                        seen = true;
                    }
                    let step = if seen {
                        Duration::from_millis(500)
                    } else {
                        Duration::from_millis(100)
                    };
                    if !seen && waited > Duration::from_secs(4) {
                        return;
                    }
                    waited += step;
                    std::thread::sleep(step);
                }
            });
        Foreground { stop }
    }
}

impl Drop for Foreground {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn win_err(what: &str, e: windows::core::Error) -> AuthError {
    AuthError::Failed(format!("{what}: {} (0x{:08x})", e.message(), e.code().0))
}

/// An IBuffer's bytes.
fn bytes(buf: &IBuffer) -> Result<Vec<u8>, windows::core::Error> {
    let mut out = windows::core::Array::<u8>::new();
    CryptographicBuffer::CopyToByteArray(buf, &mut out)?;
    Ok(out.to_vec())
}

fn status_name(s: KeyCredentialStatus) -> String {
    match s {
        KeyCredentialStatus::Success => "Success".into(),
        KeyCredentialStatus::UnknownError => "UnknownError".into(),
        KeyCredentialStatus::NotFound => "NotFound".into(),
        KeyCredentialStatus::UserCanceled => "UserCanceled".into(),
        KeyCredentialStatus::UserPrefersPassword => "UserPrefersPassword".into(),
        KeyCredentialStatus::CredentialAlreadyExists => "CredentialAlreadyExists".into(),
        KeyCredentialStatus::SecurityDeviceLocked => "SecurityDeviceLocked".into(),
        other => format!("status {}", other.0),
    }
}

/// What the key API says about attesting a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttestationStatus {
    Success,
    UnknownError,
    NotSupported,
    TemporaryFailure,
    Other(i32),
}

impl std::fmt::Display for AttestationStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AttestationStatus::Other(n) => write!(f, "status {n}"),
            s => write!(f, "{s:?}"),
        }
    }
}

/// A key's attestation as the key API returns it.
#[derive(Debug, Clone)]
pub struct Attested {
    pub status: AttestationStatus,
    pub attestation: Vec<u8>,
    pub chain: Vec<u8>,
}

/// The key API's operations, each cancellable through [`KeyApi::cancel`].
#[derive(Default)]
pub struct KeyApi {
    cancel: Mutex<Option<Box<dyn Fn() + Send>>>,
    cancelled: AtomicBool,
}

impl KeyApi {
    /// Whether Windows Hello is set up for this user.
    pub fn is_supported(&self) -> bool {
        KeyCredentialManager::IsSupportedAsync()
            .and_then(|op| op.join())
            .unwrap_or(false)
    }

    fn track<T: windows::core::RuntimeType + 'static>(
        &self,
        op: &windows_future::IAsyncOperation<T>,
    ) {
        let op = op.clone();
        *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(move || {
            let _ = op.Cancel();
        }));
    }

    fn untrack(&self) {
        *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Start a new request: forget an earlier cancel.
    fn begin(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    fn was_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Cancel the request in progress.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(c) = &*self.cancel.lock().unwrap_or_else(|e| e.into_inner()) {
            c();
        }
    }

    fn join<T: windows::core::RuntimeType + 'static>(
        &self,
        what: &str,
        op: windows::core::Result<windows_future::IAsyncOperation<T>>,
    ) -> Result<T, AuthError> {
        let op = op.map_err(|e| win_err(what, e))?;
        self.track(&op);
        let _front = Foreground::start();
        let r = op.join();
        self.untrack();
        match r {
            Ok(v) => Ok(v),
            Err(_) if self.was_cancelled() => Err(AuthError::Cancelled),
            Err(e) => Err(win_err(what, e)),
        }
    }

    /// Make a new key named `name` (a Hello prompt).
    pub fn create(&self, name: &str) -> Result<KeyCredential, AuthError> {
        let r = self.join(
            "creating the Windows Hello key",
            KeyCredentialManager::RequestCreateAsync(
                &HSTRING::from(name),
                KeyCredentialCreationOption::ReplaceExisting,
            ),
        )?;
        match r.Status().map_err(|e| win_err("creating the key", e))? {
            KeyCredentialStatus::Success => r.Credential().map_err(|e| win_err("the new key", e)),
            KeyCredentialStatus::UserCanceled => Err(AuthError::Cancelled),
            s => Err(AuthError::NotAvailable(format!(
                "Windows Hello did not make a key ({})",
                status_name(s)
            ))),
        }
    }

    /// The key named `name`.
    pub fn open(&self, name: &str) -> Result<KeyCredential, AuthError> {
        let r = KeyCredentialManager::OpenAsync(&HSTRING::from(name))
            .and_then(|op| op.join())
            .map_err(|e| win_err("opening the Windows Hello key", e))?;
        match r.Status().map_err(|e| win_err("opening the key", e))? {
            KeyCredentialStatus::Success => r.Credential().map_err(|e| win_err("the key", e)),
            s => Err(AuthError::NotAvailable(format!(
                "the Windows Hello key is not here ({})",
                status_name(s)
            ))),
        }
    }

    /// Delete the key named `name` (best effort).
    pub fn delete(&self, name: &str) -> bool {
        KeyCredentialManager::DeleteAsync(&HSTRING::from(name))
            .and_then(|op| op.join())
            .is_ok()
    }

    /// The TPM's attestation of `key`.
    pub fn attestation(&self, key: &KeyCredential) -> Result<Attested, AuthError> {
        let r = key
            .GetAttestationAsync()
            .and_then(|op| op.join())
            .map_err(|e| win_err("attesting the key", e))?;
        let status = match r.Status().map_err(|e| win_err("the attestation", e))? {
            KeyCredentialAttestationStatus::Success => AttestationStatus::Success,
            KeyCredentialAttestationStatus::UnknownError => AttestationStatus::UnknownError,
            KeyCredentialAttestationStatus::NotSupported => AttestationStatus::NotSupported,
            KeyCredentialAttestationStatus::TemporaryFailure => AttestationStatus::TemporaryFailure,
            other => AttestationStatus::Other(other.0),
        };
        let (attestation, chain) = if status == AttestationStatus::Success {
            (
                r.AttestationBuffer()
                    .and_then(|b| bytes(&b))
                    .map_err(|e| win_err("the attestation buffer", e))?,
                r.CertificateChainBuffer()
                    .and_then(|b| bytes(&b))
                    .map_err(|e| win_err("the certificate chain buffer", e))?,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        Ok(Attested {
            status,
            attestation,
            chain,
        })
    }

    /// `key`'s public key as a SubjectPublicKeyInfo.
    pub fn public_key(&self, key: &KeyCredential) -> Result<Vec<u8>, AuthError> {
        key.RetrievePublicKeyWithBlobType(CryptographicPublicKeyBlobType::X509SubjectPublicKeyInfo)
            .and_then(|b| bytes(&b))
            .map_err(|e| win_err("the key's public key", e))
    }

    /// Sign `msg` with `key` (a Hello prompt): RSA PKCS #1 v1.5 over its
    /// SHA-256, as the key API signs.
    pub fn sign(&self, key: &KeyCredential, msg: &[u8]) -> Result<Vec<u8>, AuthError> {
        let buf = CryptographicBuffer::CreateFromByteArray(msg)
            .map_err(|e| win_err("the data to sign", e))?;
        let r = self.join(
            "signing with the Windows Hello key",
            key.RequestSignAsync(&buf),
        )?;
        match r.Status().map_err(|e| win_err("signing", e))? {
            KeyCredentialStatus::Success => r
                .Result()
                .and_then(|b| bytes(&b))
                .map_err(|e| win_err("the signature", e)),
            KeyCredentialStatus::UserCanceled => Err(AuthError::Cancelled),
            s => Err(AuthError::Failed(format!(
                "Windows Hello did not sign ({})",
                status_name(s)
            ))),
        }
    }
}

/// Why the key API did not register a key: give up, or try WebAuthn.
enum Miss {
    Stop(AuthError),
    Fallback(String),
}

/// Windows' authenticators: Windows Hello through the key API where it can
/// prove the key is in the TPM, WebAuthn for security keys and otherwise.
pub struct HelloAuthenticator {
    webauthn: WindowsAuthenticator,
    keys: KeyApi,
    notes: Mutex<Vec<String>>,
}

impl HelloAuthenticator {
    /// Behind the app's window `hwnd` (the WebAuthn dialog is modal to it).
    pub fn new(hwnd: isize) -> HelloAuthenticator {
        HelloAuthenticator {
            webauthn: WindowsAuthenticator::new(hwnd),
            keys: KeyApi::default(),
            notes: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, n: impl Into<String>) {
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(n.into());
    }

    fn register_key(&self, req: &RegisterRequest) -> Result<Registration, Miss> {
        if !self.keys.is_supported() {
            return Err(Miss::Fallback(
                "Windows Hello is not set up for this user".into(),
            ));
        }
        let name = keycred::new_credential_name()
            .map_err(|e| Miss::Stop(AuthError::Failed(e.to_string())))?;
        let key = match self.keys.create(&name) {
            Ok(k) => k,
            Err(AuthError::Cancelled) => return Err(Miss::Stop(AuthError::Cancelled)),
            Err(e) => return Err(Miss::Fallback(e.to_string())),
        };
        let result = self.attested_registration(&name, &key, req);
        if result.is_err() {
            self.keys.delete(&name);
        }
        result
    }

    fn attested_registration(
        &self,
        name: &str,
        key: &KeyCredential,
        req: &RegisterRequest,
    ) -> Result<Registration, Miss> {
        let att = self
            .keys
            .attestation(key)
            .map_err(|e| Miss::Fallback(e.to_string()))?;
        self.note(format!(
            "key API attestation status {}, {} + {} bytes",
            att.status,
            att.attestation.len(),
            att.chain.len()
        ));
        match att.status {
            AttestationStatus::Success => {}
            AttestationStatus::TemporaryFailure => {
                return Err(Miss::Stop(AuthError::Failed(
                    keycred::STILL_PREPARING_MESSAGE.into(),
                )))
            }
            s => return Err(Miss::Fallback(format!("no TPM attestation ({s})"))),
        }
        let spki = self
            .keys
            .public_key(key)
            .map_err(|e| Miss::Fallback(e.to_string()))?;
        let cose = keycred::cose_from_spki(&spki).map_err(|e| Miss::Fallback(e.to_string()))?;
        let public =
            PublicKey::from_cose_bytes(&cose).map_err(|e| Miss::Fallback(e.to_string()))?;
        // Only ask for the second prompt once the proof holds: the gate
        // checks it again, but a person should not sign for a key that
        // cannot count.
        let report = keycred::examine(
            &att.attestation,
            &att.chain,
            &public,
            &Roots::for_this_platform(),
            Some(crate::now_secs()),
        );
        if !report.passed() {
            let (check, why) = report.failure().unwrap_or(("attestation", "incomplete"));
            return Err(Miss::Fallback(format!(
                "the TPM attestation fails the {check} check: {why}"
            )));
        }
        keycred::registration(
            name.as_bytes(),
            &cose,
            &att.attestation,
            &att.chain,
            &req.client_data_json,
            |m| self.keys.sign(key, m),
        )
        .map_err(Miss::Stop)
    }
}

impl Authenticator for HelloAuthenticator {
    fn name(&self) -> &str {
        "Windows Hello or a security key"
    }

    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError> {
        self.keys.begin();
        if req.attachment != Attachment::Platform {
            return self.webauthn.register(req);
        }
        match self.register_key(req) {
            Ok(reg) => {
                self.note("registered a Windows Hello key through the key API");
                Ok(reg)
            }
            Err(Miss::Stop(e)) => Err(e),
            Err(Miss::Fallback(why)) => {
                self.note(format!(
                    "Windows Hello through the key API is not available ({why}); using WebAuthn"
                ));
                self.webauthn.register(req)
            }
        }
    }

    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError> {
        self.keys.begin();
        let (mine, others): (Vec<Vec<u8>>, Vec<Vec<u8>>) = req
            .allow
            .iter()
            .cloned()
            .partition(|id| keycred::is_key_credential_id(id));
        let rest = || {
            self.webauthn.assert(&AssertRequest {
                client_data_json: req.client_data_json.clone(),
                allow: others.clone(),
                timeout_ms: req.timeout_ms,
                user_verification: req.user_verification,
            })
        };
        for id in &mine {
            let Ok(name) = std::str::from_utf8(id) else {
                continue;
            };
            let key = match self.keys.open(name) {
                Ok(k) => k,
                Err(e) => {
                    self.note(format!("a registered Windows Hello key: {e}"));
                    continue;
                }
            };
            match keycred::assertion(id, &req.client_data_json, |m| self.keys.sign(&key, m)) {
                Err(AuthError::Cancelled) if !others.is_empty() && !self.keys.was_cancelled() => {
                    self.note("Windows Hello cancelled; asking for a security key");
                    return rest();
                }
                r => return r,
            }
        }
        if others.is_empty() {
            return Err(AuthError::NotAvailable(
                "the registered Windows Hello key is not on this computer".into(),
            ));
        }
        rest()
    }

    fn cancel(&self) {
        self.keys.cancel();
        self.webauthn.cancel();
    }

    fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *self.notes.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Run the key API's flow on this machine and say what came back: the
/// status, the sizes, every parsed field and check, the verdict. Public
/// values only (certificate subjects, sizes, algorithms). The test key is
/// deleted afterwards unless `keep`; `save` writes the raw buffers (and
/// the key's public key) as JSON to a file the person names, for a test
/// fixture. `sign`: also sign a test message with the key (a second Hello
/// prompt) and check that signature against the key.
pub fn diagnose(keep: bool, sign: bool, save: Option<&std::path::Path>) -> (bool, String) {
    use std::fmt::Write;
    let api = KeyApi::default();
    let mut out = String::new();
    let supported = api.is_supported();
    let _ = writeln!(out, "Windows Hello key API available: {supported}");
    if !supported {
        let _ = writeln!(out, "verdict: Windows Hello is not set up for this user");
        return (false, out);
    }
    let name = match keycred::new_credential_name() {
        Ok(n) => n,
        Err(e) => return (false, format!("{out}no random name: {e}\n")),
    };
    let _ = writeln!(out, "creating a test key (a Windows Hello prompt follows)");
    let key = match api.create(&name) {
        Ok(k) => k,
        Err(e) => {
            let _ = writeln!(out, "verdict: no key was made: {e}");
            return (false, out);
        }
    };
    let ok = diagnose_key(&api, &key, sign, save, &mut out);
    if keep {
        let _ = writeln!(out, "the test key {name} was kept (as asked)");
    } else {
        let deleted = api.delete(&name);
        let _ = writeln!(
            out,
            "the test key was {}",
            if deleted { "deleted" } else { "NOT deleted" }
        );
    }
    (ok, out)
}

fn diagnose_key(
    api: &KeyApi,
    key: &KeyCredential,
    sign: bool,
    save: Option<&std::path::Path>,
    out: &mut String,
) -> bool {
    use std::fmt::Write;
    let att = match api.attestation(key) {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(out, "verdict: no attestation: {e}");
            return false;
        }
    };
    let _ = writeln!(out, "attestation status: {}", att.status);
    let spki = api.public_key(key);
    let public = spki
        .as_ref()
        .map_err(|e| e.to_string())
        .and_then(|s| keycred::cose_from_spki(s).map_err(|e| e.to_string()))
        .and_then(|c| PublicKey::from_cose_bytes(&c).map_err(|e| e.to_string()));
    match &public {
        Ok(p) => {
            let kind = match p {
                PublicKey::Rs256 { n, .. } => {
                    format!("RSA-{}", crate::cose::strip_zeros(n).len() * 8)
                }
                PublicKey::Es256 { .. } => "P-256".into(),
                PublicKey::EdDsa { .. } => "Ed25519".into(),
            };
            let _ = writeln!(out, "credential public key: {kind}");
        }
        Err(e) => {
            let _ = writeln!(out, "credential public key: unreadable: {e}");
        }
    }
    if let Some(path) = save {
        let json = serde_json::json!({
            "status": att.status.to_string(),
            "attestation": crate::b64::encode(&att.attestation),
            "certificateChain": crate::b64::encode(&att.chain),
            "publicKey": spki.as_ref().map(|s| crate::b64::encode(s)).unwrap_or_default(),
        });
        match std::fs::write(path, serde_json::to_vec_pretty(&json).unwrap_or_default()) {
            Ok(()) => {
                let _ = writeln!(out, "raw buffers written to {}", path.display());
            }
            Err(e) => {
                let _ = writeln!(out, "could not write {}: {e}", path.display());
            }
        }
    }
    match att.status {
        AttestationStatus::Success => {}
        AttestationStatus::TemporaryFailure => {
            let _ = writeln!(out, "verdict: {}", keycred::STILL_PREPARING_MESSAGE);
            return false;
        }
        s => {
            let _ = writeln!(
                out,
                "verdict: no TPM attestation ({s}); the app falls back to WebAuthn"
            );
            return false;
        }
    }
    let Ok(public) = public else {
        let _ = writeln!(out, "verdict: refused (no usable public key)");
        return false;
    };
    let report = keycred::examine(
        &att.attestation,
        &att.chain,
        &public,
        &Roots::for_this_platform(),
        Some(crate::now_secs()),
    );
    let _ = writeln!(out, "attestation checks:\n{report}");
    let mut ok = report.passed();
    if sign {
        let msg = b"chappa-ai: Windows Hello key diagnosis";
        let _ = writeln!(
            out,
            "signing a test message (a second Windows Hello prompt follows)"
        );
        match api.sign(key, msg) {
            Ok(sig) => match public.verify(msg, &sig) {
                Ok(()) => {
                    let _ = writeln!(out, "test signature: {} bytes, verifies", sig.len());
                }
                Err(e) => {
                    ok = false;
                    let _ = writeln!(
                        out,
                        "test signature: {} bytes, does NOT verify: {e}",
                        sig.len()
                    );
                }
            },
            Err(e) => {
                ok = false;
                let _ = writeln!(out, "test signature: none: {e}");
            }
        }
    }
    let _ = writeln!(
        out,
        "overall: {}",
        if ok {
            "the app would register this Windows Hello key as a hardware key"
        } else {
            "the app would not register this key through the key API"
        }
    );
    ok
}
