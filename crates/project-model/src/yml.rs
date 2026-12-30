//! `chappa.yml` parse + defaults + working-dir containment.
//!
//! The rules this parser enforces, each one deliberate:
//!
//! - `auto_start` defaults TRUE, `auto_restart` false: a project you open
//!   should come up, but a process you stopped should stay stopped.
//! - Unknown keys at any level are ignored rather than rejected, so a file
//!   written by a newer version still loads here — but each one is logged
//!   once, so a typo is discoverable instead of silently inert.
//! - A blank or comment-only file is a valid config with an EMPTY process
//!   map, not a parse error.
//! - `working_dir` must resolve INSIDE the project root: parent traversal
//!   and symlink escapes are rejected, while ABSOLUTE paths that land
//!   inside the root are accepted. A process whose working_dir is invalid
//!   is reported per-process and the config still loads; that one process
//!   fails at spawn time.
//! - File cap 1MB; larger files are refused (`load` → None).
//!
//! `ProcessDef`'s field order is the order a written file gets, so a
//! write→load roundtrip preserves key order (IndexMap, and YAML maps that
//! keep their order).
//!
//! ## Write-back passthrough
//! The app WRITES this file, and a human edits it too, so a write-back must
//! not quietly discard what it did not understand. Every level of the model
//! carries an `unknown: IndexMap<String, stack_core::yaml::Value>` flattened
//! passthrough: a key this version does not model (a newer field, a user's
//! own annotation) survives with its value and its order among the other
//! unknown keys intact. What the passthrough CANNOT keep, stated here
//! because a write-back silently loses it:
//! - comments (the parse drops them; the first write per file is preceded by
//!   a `chappa.yml.chappa-bak` copy — see `writeback.rs`);
//! - the POSITION of unknown keys relative to the known ones: serde's
//!   `flatten` emits them after the modelled fields;
//! - explicit `null`s for known optional keys (`icon: null`,
//!   `working_dir: null`) — they re-emit as the key being absent, which
//!   loads identically (both mean "default");
//! - scalar spelling (quoting style, flow vs block
//!   collections, anchors/aliases — resolved on parse).

use std::fs;
use std::path::{Component, Path, PathBuf};

use indexmap::IndexMap;
use log::warn;
use serde::{Deserialize, Serialize};
use stack_core::yaml::Value as YamlValue;

/// Hard cap on the project file size (larger configs are refused).
pub const MAX_YML_BYTES: usize = 1 << 20; // 1 MiB

/// The project-file name: chappa-ai's own per-project process file,
/// always, with no toggle. This crate reads, watches and backwrites exactly
/// this one name and no other; every site refers to this constant, so a
/// stray literal is a bug.
pub const CHAPPA_YML_NAME: &str = "chappa.yml";

/// One project process. Field order = the example descriptor's order, then the
/// passthrough of keys chappa-ai does not model.
///
/// `env` is an `IndexMap`: a `BTreeMap` re-sorted the user's
/// variables alphabetically on write-back, which the "order too" rule
/// forbids. Spawn semantics are unchanged (the actor applies them as a set).
///
/// `PartialEq` only: the passthrough values can carry floats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessDef {
    /// Required. A string runs via the platform execution profile (`cmd /C`
    /// Windows, `sh -c` elsewhere — see src-tauri/src/projects.rs); a list
    /// runs its first word directly with the rest as arguments, no shell.
    pub command: CommandLine,
    /// `None` = project root. Must resolve inside the project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<PathBuf>,
    /// Default TRUE (documented default).
    #[serde(default = "default_auto_start")]
    pub auto_start: bool,
    #[serde(default)]
    pub auto_restart: bool,
    /// Glob patterns, matched relative to the project root. Invalid globs are
    /// ignored, never fail the config.
    #[serde(default)]
    pub restart_when_changed: Vec<String>,
    #[serde(default)]
    pub env: IndexMap<String, String>,
    /// `source: {}` marks the command as a SOURCE: a local process that
    /// serves work items, pull requests, attention items or an environment
    /// over loopback HTTP. The app hands it a loopback address and a token
    /// in its environment at spawn and polls it from Rust. `None` = an
    /// ordinary command. Written as `source: {}` (a bare `source:` reads as
    /// null, which is "absent").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceOptions>,
    /// How long, in whole seconds, this command gets to stop on its own
    /// (Ctrl+C, then the kill at the end) when it is stopped or replaced by
    /// a restart. `None` = the app's setting for that kind of stop; 0 = stop
    /// at once. At most [`MAX_STOP_GRACE_S`]: a larger value refuses the
    /// file rather than run with a period nobody wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace: Option<u32>,
    /// What output of this command, while its pane is hidden, earns a
    /// notice in the sidebar ([`ActivityNotice`]). `None` = the app's
    /// setting for all commands. Display only: it changes nothing that
    /// runs, so it is left out of the trust hash ([`trust_file_hash`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<ActivityNotice>,
    /// Keys chappa-ai does not model, preserved verbatim through write-back.
    #[serde(default, flatten, skip_serializing_if = "IndexMap::is_empty")]
    pub unknown: IndexMap<String, YamlValue>,
}

/// A command's `notify:` value: which hidden output earns a notice.
///
/// ```yaml
/// notify: prompts   # only a bell, a notification, `blocked`, or an error exit
/// notify: output    # any output while the pane is hidden
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivityNotice {
    Output,
    Prompts,
}

/// The key [`ProcessDef::notify`] is written under.
const NOTIFY_KEY: &str = "notify:";

/// The hash a project (or workspace) file is trusted by: its content hash,
/// with every command's `notify:` line left out. A `notify:` value only
/// decides what the sidebar marks, so changing it must not ask for trust
/// again.
///
/// A line is left out only when doing so is provably harmless: the file
/// without those lines must parse to exactly the file with every `notify`
/// cleared (a `notify:` line inside a multi-line command, or one written in
/// a flow mapping, fails that check). Otherwise, and for a file with no such
/// line, the hash is the plain content hash, so files without the key keep
/// the hash their trust records already hold.
pub fn trust_file_hash(bytes: &[u8]) -> String {
    match without_notify_lines(bytes) {
        Some(stripped) => crate::hash::content_hash(stripped.as_bytes()),
        None => crate::hash::content_hash(bytes),
    }
}

/// `bytes` without its indented `notify:` lines, when there are some and
/// removing them changes nothing but the `notify` values.
fn without_notify_lines(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut stripped = String::with_capacity(text.len());
    let mut removed = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim_start_matches(' ');
        if body.len() < line.len() && body.starts_with(NOTIFY_KEY) {
            removed = true;
        } else {
            stripped.push_str(line);
        }
    }
    if !removed {
        return None;
    }
    let mut full = ProjectYml::parse(text).ok()?;
    for def in full.processes.values_mut() {
        def.notify = None;
    }
    let rest = ProjectYml::parse(&stripped).ok()?;
    (rest == full).then_some(stripped)
}

/// The longest `stop_grace` a command can ask for, in seconds.
pub const MAX_STOP_GRACE_S: u32 = 60;

/// `Err` naming the command when its `stop_grace` is out of range.
pub(crate) fn check_stop_grace(name: Option<&str>, grace: Option<u32>) -> Result<(), String> {
    match grace {
        Some(g) if g > MAX_STOP_GRACE_S => Err(match name {
            Some(name) => format!(
                "chappa.yml: `stop_grace` of `{name}` is {g}; it must be a whole number of seconds from 0 to {MAX_STOP_GRACE_S}"
            ),
            None => format!(
                "stop_grace is {g}; it must be a whole number of seconds from 0 to {MAX_STOP_GRACE_S}"
            ),
        }),
        _ => Ok(()),
    }
}

impl Default for ProcessDef {
    fn default() -> Self {
        Self {
            command: CommandLine::default(),
            working_dir: None,
            auto_start: default_auto_start(),
            auto_restart: false,
            restart_when_changed: Vec::new(),
            env: IndexMap::new(),
            source: None,
            stop_grace: None,
            notify: None,
            unknown: IndexMap::new(),
        }
    }
}

/// The options under a command's `source:` key, read on demand
/// ([`SourceOptions::needs`], [`SourceOptions::root`]); every key is
/// carried through write-back untouched so a file written for
/// a newer version keeps its options. An empty map is the common spelling
/// (`source: {}`) and means "this command is a source, defaults for all".
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SourceOptions {
    #[serde(default, flatten)]
    pub options: IndexMap<String, YamlValue>,
}

impl SourceOptions {
    /// The `needs:` list as written: what the source declares it does
    /// beyond reading and loading its own files (the app reads each word).
    /// A `needs` that is not a list of text is an error, never ignored.
    pub fn needs(&self) -> Result<Vec<String>, String> {
        match self.options.get("needs") {
            None | Some(YamlValue::Null) => Ok(Vec::new()),
            Some(YamlValue::Sequence(items)) => items
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| "every entry of `needs` must be text".to_owned())
                })
                .collect(),
            Some(_) => Err("`needs` must be a list".to_owned()),
        }
    }

    /// The `root:` folder as written: a path inside the project or
    /// workspace folder, holding the source's script, that the source's
    /// trust covers instead of the whole folder (the app checks where it
    /// leads before anything starts). A `root` that is not text is an
    /// error, never ignored: a source quietly trusted by a wider folder than
    /// written would be asked about the wrong thing.
    ///
    /// ```yaml
    /// source:
    ///   root: tools/status
    ///   needs: [child_process]
    /// ```
    pub fn root(&self) -> Result<Option<String>, String> {
        match self.options.get("root") {
            None | Some(YamlValue::Null) => Ok(None),
            Some(YamlValue::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err("`root` must be a path, written as text".to_owned()),
        }
    }

    /// The `shipped:` name as written: the source is one of the sources
    /// shipped with the app (`forgejo`, `github`), run by the command's
    /// Node from the app's own copy of its files, so the definition names
    /// no path on one machine. The app checks the name and the files.
    ///
    /// ```yaml
    /// command: [node]
    /// source:
    ///   shipped: forgejo
    ///   needs: ["service:forgejo"]
    /// ```
    pub fn shipped(&self) -> Result<Option<String>, String> {
        match self.options.get("shipped") {
            None | Some(YamlValue::Null) => Ok(None),
            Some(YamlValue::String(s)) => Ok(Some(s.trim().to_owned())),
            Some(_) => {
                Err("`shipped` must be the name of a shipped source, written as text".to_owned())
            }
        }
    }
}

fn default_auto_start() -> bool {
    true
}

/// A process's `command`, in either of its two spellings:
///
/// ```yaml
/// command: npm run build && npm start     # Shell: one line for the shell
/// command: [cargo, test, --no-fail-fast]  # Argv: program + args, no shell
/// ```
///
/// A shell line is what most commands want (`&&`, pipes, redirects,
/// `%VAR%`/`$VAR`). The list form is for commands that must not pass through
/// a shell at all: every word reaches the program exactly as written, so
/// nothing in it can be read as shell syntax. On Windows a `.cmd`/`.bat`
/// program is still run by cmd.exe — that is how Windows runs batch files —
/// so name an `.exe` where the guarantee matters.
///
/// Untagged: a string loads as `Shell`, a sequence as `Argv`, and each
/// writes back in the spelling it was read in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CommandLine {
    Shell(String),
    Argv(Vec<String>),
}

impl Default for CommandLine {
    fn default() -> Self {
        CommandLine::Shell(String::new())
    }
}

impl CommandLine {
    /// No program to run: a blank line, an empty list, or a blank first word.
    pub fn is_blank(&self) -> bool {
        match self {
            CommandLine::Shell(line) => line.trim().is_empty(),
            CommandLine::Argv(words) => words.first().is_none_or(|w| w.trim().is_empty()),
        }
    }

    /// The words of a list command; `None` for a shell line.
    pub fn argv(&self) -> Option<&[String]> {
        match self {
            CommandLine::Shell(_) => None,
            CommandLine::Argv(words) => Some(words),
        }
    }

    /// One line for display, copying and the trust prompt. A list renders as
    /// its words, quoted where needed, so the line splits back into the same
    /// list (see [`crate::words`]).
    pub fn display(&self) -> String {
        match self {
            CommandLine::Shell(line) => line.clone(),
            CommandLine::Argv(words) => crate::words::join_words(words),
        }
    }

    /// An edit arrives from the editor as one line. When the command being
    /// replaced was a list, the line is split back into a list, so editing a
    /// list command in the app never quietly turns it into a shell line.
    pub fn keeping_form_of(self, old: &CommandLine) -> CommandLine {
        match (self, old) {
            (CommandLine::Shell(line), CommandLine::Argv(_)) => {
                CommandLine::Argv(crate::words::shell_words(&line))
            }
            (new, _) => new,
        }
    }
}

impl From<&str> for CommandLine {
    fn from(line: &str) -> Self {
        CommandLine::Shell(line.to_owned())
    }
}

impl From<String> for CommandLine {
    fn from(line: String) -> Self {
        CommandLine::Shell(line)
    }
}

impl PartialEq<str> for CommandLine {
    fn eq(&self, other: &str) -> bool {
        matches!(self, CommandLine::Shell(line) if line == other)
    }
}

impl PartialEq<&str> for CommandLine {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

/// The parsed `chappa.yml`. `processes` preserves file order (IndexMap).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectYml {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_initials: Option<String>,
    #[serde(default)]
    pub processes: IndexMap<String, ProcessDef>,
    /// `secretScan:`, the project's own secret-scan options.
    #[serde(
        default,
        rename = "secretScan",
        skip_serializing_if = "Option::is_none"
    )]
    pub secret_scan: Option<SecretScanOptions>,
    /// `broker:`, the credential broker's baseline for this project: the
    /// services agents may reach and the rules for each. Kept as written:
    /// the broker parses it, only from content the person trusted (it is
    /// part of the file, so a change asks for trust again).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker: Option<YamlValue>,
    /// `environments:`, where the project's work is built, checked and run
    /// (see [`crate::environments`]). Kept as written; a parse checks it, so
    /// a file whose section does not read does not load, and nothing in it
    /// can run misread. Part of the file, so its trust hash covers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<YamlValue>,
    /// Top-level keys chappa-ai does not model, preserved through write-back.
    #[serde(default, flatten, skip_serializing_if = "IndexMap::is_empty")]
    pub unknown: IndexMap<String, YamlValue>,
}

/// The project's own secret-scan options:
///
/// ```yaml
/// secretScan:
///   config: tools/gitleaks.toml
/// ```
///
/// `config` names a gitleaks config file, relative to the project folder
/// (it must stay inside it). The file is part of what the project is
/// trusted for, like a command: its content hash joins the trust hash, the
/// trust prompt shows it, and every secret scan of the project uses it only
/// while it is the trusted content (see the app's `scan_config` module and
/// stack-core's `safety::secrets::config`). The shared workspace file takes
/// the same key, relative to its own folder, for the stack runner it starts.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SecretScanOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    /// Keys chappa-ai does not model, preserved through write-back.
    #[serde(default, flatten, skip_serializing_if = "IndexMap::is_empty")]
    pub unknown: IndexMap<String, YamlValue>,
}

impl Default for ProjectYml {
    fn default() -> Self {
        Self {
            name: None,
            icon: None,
            icon_initials: None,
            processes: IndexMap::new(),
            secret_scan: None,
            broker: None,
            environments: None,
            unknown: IndexMap::new(),
        }
    }
}

/// Unknown keys land here via `#[serde(flatten)]` so we can log them once.
#[derive(Debug, Deserialize)]
struct ProjectYmlRaw {
    name: Option<String>,
    icon: Option<String>,
    icon_initials: Option<String>,
    processes: Option<IndexMap<String, ProcessDefRaw>>,
    #[serde(default, rename = "secretScan")]
    secret_scan: Option<SecretScanOptions>,
    #[serde(default)]
    broker: Option<YamlValue>,
    #[serde(default)]
    environments: Option<YamlValue>,
    #[serde(flatten)]
    unknown: IndexMap<String, YamlValue>,
}

impl Default for ProjectYmlRaw {
    fn default() -> Self {
        Self {
            name: None,
            icon: None,
            icon_initials: None,
            processes: None,
            secret_scan: None,
            broker: None,
            environments: None,
            unknown: IndexMap::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct ProcessDefRaw {
    command: CommandLine,
    #[serde(default)]
    working_dir: Option<PathBuf>,
    #[serde(default = "default_auto_start")]
    auto_start: bool,
    #[serde(default)]
    auto_restart: bool,
    #[serde(default)]
    restart_when_changed: Vec<String>,
    #[serde(default)]
    env: IndexMap<String, String>,
    #[serde(default)]
    source: Option<SourceOptions>,
    #[serde(default)]
    stop_grace: Option<u32>,
    #[serde(default)]
    notify: Option<ActivityNotice>,
    #[serde(flatten)]
    unknown: IndexMap<String, YamlValue>,
}

/// Whether `new` is `old` with only the project's display name changed: the
/// two files are the same bytes line for line except one line, which is a
/// top-level `name:` line in both, and both parse to the same project apart
/// from `name`. A name is not something that runs, so a trusted file renamed
/// this way (in another editor, or by a pull) can stay trusted.
///
/// Both checks are needed. The line check alone would accept a `name:`
/// value that changes how the lines after it parse (a block or flow
/// collection opened on that line); the parse check alone would accept
/// any other reformatting, which the person never saw. Anything else,
/// including a `name:` line added or removed, is not a rename.
pub fn differs_only_in_name(old: &[u8], new: &[u8]) -> bool {
    let (Ok(old_text), Ok(new_text)) = (std::str::from_utf8(old), std::str::from_utf8(new)) else {
        return false;
    };
    let old_lines: Vec<&str> = old_text.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = new_text.split_inclusive('\n').collect();
    if old_lines.len() != new_lines.len() {
        return false;
    }
    let mut changed = old_lines.iter().zip(&new_lines).filter(|(a, b)| a != b);
    let Some((a, b)) = changed.next() else {
        return false;
    };
    if changed.next().is_some() || !a.starts_with("name:") || !b.starts_with("name:") {
        return false;
    }
    match (ProjectYml::parse(old_text), ProjectYml::parse(new_text)) {
        (Ok(mut o), Ok(mut n)) => {
            if n.name.as_deref().is_none_or(|s| s.trim().is_empty()) {
                return false;
            }
            o.name = None;
            n.name = None;
            o == n
        }
        _ => false,
    }
}

impl ProjectYml {
    /// Read and parse `<dir>/chappa.yml`. `None` when the file is missing,
    /// larger than 1 MiB, or structurally invalid (e.g. a process without
    /// `command`). A blank or comment-only file is a VALID empty config.
    pub fn load(dir: &Path) -> Option<ProjectYml> {
        Self::load_result(dir).ok()
    }

    /// [`load`](Self::load) with the REASON: the UI shows it while
    /// mutations are disabled ("never write while a load error is
    /// outstanding … visible reason").
    pub fn load_result(dir: &Path) -> Result<ProjectYml, String> {
        Self::load_result_with_hash(dir).map(|(yml, _)| yml)
    }

    /// [`load_result`](Self::load_result) plus the content hash of the exact
    /// bytes that were parsed — the concurrent-change guard compares
    /// it against a re-hash immediately before the atomic rename. One read
    /// serves both parse and hash, so the two can never disagree about which
    /// file version they describe.
    pub fn load_result_with_hash(dir: &Path) -> Result<(ProjectYml, String), String> {
        Self::load_with_bytes(dir).map(|(yml, hash, _)| (yml, hash))
    }

    /// [`load_result`](Self::load_result) plus the trust hash of the bytes
    /// parsed ([`trust_file_hash`]): what a trust decision is about, as
    /// opposed to the content hash a write-back pins.
    pub fn load_with_trust_hash(dir: &Path) -> Result<(ProjectYml, String), String> {
        Self::load_with_bytes(dir).map(|(yml, _, bytes)| (yml, trust_file_hash(&bytes)))
    }

    /// [`load_result_with_hash`](Self::load_result_with_hash) plus the bytes
    /// themselves, for a caller that compares this version of the file with
    /// a later one (see [`differs_only_in_name`]).
    pub fn load_with_bytes(dir: &Path) -> Result<(ProjectYml, String, Vec<u8>), String> {
        let path = dir.join(CHAPPA_YML_NAME);
        let meta = fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.len() as usize > MAX_YML_BYTES {
            warn!("{CHAPPA_YML_NAME} exceeds {MAX_YML_BYTES} bytes; refusing to load");
            return Err(format!("{CHAPPA_YML_NAME} exceeds {MAX_YML_BYTES} bytes"));
        }
        let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = std::str::from_utf8(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        let yml = Self::parse(text)?;
        let hash = crate::hash::content_hash(&bytes);
        Ok((yml, hash, bytes))
    }

    /// Parse `text`. Blank/comment-only → empty config (0.6.4).
    // Not `FromStr`: this returns an Option, and `parse` below carries the
    // error for callers that want it.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Option<ProjectYml> {
        Self::parse(text).ok()
    }

    /// [`from_str`](Self::from_str) with the parser's error text.
    pub fn parse(text: &str) -> Result<ProjectYml, String> {
        if is_blank_or_comment_only(text) {
            return Ok(ProjectYml::default());
        }
        let raw = match stack_core::yaml::from_str::<ProjectYmlRaw>(text) {
            Ok(raw) => raw,
            Err(e) => return Err(format!("chappa.yml: {e}")),
        };
        for key in raw.unknown.keys() {
            warn!("chappa.yml: ignoring unknown top-level key `{key}` (kept for write-back)");
        }
        if let Some(map) = &raw.processes {
            for (name, p) in map {
                check_stop_grace(Some(name), p.stop_grace)?;
            }
        }
        if let Some(section) = &raw.environments {
            crate::environments::parse(section).map_err(|e| format!("chappa.yml: {e}"))?;
        }
        let processes = raw
            .processes
            .map(|map| {
                map.into_iter()
                    .map(|(name, p)| {
                        for key in p.unknown.keys() {
                            warn!(
                                "chappa.yml: ignoring unknown key `{key}` on process `{name}` (kept for write-back)"
                            );
                        }
                        (
                            name,
                            ProcessDef {
                                command: p.command,
                                working_dir: p.working_dir,
                                auto_start: p.auto_start,
                                auto_restart: p.auto_restart,
                                restart_when_changed: p.restart_when_changed,
                                env: p.env,
                                source: p.source,
                                stop_grace: p.stop_grace,
                                notify: p.notify,
                                unknown: p.unknown,
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ProjectYml {
            name: raw.name,
            icon: raw.icon,
            icon_initials: raw.icon_initials,
            processes,
            secret_scan: raw.secret_scan,
            broker: raw.broker,
            environments: raw.environments,
            unknown: raw.unknown,
        })
    }

    /// Serialize back to yaml (key order preserved; used by the
    /// write-back).
    pub fn to_yaml_string(&self) -> Result<String, stack_core::yaml::Error> {
        stack_core::yaml::to_string(self)
    }

    /// Replace `<dir>/chappa.yml` atomically (temp + rename) with this model.
    /// The write-back entry point is `writeback::apply`, which adds the
    /// load-error guard and the one-time backup around this.
    /// Write the project file atomically; answers the trust hash
    /// ([`trust_file_hash`]) of the bytes written, so a caller can trust
    /// exactly what it wrote rather than whatever the file holds when it
    /// looks again.
    pub fn write(&self, dir: &Path) -> Result<String, String> {
        let text = self.to_yaml_string().map_err(|e| e.to_string())?;
        crate::atomic::write_text_atomic(&dir.join(CHAPPA_YML_NAME), &text, "yml.chappa-tmp")?;
        Ok(trust_file_hash(text.as_bytes()))
    }

    // ---- the mutation operations behind the command menu ---------

    /// `+ Add command`: insert a NEW process at the end. The name must be
    /// unused; `def` is validated against `root` (see [`ProcessDef::validate`]).
    pub fn add_process(&mut self, root: &Path, name: &str, def: ProcessDef) -> Result<(), String> {
        let name = valid_name(name)?;
        if self.processes.contains_key(&name) {
            return Err(format!("a command named `{name}` already exists"));
        }
        def.validate(root)?;
        self.processes.insert(name, def);
        Ok(())
    }

    /// `Edit command…`: replace the definition of `old_name`, optionally
    /// renaming it to `new_name`. A rename is a KEY MOVE — the entry keeps its
    /// position in the file. Unknown keys of the old entry are carried over
    /// unless `def` already carries its own (the editor passes them through).
    pub fn edit_process(
        &mut self,
        root: &Path,
        old_name: &str,
        new_name: &str,
        mut def: ProcessDef,
    ) -> Result<(), String> {
        let new_name = valid_name(new_name)?;
        let idx = self
            .processes
            .get_index_of(old_name)
            .ok_or_else(|| format!("no command named `{old_name}`"))?;
        if new_name != old_name && self.processes.contains_key(&new_name) {
            return Err(format!("a command named `{new_name}` already exists"));
        }
        def.command = def.command.keeping_form_of(&self.processes[idx].command);
        def.validate(root)?;
        if def.unknown.is_empty() {
            def.unknown = self.processes[idx].unknown.clone();
        }
        // The editor has no control for `source:` or `stop_grace:`; an edit
        // must not strip them.
        if def.source.is_none() {
            def.source = self.processes[idx].source.clone();
        }
        if def.stop_grace.is_none() {
            def.stop_grace = self.processes[idx].stop_grace;
        }
        if new_name == old_name {
            self.processes[idx] = def;
        } else {
            // Position-preserving key move: drop the old slot (shifting the
            // tail down one), append under the new name, move it back up.
            self.processes.shift_remove_index(idx);
            self.processes.insert(new_name, def);
            let last = self.processes.len() - 1;
            self.processes.move_index(last, idx);
        }
        Ok(())
    }

    /// `Delete command "<name>"`. The tail shifts up (order preserved).
    pub fn remove_process(&mut self, name: &str) -> Result<ProcessDef, String> {
        self.processes
            .shift_remove(name)
            .ok_or_else(|| format!("no command named `{name}`"))
    }

    /// `Duplicate to ▸`: append a copy of `def` under `name`, or — when that
    /// name is taken in THIS file (the same-project duplicate, or two projects
    /// sharing a name) — under `<name> copy`, `<name> copy 2`, … Returns the
    /// name actually used. `def` keeps its unknown keys.
    pub fn duplicate_process(
        &mut self,
        root: &Path,
        name: &str,
        def: ProcessDef,
    ) -> Result<String, String> {
        let base = valid_name(name)?;
        let mut candidate = base.clone();
        let mut n = 1;
        while self.processes.contains_key(&candidate) {
            n += 1;
            candidate = if n == 2 {
                format!("{base} copy")
            } else {
                format!("{base} copy {}", n - 1)
            };
        }
        def.validate(root)?;
        self.processes.insert(candidate.clone(), def);
        Ok(candidate)
    }
}

/// A process name must be non-blank after trimming (a blank yml key would be
/// an unclickable row); the TRIMMED name is what gets stored.
fn valid_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("command name must not be blank".to_owned());
    }
    Ok(name.to_owned())
}

/// True when every non-empty line is a comment — accepted as an
/// empty config (0.6.4): a pure-comment document is not a mapping, so this
/// guard runs before parsing.
fn is_blank_or_comment_only(text: &str) -> bool {
    text.lines()
        .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
}

impl ProcessDef {
    /// Resolve this process's working directory against the project root:
    /// - `None` → `Ok(None)` (caller uses the project root itself);
    /// - relative → `root.join(dir)`, must resolve inside `root`;
    /// - absolute → kept as-is, must resolve inside `root`.
    ///
    /// Symlink escapes are rejected. `Err` marks THIS process invalid — the
    /// config still loads.
    pub fn resolve_working_dir(&self, project_root: &Path) -> Result<Option<PathBuf>, String> {
        match &self.working_dir {
            None => Ok(None),
            Some(dir) => resolve_contained(project_root, dir).map(Some),
        }
    }

    /// Write-back validation: a non-blank command, env keys that
    /// are non-blank, and the containment rule REVALIDATED for
    /// `working_dir` — the editor must not be able to store what the spawn
    /// would refuse. Invalid globs pass (they are ignored at runtime).
    pub fn validate(&self, project_root: &Path) -> Result<(), String> {
        if self.command.is_blank() {
            return Err("command must not be blank".to_owned());
        }
        if let Some(key) = self.env.keys().find(|k| k.trim().is_empty()) {
            return Err(format!(
                "env variable name must not be blank (value `{}`)",
                self.env[key]
            ));
        }
        check_stop_grace(None, self.stop_grace)?;
        self.resolve_working_dir(project_root).map(|_| ())
    }

    /// True when a change between two definitions needs the LIVE process
    /// restarted: only the spawn inputs count. `auto_start`/`auto_restart`
    /// and `stop_grace` are policy read at the next start/exit/stop, and
    /// unknown keys are opaque to chappa-ai — neither justifies killing a
    /// running process (the
    /// watcher guard). `source` IS a spawn input: a source gets its address
    /// and token in the environment, an ordinary command does not.
    pub fn runtime_eq(&self, other: &ProcessDef) -> bool {
        self.command == other.command
            && self.working_dir == other.working_dir
            && self.env == other.env
            && self.restart_when_changed == other.restart_when_changed
            && self.source == other.source
    }

    /// Whether this command is a source (see [`ProcessDef::source`]).
    pub fn is_source(&self) -> bool {
        self.source.is_some()
    }
}

/// The containment algorithm. Exported so tests (and the glue) can exercise it
/// directly. `dir` may be absolute or relative to `root`.
pub fn resolve_contained(root: &Path, dir: &Path) -> Result<PathBuf, String> {
    let joined = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        root.join(dir)
    };
    let resolved = resolve_best_effort(&joined);
    // Resolve the root the same way as the child: canonicalize adds the
    // `\\?\` verbatim prefix on Windows and resolves a symlinked root (macOS
    // `/var` → `/private/var`), so a lexically-normalized root would never
    // prefix-match a canonicalized child.
    let root_resolved = resolve_best_effort(root);
    if resolved.starts_with(&root_resolved) {
        Ok(resolved)
    } else {
        Err(format!(
            "working_dir `{}` resolves outside the project root `{}`",
            dir.display(),
            root.display()
        ))
    }
}

/// Resolve `path` following symlinks for whatever part of it exists (via
/// canonicalize on the longest existing ancestor), then lexically normalize
/// the remainder (`.`/`..`). Handles: non-existent directories, `..` that
/// resolve inside the root, and symlink escapes whose target exists.
fn resolve_best_effort(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if existing.exists() {
            break;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => break,
        }
    }
    // Canonicalize the longest existing ancestor (resolves symlinks + `..`).
    let mut resolved = strip_verbatim(existing.canonicalize().unwrap_or(existing));
    for comp in tail.iter().rev() {
        resolved.push(comp);
    }
    normalize_lexically(&resolved)
}

/// `canonicalize` on Windows returns a `\\?\` verbatim path; strip the prefix
/// so resolved paths compare and display like their inputs (the containment
/// prefix check and process-spawn APIs both want the plain form).
#[allow(unused_mut)]
fn strip_verbatim(mut path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.as_os_str().to_string_lossy().into_owned();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            path = PathBuf::from(format!(r"\\{rest}"));
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            path = PathBuf::from(rest.to_owned());
        }
    }
    path
}

/// Resolve `.` and `..` components purely lexically (no filesystem access).
/// Component-wise, so `/a/b/../c` → `/a/c`; a `..` above the root stays a
/// `..` (never escapes upward past `/`).
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                out.push(comp.as_os_str());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMED: &str =
        "# team file\nname: web\nprocesses:\n  dev:\n    command: npm run dev\n    auto_start: true\n";

    #[test]
    fn a_name_line_edit_alone_is_a_rename() {
        let renamed = NAMED.replace("name: web", "name: \"web app\"");
        assert!(differs_only_in_name(NAMED.as_bytes(), renamed.as_bytes()));
    }

    /// Anything that could change what runs, or that the person did not see
    /// as a rename, is not one.
    #[test]
    fn a_rename_that_touches_anything_else_is_not_a_name_only_change() {
        let not_renames = [
            // Same name line, another line changed too.
            NAMED
                .replace("name: web", "name: app")
                .replace("npm run dev", "npm run evil"),
            // A comment changed alongside.
            NAMED
                .replace("name: web", "name: app")
                .replace("# team file", "# x"),
            // The value opens a flow collection that swallows what follows.
            NAMED.replace("name: web", "name: [web,"),
            // A name line added or removed.
            NAMED.replace("name: web\n", ""),
            format!("name: app\n{}", NAMED.replace("name: web\n", "# moved\n")),
            // Blank name.
            NAMED.replace("name: web", "name: \"\""),
            // Nothing changed.
            NAMED.to_owned(),
        ];
        for new in not_renames {
            assert!(
                !differs_only_in_name(NAMED.as_bytes(), new.as_bytes()),
                "{new:?}"
            );
        }
        // An indented `name:` (a command's own key) is not the project's.
        let nested = "processes:\n  dev:\n    command: x\n    name: a\n";
        assert!(!differs_only_in_name(
            nested.as_bytes(),
            nested.replace("name: a", "name: b").as_bytes()
        ));
    }

    /// The fixture is the example descriptor VERBATIM (fixture-copied here so
    /// tests never depend on the repo file). Key order and explicit `null`s
    /// must round-trip identically.
    const EXAMPLE: &str = r#"# Process config for this project — copy to chappa.yml and adjust.
# Each entry becomes a process tab when the project opens.
#
# Note: shared services (a database, a message broker) have NO entry here on
# purpose. Run them once from whichever project is always open, or from a
# compose file, so a single owner holds the port for every project.
name: chappa-ai
icon: null
processes:
  # Dev server with hot reload. `auto_start` means it comes up with the
  # project; `auto_restart: false` because a crash here should stay visible.
  dev server:
    command: npm run dev
    working_dir: null          # project root
    auto_start: true
    auto_restart: false
    restart_when_changed: []
    env: {}
  # Type-checks in watch mode alongside the dev server.
  typecheck watch:
    command: npm run typecheck -- --watch
    working_dir: null
    auto_start: true
    auto_restart: false
    restart_when_changed: []
    env: {}
  # A one-shot you spawn as a tab when you want it. Not auto_start —
  # it's an interactive run, not a service.
  test runner:
    command: npm test
    working_dir: null
    auto_start: false
    auto_restart: false
    restart_when_changed: []
    env: {}
"#;

    fn example_expected() -> ProjectYml {
        ProjectYml {
            name: Some("chappa-ai".into()),
            icon: None,
            icon_initials: None,
            processes: [
                (
                    "dev server".into(),
                    ProcessDef {
                        command: "npm run dev".into(),
                        working_dir: None,
                        auto_start: true,
                        auto_restart: false,
                        restart_when_changed: vec![],
                        env: IndexMap::new(),
                        source: None,
                        unknown: IndexMap::new(),
                        stop_grace: None,
                        notify: None,
                    },
                ),
                (
                    "typecheck watch".into(),
                    ProcessDef {
                        command: "npm run typecheck -- --watch".into(),
                        working_dir: None,
                        auto_start: true,
                        auto_restart: false,
                        restart_when_changed: vec![],
                        env: IndexMap::new(),
                        source: None,
                        unknown: IndexMap::new(),
                        stop_grace: None,
                        notify: None,
                    },
                ),
                (
                    "test runner".into(),
                    ProcessDef {
                        command: "npm test".into(),
                        working_dir: None,
                        auto_start: false,
                        auto_restart: false,
                        restart_when_changed: vec![],
                        env: IndexMap::new(),
                        source: None,
                        unknown: IndexMap::new(),
                        stop_grace: None,
                        notify: None,
                    },
                ),
            ]
            .into_iter()
            .collect(),
            secret_scan: None,
            broker: None,
            environments: None,
            unknown: IndexMap::new(),
        }
    }

    #[test]
    fn the_environments_section_is_read_checked_and_kept_through_write_back() {
        let text = "processes:\n  web:\n    command: npm run dev\nenvironments:\n  local:\n    kind: local\n    check: npm test\n    exclusive: true\n";
        let yml = ProjectYml::parse(text).unwrap();
        assert!(yml.environments.is_some());
        assert!(yml.unknown.is_empty(), "modelled, not passed through");
        let again = ProjectYml::parse(&yml.to_yaml_string().unwrap()).unwrap();
        assert_eq!(again, yml);
        // A file without the key is as valid as before.
        assert_eq!(
            ProjectYml::parse("processes: {}\n").unwrap().environments,
            None
        );
        // A section that does not read fails the load, with where.
        let bad = "environments:\n  local:\n    kind: lab\n";
        let err = ProjectYml::parse(bad).unwrap_err();
        assert!(err.contains("environments.local"), "{err}");
    }

    #[test]
    fn the_trust_hash_covers_the_environments_section() {
        let base = "processes:\n  web:\n    command: npm run dev\nenvironments:\n  local:\n    verify: { run: ./scripts/check.sh }\n";
        let same = base.to_owned();
        let changed = base.replace("./scripts/check.sh", "./scripts/other.sh");
        let added = format!("{base}  shared:\n    kind: shared\n");
        // The negative control: the same bytes give the same hash.
        assert_eq!(
            trust_file_hash(base.as_bytes()),
            trust_file_hash(same.as_bytes())
        );
        assert_ne!(
            trust_file_hash(base.as_bytes()),
            trust_file_hash(changed.as_bytes())
        );
        assert_ne!(
            trust_file_hash(base.as_bytes()),
            trust_file_hash(added.as_bytes())
        );
        assert!(!differs_only_in_name(base.as_bytes(), changed.as_bytes()));
    }

    #[test]
    fn the_broker_section_is_read_and_kept_through_write_back() {
        let text = "processes:\n  web:\n    command: npm run dev\nbroker:\n  services:\n    t:\n      cli: { program: tool }\n";
        let yml = ProjectYml::parse(text).unwrap();
        assert!(yml.broker.is_some());
        assert!(yml.unknown.is_empty(), "modelled, not passed through");
        let again = ProjectYml::parse(&yml.to_yaml_string().unwrap()).unwrap();
        assert_eq!(again.broker, yml.broker);
    }

    #[test]
    fn secret_scan_config_is_read_and_kept_through_write_back() {
        let text = "processes:\n  web:\n    command: npm run dev\nsecretScan:\n  config: tools/gitleaks.toml\n  later: 1\n";
        let yml = ProjectYml::parse(text).unwrap();
        let scan = yml.secret_scan.clone().unwrap();
        assert_eq!(scan.config.as_deref(), Some("tools/gitleaks.toml"));
        assert!(scan.unknown.contains_key("later"));
        assert!(yml.unknown.is_empty(), "modelled, not passed through");
        let again = ProjectYml::parse(&yml.to_yaml_string().unwrap()).unwrap();
        assert_eq!(again, yml);
        assert_eq!(
            ProjectYml::parse("processes: {}\n").unwrap().secret_scan,
            None
        );
    }

    #[test]
    fn parses_example_descriptor_verbatim_with_exact_equality() {
        let parsed = ProjectYml::from_str(EXAMPLE).expect("example must parse");
        assert_eq!(parsed, example_expected());
        // Process order is preserved (IndexMap) — index assertion is the point.
        let names: Vec<&str> = parsed.processes.keys().map(String::as_str).collect();
        assert_eq!(names, vec!["dev server", "typecheck watch", "test runner"]);
    }

    #[test]
    fn roundtrip_write_load_is_stable_and_order_preserving() {
        let parsed = ProjectYml::from_str(EXAMPLE).unwrap();
        let text = parsed.to_yaml_string().unwrap();
        let again = ProjectYml::from_str(&text).unwrap();
        assert_eq!(parsed, again);
        let names: Vec<&str> = again.processes.keys().map(String::as_str).collect();
        assert_eq!(names, vec!["dev server", "typecheck watch", "test runner"]);
    }

    #[test]
    fn minimal_process_defaults() {
        // Only `command:` present → auto_start TRUE, auto_restart false,
        // empty globs/env, working_dir None.
        let yml = ProjectYml::from_str("processes:\n  build:\n    command: make build\n").unwrap();
        let p = &yml.processes["build"];
        assert_eq!(p.command, "make build");
        assert!(
            p.auto_start,
            "auto_start defaults TRUE (documented default)"
        );
        assert!(!p.auto_restart);
        assert!(p.restart_when_changed.is_empty());
        assert!(p.env.is_empty());
        assert_eq!(p.working_dir, None);
    }

    #[test]
    fn missing_processes_is_an_empty_map() {
        let yml = ProjectYml::from_str("name: proj\n").unwrap();
        assert!(yml.processes.is_empty());
        let yml = ProjectYml::from_str("processes: null\n").unwrap();
        assert!(yml.processes.is_empty());
    }

    #[test]
    fn blank_and_comment_only_files_are_valid_empty_configs() {
        for text in ["", "   \n\t\n", "# nothing here\n\n# still nothing\n"] {
            let yml = ProjectYml::from_str(text);
            assert!(yml.is_some(), "`{text:?}` must load");
            assert!(yml.unwrap().processes.is_empty());
        }
    }

    #[test]
    fn unknown_keys_are_ignored_but_known_values_survive() {
        let yml = ProjectYml::from_str(
            r#"
frobnicate: true
name: chappa-ai
processes:
  build:
    command: make
    bogus_nested: [1, 2]
    auto_start: false
"#,
        )
        .unwrap();
        assert_eq!(yml.name.as_deref(), Some("chappa-ai"));
        assert!(!yml.processes["build"].auto_start);
        assert_eq!(yml.processes["build"].command, "make");
    }

    #[test]
    fn missing_command_fails_the_load() {
        assert!(ProjectYml::from_str("processes:\n  x:\n    auto_start: true\n").is_none());
        assert!(ProjectYml::from_str("processes:\n  x: null\n").is_none());
    }

    #[test]
    fn working_dir_null_is_none_and_resolves_to_root() {
        let yml = ProjectYml::from_str("processes:\n  s:\n    command: a\n    working_dir: null\n")
            .unwrap();
        assert_eq!(yml.processes["s"].working_dir, None);
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            yml.processes["s"].resolve_working_dir(root.path()).unwrap(),
            None
        );
    }

    #[test]
    fn working_dir_containment_table() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("work");
        fs::create_dir(&inside).unwrap();
        // Compare against the root as the resolver sees it: on Windows the
        // temp dir can be handed out as an 8.3 short name (`RUNNER~1`) that
        // canonicalize expands, so the raw tempdir path would never prefix-match.
        let root_resolved = resolve_best_effort(root.path());

        // Accepted: relative inside, absolute inside, `.` → root.
        for (label, dir) in [
            ("relative inside", "work".as_ref()),
            ("absolute inside", inside.as_path()),
            ("dot is root", Path::new(".")),
        ] {
            let resolved = resolve_contained(root.path(), dir)
                .unwrap_or_else(|e| panic!("{label} must be accepted: {e}"));
            assert!(
                resolved.starts_with(&root_resolved),
                "{label}: {resolved:?} must stay under {root_resolved:?}"
            );
        }

        // Rejected: parent traversal, absolute outside, a nonexistent `..`
        // escape, and a symlink escape.
        let outside = tempfile::tempdir().unwrap();
        for (label, dir) in [
            ("parent traversal", "../x".as_ref()),
            ("absolute outside", outside.path()),
            ("lexical .. escape", Path::new("missing/../../x")),
        ] {
            assert!(
                resolve_contained(root.path(), dir).is_err(),
                "{label} must be rejected"
            );
        }
        // The symlink escape is unix-only: `std::os::unix` does not exist on
        // Windows, so an ungated call did not merely fail at runtime — it
        // failed to COMPILE, taking every other project-model test on the host
        // with it. Linux coverage is unchanged.
        #[cfg(unix)]
        {
            let symlink = root.path().join("escape");
            std::os::unix::fs::symlink(outside.path(), &symlink).unwrap();
            assert!(
                resolve_contained(root.path(), symlink.as_path()).is_err(),
                "symlink escape must be rejected"
            );
        }
    }

    #[test]
    fn invalid_working_dir_errors_per_process_but_config_loads() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(CHAPPA_YML_NAME),
            format!(
                "processes:\n  ok:\n    command: echo hi\n  bad:\n    command: echo oops\n    working_dir: {}\n",
                outside.path().display()
            ),
        )
        .unwrap();
        let yml = ProjectYml::load(root.path()).expect("config still loads");
        assert_eq!(yml.processes.len(), 2);
        assert!(yml.processes["ok"].resolve_working_dir(root.path()).is_ok());
        assert!(yml.processes["bad"]
            .resolve_working_dir(root.path())
            .is_err());
    }

    #[test]
    fn load_reads_dir_and_refuses_oversized_files() {
        let root = tempfile::tempdir().unwrap();
        assert!(
            ProjectYml::load(root.path()).is_none(),
            "missing file → None"
        );

        fs::write(
            root.path().join(CHAPPA_YML_NAME),
            "processes:\n  a:\n    command: echo hi\n",
        )
        .unwrap();
        assert_eq!(ProjectYml::load(root.path()).unwrap().processes.len(), 1);

        // Oversized → refused (file cap).
        let big = root.path().join(CHAPPA_YML_NAME);
        fs::write(&big, vec![b'x'; MAX_YML_BYTES + 1]).unwrap();
        assert!(ProjectYml::load(root.path()).is_none());
    }

    #[test]
    fn a_list_command_loads_writes_back_and_stays_a_list_when_edited() {
        let text = "processes:\n  test:\n    command: [cargo, test, \"a b\"]\n  dev:\n    command: npm run dev\n";
        let mut yml = ProjectYml::from_str(text).unwrap();
        let test = &yml.processes["test"].command;
        assert_eq!(
            test.argv(),
            Some(&["cargo".to_owned(), "test".to_owned(), "a b".to_owned()][..])
        );
        assert_eq!(test.display(), r#"cargo test "a b""#);
        assert_eq!(
            yml.processes["dev"].command, "npm run dev",
            "a string stays a shell line"
        );

        // Write-back keeps each spelling.
        let again = ProjectYml::from_str(&yml.to_yaml_string().unwrap()).unwrap();
        assert_eq!(again, yml);

        // The editor sends one line; a list command splits back into a list.
        let root = tempfile::tempdir().unwrap();
        let edited = ProcessDef {
            command: r#"cargo test "c d" --release"#.into(),
            ..ProcessDef::default()
        };
        yml.edit_process(root.path(), "test", "test", edited)
            .unwrap();
        assert_eq!(
            yml.processes["test"].command,
            CommandLine::Argv(vec![
                "cargo".into(),
                "test".into(),
                "c d".into(),
                "--release".into()
            ])
        );
        // A shell command edited stays a shell line.
        let edited = ProcessDef {
            command: "npm run dev -- --port 1".into(),
            ..ProcessDef::default()
        };
        yml.edit_process(root.path(), "dev", "dev", edited).unwrap();
        assert_eq!(yml.processes["dev"].command, "npm run dev -- --port 1");
    }

    /// `source: {}` marks a source and round-trips as written; its options
    /// survive write-back unmodelled; a command without the key is not a
    /// source; a bare `source:` (null) reads as absent.
    #[test]
    fn a_source_key_marks_a_source_and_round_trips() {
        let text = "processes:
  feed:
    command: [node, feed.mjs]
    source: {}
  plain:
    command: npm test
  bare:
    command: x
    source:
";
        let yml = ProjectYml::from_str(text).unwrap();
        assert!(yml.processes["feed"].is_source());
        assert_eq!(yml.processes["feed"].source, Some(SourceOptions::default()));
        assert!(!yml.processes["plain"].is_source());
        assert!(
            !yml.processes["bare"].is_source(),
            "a null source key is absent, not a source"
        );
        let written = yml.to_yaml_string().unwrap();
        assert!(written.contains("source: {}"), "{written}");
        assert!(
            !written.contains(
                "plain:
    command: npm test
    source"
            ),
            "{written}"
        );
        assert_eq!(
            ProjectYml::from_str(&written).unwrap().processes["feed"],
            yml.processes["feed"]
        );

        // Options under the key are kept verbatim through a round trip.
        let text = "processes:
  feed:
    command: x
    source:
      later_option: 7
      nested: {a: b}
";
        let yml = ProjectYml::from_str(text).unwrap();
        let opts = yml.processes["feed"].source.as_ref().unwrap();
        assert_eq!(opts.options["later_option"], YamlValue::from(7));
        let again = ProjectYml::from_str(&yml.to_yaml_string().unwrap()).unwrap();
        assert_eq!(again.processes["feed"].source, yml.processes["feed"].source);

        // An edit from the command editor (which knows nothing of `source:`)
        // keeps the key, like it keeps unknown keys.
        let mut yml = yml;
        let root = tempfile::tempdir().unwrap();
        let edited = ProcessDef {
            command: "y".into(),
            ..ProcessDef::default()
        };
        yml.edit_process(root.path(), "feed", "feed", edited)
            .unwrap();
        assert_eq!(yml.processes["feed"].command, "y");
        assert!(yml.processes["feed"].is_source(), "the edit kept source:");
        assert_eq!(
            yml.processes["feed"].source.as_ref().unwrap().options["later_option"],
            YamlValue::from(7)
        );
    }

    /// Adding or removing `source:` changes what the spawn feeds the process
    /// (the address and token in its environment), so it is a runtime change.
    #[test]
    fn toggling_source_is_a_runtime_change() {
        let plain = ProcessDef {
            command: "x".into(),
            ..ProcessDef::default()
        };
        let source = ProcessDef {
            source: Some(SourceOptions::default()),
            ..plain.clone()
        };
        assert!(!plain.runtime_eq(&source));
        assert!(source.runtime_eq(&source.clone()));
        let auto = ProcessDef {
            auto_restart: true,
            ..source.clone()
        };
        assert!(source.runtime_eq(&auto), "policy fields still do not count");
    }

    #[test]
    fn an_empty_list_or_blank_program_is_a_blank_command() {
        let root = tempfile::tempdir().unwrap();
        for text in [
            "processes:\n  x:\n    command: []\n",
            "processes:\n  x:\n    command: [\" \", a]\n",
        ] {
            let yml = ProjectYml::from_str(text).unwrap();
            assert!(yml.processes["x"].command.is_blank(), "{text}");
            assert!(yml.processes["x"].validate(root.path()).is_err(), "{text}");
        }
    }

    /// `stop_grace` is a command's own grace period: kept through a load
    /// and a write, 0 and 60 accepted, anything above 60, negative or
    /// fractional refuses the file, and the editor (which has no control
    /// for it) never strips it.
    #[test]
    fn stop_grace_is_validated_and_survives_load_write_and_edit() {
        let yml = ProjectYml::parse(
            "processes:
  web:
    command: npm run dev
    stop_grace: 12
  now:
    command: x
    stop_grace: 0
  max:
    command: y
    stop_grace: 60
",
        )
        .unwrap();
        assert_eq!(yml.processes["web"].stop_grace, Some(12));
        assert_eq!(yml.processes["now"].stop_grace, Some(0));
        assert_eq!(yml.processes["max"].stop_grace, Some(60));
        let text = yml.to_yaml_string().unwrap();
        assert!(text.contains("stop_grace: 12"), "{text}");
        assert_eq!(ProjectYml::parse(&text).unwrap(), yml);

        for bad in ["61", "-1", "2.5", "soon"] {
            let err = ProjectYml::parse(&format!(
                "processes:
  web:
    command: x
    stop_grace: {bad}
"
            ))
            .expect_err(bad);
            assert!(
                err.contains("stop_grace") || err.contains("chappa.yml"),
                "{bad}: {err}"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let mut yml = yml;
        let edited = ProcessDef {
            command: CommandLine::Shell("npm run dev -- --port 4000".into()),
            ..ProcessDef::default()
        };
        yml.edit_process(dir.path(), "web", "web", edited).unwrap();
        assert_eq!(yml.processes["web"].stop_grace, Some(12));
        let too_long = ProcessDef {
            command: CommandLine::Shell("x".into()),
            stop_grace: Some(61),
            ..ProcessDef::default()
        };
        assert!(yml.add_process(dir.path(), "slow", too_long).is_err());
    }

    /// `notify:` reads as one of its two words, round-trips as written, is
    /// absent unless written, and any other value refuses the file.
    #[test]
    fn notify_round_trips_and_refuses_an_unknown_word() {
        let yml = ProjectYml::parse(
            "processes:
  web:
    command: npm run dev
    notify: output
  quiet:
    command: x
    notify: prompts
  plain:
    command: y
",
        )
        .unwrap();
        assert_eq!(yml.processes["web"].notify, Some(ActivityNotice::Output));
        assert_eq!(yml.processes["quiet"].notify, Some(ActivityNotice::Prompts));
        assert_eq!(yml.processes["plain"].notify, None);
        let text = yml.to_yaml_string().unwrap();
        assert!(text.contains("notify: output"), "{text}");
        assert!(text.contains("notify: prompts"), "{text}");
        assert_eq!(text.matches("notify").count(), 2, "{text}");
        assert_eq!(ProjectYml::parse(&text).unwrap(), yml);
        assert!(ProjectYml::parse("processes:\n  a:\n    command: x\n    notify: loud\n").is_err());
        // Not a spawn input: a running command is not restarted for it.
        let quiet = ProcessDef {
            notify: Some(ActivityNotice::Prompts),
            ..yml.processes["plain"].clone()
        };
        assert!(yml.processes["plain"].runtime_eq(&quiet));
    }

    const TRUSTED: &str = "# team file
name: web
processes:
  dev:
    command: npm run dev
    auto_start: true
  test:
    command: npm test
";

    /// Adding, changing or removing a command's `notify:` line leaves the
    /// trust hash as it was; a file without the key keeps its plain content
    /// hash, so existing trust records stay valid.
    #[test]
    fn notify_lines_stay_out_of_the_trust_hash() {
        let plain = trust_file_hash(TRUSTED.as_bytes());
        assert_eq!(plain, crate::hash::content_hash(TRUSTED.as_bytes()));
        let with_notify = [
            TRUSTED.replace(
                "    auto_start: true\n",
                "    auto_start: true\n    notify: output\n",
            ),
            TRUSTED.replace(
                "    auto_start: true\n",
                "    notify: prompts\n    auto_start: true\n",
            ),
            TRUSTED.replace("npm test\n", "npm test\n    notify: output   # noisy\n"),
            format!("{TRUSTED}    notify: prompts\n"),
        ];
        for text in &with_notify {
            assert_ne!(
                crate::hash::content_hash(text.as_bytes()),
                plain,
                "the fixture must change the bytes"
            );
            assert_eq!(trust_file_hash(text.as_bytes()), plain, "{text}");
        }
    }

    /// Everything else still changes the trust hash, also when it arrives
    /// together with a `notify:` edit, and a `notify:` line that is part of
    /// something else (a multi-line command, a stack definition, the top
    /// level) is never left out.
    #[test]
    fn a_notify_edit_never_hides_another_change_from_the_trust_hash() {
        let plain = trust_file_hash(TRUSTED.as_bytes());
        // Another change rides along with the notify line: the line is left
        // out, the change is not.
        let both = TRUSTED
            .replace(
                "    auto_start: true\n",
                "    auto_start: true\n    notify: output\n",
            )
            .replace("npm run dev", "npm run evil");
        assert_ne!(trust_file_hash(both.as_bytes()), plain);
        let changed = [
            // The line is text of a multi-line command.
            TRUSTED.replace(
                "    command: npm test\n",
                "    command: |\n      npm test\n      notify: output\n",
            ),
            // Top-level: an unknown key, kept and hashed.
            format!("notify: output\n{TRUSTED}"),
            // Under a key the app does not model.
            format!("{TRUSTED}stacks:\n  db:\n    notify: output\n"),
            // A value that is not one of the two words fails the parse.
            TRUSTED.replace(
                "    auto_start: true\n",
                "    auto_start: true\n    notify: loud\n",
            ),
        ];
        for text in &changed {
            assert_ne!(trust_file_hash(text.as_bytes()), plain, "{text}");
            assert_eq!(
                trust_file_hash(text.as_bytes()),
                crate::hash::content_hash(text.as_bytes()),
                "nothing may be left out of {text}"
            );
        }
    }

    /// A source's `root:` reads as written, absent and null read as unset,
    /// and anything but text is an error rather than the whole folder.
    #[test]
    fn a_source_root_is_read_as_text_or_refused() {
        let yml = ProjectYml::from_str(
            "processes:
  narrow:
    command: [node, tools/status/index.mjs]
    source:
      root: tools/status
  plain:
    command: x
    source: {}
  null:
    command: x
    source:
      root:
  list:
    command: x
    source:
      root: [a, b]
",
        )
        .unwrap();
        let root = |name: &str| yml.processes[name].source.as_ref().unwrap().root();
        assert_eq!(root("narrow").unwrap().as_deref(), Some("tools/status"));
        assert_eq!(root("plain").unwrap(), None);
        assert_eq!(root("null").unwrap(), None);
        assert!(root("list").unwrap_err().contains("`root`"));
        let again = ProjectYml::from_str(&yml.to_yaml_string().unwrap()).unwrap();
        assert_eq!(
            again.processes["narrow"].source,
            yml.processes["narrow"].source
        );
    }
}
