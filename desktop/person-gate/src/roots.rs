//! The attestation roots a registration must chain to.
//!
//! Bundled public certificates, never fetched at run time. Adding a vendor
//! is a data change: its PEM file under `roots/` and one line in
//! [`BUNDLED`]. Intermediates a vendor publishes separately go in the same
//! list as [`Role::Intermediate`]: they help build a chain but never end
//! one, so they add no trust of their own.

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

/// The certificates registrations are checked against.
#[derive(Debug, Clone)]
pub struct Roots {
    anchors: Vec<Anchor>,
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
        Roots { anchors }
    }

    /// An empty list (nothing is trusted).
    pub fn none() -> Roots {
        Roots {
            anchors: Vec::new(),
        }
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
