//! Automatic posting per automation: off by default, turned on only with
//! the security key, and bound to exactly what it lets the automation do.
//!
//! An automation's publishing steps leave drafts; by default each post and
//! each push waits for the person's click. The person may let one
//! automation post on its own. What they approve is one document
//! ([`automation::publish`]): the automation's `publish` section (forge,
//! repository pattern, branch prefix, allowed writes), every publishing
//! step as defined (its mode, who comments are addressed to, its gate),
//! and the forge as the app resolves it now (the source and the endpoint
//! and broker service of each allowed write).
//!
//! - **Kept twice**, as an automation's approval is: the plain record
//!   `auto-post.json` in the automation store (`{id: {hash, bytes}}`) and,
//!   while the gate is on, the key's signed grant
//!   ([`ActionKind::AutomationAutoPost`], target `automation <id>`, over the
//!   document's hash). It counts only when the document built from the
//!   automation and the forge as they are now has the recorded hash and the
//!   gate holds a grant for exactly that hash. Editing any bound field, or
//!   the forge's source moving a write to another endpoint or broker
//!   service, makes a new document: posting waits for the person again
//!   until they turn it on again. A record edited by hand has no signature
//!   and counts for nothing.
//! - **Turning it on** names the hash the screen showed; the document is
//!   built again before the key is asked and once more after.
//! - **Turning it off** needs nothing.
//! - **Using it**: [`AutoPostStore::proof`] checks it for one automation
//!   run and hands out the proof the forge write gate takes
//!   ([`AutoPostProof`]). Nothing else makes one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use automation::model::{Automation, Publish, WRITE_PUSH};
use automation::publish::{auto_post_document, AutoPostDocument};
use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::automation_approval::{Gate, InstalledGate};
use crate::sources::writes::{AutoPostProof, WriteOp, Writes};
use crate::touch_gate::Action;

/// The plain records, in the automation store.
pub const FILE: &str = "auto-post.json";

/// The gate target a grant is kept under (its kind tells it from the
/// automation's approval).
pub fn target(id: &str) -> String {
    format!("automation {id}")
}

fn not_approved(why: String) -> String {
    format!("automatic posting is turned on only for an automation approved with the security key as it is now: {why}")
}

const CHANGED: &str =
    "what automatic posting would cover changed since this page was shown; look at it again";

/// One trusted source a forge name resolves to, and what it declares.
#[derive(Debug, Clone)]
pub struct ForgeSource {
    /// The source's registry id.
    pub id: String,
    /// The id its manifest gives itself.
    pub manifest_id: String,
    pub writes: Writes,
    /// The broker services its trusted launch declares.
    pub services: Vec<String>,
}

/// The forge part of the document: the one source `publish.forge` names
/// and, for each forge write the section allows, the endpoint and broker
/// service it goes through. Refused while the name resolves to no trusted
/// source or to several, or while an allowed write is not declared through
/// a broker service the source declares.
pub fn forge_json(publish: &Publish, sources: &[ForgeSource]) -> Result<Value, String> {
    let mine: Vec<&ForgeSource> = sources
        .iter()
        .filter(|s| s.manifest_id == publish.forge)
        .collect();
    let source = match mine.as_slice() {
        [one] => *one,
        [] => {
            return Err(format!(
                "no trusted source is `{}`; add and trust it first",
                publish.forge
            ))
        }
        _ => {
            return Err(format!(
                "more than one trusted source is `{}`, so it is not clear which one posts",
                publish.forge
            ))
        }
    };
    let mut writes = Vec::new();
    for w in &publish.writes {
        if w == WRITE_PUSH {
            continue;
        }
        let Some(op) = WriteOp::parse(w) else {
            return Err(format!("`{w}` is not a forge write"));
        };
        let endpoint = source
            .writes
            .find(op)
            .ok_or_else(|| format!("`{}` declares no `{w}` write", publish.forge))?;
        let service = endpoint
            .service
            .as_deref()
            .filter(|s| source.services.iter().any(|d| d == s))
            .ok_or_else(|| {
                format!(
                    "`{}`'s `{w}` write does not go through a broker service it declares",
                    publish.forge
                )
            })?;
        writes.push(json!({
            "op": op.as_str(),
            "path": endpoint.path.path(),
            "service": service,
        }));
    }
    Ok(json!({ "source": publish.forge, "writes": writes }))
}

/// The document automatic posting of automation `id` would cover now, or
/// why there is none.
pub fn document(
    id: &str,
    a: &Automation,
    sources: &[ForgeSource],
) -> Result<AutoPostDocument, String> {
    let publish = a
        .publish
        .as_ref()
        .ok_or("the automation has no `publish` section, so everything it posts waits for you")?;
    let forge = forge_json(publish, sources)?;
    auto_post_document(id, a, &forge)
        .ok_or_else(|| "the automation has no `publish` section".into())
}

/// One record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub hash: String,
    /// The approved document.
    pub bytes: String,
}

/// The records and the questions asked of them.
#[derive(Debug, Clone)]
pub struct AutoPostStore {
    dir: PathBuf,
}

impl AutoPostStore {
    /// Over the automation store's folder.
    pub fn new(dir: PathBuf) -> AutoPostStore {
        AutoPostStore { dir }
    }

    /// The installed automation store's.
    pub fn app() -> Result<AutoPostStore, String> {
        Ok(AutoPostStore::new(
            crate::automation_approval::store()?.dir().to_path_buf(),
        ))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn records(&self) -> BTreeMap<String, Record> {
        std::fs::read_to_string(self.dir.join(FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn write_record(&self, id: &str, record: Option<Record>) -> Result<(), String> {
        let mut all = self.records();
        match record {
            Some(r) => all.insert(id.to_owned(), r),
            None => all.remove(id),
        };
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        project_model::atomic::write_json_atomic(&self.dir.join(FILE), &all)
    }

    /// Whether automatic posting of `id` stands for exactly `doc`.
    pub fn stands(&self, id: &str, doc: &AutoPostDocument, gate: &dyn Gate) -> bool {
        self.records().get(id).is_some_and(|r| {
            r.hash == doc.hash
                && r.bytes == doc.bytes
                && gate.granted(ActionKind::AutomationAutoPost, &target(id), &doc.hash)
        })
    }

    /// Whether automatic posting of `id` was turned on for some document,
    /// whether or not it still stands.
    pub fn was_on(&self, id: &str) -> bool {
        self.records().contains_key(id)
    }

    /// Turn automatic posting of `id` on over the document whose hash is
    /// `shown`, with the security key. Only for an automation whose
    /// definition is approved with the key as it is now (`approved`, the
    /// same check the engine makes before every visit): it is asked before
    /// the key and again after. The document is built again (`current`)
    /// before the key is asked and once more after; a change at either
    /// point refuses.
    pub fn turn_on(
        &self,
        id: &str,
        shown: &str,
        current: &dyn Fn() -> Result<AutoPostDocument, String>,
        approved: &dyn Fn() -> Result<(), String>,
        gate: &dyn Gate,
    ) -> Result<(), String> {
        approved().map_err(not_approved)?;
        let doc = current()?;
        if doc.hash != shown {
            return Err(CHANGED.to_owned());
        }
        gate.require(&Action {
            kind: ActionKind::AutomationAutoPost,
            target: &target(id),
            content_hash: &doc.hash,
            description: &description(id, &doc),
        })?;
        approved().map_err(not_approved)?;
        let again = current()?;
        if again.hash != shown {
            return Err(CHANGED.to_owned());
        }
        let old = self.records().remove(id);
        self.write_record(
            id,
            Some(Record {
                hash: again.hash.clone(),
                bytes: again.bytes,
            }),
        )?;
        // What it covered before is taken back: going back to it asks again.
        if let Some(old) = old.filter(|o| o.hash != again.hash) {
            gate.forget(ActionKind::AutomationAutoPost, &target(id), &old.hash);
        }
        Ok(())
    }

    /// Turn automatic posting of `id` off. Needs nothing: it only makes
    /// posting wait for the person.
    pub fn turn_off(&self, id: &str, gate: &dyn Gate) -> Result<(), String> {
        if let Some(old) = self.records().remove(id) {
            gate.forget(ActionKind::AutomationAutoPost, &target(id), &old.hash);
        }
        self.write_record(id, None)
    }

    /// The proof that automatic posting stands for automation run `run` of
    /// automation `id` (whose definition is `a`) with the forge as `sources`
    /// show it now, or why it does not.
    pub fn proof(
        &self,
        run: &str,
        id: &str,
        a: &Automation,
        sources: &[ForgeSource],
        gate: &dyn Gate,
    ) -> Result<AutoPostProof, String> {
        if !self.was_on(id) {
            return Err("automatic posting is off for this automation".into());
        }
        let doc = document(id, a, sources)?;
        if !self.stands(id, &doc, gate) {
            return Err(
                "automatic posting no longer covers this automation as it is (its publishing, forge, repositories, branch prefix or writes changed); turn it on again with the security key"
                    .into(),
            );
        }
        let publish = a.publish.as_ref().expect("a document implies a section");
        let ops: Vec<WriteOp> = publish
            .writes
            .iter()
            .filter_map(|w| WriteOp::parse(w.as_str()))
            .collect();
        Ok(AutoPostProof::checked(
            run,
            id,
            &publish.forge,
            &publish.repos,
            &publish.branch_prefix,
            ops,
            publish.writes.iter().any(|w| w == WRITE_PUSH),
            &doc.hash,
        ))
    }
}

/// What the key is asked to approve, in words. Text from the definition is
/// made visible character for character.
pub fn description(id: &str, doc: &AutoPostDocument) -> String {
    let part = crate::touch_gate::prompt_part;
    let v: Value = serde_json::from_str(&doc.bytes).unwrap_or(Value::Null);
    let p = &v["publish"];
    let writes: Vec<String> = p["writes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(part)
        .collect();
    format!(
        "Let automation {} post without asking: {} on {} under branch prefix {} through {}",
        part(id),
        writes.join(", "),
        part(p["repos"].as_str().unwrap_or("")),
        part(p["branch_prefix"].as_str().unwrap_or("(none)")),
        part(p["forge"].as_str().unwrap_or("")),
    )
}

// ---- the window's commands -----------------------------------------------------------

/// The automatic-posting part of an automation's page.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoPostDto {
    pub id: String,
    /// Automatic posting stands for the document shown.
    pub on: bool,
    /// It was turned on for an earlier document, which no longer matches.
    pub changed: bool,
    /// The document turning it on would cover, and its hash; `None` with a
    /// `problem` when it cannot be turned on.
    pub shown: Option<crate::automation_approval::ShownDto>,
    pub problem: Option<String>,
}

/// The trusted sources, as forge names resolve.
pub fn app_sources(sources: &crate::sources::Sources) -> Vec<ForgeSource> {
    sources
        .trusted_infos()
        .into_iter()
        .filter_map(|info| {
            let (writes, services) = sources.write_target(&info.id).ok()?;
            Some(ForgeSource {
                id: info.id,
                manifest_id: info.manifest_id,
                writes,
                services,
            })
        })
        .collect()
}

fn stored(id: &str) -> Result<Automation, String> {
    let found = crate::automation_approval::store()?
        .automations()
        .into_iter()
        .find(|(i, _)| i == id);
    found
        .map(|(_, a)| a)
        .ok_or_else(|| format!("no automation `{id}` in the store"))
}

/// How automatic posting of automation `id` stands, and what turning it
/// on would cover.
pub fn state(
    store: &AutoPostStore,
    id: &str,
    a: &Automation,
    sources: &[ForgeSource],
    gate: &dyn Gate,
) -> AutoPostDto {
    match document(id, a, sources) {
        Ok(doc) => {
            let on = store.stands(id, &doc, gate);
            AutoPostDto {
                id: id.to_owned(),
                on,
                changed: !on && store.was_on(id),
                shown: Some(crate::automation_approval::ShownDto {
                    bytes: doc.bytes,
                    hash: doc.hash,
                }),
                problem: None,
            }
        }
        Err(problem) => AutoPostDto {
            id: id.to_owned(),
            on: false,
            changed: store.was_on(id),
            shown: None,
            problem: Some(problem),
        },
    }
}

#[tauri::command]
pub fn automation_auto_post(
    window: tauri::Window,
    sources: tauri::State<'_, crate::sources::Sources>,
    id: String,
) -> Result<AutoPostDto, String> {
    crate::sources::main_window_only(&window)?;
    let a = stored(&id)?;
    Ok(state(
        &AutoPostStore::app()?,
        &id,
        &a,
        &app_sources(&sources),
        &InstalledGate,
    ))
}

/// Turn automatic posting of `id` on over the document whose hash is
/// `hash`. Gated: the first answer is the gate's "touch required" for
/// exactly that document; the window has the person approve it, then asks
/// again.
#[tauri::command]
pub async fn automation_auto_post_on(
    window: tauri::Window,
    sources: tauri::State<'_, crate::sources::Sources>,
    tools: tauri::State<'_, crate::agent_tools::AgentToolsState>,
    id: String,
    hash: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let sources = sources.inner().clone();
    let tools = tools.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let current = || document(&id, &stored(&id)?, &app_sources(&sources));
        let approved = || crate::automation_approval::approved(&id, &tools).map(|_| ());
        let r = AutoPostStore::app()?.turn_on(&id, &hash, &current, &approved, &InstalledGate);
        if r.is_ok() {
            crate::automation_approval::notify_changed();
        }
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Turn automatic posting of `id` off.
#[tauri::command]
pub fn automation_auto_post_off(window: tauri::Window, id: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    AutoPostStore::app()?.turn_off(&id, &InstalledGate)?;
    crate::automation_approval::notify_changed();
    Ok(())
}
