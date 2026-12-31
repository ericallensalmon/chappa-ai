//! Automations in the person's store, and their approval with the security
//! key.
//!
//! An automation is inert until the person approves it. What they approve
//! is one document ([`automation::approval`]): the definition in its
//! canonical form, the agent tool each of its roles resolves to, the agent
//! tool each `tool` value names, and the commands its script steps run.
//!
//! - **Store.** Definitions are YAML files in `<config>/automation/`
//!   (`automations: {<id>: ...}`, one or more per file). Which agent tool a
//!   role means is `roles.json` there. Approvals are kept twice: the plain
//!   record `approvals.json` (`{id: {hash, bytes}}`, the approved document
//!   itself) and, while the gate is on, the key's signed grant
//!   ([`ActionKind::AutomationActivate`], target `automation <id>`, over the
//!   document's hash) in the gate's own storage. An automation counts as
//!   approved only when the document built from the store as it is now has
//!   the recorded hash and the gate holds a grant for exactly that hash
//!   ([`Store::approved`]). A file edited by hand is a new document, so it
//!   asks again; a record edited by hand has no signature, so it counts for
//!   nothing.
//! - **The screen.** [`Store::review`] hands the window the document bytes
//!   and their hash, and the previously approved document when it verifies.
//!   The window draws the diagram and the diff from exactly those bytes and
//!   checks the hash itself before it offers Approve.
//! - **Approving.** [`Store::approve`] names the hash the screen was drawn
//!   from. The store is read and hashed again before the key is asked and
//!   once more after: a change in between refuses, and the person reviews
//!   again.
//! - **Agents** validate, dry-run and propose ([`Proposals`]). A proposal is
//!   held in memory, shown for review like a change, and written to the
//!   store only by the person's approval with the key. It never activates
//!   itself.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use automation::approval::{self, Document};
use automation::model::{Automation, AutomationFile};
use automation::source_fields::Declared;
use automation::validate::{for_engine_with, has_errors, Problem, Severity};
use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent_tools::{AgentTool, AgentToolsState};
use crate::control_http::{json as reply, ControlState, Params, Resp};
use crate::registry::TermId;
use crate::touch_gate::{Action, Requester, TouchGate};

/// The folder under the app's config folder.
pub const DIR: &str = "automation";
/// Role → agent tool id.
pub const ROLES_FILE: &str = "roles.json";
/// The plain approval records.
pub const APPROVALS_FILE: &str = "approvals.json";
/// The event the window refreshes automations waiting for approval on.
pub const CHANGED_EVENT: &str = "automations-changed";
/// The largest definition file read, and the largest definition sent.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
/// The most definition files read from the store.
pub const MAX_FILES: usize = 256;
/// The largest proposal, validation or dry run request, as sent.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// The longest reason or note.
pub const MAX_NOTE_BYTES: usize = 4 * 1024;
/// The most proposals one agent makes in its life.
pub const MAX_PER_AGENT: u32 = 20;
/// The most proposals waiting at once, all agents together.
pub const MAX_WAITING: usize = 10;
const MAX_SETTLED: usize = 200;
const POLL_WAIT_MAX_MS: u64 = 5_000;

const CHANGED: &str =
    "the automation changed since this page was shown; review it again before you approve";
const NO_SUCH_PROPOSAL: &str = "that proposal is no longer waiting";

/// The gate target an automation's approval is kept under.
pub fn target(id: &str) -> String {
    format!("automation {id}")
}

// ---- the gate, as this module uses it ------------------------------------------

/// The three things asked of the gate. The app's installed gate in the app;
/// a gate of their own in tests.
pub trait Gate {
    /// Whether a kept grant for exactly this verifies now.
    fn granted(&self, kind: ActionKind, target: &str, content_hash: &str) -> bool;
    /// The person's approval of `action`, kept as a signed grant. `Ok`: go
    /// ahead; otherwise the gate's "touch required" or refusal.
    fn require(&self, action: &Action<'_>) -> Result<(), String>;
    /// Drop a kept grant that no longer applies.
    fn forget(&self, kind: ActionKind, target: &str, content_hash: &str);
}

/// The app's installed gate, asked from the window.
pub struct InstalledGate;

impl Gate for InstalledGate {
    fn granted(&self, kind: ActionKind, target: &str, content_hash: &str) -> bool {
        crate::touch_gate::granted(kind, target, content_hash)
    }
    fn require(&self, action: &Action<'_>) -> Result<(), String> {
        crate::touch_gate::require_signed(action, &Requester::Window, true).map(|_| ())
    }
    fn forget(&self, kind: ActionKind, target: &str, content_hash: &str) {
        crate::touch_gate::forget(kind, target, content_hash)
    }
}

impl Gate for TouchGate {
    fn granted(&self, kind: ActionKind, target: &str, content_hash: &str) -> bool {
        TouchGate::granted(self, kind, target, content_hash)
    }
    fn require(&self, action: &Action<'_>) -> Result<(), String> {
        TouchGate::require(self, action, &Requester::Window)
    }
    fn forget(&self, kind: ActionKind, target: &str, content_hash: &str) {
        TouchGate::forget(self, kind, target, content_hash)
    }
}

// ---- the fields sources declare ---------------------------------------------------

/// Answers what the trusted sources of a manifest id declare.
pub type SourceFields = Arc<dyn Fn(&str) -> Option<Declared> + Send + Sync>;

static SOURCE_FIELDS: RwLock<Option<SourceFields>> = RwLock::new(None);

/// Check automations bound to a source against what `fields` answers. The
/// app answers from its trusted sources; without it nothing is declared.
pub fn set_source_fields(fields: SourceFields) {
    *SOURCE_FIELDS.write().unwrap_or_else(|e| e.into_inner()) = Some(fields);
}

/// What the source `a` is bound to declares now, when it is known.
pub fn source_fields_of(a: &Automation) -> Option<Declared> {
    let id = a.source.as_deref()?;
    let fields = SOURCE_FIELDS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()?;
    fields(id)
}

/// Every problem with `a` for this engine, told what its source declares
/// now: a field it no longer declares, or now declares as another type,
/// refuses it before a run starts as it does before an approval.
pub fn check(a: &Automation) -> Vec<Problem> {
    for_engine_with(
        a,
        crate::automation_engine::LEVEL,
        source_fields_of(a).as_ref(),
    )
}

// ---- documents -------------------------------------------------------------------

/// An agent tool as the approval document holds it: every field, with each
/// environment value replaced by its hash, so a changed value still asks
/// again but no value is copied onto the screen or into the record.
pub fn tool_json(tool: &AgentTool) -> Value {
    let mut v = serde_json::to_value(tool).unwrap_or(Value::Null);
    if let Some(env) = v.get_mut("env").and_then(Value::as_object_mut) {
        for value in env.values_mut() {
            let text = value.as_str().unwrap_or_default();
            *value = Value::String(format!(
                "sha256:{}",
                person_gate::hex(&person_gate::sha256(text.as_bytes()))
            ));
        }
    }
    v
}

/// The agent tool a `tool` value names: a saved tool's id, or the name of
/// exactly one saved tool.
pub fn tool_named<'a>(tools: &'a [AgentTool], name: &str) -> Option<&'a AgentTool> {
    if let Ok(id) = name.parse::<u32>() {
        return tools.iter().find(|t| t.id == id);
    }
    let mut it = tools.iter().filter(|t| t.name == name);
    match (it.next(), it.next()) {
        (Some(t), None) => Some(t),
        _ => None,
    }
}

/// What an automation resolves to now: its document, what it runs with, and
/// what keeps it from being approved.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub id: String,
    pub automation: Automation,
    pub document: Document,
    /// Role → agent tool id, for every role it uses that is mapped.
    pub roles: BTreeMap<String, u32>,
    /// `tool` value → agent tool id, for every one that resolves.
    pub tools: BTreeMap<String, u32>,
    /// Blocking: approval is refused while any is here.
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
}

fn problem_text(p: &Problem) -> String {
    p.to_string()
}

/// Resolve `a` (automation `id`) against the role mapping and the saved
/// agent tools.
pub fn resolve(
    id: &str,
    a: &Automation,
    role_map: &BTreeMap<String, u32>,
    saved: &[AgentTool],
) -> Resolved {
    let mut problems = Vec::new();
    let mut warnings = Vec::new();
    let checked = check(a);
    for p in &checked {
        match p.severity {
            Severity::Error => problems.push(problem_text(p)),
            Severity::Warning => warnings.push(problem_text(p)),
        }
    }
    let mut roles_json = BTreeMap::new();
    let mut roles = BTreeMap::new();
    for role in approval::roles_used(a) {
        match role_map.get(&role) {
            None => problems.push(format!(
                "role `{role}` is not mapped to an agent tool; choose one below"
            )),
            Some(tid) => match saved.iter().find(|t| t.id == *tid) {
                None => problems.push(format!(
                    "role `{role}` is mapped to agent tool {tid}, which no longer exists"
                )),
                Some(t) => {
                    roles_json.insert(role.clone(), tool_json(t));
                    roles.insert(role, t.id);
                }
            },
        }
    }
    let mut tools_json = BTreeMap::new();
    let mut tools = BTreeMap::new();
    for name in approval::tools_named(a) {
        match tool_named(saved, &name) {
            None => problems.push(format!(
                "`tool: {name}` names no saved agent tool (or more than one)"
            )),
            Some(t) => {
                tools_json.insert(name.clone(), tool_json(t));
                tools.insert(name, t.id);
            }
        }
    }
    let document = approval::document(id, a, &roles_json, &tools_json);
    Resolved {
        id: id.to_owned(),
        automation: a.clone(),
        document,
        roles,
        tools,
        problems,
        warnings,
    }
}

// ---- the store --------------------------------------------------------------------

/// One approval record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub hash: String,
    /// The approved document.
    pub bytes: String,
}

/// One automation id in the store.
#[derive(Debug, Clone)]
struct Found {
    id: String,
    /// The file name inside the store.
    file: String,
    automation: Result<Automation, String>,
}

/// An approved automation, as the engine runs it: exactly what was
/// approved, and the agent tools it was approved with.
#[derive(Debug, Clone)]
pub struct Approved {
    pub id: String,
    pub automation: Automation,
    /// The approved document's hash (what automation runs record).
    pub hash: String,
    pub bytes: String,
    /// Role → agent tool id, as approved.
    pub roles: BTreeMap<String, u32>,
    /// `tool` value → agent tool id, as approved.
    pub tools: BTreeMap<String, u32>,
}

/// How an automation in the store stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Standing {
    Approved,
    /// Approved before, changed since.
    Changed,
    /// Never approved.
    New,
    /// It cannot be read or approved as it is.
    Problem,
}

/// One automation, as the window lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedDto {
    pub id: String,
    pub label: Option<String>,
    pub file: String,
    pub standing: Standing,
    pub problems: Vec<String>,
}

/// A document the screen draws, with its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShownDto {
    pub bytes: String,
    pub hash: String,
}

/// A saved agent tool a role can be mapped to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolChoiceDto {
    pub id: u32,
    pub name: String,
}

/// The approval screen.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDto {
    pub id: String,
    pub label: Option<String>,
    /// Where it is stored (a file name in the store), or where a proposal
    /// would be written.
    pub file: String,
    /// The document approved now, and its hash.
    pub shown: ShownDto,
    /// The previously approved document, when it verifies and differs.
    pub previous: Option<ShownDto>,
    /// The shown document is the approved one.
    pub approved: bool,
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
    /// The roles the automation uses, and the tool each is mapped to.
    pub roles: Vec<RoleDto>,
    pub tool_choices: Vec<ToolChoiceDto>,
    /// For an agent's proposal: who and why.
    pub proposal: Option<ProposalInfoDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleDto {
    pub role: String,
    pub tool: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalInfoDto {
    pub id: String,
    pub agent: String,
    /// The agent's own words, unverified.
    pub reason: String,
    /// Approving replaces a stored definition that differs from the
    /// approved one (edits the person made and did not approve).
    pub replaces_unapproved: bool,
}

/// The person's automation store.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

fn is_definition_file(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()),
        Some("yml") | Some("yaml")
    )
}

impl Store {
    pub fn new(dir: PathBuf) -> Store {
        Store { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Every automation id the store's files define, by id. A file that
    /// does not read is listed under its file name; an id two files define
    /// is a problem in both.
    fn found(&self) -> Vec<Found> {
        let mut files: Vec<PathBuf> = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && is_definition_file(p))
                .collect(),
            Err(_) => Vec::new(),
        };
        files.sort();
        files.truncate(MAX_FILES);
        let mut out: Vec<Found> = Vec::new();
        for path in files {
            let file = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let read = match std::fs::metadata(&path) {
                Ok(m) if m.len() > MAX_FILE_BYTES => {
                    Err(format!("{file} is larger than {MAX_FILE_BYTES} bytes"))
                }
                _ => std::fs::read_to_string(&path).map_err(|e| format!("{file}: {e}")),
            };
            let parsed = read.and_then(|text| {
                automation::parse::parse_file(&text).map_err(|e| format!("{file}: {e}"))
            });
            match parsed {
                Err(e) => out.push(Found {
                    id: path
                        .file_stem()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    file,
                    automation: Err(e),
                }),
                Ok(f) => {
                    for (id, a) in f.automations {
                        out.push(Found {
                            id,
                            file: file.clone(),
                            automation: Ok(a),
                        });
                    }
                }
            }
        }
        let mut count: HashMap<String, Vec<String>> = HashMap::new();
        for f in &out {
            count.entry(f.id.clone()).or_default().push(f.file.clone());
        }
        for f in &mut out {
            let files = &count[&f.id];
            if files.len() > 1 {
                f.automation = Err(format!(
                    "automation `{}` is defined in more than one file: {}",
                    f.id,
                    files.join(", ")
                ));
            }
        }
        out
    }

    fn find(&self, id: &str) -> Result<Found, String> {
        self.found()
            .into_iter()
            .find(|f| f.id == id)
            .ok_or_else(|| format!("no automation `{id}` in the store"))
    }

    /// Role → agent tool id.
    pub fn roles(&self) -> BTreeMap<String, u32> {
        std::fs::read_to_string(self.dir.join(ROLES_FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    /// Map `role` to agent tool `tool` (`None`: unmap it). A plain setting:
    /// what a role resolves to is part of every approval that uses it, so a
    /// change makes those automations ask again.
    pub fn set_role(&self, role: &str, tool: Option<u32>) -> Result<(), String> {
        if !automation::parse::is_name(role) {
            return Err(format!("`{role}` is not a role name"));
        }
        let mut roles = self.roles();
        match tool {
            Some(t) => roles.insert(role.to_owned(), t),
            None => roles.remove(role),
        };
        project_model::atomic::write_json_atomic(&self.dir.join(ROLES_FILE), &roles)
    }

    fn records(&self) -> BTreeMap<String, Record> {
        std::fs::read_to_string(self.dir.join(APPROVALS_FILE))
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
        project_model::atomic::write_json_atomic(&self.dir.join(APPROVALS_FILE), &all)
    }

    /// The approval record for `id` when it holds up: its bytes hash to its
    /// hash and the gate holds a grant for exactly that hash.
    fn verified_record(&self, id: &str, gate: &dyn Gate) -> Option<Record> {
        let r = self.records().remove(id)?;
        let ok = approval::document_hash(r.bytes.as_bytes()) == r.hash
            && gate.granted(ActionKind::AutomationActivate, &target(id), &r.hash);
        ok.then_some(r)
    }

    /// Automation `id` resolved from the store as it is now.
    pub fn resolved(&self, id: &str, saved: &[AgentTool]) -> Result<Resolved, String> {
        let found = self.find(id)?;
        let a = found.automation?;
        Ok(resolve(id, &a, &self.roles(), saved))
    }

    /// Whether automation `id` may start automation runs now, and exactly
    /// what was approved. The one question the engine asks: approved only
    /// when the store, read now, resolves to the document the person
    /// approved, and the gate holds the key's grant over that document's
    /// hash.
    pub fn approved(
        &self,
        id: &str,
        saved: &[AgentTool],
        gate: &dyn Gate,
    ) -> Result<Approved, String> {
        let r = self.resolved(id, saved)?;
        if let Some(p) = r.problems.first() {
            return Err(format!("automation `{id}` cannot run: {p}"));
        }
        let record = self
            .records()
            .remove(id)
            .ok_or_else(|| format!("automation `{id}` is not approved"))?;
        if record.hash != r.document.hash || record.bytes != r.document.bytes {
            return Err(format!(
                "automation `{id}` changed since it was approved; it needs approving again"
            ));
        }
        if !gate.granted(
            ActionKind::AutomationActivate,
            &target(id),
            &r.document.hash,
        ) {
            return Err(format!(
                "automation `{id}` has no approval with the security key"
            ));
        }
        Ok(Approved {
            id: r.id,
            automation: r.automation,
            hash: r.document.hash,
            bytes: r.document.bytes,
            roles: r.roles,
            tools: r.tools,
        })
    }

    /// Every automation in the store and how it stands.
    pub fn list(&self, saved: &[AgentTool], gate: &dyn Gate) -> Vec<ListedDto> {
        let role_map = self.roles();
        let records = self.records();
        self.found()
            .into_iter()
            .map(|f| match f.automation {
                Err(e) => ListedDto {
                    id: f.id,
                    label: None,
                    file: f.file,
                    standing: Standing::Problem,
                    problems: vec![e],
                },
                Ok(a) => {
                    let r = resolve(&f.id, &a, &role_map, saved);
                    let rec = records.get(&f.id);
                    let standing = if !r.problems.is_empty() {
                        Standing::Problem
                    } else if rec.is_some_and(|rec| {
                        rec.hash == r.document.hash
                            && rec.bytes == r.document.bytes
                            && gate.granted(
                                ActionKind::AutomationActivate,
                                &target(&f.id),
                                &r.document.hash,
                            )
                    }) {
                        Standing::Approved
                    } else if rec.is_some() {
                        Standing::Changed
                    } else {
                        Standing::New
                    };
                    ListedDto {
                        id: f.id,
                        label: a.label.clone(),
                        file: f.file,
                        standing,
                        problems: r.problems,
                    }
                }
            })
            .collect()
    }

    fn review_of(
        &self,
        r: &Resolved,
        file: String,
        saved: &[AgentTool],
        gate: &dyn Gate,
        proposal: Option<ProposalInfoDto>,
    ) -> ReviewDto {
        let previous = self.verified_record(&r.id, gate);
        let approved = previous
            .as_ref()
            .is_some_and(|p| p.hash == r.document.hash && p.bytes == r.document.bytes);
        let role_map = self.roles();
        ReviewDto {
            id: r.id.clone(),
            label: r.automation.label.clone(),
            file,
            shown: ShownDto {
                bytes: r.document.bytes.clone(),
                hash: r.document.hash.clone(),
            },
            previous: previous.filter(|_| !approved).map(|p| ShownDto {
                bytes: p.bytes,
                hash: p.hash,
            }),
            approved,
            problems: r.problems.clone(),
            warnings: r.warnings.clone(),
            roles: approval::roles_used(&r.automation)
                .into_iter()
                .map(|role| RoleDto {
                    tool: role_map.get(&role).copied(),
                    role,
                })
                .collect(),
            tool_choices: saved
                .iter()
                .map(|t| ToolChoiceDto {
                    id: t.id,
                    name: t.name.clone(),
                })
                .collect(),
            proposal,
        }
    }

    /// The approval screen for stored automation `id`.
    pub fn review(
        &self,
        id: &str,
        saved: &[AgentTool],
        gate: &dyn Gate,
    ) -> Result<ReviewDto, String> {
        let found = self.find(id)?;
        let a = found.automation?;
        let r = resolve(id, &a, &self.roles(), saved);
        Ok(self.review_of(&r, found.file, saved, gate, None))
    }

    fn record_approval(&self, r: &Resolved, gate: &dyn Gate) -> Result<(), String> {
        let old = self.records().remove(&r.id);
        self.write_record(
            &r.id,
            Some(Record {
                hash: r.document.hash.clone(),
                bytes: r.document.bytes.clone(),
            }),
        )?;
        // The approval of the version this one replaces is taken back: going
        // back to it asks again.
        if let Some(old) = old.filter(|o| o.hash != r.document.hash) {
            gate.forget(ActionKind::AutomationActivate, &target(&r.id), &old.hash);
        }
        Ok(())
    }

    /// The person's Approve on the screen drawn from the document whose hash
    /// is `shown`. The store is read again before the key is asked and once
    /// more after; a change at either point refuses.
    pub fn approve(
        &self,
        id: &str,
        shown: &str,
        saved: &dyn Fn() -> Vec<AgentTool>,
        gate: &dyn Gate,
    ) -> Result<(), String> {
        let r = self.resolved(id, &saved())?;
        if r.document.hash != shown {
            return Err(CHANGED.to_owned());
        }
        if let Some(p) = r.problems.first() {
            return Err(format!("this automation cannot be approved: {p}"));
        }
        gate.require(&Action {
            kind: ActionKind::AutomationActivate,
            target: &target(id),
            content_hash: &r.document.hash,
            description: &gate_description(&r),
        })?;
        // The store may have moved on while the person was at the key.
        let again = self.resolved(id, &saved())?;
        if again.document.hash != shown || !again.problems.is_empty() {
            return Err(CHANGED.to_owned());
        }
        self.record_approval(&again, gate)
    }

    /// Take the approval of `id` back. Needs nothing: it only stops runs.
    pub fn revoke(&self, id: &str, gate: &dyn Gate) -> Result<(), String> {
        if let Some(old) = self.records().remove(id) {
            gate.forget(ActionKind::AutomationActivate, &target(id), &old.hash);
        }
        self.write_record(id, None)
    }

    /// Where a proposal for `id` is written: `<id>.yml`, unless another file
    /// already defines it (the person keeps it where they put it).
    fn proposal_file(&self, id: &str) -> Result<String, String> {
        let own = format!("{id}.yml");
        match self.found().into_iter().find(|f| f.id == id) {
            Some(f) if f.file != own => Err(format!(
                "automation `{id}` is defined in {} with others; propose a change there by hand",
                f.file
            )),
            _ => Ok(own),
        }
    }

    fn write_definition(&self, id: &str, a: &Automation) -> Result<(), String> {
        let file = self.proposal_file(id)?;
        let mut f = AutomationFile::default();
        f.automations.insert(id.to_owned(), a.clone());
        let text = automation::canonical::to_yaml(&f).map_err(|e| e.to_string())?;
        project_model::atomic::write_private_text_atomic(&self.dir.join(file), &text, "yml.tmp")
    }

    /// Every automation the store's files define that reads, by id.
    pub fn automations(&self) -> Vec<(String, Automation)> {
        self.found()
            .into_iter()
            .filter_map(|f| f.automation.ok().map(|a| (f.id, a)))
            .collect()
    }

    /// Whether a file of the store defines `id`, whether or not it reads.
    pub fn contains(&self, id: &str) -> bool {
        self.found().iter().any(|f| f.id == id)
    }

    /// Write `a` as the new automation `id`, in `<id>.yml`. Refused when
    /// `id` is defined already or that file exists: a new definition never
    /// replaces one. It approves nothing: the automation is new and inert
    /// until the person approves it. An approval left behind for the same
    /// id (its file was deleted, the record and the grant were not) is
    /// taken back first, so the same text written again asks again.
    pub fn create(&self, id: &str, a: &Automation, gate: &dyn Gate) -> Result<(), String> {
        if !automation::parse::is_name(id) {
            return Err(format!(
                "`{id}` is not an automation id (letters, digits, - and _)"
            ));
        }
        if self.contains(id) || self.dir.join(format!("{id}.yml")).exists() {
            return Err(format!(
                "there is an automation `{id}` already; choose another id"
            ));
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        self.revoke(id, gate)?;
        self.write_definition(id, a)
    }
}

/// What the key is asked to approve, in words. Text from the definition is
/// made visible character for character.
pub fn gate_description(r: &Resolved) -> String {
    let part = crate::touch_gate::prompt_part;
    let name = r.automation.label.as_deref().unwrap_or(&r.id);
    let roles: Vec<String> = r
        .roles
        .iter()
        .map(|(role, id)| format!("{} = tool {id}", part(role)))
        .collect();
    format!(
        "Activate automation \"{}\" ({}): {} steps{}",
        part(name),
        part(&r.id),
        r.automation.steps.len(),
        if roles.is_empty() {
            String::new()
        } else {
            format!(", roles {}", roles.join(", "))
        }
    )
}

// ---- the installed store ------------------------------------------------------------

static STORE: OnceLock<Store> = OnceLock::new();
type Listener = Box<dyn Fn() + Send + Sync>;
static LISTENER: OnceLock<Listener> = OnceLock::new();

/// Set this process's store (`<config>/automation`) and tell the window
/// when what waits for approval changes.
pub fn install(config_dir: &Path, app: Option<tauri::AppHandle>) {
    let _ = STORE.set(Store::new(config_dir.join(DIR)));
    if let Some(app) = app {
        let _ = LISTENER.set(Box::new(move || {
            use tauri::Emitter;
            let _ = app.emit(CHANGED_EVENT, ());
        }));
    }
}

/// The installed store.
pub fn store() -> Result<&'static Store, String> {
    STORE
        .get()
        .ok_or_else(|| "the automation store is not set up".to_owned())
}

fn changed() {
    if let Some(l) = LISTENER.get() {
        l();
    }
}

/// Tell the window that what waits for approval changed (an automation was
/// added to the store from outside this module).
pub fn notify_changed() {
    changed();
}

/// Whether automation `id` may start automation runs now, and exactly what
/// was approved: [`Store::approved`] on the installed store and gate.
pub fn approved(id: &str, tools: &AgentToolsState) -> Result<Approved, String> {
    store()?.approved(id, &tools.list(), &InstalledGate)
}

/// What the automation engine asks before it starts a run and before every
/// visit: [`Store::approved`], over the store and the agent tools as they
/// are at that moment, so an edit, a role mapped elsewhere or a revoked
/// approval stops the run at its next visit.
pub struct EngineApprovals {
    /// `None`: the store [`install`] set up, looked up on every question.
    store: Option<Store>,
    tools: AgentToolsState,
    gate: std::sync::Arc<dyn Gate + Send + Sync>,
}

impl EngineApprovals {
    /// The app's: the installed store and the installed gate.
    pub fn app(tools: AgentToolsState) -> EngineApprovals {
        EngineApprovals {
            store: None,
            tools,
            gate: std::sync::Arc::new(InstalledGate),
        }
    }

    /// Over a given store and gate.
    pub fn new(
        store: Store,
        tools: AgentToolsState,
        gate: std::sync::Arc<dyn Gate + Send + Sync>,
    ) -> EngineApprovals {
        EngineApprovals {
            store: Some(store),
            tools,
            gate,
        }
    }
}

impl crate::automation_engine::Approvals for EngineApprovals {
    fn approved(&self, id: &str) -> Result<crate::automation_engine::Approved, String> {
        let store = match &self.store {
            Some(s) => s,
            None => store()?,
        };
        let a = store.approved(id, &self.tools.list(), &*self.gate)?;
        Ok(crate::automation_engine::Approved {
            // The engine records the definition's own hash on a run and
            // compares it at every visit; the approved document (the
            // definition with its agent tools and commands) was checked
            // against the record and the kept grant just now.
            hash: automation::content_hash(&a.automation),
            id: a.id,
            automation: a.automation,
            bytes: a.bytes.into_bytes(),
            roles: a.roles,
            tools: a.tools,
        })
    }
}

// ---- proposals ------------------------------------------------------------------------

/// Who proposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposer {
    /// The agent's row; `None` for a caller with the person's own token.
    pub process_id: Option<TermId>,
    pub name: String,
}

/// What became of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum State {
    Waiting,
    /// The person approved it with the key; it is in the store.
    Approved {
        hash: String,
    },
    Declined {
        note: Option<String>,
    },
    /// A newer proposal of the same agent took its place.
    Replaced,
}

struct Proposal {
    id: String,
    by: Proposer,
    automation_id: String,
    /// `None` once settled.
    automation: Option<Automation>,
    reason: String,
    created: Instant,
    state: State,
    /// Offered by a template the automation was copied from, not by an
    /// agent: it neither counts against nor replaces an agent's proposals.
    from_template: bool,
}

/// One waiting proposal, as Needs you lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingDto {
    pub id: String,
    pub agent: String,
    pub automation_id: String,
    pub label: Option<String>,
    pub reason: String,
    pub age_secs: u64,
}

/// Why a proposal was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Bad(String),
    TooMany(String),
}

#[derive(Default)]
struct ProposalsInner {
    proposals: Vec<Proposal>,
    made: HashMap<Option<TermId>, u32>,
}

/// The proposals of this run of the app.
#[derive(Default)]
pub struct Proposals {
    inner: Mutex<ProposalsInner>,
}

static PROPOSALS: OnceLock<Proposals> = OnceLock::new();

/// This process's proposals.
pub fn proposals() -> &'static Proposals {
    PROPOSALS.get_or_init(Proposals::default)
}

fn settle(p: &mut Proposal, state: State) {
    p.state = state;
    p.automation = None;
    p.reason = String::new();
}

/// Read one automation definition an agent sent: YAML (or JSON) text of
/// one automation, without the `automations:` wrapper.
pub fn read_definition(text: &str) -> Result<Automation, String> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("a definition is at most {MAX_FILE_BYTES} bytes"));
    }
    automation::parse::parse_automation(text).map_err(|e| e.to_string())
}

impl Proposals {
    fn inner(&self) -> std::sync::MutexGuard<'_, ProposalsInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `by` proposes `definition` as automation `id`. Its waiting proposal,
    /// if any, is replaced. Nothing is written; the new proposal's id.
    pub fn propose(
        &self,
        by: Proposer,
        id: &str,
        definition: &str,
        reason: &str,
        store: &Store,
    ) -> Result<String, Refusal> {
        let bad = Refusal::Bad;
        if !automation::parse::is_name(id) {
            return Err(bad(format!(
                "`{id}` is not an automation id (letters, digits, - and _)"
            )));
        }
        if reason.len() > MAX_NOTE_BYTES {
            return Err(bad(format!("`reason` is at most {MAX_NOTE_BYTES} bytes")));
        }
        let a = read_definition(definition).map_err(bad)?;
        let problems = check(&a);
        if has_errors(&problems) {
            let list: Vec<String> = problems
                .iter()
                .filter(|p| p.severity == Severity::Error)
                .map(problem_text)
                .collect();
            return Err(bad(format!(
                "the automation has problems: {}",
                list.join("; ")
            )));
        }
        store.proposal_file(id).map_err(bad)?;
        let pid = crate::control_http::random_hex(12).map_err(|e| bad(e.to_string()))?;
        {
            let mut inner = self.inner();
            let made = inner.made.get(&by.process_id).copied().unwrap_or(0);
            if made >= MAX_PER_AGENT {
                return Err(Refusal::TooMany(format!(
                    "this agent has made its {MAX_PER_AGENT} proposals"
                )));
            }
            let others = inner
                .proposals
                .iter()
                .filter(|p| p.state == State::Waiting && p.by.process_id != by.process_id)
                .count();
            if others >= MAX_WAITING {
                return Err(Refusal::TooMany(format!(
                    "{MAX_WAITING} proposals already wait for the person; try again later"
                )));
            }
            inner.made.insert(by.process_id, made + 1);
            for older in inner.proposals.iter_mut().filter(|p| {
                p.state == State::Waiting && p.by.process_id == by.process_id && !p.from_template
            }) {
                settle(older, State::Replaced);
            }
            inner.proposals.push(Proposal {
                id: pid.clone(),
                by,
                automation_id: id.to_owned(),
                automation: Some(a),
                reason: reason.to_owned(),
                created: Instant::now(),
                state: State::Waiting,
                from_template: false,
            });
            let settled = |p: &Proposal| p.state != State::Waiting;
            if inner.proposals.iter().filter(|p| settled(p)).count() > MAX_SETTLED {
                if let Some(i) = inner.proposals.iter().position(settled) {
                    inner.proposals.remove(i);
                }
            }
        }
        changed();
        Ok(pid)
    }

    /// The state of proposal `id` for exactly the caller that made it.
    pub fn state_for(&self, id: &str, caller: Option<TermId>) -> Option<State> {
        self.inner()
            .proposals
            .iter()
            .find(|p| p.id == id && p.by.process_id == caller && !p.from_template)
            .map(|p| p.state.clone())
    }

    /// Offer `a` as a new version of stored automation `id`, from the
    /// template `by` names, for the person to review like a proposal:
    /// nothing is written, and only their approval with the key stores it
    /// (and with it, activates it). Until then the automation in the store,
    /// approved or not, is exactly as it was. A waiting offer for the same
    /// automation is replaced. The new proposal's id.
    pub fn offer(
        &self,
        by: &str,
        id: &str,
        a: Automation,
        reason: &str,
        store: &Store,
    ) -> Result<String, String> {
        let problems = check(&a);
        if has_errors(&problems) {
            let list: Vec<String> = problems
                .iter()
                .filter(|p| p.severity == Severity::Error)
                .map(problem_text)
                .collect();
            return Err(format!("the automation has problems: {}", list.join("; ")));
        }
        store.proposal_file(id)?;
        let pid = crate::control_http::random_hex(12).map_err(|e| e.to_string())?;
        {
            let mut inner = self.inner();
            for older in inner
                .proposals
                .iter_mut()
                .filter(|p| p.state == State::Waiting && p.from_template && p.automation_id == id)
            {
                settle(older, State::Replaced);
            }
            inner.proposals.push(Proposal {
                id: pid.clone(),
                by: Proposer {
                    process_id: None,
                    name: by.to_owned(),
                },
                automation_id: id.to_owned(),
                automation: Some(a),
                reason: reason.to_owned(),
                created: Instant::now(),
                state: State::Waiting,
                from_template: true,
            });
            let settled = |p: &Proposal| p.state != State::Waiting;
            if inner.proposals.iter().filter(|p| settled(p)).count() > MAX_SETTLED {
                if let Some(i) = inner.proposals.iter().position(settled) {
                    inner.proposals.remove(i);
                }
            }
        }
        changed();
        Ok(pid)
    }

    /// The proposals waiting for the person, oldest first.
    pub fn waiting(&self) -> Vec<WaitingDto> {
        self.inner()
            .proposals
            .iter()
            .filter(|p| p.state == State::Waiting)
            .map(|p| WaitingDto {
                id: p.id.clone(),
                agent: p.by.name.clone(),
                automation_id: p.automation_id.clone(),
                label: p.automation.as_ref().and_then(|a| a.label.clone()),
                reason: p.reason.clone(),
                age_secs: p.created.elapsed().as_secs(),
            })
            .collect()
    }

    fn page(
        &self,
        p: &Proposal,
        store: &Store,
        saved: &[AgentTool],
        gate: &dyn Gate,
    ) -> Result<(Resolved, ReviewDto), String> {
        let a = p.automation.as_ref().ok_or(NO_SUCH_PROPOSAL)?;
        let r = resolve(&p.automation_id, a, &store.roles(), saved);
        let file = store.proposal_file(&p.automation_id)?;
        let replaces_unapproved = match store.resolved(&p.automation_id, saved) {
            Ok(stored) => !store
                .verified_record(&p.automation_id, gate)
                .is_some_and(|rec| rec.hash == stored.document.hash),
            Err(_) => false,
        };
        let info = ProposalInfoDto {
            id: p.id.clone(),
            agent: p.by.name.clone(),
            reason: p.reason.clone(),
            replaces_unapproved,
        };
        let dto = store.review_of(&r, file, saved, gate, Some(info));
        Ok((r, dto))
    }

    /// The review screen of waiting proposal `id`.
    pub fn review(
        &self,
        id: &str,
        store: &Store,
        saved: &[AgentTool],
        gate: &dyn Gate,
    ) -> Result<ReviewDto, String> {
        let inner = self.inner();
        let p = inner
            .proposals
            .iter()
            .find(|p| p.id == id && p.state == State::Waiting)
            .ok_or(NO_SUCH_PROPOSAL)?;
        Ok(self.page(p, store, saved, gate)?.1)
    }

    /// The person's Approve on proposal `id`'s screen, drawn from the
    /// document whose hash is `shown`: the key approves exactly it, the
    /// definition is written to the store, and the store read back must
    /// resolve to that same document before the approval is recorded.
    pub fn approve(
        &self,
        id: &str,
        shown: &str,
        store: &Store,
        saved: &dyn Fn() -> Vec<AgentTool>,
        gate: &dyn Gate,
    ) -> Result<(), String> {
        let (r, _) = {
            let inner = self.inner();
            let p = inner
                .proposals
                .iter()
                .find(|p| p.id == id && p.state == State::Waiting)
                .ok_or(NO_SUCH_PROPOSAL)?;
            self.page(p, store, &saved(), gate)?
        };
        if r.document.hash != shown {
            return Err(CHANGED.to_owned());
        }
        if let Some(p) = r.problems.first() {
            return Err(format!("this automation cannot be approved: {p}"));
        }
        gate.require(&Action {
            kind: ActionKind::AutomationActivate,
            target: &target(&r.id),
            content_hash: &r.document.hash,
            description: &gate_description(&r),
        })?;
        {
            let mut inner = self.inner();
            let p = inner
                .proposals
                .iter_mut()
                .find(|p| p.id == id && p.state == State::Waiting)
                .ok_or(NO_SUCH_PROPOSAL)?;
            let a = p.automation.clone().ok_or(NO_SUCH_PROPOSAL)?;
            let now = resolve(&p.automation_id, &a, &store.roles(), &saved());
            if now.document.hash != shown {
                return Err(CHANGED.to_owned());
            }
            store.write_definition(&p.automation_id, &a)?;
            // What is stored is what was shown, or nothing is approved.
            let stored = store.resolved(&p.automation_id, &saved())?;
            if stored.document.hash != shown || !stored.problems.is_empty() {
                return Err(CHANGED.to_owned());
            }
            store.record_approval(&stored, gate)?;
            settle(
                p,
                State::Approved {
                    hash: stored.document.hash,
                },
            );
        }
        changed();
        Ok(())
    }

    /// The person declines proposal `id`, with a note the agent reads.
    pub fn decline(&self, id: &str, note: &str) -> Result<(), String> {
        if note.len() > MAX_NOTE_BYTES {
            return Err(format!("the note is at most {MAX_NOTE_BYTES} bytes"));
        }
        let note = Some(note.trim().to_owned()).filter(|n| !n.is_empty());
        {
            let mut inner = self.inner();
            let p = inner
                .proposals
                .iter_mut()
                .find(|p| p.id == id && p.state == State::Waiting)
                .ok_or(NO_SUCH_PROPOSAL)?;
            settle(p, State::Declined { note });
        }
        changed();
        Ok(())
    }
}

// ---- what agents may ask ------------------------------------------------------------------

/// One problem, as an agent reads it.
pub fn problem_json(p: &Problem) -> Value {
    let severity = match p.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    json!({
        "severity": severity,
        "code": p.code.as_str(),
        "at": p.at.to_string(),
        "message": p.message,
    })
}

/// Validate `definition`: `{ok, problems, hash}` (`hash`: the definition's
/// own content hash, when it reads).
pub fn validate_json(definition: &str) -> Value {
    match read_definition(definition) {
        Err(e) => json!({
            "ok": false,
            "problems": [{"severity": "error", "code": "parse", "at": "", "message": e}],
        }),
        Ok(a) => {
            let problems = check(&a);
            json!({
                "ok": !has_errors(&problems),
                "problems": problems.iter().map(problem_json).collect::<Vec<_>>(),
                "hash": automation::canonical::content_hash(&a),
            })
        }
    }
}

/// Walk `example` through `definition`; `Err` says why it could not.
pub fn dry_run_json(definition: &str, example: &Value) -> Result<Value, (u16, Value)> {
    let bad = |v: Value| (400u16, v);
    let a = read_definition(definition).map_err(|e| bad(json!({"error": e})))?;
    let text = serde_json::to_string(example).unwrap_or_default();
    let ex_value: stack_core::yaml::Value = stack_core::yaml::from_str(&text)
        .map_err(|e| bad(json!({"error": format!("bad example: {e}")})))?;
    let ex = automation::dry_run::Example::from_value(&ex_value)
        .map_err(|e| bad(json!({"error": format!("bad example: {}", e.0)})))?;
    match automation::dry_run::dry_run_with(&a, &ex, source_fields_of(&a).as_ref()) {
        Err(automation::dry_run::DryRunError::Invalid(problems)) => Err(bad(json!({
            "error": "the automation has problems",
            "problems": problems.iter().map(problem_json).collect::<Vec<_>>(),
        }))),
        Err(e) => Err(bad(json!({"error": e.to_string()}))),
        Ok(run) => {
            use automation::dry_run::End;
            let end = match &run.end {
                End::Done => json!({"kind": "done"}),
                End::Park => json!({"kind": "park"}),
                End::NeedsYou(ask) => json!({"kind": "needs-you", "ask": ask}),
                End::NoEntry => json!({"kind": "no-entry"}),
                End::VisitCap => json!({"kind": "visit-cap"}),
            };
            Ok(json!({
                "entry": run.entry,
                "path": run.path(),
                "visits": run.visits.iter().map(|v| json!({
                    "step": v.step,
                    "visit": v.visit,
                    "values": v.values,
                    "gate": v.gate.as_str(),
                    "row": v.row,
                    "goto": v.goto,
                })).collect::<Vec<_>>(),
                "end": end,
            }))
        }
    }
}

// ---- control surface --------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidateBody {
    definition: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DryRunBody {
    definition: String,
    example: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeBody {
    id: String,
    definition: String,
    #[serde(default)]
    reason: String,
}

/// The request body, or the status and answer that refuse it.
fn body_of<T: serde::de::DeserializeOwned>(body: &str) -> Result<T, (u16, Value)> {
    if body.len() > MAX_BODY_BYTES {
        return Err((
            413,
            json!({"error": format!("a request is at most {MAX_BODY_BYTES} bytes")}),
        ));
    }
    serde_json::from_str(body).map_err(|e| (400, json!({"error": format!("bad body: {e}")})))
}

/// `POST /automations/validate`.
pub fn route_validate(_: &ControlState, _: &Params, _: &str, body: &str) -> Resp {
    match body_of::<ValidateBody>(body) {
        Ok(b) => reply(200, validate_json(&b.definition)),
        Err((status, v)) => reply(status, v),
    }
}

/// `POST /automations/dry_run`.
pub fn route_dry_run(_: &ControlState, _: &Params, _: &str, body: &str) -> Resp {
    let b = match body_of::<DryRunBody>(body) {
        Ok(b) => b,
        Err((status, v)) => return reply(status, v),
    };
    match dry_run_json(&b.definition, &b.example) {
        Ok(v) => reply(200, v),
        Err((status, v)) => reply(status, v),
    }
}

/// `POST /automation_proposals`.
pub fn route_propose(state: &ControlState, params: &Params, _: &str, body: &str) -> Resp {
    let grant = params.caller.grant();
    if grant.is_some_and(|g| g.boundary.is_contained()) {
        return reply(
            403,
            json!({"error": "forbidden: a contained agent cannot propose automations"}),
        );
    }
    let b = match body_of::<ProposeBody>(body) {
        Ok(b) => b,
        Err((status, v)) => return reply(status, v),
    };
    let store = match store() {
        Ok(s) => s,
        Err(e) => return reply(409, json!({"error": e})),
    };
    let by = match grant {
        Some(g) => Proposer {
            process_id: Some(g.process_id),
            name: state
                .registry
                .name_of(g.process_id)
                .unwrap_or_else(|| format!("process {}", g.process_id)),
        },
        None => Proposer {
            process_id: None,
            name: "a program using your control token".to_owned(),
        },
    };
    match proposals().propose(by, &b.id, &b.definition, &b.reason, store) {
        Ok(id) => reply(202, json!({"id": id, "state": "waiting"})),
        Err(Refusal::Bad(e)) => reply(400, json!({"error": e})),
        Err(Refusal::TooMany(e)) => reply(429, json!({"error": e})),
    }
}

/// `GET /automation_proposals/{name}`.
pub fn route_state(_: &ControlState, params: &Params, query: &str, _: &str) -> Resp {
    let id = params.name.clone().unwrap_or_default();
    let caller = params.caller.grant().map(|g| g.process_id);
    let wait = chappa_ai_mcp::identity::query_value(query, "wait_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(POLL_WAIT_MAX_MS);
    let until = Instant::now() + Duration::from_millis(wait);
    loop {
        match proposals().state_for(&id, caller) {
            None => return reply(404, json!({"error": "no such proposal of yours"})),
            Some(State::Waiting) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Some(s) => return reply(200, serde_json::to_value(s).unwrap_or_default()),
        }
    }
}

// ---- the window's commands ------------------------------------------------------------------

/// Every automation in the store and how it stands.
#[tauri::command]
pub fn automations_list(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
) -> Result<Vec<ListedDto>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(store()?.list(&tools.list(), &InstalledGate))
}

/// The approval screen of stored automation `id`.
#[tauri::command]
pub fn automation_review(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
) -> Result<ReviewDto, String> {
    crate::sources::main_window_only(&window)?;
    store()?.review(&id, &tools.list(), &InstalledGate)
}

/// Approve stored automation `id` over the document whose hash is `hash`.
/// Gated: the first answer is the gate's "touch required" for exactly that
/// document; the window has the person approve it, then asks again.
#[tauri::command]
pub async fn automation_approve(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
    hash: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let tools = tools.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let r = store()?.approve(&id, &hash, &|| tools.list(), &InstalledGate);
        if r.is_ok() {
            changed();
        }
        r
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Take the approval of automation `id` back: it starts nothing until it is
/// approved again.
#[tauri::command]
pub fn automation_revoke(window: tauri::Window, id: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    store()?.revoke(&id, &InstalledGate)?;
    changed();
    Ok(())
}

/// Map `role` to agent tool `tool` (null: unmap it).
#[tauri::command]
pub fn automation_map_role(
    window: tauri::Window,
    role: String,
    tool: Option<u32>,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    store()?.set_role(&role, tool)?;
    changed();
    Ok(())
}

/// The proposals waiting for the person.
#[tauri::command]
pub fn automation_proposals_waiting(window: tauri::Window) -> Result<Vec<WaitingDto>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(proposals().waiting())
}

/// The review screen of proposal `id`.
#[tauri::command]
pub fn automation_proposal_open(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
) -> Result<ReviewDto, String> {
    crate::sources::main_window_only(&window)?;
    proposals().review(&id, store()?, &tools.list(), &InstalledGate)
}

/// Approve proposal `id` over the document whose hash is `hash`. Gated as
/// [`automation_approve`].
#[tauri::command]
pub async fn automation_proposal_approve(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
    hash: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let tools = tools.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        proposals().approve(&id, &hash, store()?, &|| tools.list(), &InstalledGate)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Decline proposal `id`, with an optional note the agent reads.
#[tauri::command]
pub fn automation_proposal_decline(
    window: tauri::Window,
    id: String,
    note: Option<String>,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    proposals().decline(&id, &note.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_values_are_hashed_in_the_document_and_a_changed_value_shows() {
        let mut t = AgentTool::default();
        t.env.insert("TOKEN".into(), "secret".into());
        let v = tool_json(&t);
        let shown = v["env"]["TOKEN"].as_str().unwrap();
        assert!(shown.starts_with("sha256:") && !shown.contains("secret"));
        t.env.insert("TOKEN".into(), "secret2".into());
        assert_ne!(tool_json(&t)["env"]["TOKEN"], v["env"]["TOKEN"]);
    }

    #[test]
    fn a_tool_value_names_one_saved_tool_by_id_or_by_a_unique_name() {
        let a = AgentTool {
            id: 3,
            name: "heavy".into(),
            ..AgentTool::default()
        };
        let b = AgentTool {
            id: 4,
            name: "twin".into(),
            ..AgentTool::default()
        };
        let c = AgentTool { id: 5, ..b.clone() };
        let saved = vec![a, b, c];
        assert_eq!(tool_named(&saved, "3").map(|t| t.id), Some(3));
        assert_eq!(tool_named(&saved, "heavy").map(|t| t.id), Some(3));
        assert!(
            tool_named(&saved, "twin").is_none(),
            "two tools by that name"
        );
        assert!(tool_named(&saved, "none").is_none());
    }
}
