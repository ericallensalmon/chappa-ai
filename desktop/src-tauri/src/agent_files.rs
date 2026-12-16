//! The trust of what agents started in a folder run on their own: the
//! hooks, servers, tasks and rules in the folder's agent and editor
//! settings, and the files those name ([`stack_core::agent_autorun`]).
//!
//! A repository can carry a settings file whose session-start hook runs a
//! script, an editor task that runs when the folder opens, or a rules file
//! that tells the agent to run something first. Starting an agent there
//! runs it, with the person's credentials, before anyone reads a line. So
//! every agent spawn (the person's or an agent's, on the host or in a
//! container) passes [`check_spawn`] from the launch gate: the folder's set
//! is read and hashed at that moment, and the spawn goes ahead only when
//! the set is empty or that exact hash is trusted. Otherwise it is refused
//! with [`REFUSAL_PREFIX`] and the folder and hash as JSON:
//!
//! - the person's own launch turns the refusal into the trust prompt
//!   ([`agent_files_prompt`], drawn by the trust prompt renderer) and, on
//!   Trust, [`confirm_agent_files_trust`], which needs the same approval as
//!   trusting a project (the security key gate, kept as a signed grant over
//!   exactly the hash shown), then launches again;
//! - an agent's spawn is refused with no way past it, and the folder waits
//!   in Needs you ([`agent_files_waiting`]) until the person reviews it.
//!
//! What is stored is the hash, in the app-private store under the start
//! folder (like a project's trust records), beside the files' manifest and
//! copies of the texts as they were trusted, which only explain the next
//! prompt's changes. A trust covers one hash: a folder that hashes to
//! anything else at the next spawn asks again, so content that changes
//! between the approval and the spawn is never started on that approval.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use stack_core::agent_autorun::{AutorunSet, ConfigState};
use stack_core::gate_store::{for_dir, Scope};
use stack_core::trust::{PromptCommand, PromptEnv, RunWhen};

use crate::caller::Caller;
use crate::registry::TermId;
use crate::trust_prompt::{
    FileTextChange, Previous, PromptContent, PromptKind, PromptNote, TrustPrompt,
};

/// What a spawn refused for untrusted agent settings fails with, followed
/// by a [`Refusal`] as JSON. The webview turns it into the trust prompt.
pub const REFUSAL_PREFIX: &str = "agent-files-untrusted:";
/// The event the window refreshes its waiting folders on.
pub const CHANGED_EVENT: &str = "agent-files-changed";
/// The trusted hash, in the start folder's store.
pub const TRUST_RECORD: &str = "agent-files-trust";
/// The named files as trusted (manifest and copies).
pub const SCRIPTS_RECORD: &str = "agent-files-content-trust";
/// The cards as trusted.
pub const PROMPT_RECORD: &str = "agent-files-prompt-trust";
/// The settings files' texts as trusted.
pub const TEXTS_RECORD: &str = "agent-files-texts";
/// What a Trust answer refused because the folder changed says (the
/// window's stale-answer check matches it).
pub const STALE: &str = "changed after the prompt was shown";
/// The heading of the files the settings name.
pub const SCRIPTS_WHAT: &str = "Files the agent settings run";

/// The stored trust: only the hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TrustRecord {
    hash: String,
}

/// The settings files' texts as trusted, with the hash they were trusted
/// under: a copy is a baseline only for that hash.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct KeptTexts {
    hash: String,
    files: BTreeMap<String, String>,
}

/// Why a spawn was refused, as the JSON after [`REFUSAL_PREFIX`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Refusal {
    pub folder: String,
    pub hash: String,
    /// An agent asked: the person reviews it in Needs you.
    pub agent_started: bool,
    pub message: String,
}

/// The folders an agent started in `dir` reads its settings from.
pub fn folders_for(dir: &Path) -> Vec<PathBuf> {
    stack_core::agent_autorun::chain(dir, crate::start_folder::home_dir().as_deref())
}

/// The set of what an agent started in `dir` runs on its own, as it is now.
pub fn set_for(dir: &Path) -> AutorunSet {
    AutorunSet::collect(&folders_for(dir))
}

/// The grant target of `dir`'s trust: its canonical path.
pub fn target(dir: &Path) -> String {
    crate::touch_gate::project_target(dir)
}

/// The hash the store records as trusted for `dir`, if any.
fn recorded(dir: &Path) -> Option<String> {
    for_dir(dir)
        .ok()?
        .read::<TrustRecord>(Scope::Project, TRUST_RECORD)
        .ok()
        .flatten()
        .map(|r| r.hash)
}

/// Whether `hash` is `dir`'s trusted set: the store's record names it and,
/// while the security key gate is on, the person's signed grant for
/// exactly that hash still verifies. The record alone is a file anything
/// running as the person can write; the grant is signed by a key it does
/// not hold.
pub fn trusted(dir: &Path, hash: &str) -> bool {
    recorded(dir).is_some_and(|r| r == hash)
        && crate::touch_gate::granted(ActionKind::TrustAgentFiles, &target(dir), hash)
}

/// The refusal of a spawn in `dir` whose set hashes to `hash`.
pub fn refusal(dir: &Path, hash: &str, agent_started: bool) -> String {
    let message = if agent_started {
        "refused: the agent settings in this folder run commands on their own that the person has not trusted; the folder waits for the person's review in the app"
    } else {
        "the agent settings in this folder run commands on their own: review them before an agent starts here"
    };
    let r = Refusal {
        folder: crate::roots::display(dir),
        hash: hash.to_owned(),
        agent_started,
        message: message.to_owned(),
    };
    format!(
        "{REFUSAL_PREFIX}{}",
        serde_json::to_string(&r).unwrap_or_default()
    )
}

/// The refusal behind a spawn error, if it is one.
pub fn parse_refusal(err: &str) -> Option<Refusal> {
    let at = err.find(REFUSAL_PREFIX)?;
    serde_json::from_str(&err[at + REFUSAL_PREFIX.len()..]).ok()
}

/// The launch gate's check for an agent starting in `dir`: the set is read
/// and hashed now, and the spawn goes ahead only when it is empty or this
/// exact hash is trusted. An agent's refused spawn waits in Needs you.
pub fn check_spawn(dir: &Path, caller: &Caller) -> Result<(), String> {
    let set = set_for(dir);
    if set.is_empty() {
        return Ok(());
    }
    let hash = set.hash();
    if trusted(dir, &hash) {
        return Ok(());
    }
    if let Some(grant) = caller.grant() {
        asks().add(dir, &hash, grant.process_id);
    }
    Err(refusal(dir, &hash, caller.is_agent()))
}

// ---- the prompt ---------------------------------------------------------------

/// The kept texts, when they were kept for `trusted`.
fn kept_texts(dir: &Path, trusted: Option<&str>) -> Option<KeptTexts> {
    let trusted = trusted?;
    for_dir(dir)
        .ok()?
        .read::<KeptTexts>(
            Scope::Project,
            &stack_core::content_diff::copies_record(TEXTS_RECORD),
        )
        .ok()
        .flatten()
        .filter(|k| k.hash == trusted)
}

/// One card per command the settings run, keyed by file and place.
fn cards(set: &AutorunSet) -> Vec<PromptCommand> {
    set.commands()
        .iter()
        .map(|c| {
            let key = format!("{} {}", c.file, c.at);
            let mut card = match (&c.argv, &c.shell) {
                (Some(argv), _) => PromptCommand::argv(key, c.what.clone(), RunWhen::Auto, argv),
                (None, Some(line)) => {
                    PromptCommand::shell(key, c.what.clone(), RunWhen::Auto, line)
                }
                (None, None) => PromptCommand::shell(key, c.what.clone(), RunWhen::Auto, ""),
            };
            card.qualifier = Some(format!("in {}", c.file));
            card.env = c.env.iter().map(|(k, v)| PromptEnv::of(k, v)).collect();
            card
        })
        .collect()
}

/// What trusting keeps to compare the next prompt with.
fn content_of(set: &AutorunSet) -> PromptContent {
    PromptContent {
        commands: cards(set),
        stacks: None,
        files: Some(
            set.scripts()
                .summary(SCRIPTS_WHAT, true, None, None)
                .iter()
                .map(|f| crate::trust_prompt::ListedFiles {
                    what: f.what.clone(),
                    part_of_trust: f.part_of_trust,
                    files: f.files.clone(),
                })
                .collect(),
        ),
    }
}

/// The trust prompt for `dir`'s set: every command the settings run, the
/// files they name (changes since the trust first, each with its lines),
/// a warning for each file read raw and each script that looks large or
/// packed, and each settings and rules file's text: in full at a first
/// trust, as a diff against the text trusted last otherwise.
pub fn prompt_for(dir: &Path, set: &AutorunSet) -> TrustPrompt {
    let had = recorded(dir);
    let trusted = had
        .as_deref()
        .filter(|h| crate::touch_gate::granted(ActionKind::TrustAgentFiles, &target(dir), h));
    let baseline = trusted.is_some();
    let mut notes = Vec::new();
    if let Some(r) = set.scripts().refusal() {
        notes.push(PromptNote {
            warn: true,
            text: format!("This content cannot be trusted: the files the agent settings run: {r}."),
            file: None,
        });
    }
    for (key, c) in set.configs() {
        if let ConfigState::Raw { reason, .. } = &c.state {
            notes.push(PromptNote {
                warn: true,
                text: format!(
                    "{key} cannot be read for what it runs ({reason}), so trusting covers its every byte; its text is shown below in full."
                ),
                file: None,
            });
        }
    }
    for (key, flags) in set.flagged_scripts() {
        notes.push(PromptNote {
            warn: true,
            text: format!("{key}: {}.", flags.join("; ")),
            file: None,
        });
    }
    let kept = kept_texts(dir, trusted);
    let mut file_texts = Vec::new();
    for (key, c) in set.configs() {
        let raw = matches!(c.state, ConfigState::Raw { .. });
        let Some(text) = &c.text else {
            notes.push(PromptNote {
                warn: true,
                text: format!("{key} is not shown: it is not UTF-8 text or is too large; trusting covers its bytes."),
                file: None,
            });
            continue;
        };
        let old = kept.as_ref().and_then(|k| k.files.get(key));
        let diff = match old {
            Some(old) if old == text && !raw => continue,
            Some(old) if !raw => stack_core::content_diff::text_diff(old, text),
            _ => stack_core::content_diff::text_diff("", text),
        };
        file_texts.push(FileTextChange {
            file: key.to_owned(),
            diff,
        });
    }
    let files = set
        .scripts()
        .summary(
            SCRIPTS_WHAT,
            true,
            baseline
                .then(|| crate::stack_trust::trusted_scripts(dir, SCRIPTS_RECORD))
                .flatten()
                .as_ref(),
            baseline
                .then(|| crate::stack_trust::trusted_copies(dir, SCRIPTS_RECORD))
                .flatten()
                .as_ref(),
        )
        .into_iter()
        .collect();
    TrustPrompt {
        kind: PromptKind::AgentFiles,
        root: crate::roots::display(dir),
        commands: cards(set),
        stacks: Vec::new(),
        files,
        notes,
        previous: Previous::of(had.is_some(), crate::trust_prompt::kept(dir, PROMPT_RECORD)),
        file_text: None,
        file_texts,
    }
}

/// Keep what was just trusted, to explain the next prompt: the named
/// files' manifest and copies, the cards, the settings texts. Best effort.
fn keep(dir: &Path, set: &AutorunSet, hash: &str) {
    crate::stack_trust::keep_trusted_content(dir, SCRIPTS_RECORD, set.scripts(), &[]);
    crate::trust_prompt::keep(dir, PROMPT_RECORD, &content_of(set));
    let texts = KeptTexts {
        hash: hash.to_owned(),
        files: set
            .configs()
            .filter_map(|(k, c)| c.text.as_ref().map(|t| (k.to_owned(), t.clone())))
            .collect(),
    };
    let name = stack_core::content_diff::copies_record(TEXTS_RECORD);
    if let Err(e) = for_dir(dir).and_then(|g| g.write(Scope::Project, &name, &texts)) {
        log::warn!(
            "{}: the trusted agent settings' text was not kept: {e}",
            dir.display()
        );
    }
}

/// The person's Trust on the prompt for `dir` that showed `shown`: the set
/// is read again and must still hash to `shown` (else nothing is trusted),
/// `approve` (the security key gate) approves exactly that hash, and only
/// then is it recorded.
pub fn confirm(
    dir: &Path,
    shown: &str,
    approve: &dyn Fn(&crate::touch_gate::Action<'_>) -> Result<(), String>,
) -> Result<(), String> {
    let set = set_for(dir);
    let hash = set.hash();
    if hash != shown {
        return Err(format!(
            "The agent settings in {} {STALE}; nothing was trusted",
            crate::roots::display(dir),
        ));
    }
    if let Some(r) = set.scripts().refusal() {
        return Err(format!(
            "This content cannot be trusted: the files the agent settings run: {r}."
        ));
    }
    let shown_dir = crate::roots::display(dir);
    approve(&crate::touch_gate::Action {
        kind: ActionKind::TrustAgentFiles,
        target: &target(dir),
        content_hash: &hash,
        description: &format!(
            "Trust what agents started in \"{}\" run on their own (the hooks, servers, tasks and rules of its agent settings)",
            crate::touch_gate::prompt_part(&shown_dir)
        ),
    })?;
    for_dir(dir)
        .and_then(|g| {
            g.write(
                Scope::Project,
                TRUST_RECORD,
                &TrustRecord { hash: hash.clone() },
            )
        })
        .map_err(|e| format!("the trust was not recorded: {e}"))?;
    keep(dir, &set, &hash);
    asks().remove_folder(dir);
    Ok(())
}

// ---- the folders waiting for the person -----------------------------------------

struct Ask {
    id: String,
    folder: PathBuf,
    hash: String,
    by: TermId,
    created: Instant,
}

/// A folder an agent's spawn was refused in, as Needs you lists it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskDto {
    pub id: String,
    pub folder: String,
    /// The agent whose spawn was refused.
    pub process_id: TermId,
    pub age_secs: u64,
}

type Listener = Box<dyn Fn() + Send + Sync>;

/// The folders waiting for the person's review.
#[derive(Default)]
pub struct Asks {
    inner: Mutex<Vec<Ask>>,
    listener: Mutex<Option<Listener>>,
}

static ASKS: OnceLock<Asks> = OnceLock::new();

/// This process's waiting folders.
pub fn asks() -> &'static Asks {
    ASKS.get_or_init(Asks::default)
}

/// Tell the window when the waiting folders change.
pub fn install(app: tauri::AppHandle) {
    asks().set_listener(Box::new(move || {
        use tauri::Emitter;
        let _ = app.emit(CHANGED_EVENT, ());
    }));
}

impl Asks {
    fn inner(&self) -> std::sync::MutexGuard<'_, Vec<Ask>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        if let Some(l) = self
            .listener
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            l();
        }
    }

    pub fn set_listener(&self, listener: Listener) {
        *self.listener.lock().unwrap_or_else(|e| e.into_inner()) = Some(listener);
    }

    /// An agent's spawn in `folder` was refused for `hash`: one entry per
    /// folder, the newest replacing an older one.
    pub fn add(&self, folder: &Path, hash: &str, by: TermId) {
        let id = crate::control_http::random_hex(12)
            .unwrap_or_else(|_| hash[..24.min(hash.len())].to_owned());
        let folder = crate::roots::resolve_best_effort(folder);
        {
            let mut inner = self.inner();
            inner.retain(|a| a.folder != folder);
            inner.push(Ask {
                id,
                folder,
                hash: hash.to_owned(),
                by,
                created: Instant::now(),
            });
        }
        self.changed();
    }

    /// The folder `folder` was trusted: its entry goes.
    pub fn remove_folder(&self, folder: &Path) {
        let folder = crate::roots::resolve_best_effort(folder);
        let removed = {
            let mut inner = self.inner();
            let before = inner.len();
            inner.retain(|a| a.folder != folder);
            before != inner.len()
        };
        if removed {
            self.changed();
        }
    }

    pub fn dismiss(&self, id: &str) {
        self.inner().retain(|a| a.id != id);
        self.changed();
    }

    /// The waiting folders, oldest first.
    pub fn waiting(&self) -> Vec<AskDto> {
        self.inner()
            .iter()
            .map(|a| AskDto {
                id: a.id.clone(),
                folder: crate::roots::display(&a.folder),
                process_id: a.by,
                age_secs: a.created.elapsed().as_secs(),
            })
            .collect()
    }

    /// The hash an entry was refused for (tests and logs).
    pub fn hash_of(&self, folder: &Path) -> Option<String> {
        let folder = crate::roots::resolve_best_effort(folder);
        self.inner()
            .iter()
            .find(|a| a.folder == folder)
            .map(|a| a.hash.clone())
    }
}

// ---- the window's commands -------------------------------------------------------

/// The prompt for a folder and the hash a Trust must be answered with.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFilesPromptDto {
    pub folder: String,
    pub hash: String,
    pub prompt: TrustPrompt,
}

#[tauri::command]
pub async fn agent_files_prompt(
    window: tauri::Window,
    folder: String,
) -> Result<AgentFilesPromptDto, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let dir = PathBuf::from(&folder);
        let set = set_for(&dir);
        Ok(AgentFilesPromptDto {
            hash: set.hash(),
            prompt: prompt_for(&dir, &set),
            folder,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Trust exactly the hash the prompt showed. Gated: the first answer is the
/// gate's "touch required", the window has the person approve, then asks
/// again.
#[tauri::command]
pub async fn confirm_agent_files_trust(
    window: tauri::Window,
    folder: String,
    hash: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        confirm(Path::new(&folder), &hash, &crate::touch_gate::require)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn agent_files_waiting(window: tauri::Window) -> Result<Vec<AskDto>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(asks().waiting())
}

#[tauri::command]
pub fn agent_files_dismiss(window: tauri::Window, id: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    asks().dismiss(&id);
    Ok(())
}
