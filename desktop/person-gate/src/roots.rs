//! The attestation roots a registration must chain to.
//!
//! Bundled public certificates, never fetched at run time. Adding a vendor
//! is a data change: its PEM file under `roots/` and one line in
//! [`BUNDLED`]. Intermediates a vendor publishes separately go in the same
//! list as [`Role::Intermediate`]: they help build a chain but never end
//! one, so they add no trust of their own.

use std::sync::Arc;

use x509_cert::der::{DecodePem, Encode};
use x509_cert::Certificate;

use crate::GateError;

/// Which attestation format a certificate may anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Security keys (`packed` attestation).
    SecurityKey,
    /// Platform TPMs (Windows Hello, `tpm` attestation).
    Tpm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A trust anchor: a chain that reaches it is accepted.
    Root,
    /// Only a link toward a root.
    Intermediate,
}

/// One bundled certificate: its family, its role, its file's text.
pub struct Bundled {
    pub family: Family,
    pub role: Role,
    pub pem: &'static str,
}

/// The bundled list.
pub const BUNDLED: &[Bundled] = &[
    Bundled {
        family: Family::SecurityKey,
        role: Role::Root,
        pem: include_str!("../roots/yubico-fido-ca-1.pem"),
    },
    Bundled {
        family: Family::SecurityKey,
        role: Role::Root,
        pem: include_str!("../roots/yubico-fido-ca-2.pem"),
    },
    Bundled {
        family: Family::SecurityKey,
        role: Role::Root,
        pem: include_str!("../roots/yubico-attestation-root-1.pem"),
    },
    Bundled {
        family: Family::SecurityKey,
        role: Role::Intermediate,
        pem: include_str!("../roots/yubico-intermediate-a-1.pem"),
    },
    Bundled {
        family: Family::SecurityKey,
        role: Role::Intermediate,
        pem: include_str!("../roots/yubico-intermediate-b-1.pem"),
    },
    Bundled {
        family: Family::SecurityKey,
        role: Role::Intermediate,
        pem: include_str!("../roots/yubico-fido-attestation-a-1.pem"),
    },
    Bundled {
        family: Family::SecurityKey,
        role: Role::Intermediate,
        pem: include_str!("../roots/yubico-fido-attestation-b-1.pem"),
    },
    Bundled {
        family: Family::SecurityKey,
        role: Role::Intermediate,
        pem: include_str!("../roots/yubico-fido-attestation-b2-1.pem"),
    },
    Bundled {
        family: Family::Tpm,
        role: Role::Root,
        pem: include_str!("../roots/microsoft-tpm-root-2014.pem"),
    },
];

/// A parsed certificate of the list.
#[derive(Debug, Clone)]
pub struct Anchor {
    pub family: Family,
    pub role: Role,
    pub cert: Certificate,
}

/// Confirms that a Secure Enclave credential is a key of this machine's
/// Secure Enclave that refuses to sign without a person. No attestation
/// exists for these keys, so this live check is what anchors them; only the
/// macOS backend can answer it.
pub trait EnclaveCheck: Send + Sync {
    fn check(&self, credential_id: &[u8], public_point: &[u8]) -> Result<(), GateError>;
}

/// Which credentials without a vendor chain this build accepts.
#[derive(Clone, Default)]
pub struct LocalPolicy {
    /// Secure Enclave keys, checked live on this machine (macOS).
    pub enclave: Option<Arc<dyn EnclaveCheck>>,
    /// `fido-u2f` attestation: security keys the app registers itself over
    /// U2F because CTAP2 would need the key's PIN (Linux). Still chained to
    /// the bundled roots.
    pub fido_u2f: bool,
    /// Windows Hello keys with self attestation only: an administrator's
    /// machine policy allows them (Windows does not prove these keys are
    /// in hardware). Set from that policy each time the gate is read, never
    /// by the app on its own; security keys are not affected.
    pub unattested_platform: bool,
}

impl std::fmt::Debug for LocalPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalPolicy")
            .field("enclave", &self.enclave.is_some())
            .field("fido_u2f", &self.fido_u2f)
            .field("unattested_platform", &self.unattested_platform)
            .finish()
    }
}

/// The certificates registrations are checked against, and the credentials
/// without a vendor chain this build accepts.
#[derive(Debug, Clone)]
pub struct Roots {
    anchors: Vec<Anchor>,
    local: LocalPolicy,
}

impl Roots {
    /// The bundled list: what every build of the app trusts.
    pub fn bundled() -> Roots {
        let anchors = BUNDLED
            .iter()
            .map(|b| Anchor {
                family: b.family,
                role: b.role,
                cert: Certificate::from_pem(b.pem.as_bytes())
                    .expect("a bundled attestation certificate parses"),
            })
            .collect();
        Roots {
            anchors,
            local: LocalPolicy::default(),
        }
    }

    /// What the app on this platform trusts: the bundled list, plus on
    /// Linux security keys registered over U2F, and on macOS a
    /// live-checked Secure Enclave key.
    pub fn for_this_platform() -> Roots {
        #[allow(unused_mut)]
        let mut roots = Roots::bundled();
        #[cfg(target_os = "linux")]
        {
            roots = roots.with_fido_u2f(true);
        }
        #[cfg(target_os = "macos")]
        {
            roots = roots.with_enclave(Arc::new(crate::macos::LiveEnclaveCheck));
        }
        roots
    }

    /// An empty list (nothing is trusted).
    pub fn none() -> Roots {
        Roots {
            anchors: Vec::new(),
            local: LocalPolicy::default(),
        }
    }

    /// Accept `fido-u2f` attestation (chained to the same roots) or not.
    pub fn with_fido_u2f(mut self, on: bool) -> Roots {
        self.local.fido_u2f = on;
        self
    }

    /// Accept Windows Hello keys with self attestation only, or not. Only
    /// an administrator's machine policy turns this on; the caller reads it
    /// fresh for every check.
    pub fn with_unattested_platform(mut self, on: bool) -> Roots {
        self.local.unattested_platform = on;
        self
    }

    /// Accept Secure Enclave keys that `check` confirms.
    pub fn with_enclave(mut self, check: Arc<dyn EnclaveCheck>) -> Roots {
        self.local.enclave = Some(check);
        self
    }

    pub fn local(&self) -> &LocalPolicy {
        &self.local
    }

    /// The list plus one more root, for tests: the software authenticator's
    /// test root goes in through the same list the bundled ones are in.
    #[cfg(feature = "soft-authenticator")]
    pub fn with_test_root(mut self, family: Family, der: &[u8]) -> Roots {
        use x509_cert::der::Decode;
        self.anchors.push(Anchor {
            family,
            role: Role::Root,
            cert: Certificate::from_der(der).expect("the test root parses"),
        });
        self
    }

    pub fn anchors(&self, family: Family) -> impl Iterator<Item = &Anchor> {
        self.anchors.iter().filter(move |a| a.family == family)
    }

    /// Every root's DER, for display and tests.
    pub fn root_ders(&self) -> Result<Vec<Vec<u8>>, GateError> {
        self.anchors
            .iter()
            .filter(|a| a.role == Role::Root)
            .map(|a| {
                a.cert
                    .to_der()
                    .map_err(|e| GateError::malformed("certificate", e.to_string()))
            })
            .collect()
    }
}
