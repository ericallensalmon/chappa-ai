//! The macOS backend: a Secure Enclave key the app creates, every
//! signature behind Touch ID (or the login password where a Mac has no
//! Touch ID).
//!
//! The key is P-256, made in the Secure Enclave with an access control of
//! private-key usage plus user presence, not stored in a keychain: the
//! credential id is the enclave's wrapped handle for it, which only this
//! Mac's enclave can use. User presence (Touch ID, or the login password
//! as its fallback) rather than "current biometry only": it works on every
//! Mac with a Secure Enclave, also without a Touch ID sensor, survives a
//! fingerprint being added, and the password fallback is a secret a
//! same-user program does not have. Each signature asks again: a fresh
//! authentication context per request, never reused.
//!
//! No attestation exists for such keys. A registration is accepted only
//! when [`LiveEnclaveCheck`] confirms, on this Mac, that the credential is
//! a key in this enclave and that it refuses to sign without a person (a
//! signing attempt with interaction forbidden must fail).
//!
//! Security keys on macOS: not offered here. The system's security-key
//! API (AuthenticationServices) needs an associated domain or a browser
//! entitlement, so a signed app with a provisioning profile; talking CTAP
//! over IOKit HID needs neither and can reuse [`crate::ctap`], but is not
//! done yet.

use std::ptr;
use std::sync::Mutex;

use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::error::CFError;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_foundation_sys::base::{kCFAllocatorDefault, CFRelease, CFTypeRef};
use core_foundation_sys::error::CFErrorRef;
use core_foundation_sys::string::CFStringRef;
use objc2::rc::Retained;
use objc2_foundation::NSString;
use objc2_local_authentication::LAContext;
use security_framework_sys::access_control::{
    kSecAccessControlPrivateKeyUsage, kSecAccessControlUserPresence,
    kSecAttrAccessibleWhenUnlockedThisDeviceOnly, SecAccessControlCreateWithFlags,
};
use security_framework_sys::base::SecKeyRef;
use security_framework_sys::item::{
    kSecAttrAccessControl, kSecAttrIsPermanent, kSecAttrKeyClass, kSecAttrKeyClassPrivate,
    kSecAttrKeySizeInBits, kSecAttrKeyType, kSecAttrKeyTypeECSECPrimeRandom, kSecAttrTokenID,
    kSecAttrTokenIDSecureEnclave, kSecPrivateKeyAttrs, kSecUseAuthenticationContext,
};
use security_framework_sys::key::{
    kSecKeyAlgorithmECDSASignatureMessageX962SHA256, SecKeyCopyAttributes,
    SecKeyCopyExternalRepresentation, SecKeyCopyPublicKey, SecKeyCreateRandomKey,
    SecKeyCreateSignature, SecKeyCreateWithData,
};

use crate::authenticator::{
    AssertRequest, Assertion, Attachment, AuthError, Authenticator, RegisterRequest, Registration,
};
use crate::roots::EnclaveCheck;
use crate::GateError;

/// The attribute that carries the enclave's wrapped key handle.
const TOKEN_OBJECT_ID: &str = "toid";
/// errSecUserCanceled, LAErrorUserCancel, LAErrorSystemCancel,
/// LAErrorAppCancel.
const CANCEL_CODES: [isize; 4] = [-128, -2, -4, -9];

/// An owned SecKeyRef.
struct Key(SecKeyRef);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { CFRelease(self.0 as CFTypeRef) }
    }
}

fn cfs(k: CFStringRef) -> CFType {
    // SAFETY: a framework constant, valid for the process.
    unsafe { CFString::wrap_under_get_rule(k) }.as_CFType()
}

/// Take a CFErrorRef out (owned) as (code, text).
fn take_error(err: CFErrorRef) -> (isize, String) {
    if err.is_null() {
        return (0, "unknown error".into());
    }
    // SAFETY: the API returned an owned error.
    let e = unsafe { CFError::wrap_under_create_rule(err) };
    (e.code(), e.description().to_string())
}

fn auth_error(what: &str, err: CFErrorRef) -> AuthError {
    let (code, text) = take_error(err);
    if CANCEL_CODES.contains(&code) {
        AuthError::Cancelled
    } else {
        AuthError::Failed(format!("{what}: {text} ({code})"))
    }
}

/// A fresh authentication context: with `reason` for the system sheet, or
/// with interaction forbidden (for the live check).
fn context(reason: Option<&str>) -> Retained<LAContext> {
    // SAFETY: plain Objective-C object creation and setters.
    unsafe {
        let ctx = LAContext::new();
        match reason {
            Some(r) => ctx.setLocalizedReason(&NSString::from_str(r)),
            None => ctx.setInteractionNotAllowed(true),
        }
        ctx
    }
}

fn context_cf(ctx: &LAContext) -> CFType {
    // SAFETY: an Objective-C object is a CFType (toll-free retain/release).
    unsafe { CFType::wrap_under_get_rule(ctx as *const LAContext as CFTypeRef) }
}

/// Create a new enclave key; returns its wrapped handle.
fn create_key() -> Result<Vec<u8>, AuthError> {
    let mut err: CFErrorRef = ptr::null_mut();
    // SAFETY: constants in, an owned access control or null out.
    let ac = unsafe {
        SecAccessControlCreateWithFlags(
            kCFAllocatorDefault,
            kSecAttrAccessibleWhenUnlockedThisDeviceOnly as CFTypeRef,
            kSecAccessControlPrivateKeyUsage | kSecAccessControlUserPresence,
            &mut err,
        )
    };
    if ac.is_null() {
        return Err(auth_error("access control", err));
    }
    // SAFETY: owned reference from the create call.
    let ac = unsafe { CFType::wrap_under_create_rule(ac as CFTypeRef) };
    let private = CFDictionary::from_CFType_pairs(&[
        (
            cfs(unsafe { kSecAttrIsPermanent }),
            CFBoolean::false_value().as_CFType(),
        ),
        (cfs(unsafe { kSecAttrAccessControl }), ac),
    ]);
    let params = CFDictionary::from_CFType_pairs(&[
        (
            cfs(unsafe { kSecAttrKeyType }),
            cfs(unsafe { kSecAttrKeyTypeECSECPrimeRandom }),
        ),
        (
            cfs(unsafe { kSecAttrKeySizeInBits }),
            CFNumber::from(256i32).as_CFType(),
        ),
        (
            cfs(unsafe { kSecAttrTokenID }),
            cfs(unsafe { kSecAttrTokenIDSecureEnclave }),
        ),
        (cfs(unsafe { kSecPrivateKeyAttrs }), private.as_CFType()),
    ]);
    // SAFETY: a valid dictionary; an owned key or null out.
    let key = unsafe { SecKeyCreateRandomKey(params.as_concrete_TypeRef(), &mut err) };
    if key.is_null() {
        return Err(AuthError::NotAvailable(format!(
            "this Mac could not make a Secure Enclave key: {}",
            take_error(err).1
        )));
    }
    let key = Key(key);
    // SAFETY: a valid key; an owned dictionary out.
    let attrs = unsafe { SecKeyCopyAttributes(key.0) };
    if attrs.is_null() {
        return Err(AuthError::Failed("the new key has no attributes".into()));
    }
    // SAFETY: owned reference from the copy call.
    let attrs: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_create_rule(attrs) };
    attrs
        .find(&CFString::new(TOKEN_OBJECT_ID))
        .and_then(|v| v.downcast::<CFData>())
        .map(|d| d.bytes().to_vec())
        .ok_or_else(|| AuthError::Failed("the new key has no enclave handle".into()))
}

/// The key behind a wrapped handle, used through `ctx`.
fn restore(handle: &[u8], ctx: &LAContext) -> Result<Key, String> {
    let blob = CFData::from_buffer(handle);
    let params = CFDictionary::from_CFType_pairs(&[
        (
            cfs(unsafe { kSecAttrKeyType }),
            cfs(unsafe { kSecAttrKeyTypeECSECPrimeRandom }),
        ),
        (
            cfs(unsafe { kSecAttrKeyClass }),
            cfs(unsafe { kSecAttrKeyClassPrivate }),
        ),
        (
            cfs(unsafe { kSecAttrTokenID }),
            cfs(unsafe { kSecAttrTokenIDSecureEnclave }),
        ),
        (CFString::new(TOKEN_OBJECT_ID).as_CFType(), blob.as_CFType()),
        (
            cfs(unsafe { kSecUseAuthenticationContext }),
            context_cf(ctx),
        ),
    ]);
    let mut err: CFErrorRef = ptr::null_mut();
    // SAFETY: valid data and dictionary; an owned key or null out.
    let key = unsafe {
        SecKeyCreateWithData(
            blob.as_concrete_TypeRef(),
            params.as_concrete_TypeRef(),
            &mut err,
        )
    };
    if key.is_null() {
        return Err(take_error(err).1);
    }
    Ok(Key(key))
}

/// The key's public point, `04 ‖ x ‖ y`.
fn public_point(key: &Key) -> Result<Vec<u8>, String> {
    // SAFETY: a valid key; an owned public key or null out.
    let public = unsafe { SecKeyCopyPublicKey(key.0) };
    if public.is_null() {
        return Err("no public key".into());
    }
    let public = Key(public);
    let mut err: CFErrorRef = ptr::null_mut();
    // SAFETY: a valid key; owned data or null out.
    let data = unsafe { SecKeyCopyExternalRepresentation(public.0, &mut err) };
    if data.is_null() {
        return Err(take_error(err).1);
    }
    // SAFETY: owned reference from the copy call.
    Ok(unsafe { CFData::wrap_under_create_rule(data) }
        .bytes()
        .to_vec())
}

/// A DER ECDSA P-256 / SHA-256 signature over `msg`.
fn sign(key: &Key, msg: &[u8]) -> Result<Vec<u8>, CFErrorRef> {
    let data = CFData::from_buffer(msg);
    let mut err: CFErrorRef = ptr::null_mut();
    // SAFETY: a valid key and data; owned data or null out.
    let sig = unsafe {
        SecKeyCreateSignature(
            key.0,
            kSecKeyAlgorithmECDSASignatureMessageX962SHA256,
            data.as_concrete_TypeRef(),
            &mut err,
        )
    };
    if sig.is_null() {
        return Err(err);
    }
    // SAFETY: owned reference from the create call.
    Ok(unsafe { CFData::wrap_under_create_rule(sig) }
        .bytes()
        .to_vec())
}

/// The live check of a Secure Enclave credential on this Mac.
pub struct LiveEnclaveCheck;

impl EnclaveCheck for LiveEnclaveCheck {
    fn check(&self, credential_id: &[u8], point: &[u8]) -> Result<(), GateError> {
        let ctx = context(None);
        let key = restore(credential_id, &ctx).map_err(|e| {
            GateError::refused(format!("the key is not in this Mac's Secure Enclave: {e}"))
        })?;
        let actual = public_point(&key).map_err(GateError::refused)?;
        if actual != point {
            return Err(GateError::refused(
                "the Secure Enclave key does not match the registered one",
            ));
        }
        match sign(&key, b"chappa-ai: does this key need a person?") {
            Ok(_) => Err(GateError::refused(
                "the Secure Enclave key signs without a person, so it proves nothing",
            )),
            Err(err) => {
                take_error(err);
                Ok(())
            }
        }
    }
}

/// The context of the request in progress, so `cancel` can end it.
struct Current(Option<Retained<LAContext>>);
// SAFETY: LAContext's `invalidate` is meant to be called from any thread
// to end an evaluation in progress; nothing else is called across threads.
unsafe impl Send for Current {}

/// Touch ID through a Secure Enclave key.
pub struct MacAuthenticator {
    current: Mutex<Current>,
}

impl Default for MacAuthenticator {
    fn default() -> Self {
        MacAuthenticator::new()
    }
}

impl MacAuthenticator {
    pub fn new() -> MacAuthenticator {
        MacAuthenticator {
            current: Mutex::new(Current(None)),
        }
    }

    fn begin(&self, reason: &str) -> Retained<LAContext> {
        let ctx = context(Some(reason));
        self.current.lock().unwrap_or_else(|e| e.into_inner()).0 = Some(ctx.clone());
        ctx
    }

    fn end(&self) {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).0 = None;
    }

    fn signer(&self, handle: &[u8], reason: &str) -> Result<Key, AuthError> {
        let ctx = self.begin(reason);
        restore(handle, &ctx).map_err(|e| {
            self.end();
            AuthError::Failed(format!("the Secure Enclave key cannot be used: {e}"))
        })
    }
}

impl Authenticator for MacAuthenticator {
    fn name(&self) -> &str {
        "Touch ID"
    }

    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError> {
        match req.attachment {
            Attachment::Any | Attachment::Platform => {}
            Attachment::CrossPlatform => {
                return Err(AuthError::NotAvailable(
                    "security keys are not supported on macOS yet: use Touch ID".into(),
                ))
            }
            Attachment::Passphrase => {
                return Err(AuthError::NotAvailable(
                    "a passphrase is not offered where Touch ID is".into(),
                ))
            }
        }
        let handle = create_key()?;
        let key = self.signer(&handle, "set up confirmation of protected actions")?;
        let result = public_point(&key)
            .map_err(AuthError::Failed)
            .and_then(|point| {
                crate::local::enclave_registration(&handle, &point, &req.client_data_json, |m| {
                    sign(&key, m).map_err(|e| auth_error("signing", e))
                })
            });
        self.end();
        result
    }

    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError> {
        let handle = req
            .allow
            .first()
            .ok_or_else(|| AuthError::Failed("no key may approve this".into()))?;
        let key = self.signer(handle, "approve a protected action")?;
        let result = crate::local::enclave_assertion(handle, &req.client_data_json, |m| {
            sign(&key, m).map_err(|e| auth_error("signing", e))
        });
        self.end();
        result
    }

    fn cancel(&self) {
        if let Some(ctx) = &self.current.lock().unwrap_or_else(|e| e.into_inner()).0 {
            // SAFETY: ends the context's evaluation; callable from any thread.
            unsafe { ctx.invalidate() };
        }
    }
}
