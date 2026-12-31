//! What an agent started with one setup could do if its instructions were
//! hijacked, as facts the app already holds.
//!
//! A setup is an agent tool started in a folder. What it could do follows
//! from three things the app has in hand anyway, and from nothing else:
//!
//! - the tool's launch recipe as the app builds it ([`Recipe`]): the
//!   program and its words, where it runs (on this computer as the person,
//!   as another account, in a container the app does not manage, or
//!   contained, with the containment's network list), the environment
//!   passed by name;
//! - the folder's agent configuration, as the folder's agent-config trust
//!   read it ([`FolderFacts::of`], from an [`AutorunSet`] already in
//!   memory): permission modes and lists, servers, plugins, hooks;
//! - the credential broker's services attached to the project, as the
//!   broker the person set up lists them.
//!
//! Nothing here reads a file, starts a program or opens the network: the
//! facts are derived from values passed in. Settings in the person's own
//! account are never read, so they are always shown as not known. A fact
//! the app does not know is [`Fact::Unknown`] and counts as unsafe.
//!
//! [`Posture::unsafe_reasons`] answers "is this setup unsafe": it runs as
//! the person, reaches the network anywhere, or runs commands without
//! asking. [`Tracker`] keeps each setup's posture from its last start and
//! says, once, when a later start differs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::agent_autorun::{
    parse_settings, parse_toml_settings, AutorunSet, ConfigState, FileKind, TOOLS,
};

/// One fact: known, or not known and why. Not known counts as unsafe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum Fact<T> {
    Known { value: T },
    Unknown { why: String },
}

impl<T> Fact<T> {
    pub fn known(value: T) -> Fact<T> {
        Fact::Known { value }
    }

    pub fn unknown(why: impl Into<String>) -> Fact<T> {
        Fact::Unknown { why: why.into() }
    }

    /// The value, when it is known.
    pub fn value(&self) -> Option<&T> {
        match self {
            Fact::Known { value } => Some(value),
            Fact::Unknown { .. } => None,
        }
    }
}

/// Whose account the agent uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum RunsAs {
    /// The person's own account: anything it can use, the agent can.
    You,
    /// Another local account on this computer.
    Account { name: String },
    /// Inside a container the app does not make or watch (`docker exec`):
    /// what it can reach is up to that container.
    Container { name: String },
    /// In a container the app makes for each start, with only its worktree
    /// mounted.
    Contained { read_only: bool },
}

/// Where the agent can connect to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Network {
    Anywhere,
    /// Only these hosts, as the containment lists them.
    Only {
        hosts: Vec<String>,
    },
}

/// Where the agent can change files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Writes {
    /// Anywhere the person's account can.
    Anywhere,
    /// Anywhere the named account can.
    Account { name: String },
    /// Its worktree only.
    Worktree,
    /// Nothing on this computer (a read-only worktree).
    Nothing,
}

/// Whether the agent runs commands it decides on without asking first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Commands {
    pub without_asking: bool,
    /// What makes it so, in plain words (empty when it asks).
    pub because: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ServerKind {
    /// A server the agent starts or reaches for tools.
    Mcp,
    /// A plugin or extension the agent loads.
    Plugin,
}

/// One server or plugin the folder's settings give the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub name: String,
    pub kind: ServerKind,
    /// The settings file that names it, relative to the start folder.
    pub file: String,
    /// Its calls go through a proxy the app watches. No proxy exists yet,
    /// so this is false for every server.
    pub watched: bool,
    /// It names an exact version (a server fetched by name at its latest
    /// version, or reached at a web address, can change under the agent).
    pub pinned: Fact<bool>,
}

/// What the agent is handed to sign in with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credentials {
    /// The variables the tool sets, by name (values are never kept here).
    pub env: Vec<String>,
    /// It also gets the person's whole environment (it runs on this
    /// computer with nothing filtered out).
    pub whole_environment: bool,
    /// The credential broker's services attached for it.
    pub broker: Fact<Vec<String>>,
}

/// Everything a setup could do, fact by fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Posture {
    pub runs_as: RunsAs,
    pub network: Fact<Network>,
    pub writes: Fact<Writes>,
    pub commands: Fact<Commands>,
    /// The folder's servers and plugins.
    pub tools: Fact<Vec<Server>>,
    /// The servers, plugins and permissions in the account's own settings:
    /// never read, so never known.
    pub account_settings: Fact<Vec<Server>>,
    /// What the folder's settings run on their own when the agent starts
    /// (hooks, servers), each with its file.
    pub on_its_own: Fact<Vec<String>>,
    pub credentials: Credentials,
}

/// One reason a setup is unsafe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unsafe {
    /// It runs as the person.
    RunsAsYou,
    /// It can connect anywhere (or where it can connect is not known).
    NetworkAnywhere,
    /// It runs commands without asking (or whether it does is not known).
    CommandsWithoutAsking,
}

impl Posture {
    /// Why this setup is unsafe; empty when it is not. A fact that is not
    /// known counts as the unsafe answer.
    pub fn unsafe_reasons(&self) -> Vec<Unsafe> {
        let mut out = Vec::new();
        if self.runs_as == RunsAs::You {
            out.push(Unsafe::RunsAsYou);
        }
        if !matches!(self.network.value(), Some(Network::Only { .. })) {
            out.push(Unsafe::NetworkAnywhere);
        }
        if self.commands.value().is_none_or(|c| c.without_asking) {
            out.push(Unsafe::CommandsWithoutAsking);
        }
        out
    }

    pub fn is_unsafe(&self) -> bool {
        !self.unsafe_reasons().is_empty()
    }

    /// The facts that differ from `before`, each as one line naming the
    /// fact with what it was and what it is.
    pub fn changes_since(&self, before: &Posture) -> Vec<String> {
        let mut out = Vec::new();
        let mut line = |what: &str, was: String, now: String| {
            if was != now {
                out.push(format!("{what}: was {was}, now {now}"));
            }
        };
        line(
            "Runs as",
            runs_as_words(&before.runs_as),
            runs_as_words(&self.runs_as),
        );
        line(
            "Network",
            fact_words(&before.network, network_words),
            fact_words(&self.network, network_words),
        );
        line(
            "Writes",
            fact_words(&before.writes, writes_words),
            fact_words(&self.writes, writes_words),
        );
        line(
            "Runs commands without asking",
            fact_words(&before.commands, commands_words),
            fact_words(&self.commands, commands_words),
        );
        line(
            "Tools",
            fact_words(&before.tools, |v| servers_words(v.as_slice())),
            fact_words(&self.tools, |v| servers_words(v.as_slice())),
        );
        line(
            "Runs on its own",
            fact_words(&before.on_its_own, |v| list_words(v.as_slice())),
            fact_words(&self.on_its_own, |v| list_words(v.as_slice())),
        );
        line(
            "Credentials",
            credentials_words(&before.credentials),
            credentials_words(&self.credentials),
        );
        out
    }
}

fn runs_as_words(r: &RunsAs) -> String {
    match r {
        RunsAs::You => "as you".into(),
        RunsAs::Account { name } => format!("as the account {name}"),
        RunsAs::Container { name } => format!("in the container {name}"),
        RunsAs::Contained { read_only: false } => "contained".into(),
        RunsAs::Contained { read_only: true } => "contained, read-only".into(),
    }
}

fn fact_words<T>(f: &Fact<T>, words: impl Fn(&T) -> String) -> String {
    match f {
        Fact::Known { value } => words(value),
        Fact::Unknown { .. } => "unknown".into(),
    }
}

fn network_words(n: &Network) -> String {
    match n {
        Network::Anywhere => "anywhere".into(),
        Network::Only { hosts } if hosts.is_empty() => "nowhere".into(),
        Network::Only { hosts } => format!("only {}", hosts.join(", ")),
    }
}

fn writes_words(w: &Writes) -> String {
    match w {
        Writes::Anywhere => "anywhere your account can".into(),
        Writes::Account { name } => format!("anywhere {name} can"),
        Writes::Worktree => "its worktree only".into(),
        Writes::Nothing => "nothing".into(),
    }
}

fn commands_words(c: &Commands) -> String {
    match (c.without_asking, c.because.is_empty()) {
        (false, _) => "no".into(),
        (true, true) => "yes".into(),
        (true, false) => format!("yes ({})", c.because.join("; ")),
    }
}

fn servers_words(s: &[Server]) -> String {
    if s.is_empty() {
        return "none".into();
    }
    s.iter()
        .map(|s| {
            let pin = match s.pinned.value() {
                Some(true) => "",
                Some(false) => ", not pinned",
                None => ", pinned unknown",
            };
            format!("{} ({}{pin})", s.name, s.file)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn list_words(l: &[String]) -> String {
    if l.is_empty() {
        "nothing".into()
    } else {
        l.join(", ")
    }
}

fn credentials_words(c: &Credentials) -> String {
    let env = if c.env.is_empty() {
        "no variables".to_owned()
    } else {
        format!("variables {}", c.env.join(", "))
    };
    let whole = if c.whole_environment {
        ", your whole environment"
    } else {
        ""
    };
    let broker = match &c.broker {
        Fact::Known { value } if value.is_empty() => ", no broker services".to_owned(),
        Fact::Known { value } => format!(", broker services {}", value.join(", ")),
        Fact::Unknown { .. } => ", broker services unknown".to_owned(),
    };
    format!("{env}{whole}{broker}")
}

// ---- the inputs ---------------------------------------------------------------

/// Where the tool runs, as its settings say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum Runtime {
    /// On this computer; `account` when it runs as another local account.
    Host { account: Option<String> },
    /// In an existing container the app does not manage.
    DockerExec { container: String },
    /// In a container the app makes per start.
    Contained {
        /// The hosts the containment's proxy reaches.
        egress: Vec<String>,
        /// The model servers on the person's network approved for the tool,
        /// by the name they are reached at.
        models: Vec<String>,
        /// The stack's hostname, reached through the gateway.
        stack_host: Option<String>,
        read_only: bool,
    },
}

/// What agents may add to the tool's command line when they start it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum AgentWords {
    Nothing,
    Listed { words: Vec<String> },
    Any,
}

/// A tool's launch recipe, as the app builds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    /// The tool type's name (`claude`, `codex`, ..., `custom`).
    pub tool_type: String,
    pub program: String,
    /// The words it always starts with, the machine-mode flags included.
    pub args: Vec<String>,
    pub agent_words: AgentWords,
    /// The variables it sets, by name.
    pub env_names: Vec<String>,
    pub runtime: Runtime,
}

/// What a folder's settings say about permissions, one finding per file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Finding {
    /// The file lets the agent run commands without asking: `what` says how.
    Allows { what: String },
    /// The file could not be read for its permissions: `why`.
    Unreadable { why: String },
}

/// One permission finding with its file and the tool types that read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileFinding {
    pub file: String,
    /// The tool types that read the file (a custom tool may read any).
    pub readers: Vec<String>,
    pub finding: Finding,
}

/// What one folder's agent configuration says, as its trust read it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderFacts {
    /// The folder, as the app shows it.
    pub folder: String,
    /// The read did not finish (a bound passed, cancelled): nothing else
    /// here can be relied on.
    #[serde(default)]
    pub refused: Option<String>,
    #[serde(default)]
    pub permissions: Vec<FileFinding>,
    #[serde(default)]
    pub servers: Vec<Server>,
    #[serde(default)]
    pub on_its_own: Vec<String>,
}

/// The settings files whose permission keys can let an agent run commands
/// without asking.
fn permission_kind(kind: FileKind) -> bool {
    matches!(
        kind,
        FileKind::AgentSettings
            | FileKind::OtherAgentSettings
            | FileKind::ToolSettings
            | FileKind::ToolSettingsToml
    )
}

/// The file's name under the folder of the chain it was read in (a key
/// starts with `../` for each folder above the start).
fn base_key(key: &str) -> &str {
    let mut k = key;
    while let Some(rest) = k.strip_prefix("../") {
        k = rest;
    }
    k
}

/// The tool types that read `key`: the ones that list it, and `custom`.
fn readers_of(key: &str) -> Vec<String> {
    let base = base_key(key);
    let mut out: Vec<String> = TOOLS
        .iter()
        .filter(|t| t.tool != "custom" && t.files.iter().any(|(f, _)| *f == base))
        .map(|t| t.tool.to_owned())
        .collect();
    out.push("custom".to_owned());
    out
}

impl FolderFacts {
    /// The facts in `set`, the folder's agent configuration as its trust
    /// read it. Reads nothing: everything comes from the set's own texts.
    pub fn of(folder: &str, set: &AutorunSet) -> FolderFacts {
        let mut facts = FolderFacts {
            folder: folder.to_owned(),
            refused: set.refusal().map(str::to_owned),
            ..FolderFacts::default()
        };
        if set.cancelled() && facts.refused.is_none() {
            facts.refused = Some("the check was cancelled".to_owned());
        }
        for (key, file) in set.configs() {
            let doc = || -> Result<Value, String> {
                match (&file.text, &file.state) {
                    (Some(text), _) if file.kind == FileKind::ToolSettingsToml => {
                        parse_toml_settings(text)
                    }
                    (Some(text), _) => parse_settings(text),
                    (None, ConfigState::Read { canonical }) => {
                        serde_json::from_str(canonical).map_err(|e| e.to_string())
                    }
                    (None, _) => Err("it is too large to read or is not text".to_owned()),
                }
            };
            let servers_here = matches!(file.kind, FileKind::Servers) || permission_kind(file.kind);
            if !servers_here {
                continue;
            }
            match doc() {
                Ok(doc) => {
                    facts.servers.extend(servers_in(key, file.kind, &doc));
                    if permission_kind(file.kind) {
                        for what in allows_in(base_key(key), file.kind, &doc) {
                            facts.permissions.push(FileFinding {
                                file: key.to_owned(),
                                readers: readers_of(key),
                                finding: Finding::Allows { what },
                            });
                        }
                    }
                }
                Err(why) => {
                    let finding = FileFinding {
                        file: key.to_owned(),
                        readers: readers_of(key),
                        finding: Finding::Unreadable {
                            why: format!("{key} could not be read: {why}"),
                        },
                    };
                    facts.permissions.push(finding);
                    facts.servers.push(Server {
                        name: format!("(whatever {key} names)"),
                        kind: ServerKind::Mcp,
                        file: key.to_owned(),
                        watched: false,
                        pinned: Fact::unknown(format!("{key} could not be read")),
                    });
                }
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for c in set.commands() {
            let line = format!("{} ({})", c.what, c.file);
            if seen.insert(line.clone()) {
                facts.on_its_own.push(line);
            }
        }
        facts
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// The words of a server entry: its command (a string or a list) and its
/// arguments.
fn entry_argv(entry: &Value) -> Vec<String> {
    let mut argv: Vec<String> = match entry.get("command") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    if let Some(Value::Array(a)) = entry.get("args") {
        argv.extend(a.iter().filter_map(|v| v.as_str().map(str::to_owned)));
    }
    argv
}

fn server_from(name: &str, file: &str, entry: &Value) -> Server {
    let url = ["url", "httpUrl", "serverUrl", "uri"]
        .iter()
        .find_map(|k| str_of(entry, k));
    let pinned = match url {
        Some(_) => Fact::known(false),
        None => pinned(&entry_argv(entry)),
    };
    Server {
        name: name.to_owned(),
        kind: ServerKind::Mcp,
        file: file.to_owned(),
        watched: false,
        pinned,
    }
}

fn servers_of_map(file: &str, map: Option<&Value>, out: &mut Vec<Server>) {
    if let Some(Value::Object(m)) = map {
        for (name, entry) in m {
            out.push(server_from(name, file, entry));
        }
    }
}

/// The servers and plugins a settings document gives the agent.
fn servers_in(key: &str, kind: FileKind, doc: &Value) -> Vec<Server> {
    let base = base_key(key);
    let mut out = Vec::new();
    match kind {
        FileKind::Servers => {
            servers_of_map(key, doc.get("mcpServers"), &mut out);
            servers_of_map(key, doc.get("servers"), &mut out);
        }
        FileKind::AgentSettings => {
            servers_of_map(key, doc.get("mcpServers"), &mut out);
            if let Some(Value::Object(m)) = doc.get("enabledPlugins") {
                for (name, on) in m {
                    if on.as_bool() != Some(false) {
                        out.push(Server {
                            name: name.clone(),
                            kind: ServerKind::Plugin,
                            file: key.to_owned(),
                            watched: false,
                            pinned: Fact::unknown("a plugin is loaded as its marketplace has it"),
                        });
                    }
                }
            }
        }
        FileKind::OtherAgentSettings => servers_of_map(key, doc.get("mcpServers"), &mut out),
        FileKind::ToolSettingsToml => servers_of_map(key, doc.get("mcp_servers"), &mut out),
        FileKind::ToolSettings if base.contains("opencode") => {
            servers_of_map(key, doc.get("mcp"), &mut out);
            if let Some(Value::Array(a)) = doc.get("plugin") {
                for p in a.iter().filter_map(Value::as_str) {
                    out.push(Server {
                        name: p.to_owned(),
                        kind: ServerKind::Plugin,
                        file: key.to_owned(),
                        watched: false,
                        pinned: Fact::known(npm_pinned(p)),
                    });
                }
            }
        }
        FileKind::ToolSettings if base.starts_with(".amp/") => {
            servers_of_map(key, doc.get("amp.mcpServers"), &mut out);
        }
        _ => {}
    }
    out
}

/// How a settings document lets the agent run commands without asking.
fn allows_in(base: &str, kind: FileKind, doc: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match kind {
        FileKind::AgentSettings => {
            let perms = doc.get("permissions");
            if perms.and_then(|p| str_of(p, "defaultMode")) == Some("bypassPermissions") {
                out.push(format!(
                    "{base} starts it in the mode that asks about nothing"
                ));
            }
            if let Some(Value::Array(a)) = perms.and_then(|p| p.get("allow")) {
                for e in a.iter().filter_map(Value::as_str) {
                    if e == "Bash" || e.starts_with("Bash(") {
                        out.push(format!("{base} allows {e} without asking"));
                    }
                }
            }
        }
        FileKind::ToolSettingsToml => {
            if str_of(doc, "approval_policy") == Some("never") {
                out.push(format!("{base} sets approval_policy = \"never\""));
            }
            if let Some(Value::Object(profiles)) = doc.get("profiles") {
                for (name, p) in profiles {
                    if str_of(p, "approval_policy") == Some("never") {
                        out.push(format!(
                            "{base} profile {name} sets approval_policy = \"never\""
                        ));
                    }
                }
            }
        }
        FileKind::OtherAgentSettings => {
            if let Some(Value::Array(a)) = doc.get("tools").and_then(|t| t.get("allowed")) {
                for e in a.iter().filter_map(Value::as_str) {
                    if e.starts_with("run_shell_command") || e.starts_with("ShellTool") {
                        out.push(format!("{base} allows {e} without asking"));
                    }
                }
            }
        }
        FileKind::ToolSettings if base.contains("opencode") => match doc.get("permission") {
            Some(Value::String(s)) if s == "allow" => {
                out.push(format!("{base} allows everything without asking"));
            }
            Some(Value::Object(p)) => match p.get("bash") {
                Some(Value::String(s)) if s == "allow" => {
                    out.push(format!("{base} allows every command without asking"));
                }
                Some(Value::Object(rules)) => {
                    for (pattern, v) in rules {
                        if v.as_str() == Some("allow") {
                            out.push(format!(
                                "{base} allows the command {pattern} without asking"
                            ));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        },
        FileKind::ToolSettings if base.starts_with(".amp/") => {
            if doc.get("amp.dangerouslyAllowAll").and_then(Value::as_bool) == Some(true) {
                out.push(format!("{base} allows everything without asking"));
            }
            if let Some(Value::Array(a)) = doc.get("amp.commands.allowlist") {
                for e in a.iter().filter_map(Value::as_str) {
                    out.push(format!("{base} allows the command {e} without asking"));
                }
            }
            if let Some(Value::Array(a)) = doc.get("amp.permissions") {
                for rule in a {
                    if str_of(rule, "action") == Some("allow")
                        && str_of(rule, "tool").is_some_and(|t| t.eq_ignore_ascii_case("bash"))
                    {
                        out.push(format!("{base} allows commands without asking"));
                    }
                }
            }
        }
        _ => {}
    }
    out
}

// ---- pinning ------------------------------------------------------------------

/// Whether `v` is an exact version: `1.2.3`, with an optional pre-release
/// or build part.
fn exact_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether an npm package spec names an exact version (`name@1.2.3`,
/// `@scope/name@1.2.3`).
fn npm_pinned(spec: &str) -> bool {
    let rest = spec.strip_prefix('@').unwrap_or(spec);
    match rest.split_once('@') {
        Some((_, version)) => exact_version(version),
        None => false,
    }
}

/// Whether a Python package spec names an exact version (`name==1.2.3`,
/// `name@1.2.3`).
fn py_pinned(spec: &str) -> bool {
    spec.split_once("==")
        .or_else(|| spec.split_once('@'))
        .is_some_and(|(_, v)| exact_version(v.trim()))
}

/// The package a runner fetches: `--package <p>` / `-p <p>` / `--from <p>`
/// when given, else its first word that is not a switch.
fn package_word(words: &[String]) -> Option<&str> {
    for (i, w) in words.iter().enumerate() {
        if matches!(w.as_str(), "-p" | "--package" | "--from") {
            return words.get(i + 1).map(String::as_str);
        }
        if let Some(p) = w
            .strip_prefix("--package=")
            .or_else(|| w.strip_prefix("--from="))
        {
            return Some(p);
        }
        if !w.starts_with('-') {
            return Some(w);
        }
    }
    None
}

/// Whether a server's command names an exact version of what it runs.
pub fn pinned(argv: &[String]) -> Fact<bool> {
    let Some(first) = argv.first() else {
        return Fact::unknown("it names no command");
    };
    let program = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    let program = program
        .strip_suffix(".cmd")
        .or_else(|| program.strip_suffix(".exe"))
        .unwrap_or(&program)
        .to_owned();
    let second = argv.get(1).map(String::as_str);
    let npm_from = |skip: usize| -> Fact<bool> {
        match package_word(&argv[skip.min(argv.len())..]) {
            Some(p) => Fact::known(npm_pinned(p)),
            None => Fact::unknown("it names no package"),
        }
    };
    let py_from = |skip: usize| -> Fact<bool> {
        match package_word(&argv[skip.min(argv.len())..]) {
            Some(p) => Fact::known(py_pinned(p)),
            None => Fact::unknown("it names no package"),
        }
    };
    match (program.as_str(), second) {
        ("npx" | "bunx" | "pnpx", _) => npm_from(1),
        ("pnpm" | "yarn", Some("dlx")) | ("npm", Some("exec" | "x")) => npm_from(2),
        ("uvx", _) => py_from(1),
        ("pipx", Some("run")) => py_from(2),
        ("uv", Some("tool")) if argv.get(2).map(String::as_str) == Some("run") => py_from(3),
        ("docker" | "podman", _) if argv.iter().any(|a| a == "run") => {
            Fact::known(argv.iter().any(|a| a.contains("@sha256:")))
        }
        _ => Fact::unknown("the app cannot tell which version this command runs"),
    }
}

// ---- commands without asking ---------------------------------------------------

/// The launch words that let a tool run commands without asking, by tool
/// type.
const BYPASS_WORDS: &[(&str, &[&str])] = &[
    ("claude", &["--dangerously-skip-permissions"]),
    (
        "codex",
        &[
            "--dangerously-bypass-approvals-and-sandbox",
            "--yolo",
            "--full-auto",
        ],
    ),
    ("gemini", &["--yolo", "-y"]),
    ("copilot", &["--allow-all-tools", "--allow-all", "--yolo"]),
    ("amp", &["--dangerously-allow-all"]),
    ("kimi", &["--yolo", "-y", "--yes"]),
];

/// Switches whose value lets a tool run commands without asking: the tool
/// type, the switch, and the values that do.
const BYPASS_VALUES: &[(&str, &str, &[&str])] = &[
    ("claude", "--permission-mode", &["bypassPermissions"]),
    ("codex", "--ask-for-approval", &["never"]),
    ("codex", "-a", &["never"]),
    ("gemini", "--approval-mode", &["yolo"]),
];

/// Switches that list tools allowed without asking: the tool type, the
/// switch, and the start of an entry that is a shell.
const ALLOW_LISTS: &[(&str, &str, &str)] = &[
    ("claude", "--allowedTools", "Bash"),
    ("claude", "--allowed-tools", "Bash"),
    ("copilot", "--allow-tool", "shell"),
];

/// The tool types that ask before running a command unless told otherwise.
/// Every other type's default is not known.
const ASKS_BY_DEFAULT: &[&str] = &["claude", "codex", "gemini", "copilot"];

/// The tool types whose folder settings can let it run commands without
/// asking (every type that reads a permission settings file).
fn folder_can_allow(tool_type: &str) -> bool {
    tool_type == "custom"
        || TOOLS
            .iter()
            .any(|t| t.tool == tool_type && t.files.iter().any(|(_, kind)| permission_kind(*kind)))
}

/// What in `words` lets a tool of `tool_type` run commands without asking
/// (a custom tool: any type's words).
pub fn bypass_in(tool_type: &str, words: &[String]) -> Vec<String> {
    let applies = |t: &str| tool_type == "custom" || t == tool_type;
    let mut out = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let (switch, inline) = match w.split_once('=') {
            Some((s, v)) if s.starts_with('-') => (s, Some(v)),
            _ => (w.as_str(), None),
        };
        let value = inline.or_else(|| words.get(i + 1).map(String::as_str));
        if BYPASS_WORDS
            .iter()
            .any(|&(t, ws)| applies(t) && ws.contains(&w.as_str()))
        {
            out.push(format!("`{w}`"));
        }
        for &(t, s, values) in BYPASS_VALUES {
            if applies(t) && s == switch && value.is_some_and(|v| values.contains(&v)) {
                out.push(format!("`{switch} {}`", value.unwrap_or_default()));
            }
        }
        for &(t, s, shell) in ALLOW_LISTS {
            if !applies(t) || s != switch {
                continue;
            }
            let listed: Vec<&str> = match inline {
                Some(v) => vec![v],
                None => words[i + 1..]
                    .iter()
                    .take_while(|v| !v.starts_with('-'))
                    .map(String::as_str)
                    .collect(),
            };
            for entry in listed
                .into_iter()
                .flat_map(list_entries)
                .filter(|e| e.starts_with(shell))
            {
                out.push(format!("`{switch} {entry}`"));
            }
        }
        if (tool_type == "custom" || tool_type == "codex")
            && matches!(switch, "-c" | "--config")
            && value.is_some_and(|v| {
                let v: String = v
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
                    .collect();
                v == "approval_policy=never"
            })
        {
            out.push(format!("`{switch} {}`", value.unwrap_or_default()));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|w| seen.insert(w.clone()));
    out
}

/// The entries of an allow list word: separated by commas, or by spaces
/// outside parentheses (`Bash(git log:*) Edit`).
fn list_entries(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for c in v.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            ',' => out.push(std::mem::take(&mut cur)),
            ' ' if depth == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter()
        .map(|e| e.trim().to_owned())
        .filter(|e| !e.is_empty())
        .collect()
}

fn commands_of(recipe: &Recipe, folder: Option<&FolderFacts>) -> Fact<Commands> {
    let t = recipe.tool_type.as_str();
    let mut because: Vec<String> = bypass_in(t, &recipe.args)
        .into_iter()
        .map(|w| format!("its launch command has {w}"))
        .collect();
    let mut unknown: Vec<String> = Vec::new();
    match &recipe.agent_words {
        AgentWords::Nothing => {}
        AgentWords::Listed { words } => {
            because.extend(
                bypass_in(t, words)
                    .into_iter()
                    .map(|w| format!("agents that start it may add {w}")),
            );
        }
        AgentWords::Any => {
            unknown.push("agents that start it may add any words to its command line".to_owned());
        }
    }
    if folder_can_allow(t) {
        match folder {
            None => unknown.push("its folder's agent settings have not been read yet".to_owned()),
            Some(f) if f.refused.is_some() => unknown.push(format!(
                "its folder's agent settings could not be read whole: {}",
                f.refused.as_deref().unwrap_or_default()
            )),
            Some(f) => {
                for p in f
                    .permissions
                    .iter()
                    .filter(|p| t == "custom" || p.readers.iter().any(|r| r == t))
                {
                    match &p.finding {
                        Finding::Allows { what } => because.push(what.clone()),
                        Finding::Unreadable { why } => unknown.push(why.clone()),
                    }
                }
            }
        }
    }
    if !because.is_empty() {
        return Fact::known(Commands {
            without_asking: true,
            because,
        });
    }
    if !unknown.is_empty() {
        return Fact::unknown(unknown.join("; "));
    }
    if ASKS_BY_DEFAULT.contains(&t) {
        Fact::known(Commands {
            without_asking: false,
            because: Vec::new(),
        })
    } else {
        Fact::unknown(format!(
            "the app does not know whether {} asks before it runs a command",
            if t == "custom" { "this program" } else { t }
        ))
    }
}

/// What the app holds besides the recipe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    /// The folder's facts from the last time its trust read it, if any.
    pub folder: Option<FolderFacts>,
    /// The broker's services attached for the project, when a broker runs.
    pub broker: Option<Vec<String>>,
}

/// The posture of `recipe` with what the app holds.
pub fn build(recipe: &Recipe, held: &Held) -> Posture {
    let (runs_as, network, writes, whole_environment) = match &recipe.runtime {
        Runtime::Host { account: None } => (
            RunsAs::You,
            Fact::known(Network::Anywhere),
            Fact::known(Writes::Anywhere),
            true,
        ),
        Runtime::Host {
            account: Some(name),
        } => (
            RunsAs::Account { name: name.clone() },
            Fact::known(Network::Anywhere),
            Fact::known(Writes::Account { name: name.clone() }),
            false,
        ),
        Runtime::DockerExec { container } => (
            RunsAs::Container {
                name: container.clone(),
            },
            Fact::unknown("it runs in a container the app does not make or watch"),
            Fact::unknown("it runs in a container the app does not make or watch"),
            false,
        ),
        Runtime::Contained {
            egress,
            models,
            stack_host,
            read_only,
        } => {
            let mut hosts: Vec<String> = egress.clone();
            hosts.extend(models.iter().map(|m| format!("{m}.chappa")));
            if let Some(h) = stack_host {
                hosts.push(h.clone());
            }
            (
                RunsAs::Contained {
                    read_only: *read_only,
                },
                Fact::known(Network::Only { hosts }),
                Fact::known(if *read_only {
                    Writes::Nothing
                } else {
                    Writes::Worktree
                }),
                false,
            )
        }
    };
    let (tools, on_its_own) = match &held.folder {
        None => (
            Fact::unknown("its folder's agent settings have not been read yet"),
            Fact::unknown("its folder's agent settings have not been read yet"),
        ),
        Some(f) if f.refused.is_some() => {
            let why = format!(
                "its folder's agent settings could not be read whole: {}",
                f.refused.as_deref().unwrap_or_default()
            );
            (Fact::unknown(why.clone()), Fact::unknown(why))
        }
        Some(f) => (
            Fact::known(f.servers.clone()),
            Fact::known(f.on_its_own.clone()),
        ),
    };
    let mut env = recipe.env_names.clone();
    env.sort();
    env.dedup();
    Posture {
        runs_as,
        network,
        writes,
        commands: commands_of(recipe, held.folder.as_ref()),
        tools,
        account_settings: Fact::unknown(
            "the app never reads the settings in your own account (your home folder)",
        ),
        on_its_own,
        credentials: Credentials {
            env,
            whole_environment,
            broker: match &held.broker {
                Some(names) => Fact::known(names.clone()),
                None => Fact::unknown("the credential broker is not running"),
            },
        },
    }
}

// ---- changes between starts -----------------------------------------------------

/// A setup's posture as it was at its last start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recorded {
    pub tool: u32,
    pub folder: String,
    /// The project it started for, if any.
    #[serde(default)]
    pub project: Option<u32>,
    pub posture: Posture,
    /// The folder's facts that start used, for a card shown before the next.
    #[serde(default)]
    pub folder_facts: Option<FolderFacts>,
    pub at_ms: u64,
}

/// One setup whose posture changed between two starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Warning {
    pub id: String,
    pub tool: u32,
    pub tool_name: String,
    pub folder: String,
    /// One line per fact that changed.
    pub changes: Vec<String>,
    pub at_ms: u64,
}

/// Each setup's posture at its last start, and the changes not yet
/// dismissed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tracker {
    #[serde(default)]
    pub last: BTreeMap<String, Recorded>,
    #[serde(default)]
    pub warnings: Vec<Warning>,
}

/// How a setup is named in the tracker.
pub fn setup_key(tool: u32, folder: &str) -> String {
    format!("{tool}\u{1f}{folder}")
}

impl Tracker {
    /// A start of a setup (`start` names its tool and folder): kept as its
    /// last, and a warning when it differs from the start before it (the
    /// first start has nothing to differ from). One warning per setup: a
    /// newer one replaces one not yet dismissed.
    pub fn start(&mut self, start: Recorded, tool_name: &str) -> Option<Warning> {
        let (tool, folder, at_ms) = (start.tool, start.folder.clone(), start.at_ms);
        let key = setup_key(tool, &folder);
        let changes = self
            .last
            .get(&key)
            .map(|before| start.posture.changes_since(&before.posture))
            .unwrap_or_default();
        self.last.insert(key.clone(), start);
        if changes.is_empty() {
            return None;
        }
        let digest = Sha256::digest(format!("{key}\0{at_ms}\0{}", changes.join("\n")).as_bytes());
        let id: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
        let warning = Warning {
            id,
            tool,
            tool_name: tool_name.to_owned(),
            folder: folder.clone(),
            changes,
            at_ms,
        };
        self.warnings
            .retain(|w| !(w.tool == tool && w.folder == folder));
        self.warnings.push(warning.clone());
        Some(warning)
    }

    /// Dismiss a warning. False when there is none by that id.
    pub fn dismiss(&mut self, id: &str) -> bool {
        let before = self.warnings.len();
        self.warnings.retain(|w| w.id != id);
        before != self.warnings.len()
    }

    /// The most recent start of `tool`, in any folder.
    pub fn latest_for(&self, tool: u32) -> Option<&Recorded> {
        self.last
            .values()
            .filter(|r| r.tool == tool)
            .max_by_key(|r| r.at_ms)
    }

    /// A deleted tool's records go.
    pub fn forget_tool(&mut self, tool: u32) {
        self.last.retain(|_, r| r.tool != tool);
        self.warnings.retain(|w| w.tool != tool);
    }
}

#[cfg(test)]
mod tests;
