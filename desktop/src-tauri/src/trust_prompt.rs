//! The trust prompts of a project's `chappa.yml` and of the workspace file,
//! as data the webview draws with one renderer.
//!
//! What a prompt lists is exactly what the trust hash covers (see
//! [`crate::stack_trust::project_trust_hash`]): every command of the file,
//! each stack runner's definition, the files the commands and
//! the stacks run, and the project's gitleaks config. This module only
//! shapes it; nothing here takes part in the hash.
//!
//! A copy of the cards last trusted is kept in the app-private store beside
//! the folder's other trust records, so the next prompt can say what was
//! added, removed or changed. Like the files' records, it explains a change
//! and never decides one.

use std::path::Path;

use indexmap::IndexMap;
use project_model::yml::{CommandLine, ProcessDef};
use serde::{Deserialize, Serialize};
use stack_core::content_trust::{ContentSet, FilesSummary};
use stack_core::trust::{PromptCommand, PromptEnv, RunWhen};

use crate::stack_trust::StackSource;

/// Which trust a prompt is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PromptKind {
    Project,
    Workspace,
}

/// A trust prompt for a project file or the workspace file.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustPrompt {
    pub kind: PromptKind,
    /// The folder the file belongs to, for telling a program inside it
    /// from one outside.
    pub root: String,
    /// The file's commands in file order, then each stack's cards.
    pub commands: Vec<PromptCommand>,
    /// The stack runners and the definition each serves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stacks: Vec<StackRunner>,
    /// The files the trust covers by content, and the ones clicks run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FilesSummary>,
    /// Other things the trust covers or refuses, one note each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<PromptNote>,
    /// What was trusted last, for the list of what changed.
    pub previous: Previous<PromptContent>,
}

/// One stack runner of a file and what its folder's definition is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StackRunner {
    pub name: String,
    pub folder: String,
    /// The file the definition came from, when it loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// `loaded`, `none` (the folder defines no stack) or `unreadable`.
    pub state: &'static str,
    /// Why it does not load (a credential in the error text masked:
    /// nothing in a definition that does not load runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A note a prompt shows as it is: `warn` for a refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptNote {
    pub warn: bool,
    pub text: String,
}

/// What a prompt knows about the content trusted before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum Previous<T> {
    /// Nothing was ever trusted here.
    First,
    /// Something was trusted, but what it was is not on record (trusted
    /// before records were kept, or the record is gone).
    Unrecorded,
    /// What was trusted last.
    Recorded { content: T },
}

impl<T> Previous<T> {
    /// From whether a trust record exists and what was kept with it.
    pub fn of(had_trust: bool, kept: Option<T>) -> Previous<T> {
        match (kept, had_trust) {
            (Some(content), _) => Previous::Recorded { content },
            (None, true) => Previous::Unrecorded,
            (None, false) => Previous::First,
        }
    }
}

/// The part of a prompt kept when it is trusted, to compare the next
/// prompt with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptContent {
    pub commands: Vec<PromptCommand>,
}

/// The record name of a project's kept cards in its folder's store.
pub const PROJECT_RECORD: &str = "prompt-content-trust";
/// The same for the workspace file's, in the workspace file's folder.
pub const WORKSPACE_RECORD: &str = "workspace-prompt-content-trust";

/// Keep `content` as the last trusted under `record` in `folder`'s store.
/// Best effort, like the files' records: it only explains a later change.
pub fn keep(folder: &Path, record: &str, content: &PromptContent) {
    use stack_core::gate_store::{for_dir, Scope};
    if let Err(e) = for_dir(folder).and_then(|g| g.write(Scope::Project, record, content)) {
        log::warn!(
            "{}: the trusted commands' record was not kept: {e}",
            folder.display()
        );
    }
}

/// The cards kept under `record` in `folder`'s store, if readable.
pub fn kept(folder: &Path, record: &str) -> Option<PromptContent> {
    use stack_core::gate_store::{for_dir, Scope};
    for_dir(folder)
        .ok()?
        .read(Scope::Project, record)
        .ok()
        .flatten()
}

/// The author's own `description:` of a command, when written as text.
fn description(def: &ProcessDef) -> Option<String> {
    def.unknown
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
}

/// One command of a file as a card: when it runs, its command line exactly
/// as written, its working folder and every variable the definition feeds
/// it (a harmless-looking command is only as harmless as its environment —
/// `NODE_OPTIONS` or `PATH` can make `npm test` run anything), and for a
/// source what else it receives and how it will be held.
pub fn command_card(name: &str, def: &ProcessDef, held_back: bool) -> PromptCommand {
    let runs = if def.auto_start {
        RunWhen::Auto
    } else if held_back {
        RunWhen::WasRunning
    } else {
        RunWhen::Click
    };
    let mut card = match &def.command {
        CommandLine::Argv(words) => {
            PromptCommand::argv(name.to_owned(), name.to_owned(), runs, words)
        }
        CommandLine::Shell(line) => {
            PromptCommand::shell(name.to_owned(), name.to_owned(), runs, line)
        }
    };
    card.description = description(def);
    card.working_dir = def.working_dir.as_ref().map(|d| d.display().to_string());
    card.env = def.env.iter().map(|(k, v)| PromptEnv::of(k, v)).collect();
    if crate::stack_trust::is_stack_runner(def) {
        card.source = true;
        card.details.push(format!(
            "receives {} and {} from the app, its token and proof key over an inherited pipe, and is polled for its views",
            crate::sources::identity::ADDR_ENV,
            stack_core::child_env::RESERVED_PORTS_ENV
        ));
        card.hold = Some(
            "the app's stack runner: what it runs on its own is held by its stack definition's trust"
                .to_owned(),
        );
    } else if def.is_source() {
        card.source = true;
        card.details.push(format!(
            "receives {}, {} and {} from the app and is polled for its views",
            crate::sources::identity::ADDR_ENV,
            crate::sources::identity::TOKEN_ENV,
            stack_core::child_env::RESERVED_PORTS_ENV
        ));
        card.hold = Some(source_hold_hint(def));
    }
    card
}

/// How a source command will be held, as far as its definition tells: the
/// program and the declared trust folder. Whether the Node on this machine
/// can enforce it is known only when it starts; its own prompt says.
pub fn source_hold_hint(def: &ProcessDef) -> String {
    let words = crate::stack_trust::words(def);
    let program = words
        .first()
        .map(|w| w.trim_matches(['"', '\'']))
        .unwrap_or("");
    let file = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let node = Path::new(file)
        .file_stem()
        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("node"));
    let root = def.source.as_ref().and_then(|s| s.root().ok().flatten());
    let folder = match &root {
        Some(r) => format!("the folder {r}"),
        None => "its whole folder".to_owned(),
    };
    let shell = matches!(&def.command, CommandLine::Shell(line) if !crate::sources::guard::plain_shell_line(line));
    if node && !shell {
        format!(
            "limited by Node to its folder when this machine's Node can enforce it, else trusted by {folder}; its own prompt says which when it starts"
        )
    } else {
        format!("trusted by {folder}: any change there asks again")
    }
}

/// Each stack runner's cards (keys prefixed with the runner's name), its
/// header, and the files its definition runs.
pub fn stack_parts(
    stacks: &[StackSource],
) -> (Vec<PromptCommand>, Vec<StackRunner>, Vec<FilesSummary>) {
    let mut cards = Vec::new();
    let mut runners = Vec::new();
    let mut files = Vec::new();
    for s in stacks {
        let folder = s.folder.display().to_string();
        match &s.definition {
            Ok(Some(t)) => {
                runners.push(StackRunner {
                    name: s.name.clone(),
                    folder,
                    file: Some(t.file.display().to_string()),
                    state: "loaded",
                    error: None,
                });
                cards.extend(t.cards.iter().cloned().map(|mut c| {
                    c.key = format!("{}/{}", s.name, c.key);
                    c
                }));
                let baseline = stack_core::trust::load_baseline(&s.folder);
                let copies = stack_core::trust::load_baseline_copies(&s.folder);
                files.extend(stack_core::trust::content_summaries(
                    t,
                    baseline.as_ref(),
                    copies.as_ref(),
                ));
            }
            Ok(None) => runners.push(StackRunner {
                name: s.name.clone(),
                folder,
                file: None,
                state: "none",
                error: None,
            }),
            Err(e) => runners.push(StackRunner {
                name: s.name.clone(),
                folder,
                file: None,
                state: "unreadable",
                error: Some(stack_core::credentials::mask_text(e)),
            }),
        }
    }
    (cards, runners, files)
}

/// What trusting a file's content keeps: its commands' cards and its
/// stacks'.
pub fn content_of<'a>(
    processes: impl IntoIterator<Item = (&'a String, &'a ProcessDef)>,
    stacks: &[StackSource],
) -> PromptContent {
    let mut commands: Vec<PromptCommand> = processes
        .into_iter()
        .map(|(n, d)| command_card(n, d, false))
        .collect();
    commands.extend(stack_parts(stacks).0);
    PromptContent { commands }
}

/// Everything a file prompt is built from.
pub struct FileInputs<'a> {
    pub kind: PromptKind,
    pub root: &'a Path,
    /// The file's commands and whether each was running when it changed.
    pub commands: Vec<(&'a str, &'a ProcessDef, bool)>,
    pub stacks: &'a [StackSource],
    pub scripts: &'a ContentSet,
    /// The record the commands' files were kept under.
    pub scripts_record: &'a str,
    pub notes: Vec<PromptNote>,
    pub previous: Previous<PromptContent>,
}

/// The prompt for a file's content (see the module docs).
pub fn file_prompt(i: FileInputs<'_>) -> TrustPrompt {
    let mut commands: Vec<PromptCommand> = i
        .commands
        .iter()
        .map(|(n, d, held)| command_card(n, d, *held))
        .collect();
    let (stack_cards, stacks, stack_files) = stack_parts(i.stacks);
    commands.extend(stack_cards);
    let mut files: Vec<FilesSummary> = i
        .scripts
        .summary(
            "Files the commands run",
            true,
            crate::stack_trust::trusted_scripts(i.root, i.scripts_record).as_ref(),
            crate::stack_trust::trusted_copies(i.root, i.scripts_record).as_ref(),
        )
        .into_iter()
        .collect();
    files.extend(stack_files);
    let mut notes = i.notes;
    if let Some(r) = crate::stack_trust::content_refusal(i.stacks, i.scripts) {
        notes.insert(
            0,
            PromptNote {
                warn: true,
                text: r,
            },
        );
    }
    TrustPrompt {
        kind: i.kind,
        root: i.root.display().to_string(),
        commands,
        stacks,
        files,
        notes,
        previous: i.previous,
    }
}

/// Whether a file's content asks at all: something would run without a
/// click (an auto-start command, a held-back restart), or it holds what
/// runs on its own or is checked by content (a stack, the auto-start
/// commands' files, a gitleaks config). Otherwise the webview trusts it
/// without a prompt. When it asks, EVERY command is listed: trusting
/// covers the whole file, so a command left off would be trusted unseen.
pub fn asks<'a>(
    processes: impl IntoIterator<Item = (&'a String, &'a ProcessDef)>,
    held_back: &[String],
    stacks: &[StackSource],
    scripts: &ContentSet,
    scan_config: bool,
) -> bool {
    processes
        .into_iter()
        .any(|(n, d)| d.auto_start || held_back.contains(n))
        || !stacks.is_empty()
        || !scripts.is_empty()
        || scan_config
}

impl TrustPrompt {
    /// The prompt as plain text, one fact per line, for logs and tests (the
    /// webview draws the data itself).
    pub fn text(&self) -> String {
        let mut out = Vec::new();
        for c in &self.commands {
            let line = match (&c.argv, &c.shell) {
                (Some(a), _) => project_model::words::join_words(a),
                (None, Some(s)) => s.clone(),
                (None, None) => String::new(),
            };
            out.push(format!("{}: {line}", c.name));
            if let Some(d) = &c.working_dir {
                out.push(format!("    in {d}"));
            }
            for e in &c.env {
                out.push(format!("    env {}={}", e.name, e.value));
            }
            out.extend(c.details.iter().map(|d| format!("    {d}")));
        }
        for f in &self.files {
            for ch in &f.changes {
                out.push(format!("{} changed since trusted: {}", f.what, ch.text));
            }
            out.push(format!(
                "{} covered by content ({} {}; a change to any asks again):",
                f.what,
                f.total,
                if f.total == 1 { "file" } else { "files" }
            ));
            out.extend(f.files.iter().map(|l| format!("    {l}")));
            out.extend(f.packages.iter().map(|l| format!("    {l}")));
        }
        out.extend(self.notes.iter().map(|n| n.text.clone()));
        out.join("\n")
    }
}

/// The names in `processes`, for [`FileInputs::commands`].
pub fn listed<'a>(
    processes: &'a IndexMap<String, ProcessDef>,
    held_back: &[String],
) -> Vec<(&'a str, &'a ProcessDef, bool)> {
    processes
        .iter()
        .map(|(n, d)| (n.as_str(), d, held_back.contains(n)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(yml: &str) -> ProcessDef {
        let indented: String = yml.lines().map(|l| format!("    {l}\n")).collect();
        project_model::yml::ProjectYml::from_str(&format!("processes:\n  x:\n{indented}"))
            .unwrap()
            .processes
            .shift_remove("x")
            .unwrap()
    }

    #[test]
    fn a_command_card_keeps_the_command_exactly_as_written() {
        let d = def("command: [pwsh, -NoProfile, -File, \"tools/Stop.ps1\", -Slot, \"{slot}\"]\nauto_start: true\nworking_dir: tools\nenv: { API_TOKEN: abc123def456ghi789, MODE: dev }\ndescription: Stops the slot\n");
        let c = command_card("stop", &d, false);
        assert_eq!(c.runs, RunWhen::Auto);
        assert_eq!(
            c.argv.as_deref().unwrap(),
            [
                "pwsh",
                "-NoProfile",
                "-File",
                "tools/Stop.ps1",
                "-Slot",
                "{slot}"
            ]
        );
        assert_eq!(c.working_dir.as_deref(), Some("tools"));
        assert_eq!(c.description.as_deref(), Some("Stops the slot"));
        assert_eq!(c.env.len(), 2);
        assert!(
            c.env[0].credential.is_some(),
            "a token written inline is flagged"
        );
        assert!(c.env[1].credential.is_none());
        let shell = command_card(
            "x",
            &def("command: \"echo a\\nb\"\nauto_start: false\n"),
            true,
        );
        assert_eq!(shell.runs, RunWhen::WasRunning);
        assert_eq!(
            shell.shell.as_deref(),
            Some("echo a\nb"),
            "raw: the renderer makes the break visible"
        );
    }

    #[test]
    fn the_previous_content_states() {
        assert_eq!(Previous::<u8>::of(false, None), Previous::First);
        assert_eq!(Previous::<u8>::of(true, None), Previous::Unrecorded);
        assert_eq!(
            Previous::of(true, Some(1u8)),
            Previous::Recorded { content: 1 }
        );
        let json = serde_json::to_value(Previous::<u8>::Unrecorded).unwrap();
        assert_eq!(json, serde_json::json!({"state": "unrecorded"}));
    }
}
