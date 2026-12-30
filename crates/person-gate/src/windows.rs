//! The Windows backend: the system WebAuthn API in `webauthn.dll`.
//!
//! The system draws the dialog (Windows Hello or "insert and touch your
//! security key") itself; the app only passes its own client data through
//! and copies the answer out. It decides nothing: every byte it returns is
//! checked by [`crate::verify`] before anything happens. The `unsafe` is
//! confined to building the request structures from buffers that outlive
//! the call and copying the answer before it is freed.

use std::sync::Mutex;

use windows_sys::core::{GUID, HRESULT};
use windows_sys::Win32::Foundation::{HWND, NTE_USER_CANCELLED};
use windows_sys::Win32::Networking::WindowsWebServices::*;

use crate::authenticator::{
    AssertRequest, Assertion, Attachment, AuthError, Authenticator, RegisterRequest, Registration,
};
use crate::verify::Verification;
use crate::{cose, RP_ID, RP_NAME};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The authenticator behind the app's window `hwnd` (the dialog is modal
/// to it).
pub struct WindowsAuthenticator {
    hwnd: isize,
    cancel: Mutex<Option<GUID>>,
}

impl WindowsAuthenticator {
    pub fn new(hwnd: isize) -> WindowsAuthenticator {
        WindowsAuthenticator {
            hwnd,
            cancel: Mutex::new(None),
        }
    }

    /// The API version this Windows offers (0 when it has none).
    pub fn api_version() -> u32 {
        // SAFETY: no arguments; returns a number.
        unsafe { WebAuthNGetApiVersionNumber() }
    }

    fn new_cancellation(&self) -> GUID {
        let mut id: GUID = unsafe { std::mem::zeroed() };
        // SAFETY: writes one GUID into `id`.
        let hr = unsafe { WebAuthNGetCancellationId(&mut id) };
        if hr == 0 {
            *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = Some(id);
        }
        id
    }

    fn done(&self) {
        *self.cancel.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn hwnd(&self) -> HWND {
        self.hwnd as HWND
    }
}

fn error(hr: HRESULT) -> AuthError {
    if hr == NTE_USER_CANCELLED {
        return AuthError::Cancelled;
    }
    // SAFETY: returns a static wide string owned by the system, or null.
    let name = unsafe { WebAuthNGetErrorName(hr) };
    let text = if name.is_null() {
        String::new()
    } else {
        let mut len = 0;
        // SAFETY: a null-terminated string the system owns.
        unsafe {
            while *name.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(name, len))
        }
    };
    AuthError::Failed(format!(
        "the system authenticator refused ({text}, 0x{hr:08x})"
    ))
}

/// Copy `len` bytes from `ptr` (null or empty gives nothing).
///
/// # Safety
/// `ptr` must point to `len` readable bytes when it is not null.
unsafe fn copy(ptr: *const u8, len: u32) -> Vec<u8> {
    if ptr.is_null() || len == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(ptr, len as usize).to_vec()
    }
}

fn credential_list(ids: &mut [Vec<u8>]) -> Vec<WEBAUTHN_CREDENTIAL> {
    ids.iter_mut()
        .map(|id| WEBAUTHN_CREDENTIAL {
            dwVersion: WEBAUTHN_CREDENTIAL_CURRENT_VERSION,
            cbId: id.len() as u32,
            pbId: id.as_mut_ptr(),
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
        })
        .collect()
}

impl Authenticator for WindowsAuthenticator {
    fn name(&self) -> &str {
        "Windows Hello or a security key"
    }

    fn register(&self, req: &RegisterRequest) -> Result<Registration, AuthError> {
        let rp_id = wide(RP_ID);
        let rp_name = wide(RP_NAME);
        let user_name = wide(&req.user_name);
        let mut user_id = req.user_id.clone();
        let mut client = req.client_data_json.clone();
        let mut exclude = req.exclude.clone();
        let mut exclude_list = credential_list(&mut exclude);
        let rp = WEBAUTHN_RP_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_RP_ENTITY_INFORMATION_CURRENT_VERSION,
            pwszId: rp_id.as_ptr(),
            pwszName: rp_name.as_ptr(),
            pwszIcon: std::ptr::null(),
        };
        let user = WEBAUTHN_USER_ENTITY_INFORMATION {
            dwVersion: WEBAUTHN_USER_ENTITY_INFORMATION_CURRENT_VERSION,
            cbId: user_id.len() as u32,
            pbId: user_id.as_mut_ptr(),
            pwszName: user_name.as_ptr(),
            pwszIcon: std::ptr::null(),
            pwszDisplayName: user_name.as_ptr(),
        };
        let mut params: Vec<WEBAUTHN_COSE_CREDENTIAL_PARAMETER> =
            [cose::ES256, cose::RS256, cose::EDDSA]
                .iter()
                .map(|&alg| WEBAUTHN_COSE_CREDENTIAL_PARAMETER {
                    dwVersion: WEBAUTHN_COSE_CREDENTIAL_PARAMETER_CURRENT_VERSION,
                    pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
                    lAlg: alg as i32,
                })
                .collect();
        let cose_params = WEBAUTHN_COSE_CREDENTIAL_PARAMETERS {
            cCredentialParameters: params.len() as u32,
            pCredentialParameters: params.as_mut_ptr(),
        };
        let client_data = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: client.len() as u32,
            pbClientDataJSON: client.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        let mut cancel = self.new_cancellation();
        let options = WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS {
            dwVersion: WEBAUTHN_AUTHENTICATOR_MAKE_CREDENTIAL_OPTIONS_VERSION_3,
            dwTimeoutMilliseconds: req.timeout_ms,
            CredentialList: WEBAUTHN_CREDENTIALS {
                cCredentials: exclude_list.len() as u32,
                pCredentials: exclude_list.as_mut_ptr(),
            },
            dwAuthenticatorAttachment: match req.attachment {
                Attachment::Any => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY,
                Attachment::Platform => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_PLATFORM,
                Attachment::CrossPlatform => WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM,
            },
            bRequireResidentKey: 0,
            // Preferred: a key with a PIN asks for it here, so the key is
            // registered as one that verifies and its security-change
            // approvals must carry the PIN; a key that cannot verify at all
            // still registers (it then approves with a touch).
            dwUserVerificationRequirement: WEBAUTHN_USER_VERIFICATION_REQUIREMENT_PREFERRED,
            dwAttestationConveyancePreference: WEBAUTHN_ATTESTATION_CONVEYANCE_PREFERENCE_DIRECT,
            pCancellationId: &mut cancel,
            ..Default::default()
        };
        let mut out: *mut WEBAUTHN_CREDENTIAL_ATTESTATION = std::ptr::null_mut();
        // SAFETY: every pointer in the structures points into a buffer
        // declared above that lives until after the call returns.
        let hr = unsafe {
            WebAuthNAuthenticatorMakeCredential(
                self.hwnd(),
                &rp,
                &user,
                &cose_params,
                &client_data,
                &options,
                &mut out,
            )
        };
        self.done();
        if hr != 0 || out.is_null() {
            return Err(error(hr));
        }
        // SAFETY: the system returned a valid structure; it is copied out
        // and then freed exactly once.
        let attestation_object = unsafe {
            let a = &*out;
            let bytes = copy(a.pbAttestationObject, a.cbAttestationObject);
            WebAuthNFreeCredentialAttestation(out);
            bytes
        };
        if attestation_object.is_empty() {
            return Err(AuthError::Failed(
                "the system returned no attestation object".into(),
            ));
        }
        Ok(Registration {
            attestation_object,
            client_data_json: req.client_data_json.clone(),
        })
    }

    fn assert(&self, req: &AssertRequest) -> Result<Assertion, AuthError> {
        let rp_id = wide(RP_ID);
        let mut client = req.client_data_json.clone();
        let mut allow = req.allow.clone();
        let mut allow_list = credential_list(&mut allow);
        let client_data = WEBAUTHN_CLIENT_DATA {
            dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
            cbClientDataJSON: client.len() as u32,
            pbClientDataJSON: client.as_mut_ptr(),
            pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
        };
        let mut cancel = self.new_cancellation();
        let options = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
            dwVersion: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_3,
            dwTimeoutMilliseconds: req.timeout_ms,
            CredentialList: WEBAUTHN_CREDENTIALS {
                cCredentials: allow_list.len() as u32,
                pCredentials: allow_list.as_mut_ptr(),
            },
            // Discouraged: a touch only, no PIN, for everyday approvals.
            // Required: the PIN (or the key's fingerprint) for security
            // changes. Windows Hello verifies either way.
            dwUserVerificationRequirement: match req.user_verification {
                Verification::Presence => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_DISCOURAGED,
                Verification::Required => WEBAUTHN_USER_VERIFICATION_REQUIREMENT_REQUIRED,
            },
            pCancellationId: &mut cancel,
            ..Default::default()
        };
        let mut out: *mut WEBAUTHN_ASSERTION = std::ptr::null_mut();
        // SAFETY: as in `register`.
        let hr = unsafe {
            WebAuthNAuthenticatorGetAssertion(
                self.hwnd(),
                rp_id.as_ptr(),
                &client_data,
                &options,
                &mut out,
            )
        };
        self.done();
        if hr != 0 || out.is_null() {
            return Err(error(hr));
        }
        // SAFETY: as in `register`.
        let assertion = unsafe {
            let a = &*out;
            let assertion = Assertion {
                credential_id: copy(a.Credential.pbId, a.Credential.cbId),
                authenticator_data: copy(a.pbAuthenticatorData, a.cbAuthenticatorData),
                client_data_json: req.client_data_json.clone(),
                signature: copy(a.pbSignature, a.cbSignature),
            };
            WebAuthNFreeAssertion(out);
            assertion
        };
        Ok(assertion)
    }

    fn cancel(&self) {
        let id = *self.cancel.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = id {
            // SAFETY: names an operation by the id the system gave us.
            unsafe {
                WebAuthNCancelCurrentOperation(&id);
            }
        }
    }
}
