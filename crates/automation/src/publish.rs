//! What a person turns on when they let an automation post without asking:
//! one document of exactly the bytes the key signs over.
//!
//! The document holds the automation's `publish` section (forge,
//! repository pattern, branch prefix, the write operations allowed), every
//! publishing step as it is defined (what it runs, its gate, its values:
//! the publish mode, who comments are addressed to), and the forge as the
//! app resolved it (the source and the endpoint and broker service each
//! allowed write goes through). A change to any of them is a different
//! document with a different hash, so the grant no longer counts and
//! posting waits for the person again.
//!
//! Which source the forge resolves to is the app's knowledge: the caller
//! hands it in as a JSON value. This crate only fixes the shape, the bytes
//! and the hash.

use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::canonical::{canonical_text, publish_json, step_json};
use crate::model::{publishing_builtin, Automation, Publish};

/// The format tag of the document and of its hash.
pub const AUTO_POST_DOMAIN: &str = "chappa automation auto-post v1";

/// The bytes the person approves, and their hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoPostDocument {
    /// Canonical JSON text (sorted keys, no whitespace).
    pub bytes: String,
    /// [`auto_post_hash`] of `bytes`.
    pub hash: String,
}

/// sha256 (lowercase hex) of [`AUTO_POST_DOMAIN`], a NUL and `bytes`.
pub fn auto_post_hash(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(AUTO_POST_DOMAIN.as_bytes());
    h.update([0u8]);
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The publishing steps of `a`, by name, each with the built-in it runs.
pub fn publishing_steps(a: &Automation) -> Vec<(&str, &'static str)> {
    a.steps
        .iter()
        .filter_map(|(name, st)| publishing_builtin(st).map(|b| (name.as_str(), b)))
        .collect()
}

/// The document for automation `id`, `None` when it has no `publish`
/// section (then nothing can be posted without asking). `forge` is the
/// forge as resolved now: the source and its allowed writes.
pub fn auto_post_document(id: &str, a: &Automation, forge: &Json) -> Option<AutoPostDocument> {
    let publish: &Publish = a.publish.as_ref()?;
    let steps: Map<String, Json> = a
        .steps
        .iter()
        .filter(|(_, st)| publishing_builtin(st).is_some())
        .map(|(name, st)| (name.clone(), step_json(st)))
        .collect();
    let mut m = Map::new();
    m.insert("format".into(), Json::String(AUTO_POST_DOMAIN.to_owned()));
    m.insert("automation".into(), Json::String(id.to_owned()));
    m.insert("publish".into(), publish_json(publish));
    m.insert("steps".into(), Json::Object(steps));
    m.insert("forge".into(), forge.clone());
    let bytes = canonical_text(&Json::Object(m));
    let hash = auto_post_hash(bytes.as_bytes());
    Some(AutoPostDocument { bytes, hash })
}
