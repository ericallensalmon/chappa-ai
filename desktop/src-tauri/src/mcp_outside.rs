//! Settings ▸ MCP, for sessions started outside the app: which agent CLIs
//! are installed, whether each has the app's MCP server registered, and the
//! three things the person can do about it.
//!
//! - The app reads a CLI's config and never writes it. Register, Update and
//!   Remove run the CLI's own command, as an argument list (no shell reads
//!   it), and the page shows that command in full first: what runs must be
//!   exactly what was shown.
//! - Such a session presents the person's token, so registering and
//!   updating need the person's key over exactly the commands. Removing
//!   takes a way in away and needs none.
//! - Only the app's main window asks for any of it; the control surface
//!   agents reach has no route here.
//! - A CLI without a command the app knows gets the lines to paste.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use chappa_ai_mcp::SERVER_NAME;
use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::touch_gate::Action;

/// How long one command of a CLI may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(60);
/// The largest config read.
const MAX_CONFIG: u64 = 64 * 1024 * 1024;
/// Most of a failed command's own words shown.
const MAX_WORDS: usize = 400;
/// What a registration under a profile would do.
const PROFILE_SAY: &str =
    "This copy of the app runs under a profile of its own; registering it would replace the \
     everyday app's server for every session.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cli {
    Claude,
    Codex,
    Gemini,
    Copilot,
    Opencode,
    Kimi,
    Amp,
}

const CLIS: [Cli; 7] = [
    Cli::Claude,
    Cli::Codex,
    Cli::Gemini,
    Cli::Copilot,
    Cli::Opencode,
    Cli::Kimi,
    Cli::Amp,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Act {
    Register,
    Update,
    Remove,
}

impl Cli {
    /// Its id on the wire and the program's name.
    fn id(self) -> &'static str {
        match self {
            Cli::Claude => "claude",
            Cli::Codex => "codex",
            Cli::Gemini => "gemini",
            Cli::Copilot => "copilot",
            Cli::Opencode => "opencode",
            Cli::Kimi => "kimi",
            Cli::Amp => "amp",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Cli::Claude => "Claude Code",
            Cli::Codex => "Codex",
            Cli::Gemini => "Gemini CLI",
            Cli::Copilot => "Copilot CLI",
            Cli::Opencode => "opencode",
            Cli::Kimi => "Kimi",
            Cli::Amp => "Amp",
        }
    }

    /// Where the person's own config of it is, first match first.
    fn configs(self, at: &Place) -> Vec<PathBuf> {
        let dir = |var: &str, default: &str| {
            (at.var)(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| at.home.join(default))
        };
        match self {
            Cli::Claude => vec![dir("CLAUDE_CONFIG_DIR", "").join(".claude.json")],
            Cli::Codex => vec![dir("CODEX_HOME", ".codex").join("config.toml")],
            Cli::Gemini => vec![at.home.join(".gemini/settings.json")],
            Cli::Copilot => vec![dir("COPILOT_HOME", ".copilot").join("mcp-config.json")],
            Cli::Opencode => {
                let dir = dir("XDG_CONFIG_HOME", ".config").join("opencode");
                vec![dir.join("opencode.jsonc"), dir.join("opencode.json")]
            }
            Cli::Kimi => vec![
                at.home.join(".kimi-code/mcp.json"),
                at.home.join(".kimi/mcp.json"),
            ],
            Cli::Amp => vec![dir("XDG_CONFIG_HOME", ".config").join("amp/settings.json")],
        }
    }

    /// The entry of the app's server in its config.
    fn entry(self, config: &Value) -> Option<&Value> {
        match self {
            Cli::Codex => config.get("mcp_servers")?.get(SERVER_NAME),
            Cli::Opencode => {
                let mcp = config.get("mcp")?;
                mcp.get("servers")
                    .and_then(|s| s.get(SERVER_NAME))
                    .or_else(|| mcp.get(SERVER_NAME))
            }
            Cli::Amp => config.get("amp.mcpServers")?.get(SERVER_NAME),
            _ => config.get("mcpServers")?.get(SERVER_NAME),
        }
    }

    /// Its own command that adds (`Some`: this server) or removes the
    /// registration, in the person's scope. `None`: it has none the app
    /// knows.
    fn own_command(self, add: Option<&str>) -> Option<Vec<String>> {
        let words: Vec<&str> = match (self, add) {
            (Cli::Claude, Some(s)) => vec!["mcp", "add", "-s", "user", SERVER_NAME, "--", s],
            (Cli::Codex | Cli::Copilot, Some(s)) => vec!["mcp", "add", SERVER_NAME, "--", s],
            (Cli::Gemini, Some(s)) => vec!["mcp", "add", "-s", "user", SERVER_NAME, s],
            (Cli::Claude | Cli::Gemini, None) => {
                vec!["mcp", "remove", "-s", "user", SERVER_NAME]
            }
            (Cli::Codex | Cli::Copilot, None) => vec!["mcp", "remove", SERVER_NAME],
            (Cli::Opencode | Cli::Kimi | Cli::Amp, _) => return None,
        };
        Some(words.into_iter().map(str::to_owned).collect())
    }

    /// The lines to put in its config by hand.
    fn snippet(self, server: &str) -> String {
        let value = match self {
            Cli::Opencode => json!({"mcp": {SERVER_NAME: {
                "type": "local", "command": [server], "enabled": true}}}),
            Cli::Amp => json!({"amp.mcpServers": {SERVER_NAME: {"command": server}}}),
            _ => return generic_snippet(server),
        };
        serde_json::to_string_pretty(&value).unwrap_or_default()
    }
}

/// The form most clients and editors read.
fn generic_snippet(server: &str) -> String {
    let value = json!({"mcpServers": {SERVER_NAME: {"command": server, "args": []}}});
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

/// Something looked up by name on this computer.
pub type Lookup<T> = Box<dyn Fn(&str) -> Option<T> + Send + Sync>;

/// Where things are; a test's own instead of this computer's.
pub struct Place {
    pub home: PathBuf,
    /// This app's server.
    pub server: Option<PathBuf>,
    /// The app runs under a profile of its own.
    pub profile: bool,
    /// A program's full path by its name.
    pub find: Lookup<PathBuf>,
    pub var: Lookup<OsString>,
}

/// What a CLI's config says about the app's server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not registered.
    None,
    /// Registered with this app's server.
    Current,
    /// Registered with something else, or with a path that is gone.
    Outdated,
    /// The config could not be read.
    Unknown,
}

/// One command, as the page shows it before it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Offer {
    pub act: Act,
    /// The command lines, in order; the page sends them back.
    pub commands: Vec<String>,
    /// It asks for the person's key.
    pub key: bool,
}

/// One CLI found on this computer.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub id: &'static str,
    pub label: &'static str,
    pub program: String,
    pub state: State,
    /// What was found, in words.
    pub say: String,
    pub offers: Vec<Offer>,
    /// Lines to paste, for a CLI without a command of its own.
    pub snippet: Option<String>,
    /// The file they go in.
    pub config: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutsideDto {
    pub rows: Vec<Row>,
    /// Lines most other clients and editors read.
    pub snippet: Option<String>,
    /// Why nothing can be registered here.
    pub refusal: Option<String>,
}

fn read_config(cli: Cli, path: &Path) -> Result<Value, String> {
    let fail = |e: String| format!("{} could not be read: {e}", path.display());
    let len = std::fs::metadata(path)
        .map_err(|e| fail(e.to_string()))?
        .len();
    if len > MAX_CONFIG {
        return Err(fail("it is too large".into()));
    }
    let text = std::fs::read_to_string(path).map_err(|e| fail(e.to_string()))?;
    // The parsers quote the line they stop at, which may hold a secret.
    if cli == Cli::Codex {
        toml::from_str(&text).map_err(|_| fail("it is not valid TOML".into()))
    } else {
        serde_json::from_str(&stack_core::agent_autorun::strip_jsonc(&text))
            .map_err(|_| fail("it is not valid JSON".into()))
    }
}

/// What an entry starts: the program and its arguments.
fn entry_command(entry: &Value) -> Vec<String> {
    let text = |v: &Value| v.as_str().map(str::to_owned);
    let list = |v: Option<&Value>| -> Vec<String> {
        v.and_then(Value::as_array)
            .map(|a| a.iter().filter_map(text).collect())
            .unwrap_or_default()
    };
    match entry.get("command") {
        Some(Value::String(program)) => {
            let mut out = vec![program.clone()];
            out.extend(list(entry.get("args")));
            out
        }
        other => list(other),
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether what is registered is this app's server.
fn judge(command: &[String], at: &Place) -> (State, String) {
    let Some(program) = command.first() else {
        return (
            State::Outdated,
            "Registered, but not with this app's server.".into(),
        );
    };
    let path = PathBuf::from(program);
    let found = if path.components().count() > 1 {
        path.is_file().then_some(path)
    } else {
        (at.find)(program)
    };
    let Some(found) = found else {
        return (
            State::Outdated,
            format!("Registered with a path that is missing: {program}"),
        );
    };
    if !at.server.as_deref().is_some_and(|s| same_file(&found, s)) {
        return (
            State::Outdated,
            format!("Registered, but not with this app's server: {program}"),
        );
    }
    if command.len() > 1 {
        return (
            State::Outdated,
            "Registered with arguments a session outside the app should not have.".into(),
        );
    }
    (State::Current, "Registered.".into())
}

/// Folders in which Claude Code has a registration of its own, which wins
/// over the person's one there.
fn folder_registrations(config: &Value) -> usize {
    config
        .get("projects")
        .and_then(Value::as_object)
        .map(|p| {
            p.values()
                .filter(|v| {
                    v.get("mcpServers")
                        .is_some_and(|s| s.get(SERVER_NAME).is_some())
                })
                .count()
        })
        .unwrap_or(0)
}

/// `argv` as one line a person reads. Only shown, never run.
fn display(argv: &[String]) -> String {
    argv.iter()
        .map(|w| {
            if w.is_empty() || w.chars().any(char::is_whitespace) {
                format!("\"{w}\"")
            } else {
                w.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The command lines `act` runs, the program first in each.
fn commands(cli: Cli, act: Act, program: &Path, at: &Place) -> Result<Vec<Vec<String>>, String> {
    let program = program
        .to_str()
        .ok_or("the CLI's path is not plain text")?
        .to_owned();
    let none = || format!("the app knows no command of {} for this", cli.label());
    let line = |own: Option<Vec<String>>| -> Result<Vec<String>, String> {
        Ok([vec![program.clone()], own.ok_or_else(none)?].concat())
    };
    if at.profile {
        return Err(PROFILE_SAY.to_owned());
    }
    let mut out = Vec::new();
    // Adding over an existing entry is refused by some of them, so an
    // update takes the old one away first.
    if act != Act::Register {
        out.push(line(cli.own_command(None))?);
    }
    if act != Act::Remove {
        let server = at
            .server
            .as_deref()
            .ok_or("chappa-ai-mcp was found neither beside the app nor on PATH")?
            .to_str()
            .ok_or("the server's path is not plain text")?;
        out.push(line(cli.own_command(Some(server)))?);
    }
    if term_core::pty::is_batch_file(Path::new(&program)) {
        if let Some(c) = out
            .iter()
            .flat_map(|l| &l[1..])
            .find_map(|w| term_core::pty::batch_unsafe_char(w))
        {
            return Err(format!(
                "the server's path holds {c:?}, which this CLI's batch file does not pass on"
            ));
        }
    }
    Ok(out)
}

fn row(cli: Cli, at: &Place) -> Option<Row> {
    let program = (at.find)(cli.id())?;
    let files = cli.configs(at);
    let config = files
        .iter()
        .find(|p| p.is_file())
        .or_else(|| files.last())
        .cloned()
        .unwrap_or_default();
    let (state, mut say) = if !config.is_file() {
        (State::None, "Not registered.".to_owned())
    } else {
        match read_config(cli, &config) {
            Err(why) => (State::Unknown, why),
            Ok(v) => {
                let (state, mut say) = match cli.entry(&v) {
                    None => (State::None, "Not registered.".to_owned()),
                    Some(entry) => judge(&entry_command(entry), at),
                };
                let folders = folder_registrations(&v);
                if cli == Cli::Claude && folders > 0 {
                    say.push_str(&format!(
                        " {folders} folder(s) have a registration of their own, which counts there; \
                         `claude mcp remove -s local {SERVER_NAME}` in the folder removes it."
                    ));
                }
                (state, say)
            }
        }
    };
    let mut managed = cli.own_command(None).is_some();
    let acts: &[Act] = match state {
        _ if !managed => &[],
        State::None => &[Act::Register],
        State::Current => &[Act::Remove],
        State::Outdated => &[Act::Update, Act::Remove],
        State::Unknown => &[],
    };
    let mut offers = Vec::new();
    for act in acts {
        match commands(cli, *act, &program, at) {
            Ok(lines) => offers.push(Offer {
                act: *act,
                commands: lines.iter().map(|l| display(l)).collect(),
                key: *act != Act::Remove,
            }),
            Err(why) if !at.profile => {
                say.push_str(&format!(" By hand here: {why}."));
                managed = false;
            }
            Err(_) => {}
        }
    }
    let snippet = (!managed && !at.profile)
        .then(|| at.server.as_deref()?.to_str().map(|s| cli.snippet(s)))
        .flatten();
    Some(Row {
        id: cli.id(),
        label: cli.label(),
        program: program.display().to_string(),
        state,
        say,
        offers,
        snippet,
        config: config.display().to_string(),
    })
}

/// Every agent CLI found, and what its config says.
pub fn look(at: &Place) -> OutsideDto {
    OutsideDto {
        rows: CLIS.into_iter().filter_map(|c| row(c, at)).collect(),
        snippet: (!at.profile)
            .then(|| at.server.as_deref()?.to_str().map(generic_snippet))
            .flatten(),
        refusal: at.profile.then(|| PROFILE_SAY.to_owned()),
    }
}

/// Whether the person approves an action (the security key gate).
pub type Approve<'a> = &'a dyn Fn(&Action<'_>) -> Result<(), String>;

/// Do `act` for the CLI `id`: `shown` must be exactly the commands it runs,
/// and registering or updating waits for `approve` over exactly them.
/// Nothing runs otherwise. Answers what the config says afterwards.
pub fn apply(
    at: &Place,
    id: &str,
    act: Act,
    shown: &[String],
    approve: Approve<'_>,
) -> Result<Row, String> {
    let cli = CLIS
        .into_iter()
        .find(|c| c.id() == id)
        .ok_or("there is no such CLI")?;
    let gone = || format!("{} is not found any more", cli.label());
    let program = (at.find)(cli.id()).ok_or_else(gone)?;
    let lines = commands(cli, act, &program, at)?;
    let now: Vec<String> = lines.iter().map(|l| display(l)).collect();
    if now != shown {
        return Err("What this runs has changed; look at it again.".into());
    }
    if act != Act::Remove {
        approve(&Action {
            kind: ActionKind::McpRegistration,
            target: &format!("mcp registration {}", cli.id()),
            content_hash: &hash(&lines),
            description: &format!(
                "Register the app's MCP server with {}: every session of it you start outside \
                 the app then acts as you. This runs:\n{}",
                cli.label(),
                now.join("\n")
            ),
        })?;
    }
    for line in &lines {
        run(line, at)?;
    }
    let row = row(cli, at).ok_or_else(gone)?;
    let wanted = if act == Act::Remove {
        State::None
    } else {
        State::Current
    };
    if row.state != wanted {
        return Err(format!(
            "{}'s command ended without an error, but its config does not show the change. {}",
            cli.label(),
            row.say
        ));
    }
    Ok(row)
}

/// The hash of exactly these command lines.
fn hash(lines: &[Vec<String>]) -> String {
    let text = serde_json::to_string(lines).unwrap_or_default();
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn run(line: &[String], at: &Place) -> Result<(), String> {
    let (program, args) = line.split_first().ok_or("nothing to run")?;
    let mut cmd = Command::new(program);
    // The home folder: a CLI started in a project would read its files.
    cmd.args(args).current_dir(&at.home);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("CHAPPA_") {
            cmd.env_remove(name);
        }
    }
    let (status, out, err) = crate::agents::run_bounded(cmd, RUN_TIMEOUT)
        .map_err(|e| format!("{} does not start: {e}", display(line)))?;
    match status {
        Some(s) if s.success() => Ok(()),
        Some(_) => {
            let words = if err.trim().is_empty() { out } else { err };
            let words: String = words.trim().chars().take(MAX_WORDS).collect();
            Err(format!("{} failed: {words}", display(line)))
        }
        None => Err(format!("{} did not end in time", display(line))),
    }
}

// ---- IPC -------------------------------------------------------------------

/// `name` on `PATH`, as something the system can start: on Windows the npm
/// CLIs put a shell script of the bare name beside their `.cmd`.
fn find_program(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names: Vec<String> = if cfg!(windows) {
        if Path::new(name).extension().is_some() {
            vec![name.to_owned()]
        } else {
            [".exe", ".cmd", ".bat"]
                .iter()
                .map(|e| format!("{name}{e}"))
                .collect()
        }
    } else {
        vec![name.to_owned()]
    };
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .find_map(|d| names.iter().map(|n| d.join(n)).find(|p| p.is_file()))
}

fn here(server: Option<PathBuf>) -> Result<Place, String> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("your home folder is not known")?;
    Ok(Place {
        home,
        server,
        profile: std::env::var_os(chappa_ai_mcp::profile::PROFILE_DIR_ENV)
            .is_some_and(|v| !v.is_empty()),
        find: Box::new(find_program),
        var: Box::new(|name| std::env::var_os(name)),
    })
}

/// One change at a time: two would read and write the same config.
static BUSY: Mutex<()> = Mutex::new(());

#[tauri::command]
pub async fn mcp_outside(
    window: tauri::Window,
    tools: tauri::State<'_, crate::agent_tools::AgentToolsState>,
) -> Result<OutsideDto, String> {
    crate::sources::main_window_only(&window)?;
    let at = here(tools.mcp_server())?;
    tauri::async_runtime::spawn_blocking(move || look(&at))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn mcp_outside_apply(
    window: tauri::Window,
    tools: tauri::State<'_, crate::agent_tools::AgentToolsState>,
    id: String,
    act: Act,
    shown: Vec<String>,
) -> Result<Row, String> {
    crate::sources::main_window_only(&window)?;
    let at = here(tools.mcp_server())?;
    tauri::async_runtime::spawn_blocking(move || {
        let _one = BUSY.try_lock().map_err(|_| "another change is running")?;
        apply(&at, &id, act, &shown, &crate::touch_gate::require)
    })
    .await
    .map_err(|e| e.to_string())?
}
