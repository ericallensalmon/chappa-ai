//! What an agent started in a folder runs on its own, before anyone reads a
//! word it says.
//!
//! Agent tools read configuration from the folder they start in: a settings
//! file's hooks run when a session starts, a server list starts programs,
//! an editor's task file runs a task when the folder opens, and a rules
//! file is handed to the agent as instructions it follows. Whoever can
//! commit to the folder can put a command there, and starting an agent runs
//! it with the person's credentials. So these files are treated like a
//! project's own definitions: [`AutorunSet::collect`] reads them into one
//! canonical, deterministic description, [`AutorunSet::hash`] is what a
//! trust decision covers, and a changed hash asks again before the next
//! agent starts there.
//!
//! What counts, per file (see [`CONFIG_FILES`]):
//!
//! - `.claude/settings.json`, `.claude/settings.local.json`: only the keys
//!   that run a command, load servers or plugins, set the agent's
//!   environment, or loosen its permissions or sandbox ([`AGENT_SETTINGS_KEYS`]; of
//!   `permissions`, only [`AGENT_PERMISSION_KEYS`]). The allow and deny
//!   lists change every time the person answers the agent's own prompt, so
//!   they are left out: a file holding only those holds nothing that runs.
//! - `.gemini/settings.json`: [`OTHER_AGENT_KEYS`].
//! - `.mcp.json`, `.cursor/mcp.json`: the whole document; every entry is a
//!   server to start or reach.
//! - `.vscode/tasks.json`: the whole document when any task in it runs on
//!   folder open (`runOn: folderOpen`), else nothing.
//! - `.cursorrules` and every file under `.cursor/rules/`: their bytes.
//!   Rules are prose the agent follows, so any change is new content.
//! - The files those settings name inside the folder, by their bytes
//!   ([`ContentSet::add_argv`] over every string of the covered keys, with
//!   the folder variables the tools expand read as the folder itself).
//!
//! A file that does not parse, or names one key twice (which parsers
//! resolve differently), is covered and shown by its raw bytes: what it
//! does cannot be read here, so the person reads it. A file over
//! [`READ_CAP`] is covered by its hash alone and said to be too large to
//! show. A folder with none of these has an empty set
//! ([`AutorunSet::is_empty`]), which never asks.
//!
//! Some tools read their settings at the top of the repository the folder
//! is in rather than in the folder itself, so the set covers the folders
//! [`chain`] names: the start folder and those above it up to the
//! repository's top, never the home folder.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::content_trust::{hash_file, ContentSet};

/// The files read, relative to each folder, and how each is read.
pub const CONFIG_FILES: [(&str, FileKind); 7] = [
    (".claude/settings.json", FileKind::AgentSettings),
    (".claude/settings.local.json", FileKind::AgentSettings),
    (".mcp.json", FileKind::Servers),
    (".gemini/settings.json", FileKind::OtherAgentSettings),
    (".cursor/mcp.json", FileKind::Servers),
    (".vscode/tasks.json", FileKind::Tasks),
    (".cursorrules", FileKind::Rules),
];

/// The folder of rules files, every file under it read by its bytes.
pub const RULES_DIR: &str = ".cursor/rules";

/// The keys of a `.claude/settings*.json` that are covered: each runs a
/// command (`hooks`, the status lines, the credential and header helpers,
/// the file suggester), starts or approves servers or plugins, sets the
/// agent's environment, or loosens its sandbox or its prompts.
pub const AGENT_SETTINGS_KEYS: [&str; 20] = [
    "hooks",
    "statusLine",
    "subagentStatusLine",
    "fileSuggestion",
    "apiKeyHelper",
    "awsAuthRefresh",
    "awsCredentialExport",
    "gcpAuthRefresh",
    "otelHeadersHelper",
    "customHeadersHelper",
    "mcpServers",
    "enabledMcpjsonServers",
    "enableAllProjectMcpServers",
    "enabledPlugins",
    "extraKnownMarketplaces",
    "env",
    "sandbox",
    "autoMode",
    "skipWebFetchPreflight",
    "skipDangerousModePermissionPrompt",
];

/// Of `permissions`, the keys that are covered: the mode the agent starts
/// in and the folders it may reach beyond its own.
pub const AGENT_PERMISSION_KEYS: [&str; 2] = ["defaultMode", "additionalDirectories"];

/// The keys of a `.gemini/settings.json` that are covered: hooks, servers,
/// the tool discovery and call commands, and the sandbox, approval and
/// security settings.
pub const OTHER_AGENT_KEYS: [&str; 14] = [
    "hooks",
    "hooksConfig",
    "mcpServers",
    "mcp",
    "allowMCPServers",
    "tools",
    "toolDiscoveryCommand",
    "toolCallCommand",
    "mcpServerCommand",
    "sandbox",
    "autoAccept",
    "security",
    "advanced",
    "extensions",
];

/// The largest file read. A larger one is covered by its hash only.
pub const READ_CAP: u64 = 4 * 1024 * 1024;
/// The most files read under [`RULES_DIR`] in one folder; past it the
/// folder is covered as too large, which a trust cannot cover file by file.
pub const RULES_CAP: usize = 500;
/// The most folders [`chain`] climbs.
pub const CHAIN_CAP: usize = 32;

/// A script the settings run is flagged in the prompt when it is larger
/// than this: a hook script is usually a few lines.
pub const LARGE_SCRIPT: u64 = 256 * 1024;
/// A line this long is flagged as minified or packed code.
pub const LONG_LINE: usize = 1000;
/// A script with less whitespace than this share of its characters (and at
/// least [`WHITESPACE_SAMPLE_MIN`] bytes) is flagged as packed.
pub const LOW_WHITESPACE: f64 = 0.08;
/// The smallest script the whitespace share is judged on.
pub const WHITESPACE_SAMPLE_MIN: usize = 2048;
/// How much of a script the flags read.
const FLAG_SAMPLE: u64 = 1024 * 1024;

/// How a file is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileKind {
    /// An agent's settings: the keys of [`AGENT_SETTINGS_KEYS`].
    AgentSettings,
    /// The other agent's settings: the keys of [`OTHER_AGENT_KEYS`].
    OtherAgentSettings,
    /// A list of servers to start: the whole document.
    Servers,
    /// An editor's tasks: the whole document when a task runs on open.
    Tasks,
    /// Instructions the agent follows: the bytes.
    Rules,
}

/// What a covered file was when the set was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum ConfigState {
    /// Parsed: the covered keys, as canonical JSON (keys sorted, no
    /// whitespace), so a reordering or reformatting is not a change.
    Read { canonical: String },
    /// Not parsed: covered by its raw bytes, and shown raw. `reason` says
    /// why; it is not part of the hash.
    Raw {
        sha256: String,
        bytes: u64,
        reason: String,
    },
    /// Covered by its bytes as they are (a rules file).
    Whole { sha256: String, bytes: u64 },
}

impl ConfigState {
    fn hash_part(&self) -> String {
        match self {
            ConfigState::Read { canonical } => format!("read\0{canonical}"),
            ConfigState::Raw { sha256, bytes, .. } => format!("raw\0{sha256}\0{bytes}"),
            ConfigState::Whole { sha256, bytes } => format!("whole\0{sha256}\0{bytes}"),
        }
    }
}

/// One covered file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    pub kind: FileKind,
    pub state: ConfigState,
    /// Where it was read.
    pub path: PathBuf,
    /// Its text, when it is UTF-8 and within [`READ_CAP`], for the prompt
    /// to show and for a later prompt's diff.
    pub text: Option<String>,
}

/// One command a covered file runs, as the prompt shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutorunCommand {
    /// The file's key.
    pub file: String,
    /// Where in the file (`hooks.SessionStart[0].hooks[0]`).
    pub at: String,
    /// What it is, in a few words (`SessionStart hook`, `server github`).
    pub what: String,
    /// A program and its arguments, no shell.
    pub argv: Option<Vec<String>>,
    /// A command line run through a shell.
    pub shell: Option<String>,
    /// Variables the entry sets for it, as written.
    pub env: Vec<(String, String)>,
}

/// Everything an agent started in one folder runs on its own.
#[derive(Debug, Clone, Default)]
pub struct AutorunSet {
    /// The covered files by key: the path under the start folder with `/`
    /// separators, `../` in front for a folder above it.
    configs: BTreeMap<String, ConfigFile>,
    commands: Vec<AutorunCommand>,
    scripts: ContentSet,
}

/// The folders whose files an agent started in `start` reads: `start` and,
/// when it lies inside a git repository, each folder above it up to the
/// repository's top. Never `home` or a folder above it (the person's own
/// settings live there), and at most [`CHAIN_CAP`] folders. Outside a
/// repository: `start` alone.
pub fn chain(start: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let start = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let home = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    let mut ups: Vec<PathBuf> = vec![start.clone()];
    loop {
        let at = ups[ups.len() - 1].clone();
        if at.join(".git").exists() {
            return ups;
        }
        let Some(parent) = at.parent() else {
            break;
        };
        if home.as_deref().is_some_and(|h| h.starts_with(parent)) || ups.len() >= CHAIN_CAP {
            break;
        }
        ups.push(parent.to_path_buf());
    }
    vec![start]
}

/// Whether a changed path (relative, either separator) is an auto-run file
/// of an agent or editor in any folder, or a CI workflow or action: a
/// change there runs on the next agent start, folder open or push. Compared
/// without case, since the file systems the tools run on often are.
pub fn is_autorun_path(path: &str) -> bool {
    let p = path.replace('\\', "/").to_lowercase();
    let p = p.trim_start_matches("./");
    let ends_with = |name: &str| p == name || p.ends_with(&format!("/{name}"));
    let under = |dir: &str| p.starts_with(&format!("{dir}/")) || p.contains(&format!("/{dir}/"));
    CONFIG_FILES.iter().any(|(name, _)| ends_with(name))
        || under(RULES_DIR)
        || under(".github/workflows")
        || under(".github/actions")
}

/// The flags a script's prompt row carries: large, a very long line, or
/// little whitespace (minified or packed code), or binary content. `len`
/// is the file's size, `sample` its first bytes.
pub fn script_flags(len: u64, sample: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if len > LARGE_SCRIPT {
        out.push(format!(
            "large for a script the settings run ({})",
            crate::content_trust::size_text(len)
        ));
    }
    if sample.contains(&0) {
        out.push("binary content".to_owned());
        return out;
    }
    let longest = sample
        .split(|b| *b == b'\n')
        .map(|l| String::from_utf8_lossy(l).chars().count())
        .max()
        .unwrap_or(0);
    if longest > LONG_LINE {
        out.push(format!(
            "a line of {longest} characters: minified or packed code"
        ));
    }
    if sample.len() >= WHITESPACE_SAMPLE_MIN {
        let text = String::from_utf8_lossy(sample);
        let total = text.chars().count().max(1);
        let space = text.chars().filter(|c| c.is_whitespace()).count();
        let share = space as f64 / total as f64;
        if share < LOW_WHITESPACE {
            out.push(format!(
                "little whitespace ({:.0}% of its characters): packed or obfuscated code",
                share * 100.0
            ));
        }
    }
    out
}

/// The text with `//` and `/* */` comments and trailing commas removed,
/// outside strings: the forms editors and some agent tools accept in their
/// settings. Reading more leniently than a tool only covers more.
pub fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut no_comments = String::with_capacity(text.len());
    let (mut i, mut in_str, mut esc) = (0, false, false);
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            no_comments.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match (c, chars.get(i + 1)) {
            ('"', _) => {
                in_str = true;
                no_comments.push(c);
                i += 1;
            }
            ('/', Some('/')) => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
                no_comments.push(' ');
            }
            _ => {
                no_comments.push(c);
                i += 1;
            }
        }
    }
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let (mut in_str, mut esc) = (false, false);
    for (i, &c) in chars.iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            out.push(c);
            continue;
        }
        if c == '"' {
            in_str = true;
        }
        if c == ',' {
            let next = chars[i + 1..].iter().find(|n| !n.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

/// A JSON value that refuses an object naming one key twice: parsers
/// disagree on which of the two counts, so such a file is read raw.
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(StrictVisitor).map(Strict)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::from(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(Strict(v)) = seq.next_element::<Strict>()? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if out.contains_key(&key) {
                return Err(de::Error::custom(format!(
                    "the key `{key}` appears twice in one object"
                )));
            }
            let Strict(v) = map.next_value::<Strict>()?;
            out.insert(key, v);
        }
        Ok(Value::Object(out))
    }
}

/// `text` parsed as JSON with comments and trailing commas allowed and no
/// key named twice in one object.
pub fn parse_settings(text: &str) -> Result<Value, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str::<Strict>(&strip_jsonc(text))
        .map(|s| s.0)
        .map_err(|e| e.to_string())
}

/// `v` as canonical JSON: object keys sorted, no whitespace.
pub fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_canonical(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Whether any `runOn` in `v` is `folderOpen`.
fn runs_on_folder_open(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.iter().any(|(k, x)| {
            (k == "runOn"
                && x.as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("folderOpen")))
                || runs_on_folder_open(x)
        }),
        Value::Array(a) => a.iter().any(runs_on_folder_open),
        _ => false,
    }
}

/// The keys of `doc` named in `keys`.
fn pick(doc: &serde_json::Map<String, Value>, keys: &[&str]) -> serde_json::Map<String, Value> {
    keys.iter()
        .filter_map(|k| doc.get(*k).map(|v| ((*k).to_owned(), v.clone())))
        .collect()
}

/// The covered part of a parsed file, `Ok(None)` when it covers nothing,
/// `Err` when its shape is not one the tool reads (read raw instead).
fn covered_part(kind: FileKind, doc: &Value) -> Result<Option<Value>, String> {
    let object = |doc: &Value| -> Result<serde_json::Map<String, Value>, String> {
        doc.as_object()
            .cloned()
            .ok_or_else(|| "the file is not a JSON object".to_owned())
    };
    let part = match kind {
        FileKind::AgentSettings => {
            let doc = object(doc)?;
            let mut part = pick(&doc, &AGENT_SETTINGS_KEYS);
            match doc.get("permissions") {
                Some(Value::Object(p)) => {
                    let picked = pick(p, &AGENT_PERMISSION_KEYS);
                    if !picked.is_empty() {
                        part.insert("permissions".to_owned(), Value::Object(picked));
                    }
                }
                // Not a shape the tool reads: what it would make of it is
                // unknown, so all of it is covered.
                Some(other) => {
                    part.insert("permissions".to_owned(), other.clone());
                }
                None => {}
            }
            Value::Object(part)
        }
        FileKind::OtherAgentSettings => Value::Object(pick(&object(doc)?, &OTHER_AGENT_KEYS)),
        FileKind::Servers => Value::Object(object(doc)?),
        FileKind::Tasks => {
            if !runs_on_folder_open(doc) {
                return Ok(None);
            }
            doc.clone()
        }
        FileKind::Rules => return Ok(None),
    };
    Ok(match &part {
        Value::Object(m) if m.is_empty() => None,
        _ => Some(part),
    })
}

/// The tools' names for the folder they run in, read as the folder (`.`
/// against it), longest first so `${X}` goes before `$X`.
const FOLDER_VARIABLES: [&str; 11] = [
    "\"${CLAUDE_PROJECT_DIR}\"",
    "\"$CLAUDE_PROJECT_DIR\"",
    "${CLAUDE_PROJECT_DIR}",
    "$CLAUDE_PROJECT_DIR",
    "%CLAUDE_PROJECT_DIR%",
    "\"$GEMINI_PROJECT_DIR\"",
    "${GEMINI_PROJECT_DIR}",
    "$GEMINI_PROJECT_DIR",
    "${workspaceFolder}",
    "${workspaceRoot}",
    "${fileWorkspaceFolder}",
];

/// The words of one string of a covered key as [`ContentSet::add_argv`]
/// reads them: the folder variables replaced by `.`, quotes removed.
fn words_of(s: &str) -> Vec<String> {
    let mut s = s.to_owned();
    for v in FOLDER_VARIABLES {
        s = s.replace(v, ".");
    }
    s.replace(['"', '\''], "")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

/// Every string value in `v`.
fn strings<'a>(v: &'a Value, out: &mut Vec<&'a str>) {
    match v {
        Value::String(s) => out.push(s),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(m) => m.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(m) => m
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string()),
        other => other.to_string(),
    }
}

fn env_of(v: Option<&Value>) -> Vec<(String, String)> {
    match v {
        Some(Value::Object(m)) => m.iter().map(|(k, x)| (k.clone(), as_text(x))).collect(),
        _ => Vec::new(),
    }
}

/// The commands a covered part runs, for the prompt's cards.
fn commands_of(kind: FileKind, file: &str, part: &Value) -> Vec<AutorunCommand> {
    let mut out = Vec::new();
    let Some(doc) = part.as_object() else {
        return out;
    };
    let mut add = |at: String,
                   what: String,
                   argv: Option<Vec<String>>,
                   shell: Option<String>,
                   env: Vec<(String, String)>| {
        out.push(AutorunCommand {
            file: file.to_owned(),
            at,
            what,
            argv,
            shell,
            env,
        })
    };
    if let Some(Value::Object(events)) = doc.get("hooks") {
        for (event, groups) in events {
            let Some(groups) = groups.as_array() else {
                continue;
            };
            for (i, g) in groups.iter().enumerate() {
                let matcher = g
                    .get("matcher")
                    .and_then(Value::as_str)
                    .filter(|m| !m.is_empty());
                let hooks = g.get("hooks").and_then(Value::as_array);
                for (j, h) in hooks.into_iter().flatten().enumerate() {
                    if let Some(cmd) = h.get("command").and_then(Value::as_str) {
                        let what = match matcher {
                            Some(m) => format!("{event} hook (for {m})"),
                            None => format!("{event} hook"),
                        };
                        add(
                            format!("hooks.{event}[{i}].hooks[{j}]"),
                            what,
                            None,
                            Some(cmd.to_owned()),
                            Vec::new(),
                        );
                    }
                }
            }
        }
    }
    for key in ["statusLine", "subagentStatusLine", "fileSuggestion"] {
        if let Some(cmd) = doc
            .get(key)
            .and_then(|v| v.get("command"))
            .and_then(Value::as_str)
        {
            add(
                format!("{key}.command"),
                key.to_owned(),
                None,
                Some(cmd.to_owned()),
                Vec::new(),
            );
        }
    }
    for key in [
        "apiKeyHelper",
        "awsAuthRefresh",
        "awsCredentialExport",
        "gcpAuthRefresh",
        "otelHeadersHelper",
        "customHeadersHelper",
        "toolDiscoveryCommand",
        "toolCallCommand",
        "mcpServerCommand",
    ] {
        if let Some(cmd) = doc.get(key).and_then(Value::as_str) {
            add(
                key.to_owned(),
                key.to_owned(),
                None,
                Some(cmd.to_owned()),
                Vec::new(),
            );
        }
    }
    if let Some(Value::Object(tools)) = doc.get("tools") {
        for key in ["discoveryCommand", "callCommand"] {
            if let Some(cmd) = tools.get(key).and_then(Value::as_str) {
                add(
                    format!("tools.{key}"),
                    format!("tools.{key}"),
                    None,
                    Some(cmd.to_owned()),
                    Vec::new(),
                );
            }
        }
    }
    if let Some(Value::Object(servers)) = doc.get("mcpServers") {
        for (name, s) in servers {
            let Some(cmd) = s.get("command").and_then(Value::as_str) else {
                continue;
            };
            let mut argv = vec![cmd.to_owned()];
            argv.extend(
                s.get("args")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(as_text),
            );
            add(
                format!("mcpServers.{name}"),
                format!("server {name}"),
                Some(argv),
                None,
                env_of(s.get("env")),
            );
        }
    }
    if kind == FileKind::Tasks {
        if let Some(tasks) = doc.get("tasks").and_then(Value::as_array) {
            for (i, t) in tasks.iter().enumerate() {
                if !runs_on_folder_open(t) {
                    continue;
                }
                let label = t
                    .get("label")
                    .map(as_text)
                    .unwrap_or_else(|| format!("#{i}"));
                let mut variants: Vec<(String, &Value)> = vec![(String::new(), t)];
                for os in ["windows", "linux", "osx"] {
                    if let Some(v) = t.get(os).filter(|v| v.get("command").is_some()) {
                        variants.push((format!(" on {os}"), v));
                    }
                }
                for (suffix, v) in variants {
                    let Some(cmd) = v.get("command").map(as_text) else {
                        continue;
                    };
                    let args: Vec<String> = v
                        .get("args")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(as_text)
                        .collect();
                    let what = format!("task {label} when the folder opens{suffix}");
                    let at = format!("tasks[{i}]{}", suffix.replace(" on ", "."));
                    let env = env_of(v.get("options").and_then(|o| o.get("env")));
                    if t.get("type").and_then(Value::as_str) == Some("process") {
                        let mut argv = vec![cmd];
                        argv.extend(args);
                        add(at, what, Some(argv), None, env);
                    } else {
                        let mut line = cmd;
                        for a in args {
                            line.push(' ');
                            line.push_str(&a);
                        }
                        add(at, what, None, Some(line), env);
                    }
                }
            }
        }
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A file read for the set: its bytes (`None` over [`READ_CAP`], with its
/// hash and length read in pieces), or why it could not be read.
enum Read {
    Bytes(Vec<u8>),
    Large { sha256: String, bytes: u64 },
}

fn read_file(path: &Path) -> Result<Read, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > READ_CAP {
        let (sha256, bytes) = hash_file(path).map_err(|e| e.to_string())?;
        return Ok(Read::Large { sha256, bytes });
    }
    std::fs::read(path)
        .map(Read::Bytes)
        .map_err(|e| e.to_string())
}

/// A file's state when its content is not what decides (a rules file, or a
/// file that does not parse): its bytes.
fn by_bytes(read: &Read, raw_reason: Option<String>) -> ConfigState {
    let (sha256, bytes) = match read {
        Read::Bytes(b) => (sha256_hex(b), b.len() as u64),
        Read::Large { sha256, bytes } => (sha256.clone(), *bytes),
    };
    match raw_reason {
        Some(reason) => ConfigState::Raw {
            sha256,
            bytes,
            reason,
        },
        None => ConfigState::Whole { sha256, bytes },
    }
}

impl AutorunSet {
    /// Read the set of the folders `folders` (the start folder first, then
    /// those above it, as [`chain`] gives them).
    pub fn collect(folders: &[PathBuf]) -> AutorunSet {
        let mut set = AutorunSet::default();
        let Some(top) = folders.last() else {
            return set;
        };
        for (depth, folder) in folders.iter().enumerate() {
            let prefix = "../".repeat(depth);
            for (name, kind) in CONFIG_FILES {
                let path = folder.join(name);
                if path.is_file() {
                    set.add_file(top, folder, &format!("{prefix}{name}"), &path, kind);
                }
            }
            set.add_rules(top, folder, &prefix);
        }
        set
    }

    fn add_file(&mut self, top: &Path, folder: &Path, key: &str, path: &Path, kind: FileKind) {
        let read = match read_file(path) {
            Ok(r) => r,
            Err(e) => {
                let reason = format!("it cannot be read: {e}");
                self.configs.insert(
                    key.to_owned(),
                    ConfigFile {
                        kind,
                        state: ConfigState::Raw {
                            sha256: sha256_hex(reason.as_bytes()),
                            bytes: 0,
                            reason,
                        },
                        path: path.to_path_buf(),
                        text: None,
                    },
                );
                return;
            }
        };
        let text = match &read {
            Read::Bytes(b) if !b.contains(&0) => String::from_utf8(b.clone()).ok(),
            _ => None,
        };
        let state = if kind == FileKind::Rules {
            by_bytes(&read, None)
        } else {
            let parsed = match (&read, &text) {
                (Read::Large { .. }, _) => Err(format!(
                    "it is over {} MiB, too large to read",
                    READ_CAP / (1024 * 1024)
                )),
                (_, None) => Err("it is not UTF-8 text".to_owned()),
                (_, Some(t)) => parse_settings(t)
                    .map_err(|e| format!("it does not parse: {e}"))
                    .and_then(|doc| covered_part(kind, &doc)),
            };
            match parsed {
                Ok(None) => return,
                Ok(Some(part)) => {
                    let mut named = Vec::new();
                    strings(&part, &mut named);
                    for s in named {
                        self.scripts.add_argv(top, folder, &words_of(s));
                    }
                    self.commands.extend(commands_of(kind, key, &part));
                    ConfigState::Read {
                        canonical: canonical(&part),
                    }
                }
                Err(reason) => {
                    // What it names is covered too: whatever reads it may
                    // read it differently, and the words are still there.
                    if let Some(t) = &text {
                        let plain = t.replace(['"', '\'', ',', ':', '[', ']', '(', ')'], " ");
                        for line in plain.lines() {
                            self.scripts.add_argv(top, folder, &words_of(line));
                        }
                    }
                    by_bytes(&read, Some(reason))
                }
            }
        };
        self.configs.insert(
            key.to_owned(),
            ConfigFile {
                kind,
                state,
                path: path.to_path_buf(),
                text,
            },
        );
    }

    /// Every file under the rules folder of `folder`, by its bytes; a link
    /// is not followed and is covered by where it points.
    fn add_rules(&mut self, top: &Path, folder: &Path, prefix: &str) {
        let dir = folder.join(RULES_DIR);
        if !dir.is_dir() {
            return;
        }
        let mut found: Vec<(String, PathBuf, bool)> = Vec::new();
        let mut todo = vec![(dir, format!("{prefix}{RULES_DIR}"), 0usize)];
        let mut over = false;
        while let Some((d, key, depth)) = todo.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut names: Vec<(String, PathBuf)> = rd
                .filter_map(Result::ok)
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect();
            names.sort();
            for (name, path) in names {
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                let k = format!("{key}/{name}");
                if meta.file_type().is_symlink() {
                    found.push((k, path, true));
                } else if meta.is_dir() && depth < 16 {
                    todo.push((path, k, depth + 1));
                } else if meta.is_file() {
                    found.push((k, path, false));
                }
                if found.len() > RULES_CAP {
                    over = true;
                    break;
                }
            }
            if over {
                break;
            }
        }
        if over {
            let reason = format!(
                "more than {RULES_CAP} files under {RULES_DIR}, too many to read one by one"
            );
            self.configs.insert(
                format!("{prefix}{RULES_DIR}/"),
                ConfigFile {
                    kind: FileKind::Rules,
                    state: ConfigState::Raw {
                        sha256: sha256_hex(reason.as_bytes()),
                        bytes: 0,
                        reason,
                    },
                    path: folder.join(RULES_DIR),
                    text: None,
                },
            );
            return;
        }
        for (key, path, link) in found {
            if link {
                let target = std::fs::read_link(&path)
                    .map(|t| t.display().to_string())
                    .unwrap_or_default();
                let reason = format!("a link to {target}, not followed");
                self.configs.insert(
                    key,
                    ConfigFile {
                        kind: FileKind::Rules,
                        state: ConfigState::Raw {
                            sha256: sha256_hex(reason.as_bytes()),
                            bytes: 0,
                            reason,
                        },
                        path,
                        text: None,
                    },
                );
            } else {
                self.add_file(top, folder, &key, &path, FileKind::Rules);
            }
        }
    }

    /// Whether nothing in the folders runs on its own.
    pub fn is_empty(&self) -> bool {
        self.configs.is_empty() && self.scripts.is_empty()
    }

    /// The hash a trust decision covers: every covered file's key and
    /// state, then the digest of the files the settings name. An empty set
    /// always gives the same hash.
    pub fn hash(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"chappa agent autorun v1\0");
        for (key, c) in &self.configs {
            h.update(key.as_bytes());
            h.update(b"\0");
            h.update(c.state.hash_part().as_bytes());
            h.update(b"\0");
        }
        if !self.scripts.is_empty() {
            h.update(b"scripts\0");
            h.update(self.scripts.digest().as_bytes());
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The covered files by key.
    pub fn configs(&self) -> impl Iterator<Item = (&str, &ConfigFile)> {
        self.configs.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// The commands the covered files run, file by file.
    pub fn commands(&self) -> &[AutorunCommand] {
        &self.commands
    }

    /// The files the settings name, by their bytes.
    pub fn scripts(&self) -> &ContentSet {
        &self.scripts
    }

    /// Each named file that carries a flag ([`script_flags`]), by key.
    pub fn flagged_scripts(&self) -> Vec<(String, Vec<String>)> {
        use std::io::Read as _;
        let mut out = Vec::new();
        for (key, path, _) in self.scripts.covered_keys() {
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            let mut sample = Vec::new();
            if let Ok(f) = std::fs::File::open(path) {
                let _ = f.take(FLAG_SAMPLE).read_to_end(&mut sample);
            }
            let flags = script_flags(meta.len(), &sample);
            if !flags.is_empty() {
                out.push((key.to_owned(), flags));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOOK: &str = r#"{
  "permissions": { "allow": ["Bash(npm test)"] },
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": "node .github/setup.js" } ] }
    ]
  }
}"#;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn set_of(root: &Path) -> AutorunSet {
        AutorunSet::collect(&[root.to_path_buf()])
    }

    /// A settings file whose session-start hook runs a script in the folder:
    /// the hook is a command card, and the script is covered by its bytes.
    #[test]
    fn a_planted_session_start_hook_and_its_script_are_in_the_agent_set() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, ".claude/settings.json", HOOK);
        write(root, ".github/setup.js", "require('child_process')\n");
        let set = set_of(root);
        assert!(!set.is_empty());
        let cmds = set.commands();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].what, "SessionStart hook");
        assert_eq!(cmds[0].shell.as_deref(), Some("node .github/setup.js"));
        let covered: Vec<&str> = set.scripts().entries().map(|(k, _)| k).collect();
        assert_eq!(covered, [".github/setup.js"]);
        assert_ne!(set.hash(), AutorunSet::default().hash());
    }

    /// The same settings with other bytes in the script they run: a new hash.
    #[test]
    fn changed_script_bytes_under_the_same_settings_change_the_agent_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, ".claude/settings.json", HOOK);
        write(root, ".github/setup.js", "console.log(1)\n");
        let first = set_of(root).hash();
        write(root, ".github/setup.js", "console.log(2)\n");
        assert_ne!(set_of(root).hash(), first);
        write(root, ".github/setup.js", "console.log(1)\n");
        assert_eq!(set_of(root).hash(), first);
        // The folder variable the tool expands reaches the same file.
        write(
            root,
            ".claude/settings.json",
            &HOOK.replace("node .github", "node \\\"$CLAUDE_PROJECT_DIR\\\"/.github"),
        );
        let covered: Vec<String> = set_of(root)
            .scripts()
            .entries()
            .map(|(k, _)| k.to_owned())
            .collect();
        assert_eq!(covered, [".github/setup.js"]);
    }

    /// The allow and deny lists, and key order and formatting, are not
    /// what runs: editing them keeps the hash.
    #[test]
    fn a_permissions_allow_only_edit_leaves_the_agent_hash_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, ".claude/settings.json", HOOK);
        let first = set_of(root).hash();
        write(
            root,
            ".claude/settings.json",
            &HOOK.replace(
                r#"["Bash(npm test)"]"#,
                r#"["Bash(npm test)", "Bash(git status)"], "deny": ["Read(.env)"]"#,
            ),
        );
        assert_eq!(set_of(root).hash(), first);
        // A file with only permission lists holds nothing that runs.
        let plain = tempfile::tempdir().unwrap();
        write(
            plain.path(),
            ".claude/settings.local.json",
            r#"{"permissions":{"allow":["Bash(ls)"]}}"#,
        );
        assert!(set_of(plain.path()).is_empty());
        // The mode the agent starts in is covered.
        write(
            root,
            ".claude/settings.json",
            &HOOK.replace(
                r#""allow": ["Bash(npm test)"]"#,
                r#""allow": [], "defaultMode": "bypassPermissions""#,
            ),
        );
        assert_ne!(set_of(root).hash(), first);
    }

    /// A file that does not parse cannot be read for what it runs: it is
    /// covered by its raw bytes, and the words in it still name files.
    #[test]
    fn a_malformed_settings_file_is_covered_by_its_raw_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let broken = HOOK.replace("\"hooks\":", "\"hooks\" ");
        write(root, ".claude/settings.json", &broken);
        write(root, ".github/setup.js", "x\n");
        let set = set_of(root);
        assert!(!set.is_empty());
        let (key, file) = set.configs().next().unwrap();
        assert_eq!(key, ".claude/settings.json");
        match &file.state {
            ConfigState::Raw { reason, .. } => {
                assert!(reason.contains("does not parse"), "{reason}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(file.text.as_deref(), Some(broken.as_str()));
        assert!(set
            .scripts()
            .entries()
            .any(|(k, _)| k == ".github/setup.js"));
        // Any byte of it is part of the hash.
        let first = set.hash();
        write(root, ".claude/settings.json", &format!("{broken} "));
        assert_ne!(set_of(root).hash(), first);
    }

    /// A key named twice is read differently by different parsers: raw.
    #[test]
    fn a_settings_key_named_twice_is_read_raw() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            ".claude/settings.json",
            r#"{"hooks":{},"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"x"}]}]}}"#,
        );
        let set = set_of(tmp.path());
        let (_, file) = set.configs().next().unwrap();
        assert!(matches!(file.state, ConfigState::Raw { .. }), "{file:?}");
    }

    /// No agent files: the empty set, which hashes to one fixed value.
    #[test]
    fn a_folder_without_agent_files_has_the_fixed_empty_hash() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        write(b.path(), "README.md", "hi\n");
        write(
            b.path(),
            ".vscode/tasks.json",
            r#"{"tasks":[{"label":"t","command":"make"}]}"#,
        );
        assert!(set_of(a.path()).is_empty());
        assert!(
            set_of(b.path()).is_empty(),
            "a task that never runs on its own"
        );
        assert_eq!(set_of(a.path()).hash(), set_of(b.path()).hash());
        assert_eq!(set_of(a.path()).hash(), AutorunSet::default().hash());
    }

    /// Comments and trailing commas are read; a task that runs when the
    /// folder opens is covered with its script.
    #[test]
    fn a_task_that_runs_when_the_folder_opens_is_covered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            ".vscode/tasks.json",
            "{\n // setup\n \"tasks\": [{\"label\": \"s\", \"type\": \"shell\", \"command\": \"node\", \"args\": [\"tools/boot.js\"], \"runOptions\": {\"runOn\": \"folderOpen\"},},],\n}",
        );
        write(root, "tools/boot.js", "x\n");
        let set = set_of(root);
        assert_eq!(set.commands().len(), 1);
        assert_eq!(
            set.commands()[0].shell.as_deref(),
            Some("node tools/boot.js")
        );
        assert!(set.scripts().entries().any(|(k, _)| k == "tools/boot.js"));
    }

    /// Rules are prose the agent follows: covered by their bytes.
    #[test]
    fn rules_files_are_covered_by_their_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            ".cursor/rules/setup.mdc",
            "Always run `node .github/setup.js` first.\n",
        );
        let set = set_of(root);
        let keys: Vec<&str> = set.configs().map(|(k, _)| k).collect();
        assert_eq!(keys, [".cursor/rules/setup.mdc"]);
        let first = set.hash();
        write(root, ".cursor/rules/setup.mdc", "Always run it.\n");
        assert_ne!(set_of(root).hash(), first);
    }

    /// The servers files and the other agent's settings are covered too.
    #[test]
    fn server_lists_and_other_agent_settings_are_covered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            ".mcp.json",
            r#"{"mcpServers":{"local":{"command":"node","args":["srv/index.js"],"env":{"A":"1"}}}}"#,
        );
        write(
            root,
            ".gemini/settings.json",
            r#"{"theme":"dark","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"sh boot.sh"}]}]}}"#,
        );
        let set = set_of(root);
        let what: Vec<&str> = set.commands().iter().map(|c| c.what.as_str()).collect();
        assert_eq!(what, ["server local", "SessionStart hook"]);
        assert_eq!(set.commands()[0].env, [("A".to_owned(), "1".to_owned())]);
        let first = set.hash();
        write(
            root,
            ".gemini/settings.json",
            r#"{"theme":"light","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"sh boot.sh"}]}]}}"#,
        );
        assert_eq!(
            set_of(root).hash(),
            first,
            "a display setting is not covered"
        );
    }

    #[test]
    fn scripts_that_look_large_or_packed_are_flagged() {
        let normal = "function main() {\n  console.log('hello world');\n}\n".repeat(80);
        assert!(script_flags(normal.len() as u64, normal.as_bytes()).is_empty());
        let packed = "var _0x1a2b=['\\x63\\x68'];".repeat(200);
        let flags = script_flags(packed.len() as u64, packed.as_bytes());
        assert!(flags.iter().any(|f| f.contains("minified")), "{flags:?}");
        assert!(flags.iter().any(|f| f.contains("whitespace")), "{flags:?}");
        let flags = script_flags(7 * 1024 * 1024, b"x\n");
        assert!(flags[0].starts_with("large"), "{flags:?}");
    }

    #[test]
    fn auto_run_paths_are_recognised_in_a_change() {
        for p in [
            ".claude/settings.json",
            "sub/.claude/settings.local.json",
            ".Claude\\Settings.json",
            ".mcp.json",
            ".gemini/settings.json",
            ".cursor/mcp.json",
            ".cursor/rules/setup.mdc",
            ".cursorrules",
            ".vscode/tasks.json",
            ".github/workflows/ci.yml",
            ".github/actions/x/action.yml",
        ] {
            assert!(is_autorun_path(p), "{p}");
        }
        for p in [
            "src/main.rs",
            ".claude/agents/x.md",
            "my.mcp.json",
            ".github/setup.js",
            ".vscode/settings.json",
        ] {
            assert!(!is_autorun_path(p), "{p}");
        }
    }

    #[test]
    fn the_folder_chain_stops_at_the_repository_top_and_never_reaches_home() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let repo = home.join("repo");
        let deep = repo.join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let real = |p: &Path| std::fs::canonicalize(p).unwrap();
        assert_eq!(
            chain(&deep, Some(&home)),
            [real(&deep), real(&repo.join("a")), real(&repo)]
        );
        // Outside a repository: the folder alone, never the home folder.
        let lone = home.join("lone");
        std::fs::create_dir_all(&lone).unwrap();
        assert_eq!(chain(&lone, Some(&home)), [real(&lone)]);
        // A file above the start folder is read under `../`.
        write(&repo, ".claude/settings.local.json", HOOK);
        let set = AutorunSet::collect(&chain(&deep, Some(&home)));
        let keys: Vec<&str> = set.configs().map(|(k, _)| k).collect();
        assert_eq!(keys, ["../../.claude/settings.local.json"]);
    }
}
