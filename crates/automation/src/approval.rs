//! What a person approves when they activate an automation: one document
//! of exactly the bytes the approval screen draws and the key signs over.
//!
//! The document holds the definition (in its canonical form, under
//! `automations.<id>`, so the diagram reads the document itself), the agent
//! tool each role resolves to, the agent tool each `tool` value names, and
//! every command the automation's script steps run. A change to any of
//! them is a different document with a different hash, so the approval no
//! longer counts: editing a prompt, mapping a role to another tool or
//! changing that tool's command line each ask again.
//!
//! Which tool a role resolves to is the app's knowledge, not this crate's:
//! the caller hands each one in as a JSON value (`null` when it resolves to
//! nothing, which the app refuses to approve). This crate only fixes the
//! shape, the bytes and the hash.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::canonical::{automation_json, canonical_text};
use crate::model::{Automation, StepKind};

/// The format tag of the document and of its hash. A change to what the
/// document means gets a new tag, so an old approval cannot match a new
/// meaning.
pub const APPROVAL_DOMAIN: &str = "chappa automation approval v1";

/// The value name a values row sets to launch another agent tool than the
/// role's.
pub const TOOL_VALUE: &str = "tool";

/// The bytes the person approves, and their hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Canonical JSON text (sorted keys, no whitespace).
    pub bytes: String,
    /// [`document_hash`] of `bytes`.
    pub hash: String,
}

/// The roles the automation's agent steps name.
pub fn roles_used(a: &Automation) -> BTreeSet<String> {
    a.steps
        .values()
        .filter(|s| s.kind == StepKind::Agent)
        .filter_map(|s| s.role.clone())
        .collect()
}

/// The agent tools values rows name with `tool` (as written).
pub fn tools_named(a: &Automation) -> BTreeSet<String> {
    a.steps
        .values()
        .flat_map(|s| s.values.iter())
        .filter_map(|r| r.set.get(TOOL_VALUE).cloned())
        .collect()
}

/// Every command a script step runs, as `(step, run)`, by step name.
pub fn commands(a: &Automation) -> Vec<(String, String)> {
    a.steps
        .iter()
        .filter(|(_, s)| s.kind == StepKind::Script)
        .filter_map(|(name, s)| s.run.clone().map(|r| (name.clone(), r)))
        .collect()
}

/// sha256 (lowercase hex) of [`APPROVAL_DOMAIN`], a NUL and `bytes`.
pub fn document_hash(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(APPROVAL_DOMAIN.as_bytes());
    h.update([0u8]);
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The document for automation `id`: `roles` maps every role of
/// [`roles_used`] to its resolved agent tool and `tools` every name of
/// [`tools_named`] to the agent tool it names (`null`: none). Entries for
/// roles or tools the automation does not use are left out, so an unused
/// mapping changes nothing.
pub fn document(
    id: &str,
    a: &Automation,
    roles: &BTreeMap<String, Json>,
    tools: &BTreeMap<String, Json>,
) -> Document {
    let pick = |used: BTreeSet<String>, from: &BTreeMap<String, Json>| -> Json {
        Json::Object(
            used.into_iter()
                .map(|k| {
                    let v = from.get(&k).cloned().unwrap_or(Json::Null);
                    (k, v)
                })
                .collect(),
        )
    };
    let mut automations = Map::new();
    automations.insert(id.to_owned(), automation_json(a));
    let cmds: Vec<Json> = commands(a)
        .into_iter()
        .map(|(step, run)| {
            let mut m = Map::new();
            m.insert("step".into(), Json::String(step));
            m.insert("run".into(), Json::String(run));
            Json::Object(m)
        })
        .collect();
    let mut m = Map::new();
    m.insert("format".into(), Json::String(APPROVAL_DOMAIN.to_owned()));
    m.insert("automations".into(), Json::Object(automations));
    m.insert("roles".into(), pick(roles_used(a), roles));
    m.insert("tools".into(), pick(tools_named(a), tools));
    m.insert("commands".into(), Json::Array(cmds));
    let bytes = canonical_text(&Json::Object(m));
    let hash = document_hash(bytes.as_bytes());
    Document { bytes, hash }
}
