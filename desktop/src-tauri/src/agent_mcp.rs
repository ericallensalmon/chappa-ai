//! The app's own MCP server, handed to every agent the app starts.
//!
//! At each launch, a resume included, the app adds `chappa-ai-mcp` through
//! the CLI's own per-launch option. No file of the project and no config of
//! the CLI is changed:
//!
//! - Claude Code: `--mcp-config=<file>`. The option takes any number of
//!   values, so written as two words it would take a prompt that follows it
//!   for one more file; joined with `=` it takes exactly one. It adds to
//!   what the tool's own arguments load, and wins over a registration of the
//!   same name;
//! - Copilot: `--additional-mcp-config=@<file>`, which does the same;
//! - Codex: `-c mcp_servers.chappa-ai.…`, over whatever its config says;
//! - opencode: `mcp.chappa-ai` in the inline config variable
//!   `OPENCODE_CONFIG_CONTENT` (the older of its two spellings, which every
//!   version reads).
//!
//! Other CLIs have no such option the app knows; there the person registers
//! the server. The form says which it is.
//!
//! The server is always started with [`AGENT_FLAG`], so it speaks with the
//! agent's own token or not at all. The file names the variables that hold
//! it and never a value: there is no token in it, on a command line or in a
//! log. One file serves every launch, owner-only in the app's data folder
//! (which a separate profile has its own of), and it is checked again before
//! each one. The address is in the agent's environment too, so an agent
//! talks to the app that started it.
//!
//! A CLI that starts its servers with a trimmed environment would run a
//! registration of the person's without anything that says an agent asked,
//! and so with the person's token. For those (Codex, Copilot) the switch
//! being off turns the server off for the launch instead of leaving it to
//! the registration.

use std::path::{Path, PathBuf};

use chappa_ai_mcp::{AGENT_ENV, AGENT_FLAG, SERVER_NAME};
use serde_json::{json, Value};

use crate::agent_tools::{AgentTool, Runtime, ToolType};

/// The config file in the app's data folder.
pub const FILE_NAME: &str = "agent-mcp.json";
/// opencode's inline config variable.
const OPENCODE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";

/// How a tool's CLI is handed the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    ClaudeFile,
    CopilotFile,
    CodexConfig,
    OpencodeConfig,
}

/// Why a launch does not get the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// Switched off, for the app or for this tool.
    Off,
    /// The tool asks for only its own servers.
    Strict,
    /// The tool's arguments already define a server of this name.
    OwnServer,
    /// It runs as another account, which cannot read the app's files.
    Account,
    /// It runs in a container the app does not put the server into.
    Container,
    /// The app knows no per-launch option of this CLI.
    Unsupported,
}

/// The options among `args` (up to `--`, after which every word is the
/// prompt).
fn options(args: &[String]) -> impl Iterator<Item = &String> {
    args.iter().take_while(|a| *a != "--")
}

/// How `tool` started with `args` (its own and the launch's) is handed the
/// server, or why it is not. `on`: the app's switch and the tool's.
pub fn route(tool: &AgentTool, args: &[String], on: bool, as_account: bool) -> Result<Route, Skip> {
    if as_account {
        return Err(Skip::Account);
    }
    if tool.runtime.is_docker() {
        return Err(Skip::Container);
    }
    let route = match tool.tool_type {
        ToolType::Claude => Route::ClaudeFile,
        ToolType::Copilot => Route::CopilotFile,
        ToolType::Codex => Route::CodexConfig,
        ToolType::Opencode => Route::OpencodeConfig,
        ToolType::Gemini | ToolType::Kimi | ToolType::Amp | ToolType::Custom => {
            return Err(Skip::Unsupported)
        }
    };
    if !on {
        return Err(Skip::Off);
    }
    if route == Route::ClaudeFile && options(args).any(|a| a == "--strict-mcp-config") {
        return Err(Skip::Strict);
    }
    let own = format!("mcp_servers.{SERVER_NAME}");
    if route == Route::CodexConfig && options(args).any(|a| a.contains(&own)) {
        return Err(Skip::OwnServer);
    }
    Ok(route)
}

/// The config file for `command`: the one server, with the variables it
/// needs by name for a CLI that hands a server only what its config lists.
/// `tools` is Copilot's; Claude Code ignores it.
pub fn config_json(command: &str) -> String {
    let env: serde_json::Map<String, Value> = AGENT_ENV
        .iter()
        .map(|name| ((*name).to_owned(), json!(format!("${{{name}:-}}"))))
        .collect();
    let value = json!({"mcpServers": {SERVER_NAME: {
        "type": "stdio",
        "command": command,
        "args": [AGENT_FLAG],
        "env": env,
        "tools": ["*"],
    }}});
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

/// Make sure `<dir>/agent-mcp.json` holds exactly the config for `command`,
/// readable by the person only, and answer its path.
pub fn write_config(dir: &Path, command: &str) -> Result<PathBuf, String> {
    let path = dir.join(FILE_NAME);
    let text = config_json(command);
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        project_model::atomic::write_private_text_atomic(&path, &text, "mcp.tmp")
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(path)
}

/// `text` as a TOML literal string (single quotes, nothing escaped), which
/// a batch-file shim passes on whole, unlike double quotes. `None` when it
/// cannot be one.
fn toml_literal(text: &str) -> Option<String> {
    (!text.contains('\'') && !text.chars().any(char::is_control)).then(|| format!("'{text}'"))
}

/// The server as one launch names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// The program, where the agent runs.
    pub command: String,
    /// The config file, where the agent runs.
    pub file: String,
}

/// What a launch adds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Addition {
    /// Words put after the tool's own options ([`with_words`]).
    pub args: Vec<String>,
    /// Variables set over the tool's own.
    pub env: Vec<(String, String)>,
}

fn codex(server: &Server, enabled: bool) -> Result<Vec<String>, String> {
    let command = toml_literal(&server.command)
        .ok_or("the MCP server's path holds a character Codex's option cannot carry")?;
    let names: Vec<String> = AGENT_ENV.iter().filter_map(|n| toml_literal(n)).collect();
    let mut out = Vec::new();
    for (key, value) in [
        ("command", command),
        ("args", format!("['{AGENT_FLAG}']")),
        ("env_vars", format!("[{}]", names.join(","))),
        ("enabled", enabled.to_string()),
    ] {
        out.push("-c".to_owned());
        out.push(format!("mcp_servers.{SERVER_NAME}.{key}={value}"));
    }
    Ok(out)
}

/// What the launch of a tool on `route` adds to hand it `server`. `env_of`:
/// a variable's value as the launch would leave it. `Err`: it cannot be
/// passed here, and why.
pub fn addition(
    route: Route,
    server: &Server,
    env_of: &dyn Fn(&str) -> Option<String>,
) -> Result<Addition, String> {
    Ok(match route {
        Route::ClaudeFile => Addition {
            args: vec![format!("--mcp-config={}", server.file)],
            ..Addition::default()
        },
        Route::CopilotFile => Addition {
            args: vec![format!("--additional-mcp-config=@{}", server.file)],
            ..Addition::default()
        },
        Route::CodexConfig => Addition {
            args: codex(server, true)?,
            ..Addition::default()
        },
        Route::OpencodeConfig => {
            let mut config = match env_of(OPENCODE_CONFIG).filter(|v| !v.trim().is_empty()) {
                Some(own) => serde_json::from_str::<Value>(&own)
                    .ok()
                    .filter(Value::is_object)
                    .ok_or_else(|| format!("{OPENCODE_CONFIG} is not a JSON object"))?,
                None => json!({}),
            };
            let servers = config
                .as_object_mut()
                .map(|o| o.entry("mcp").or_insert_with(|| json!({})))
                .and_then(Value::as_object_mut)
                .ok_or_else(|| format!("`mcp` in {OPENCODE_CONFIG} is not an object"))?;
            // Either spelling of a server of this name is the person's own.
            let own = servers.contains_key(SERVER_NAME)
                || servers
                    .get("servers")
                    .is_some_and(|s| s.get(SERVER_NAME).is_some());
            if own {
                return Ok(Addition::default());
            }
            servers.insert(
                SERVER_NAME.to_owned(),
                json!({"type": "local", "command": [server.command, AGENT_FLAG], "enabled": true}),
            );
            Addition {
                env: vec![(OPENCODE_CONFIG.to_owned(), config.to_string())],
                ..Addition::default()
            }
        }
    })
}

/// What a launch with the switch off adds: nothing for a CLI that hands its
/// servers the agent's environment (a registered one then finds the agent's
/// token), the server turned off for one that does not.
pub fn addition_when_off(tool: &AgentTool, args: &[String], server: Option<&Server>) -> Addition {
    let args = match tool.tool_type {
        ToolType::Codex if route(tool, args, true, false).is_ok() => server
            .and_then(|s| codex(s, false).ok())
            .unwrap_or_default(),
        ToolType::Copilot => vec![format!("--disable-mcp-server={SERVER_NAME}")],
        _ => Vec::new(),
    };
    Addition {
        args,
        ..Addition::default()
    }
}

/// `args` with `words` after their last option: before a `--`, else at the
/// end. Not at the front, where a tool that starts its CLI through another
/// program (`npx`, `wsl`) would hand them to that program.
pub fn with_words(args: &[String], words: Vec<String>) -> Vec<String> {
    let at = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let mut out = args.to_vec();
    out.splice(at..at, words);
    out
}

/// The server inside a contained agent's container.
pub fn contained_server() -> Server {
    let dir = contain::plan::STANDIN_DIR;
    Server {
        command: format!("{dir}/{}", contain::standins::MCP_SERVER),
        file: format!("{dir}/{FILE_NAME}"),
    }
}

/// A launch, as far as the server is concerned.
#[derive(Debug, Clone, Copy, Default)]
pub struct Launch<'a> {
    /// What the launch appends to the tool's arguments.
    pub extra: &'a [String],
    /// The app's switch and the tool's.
    pub on: bool,
    /// The tool runs as another account.
    pub as_account: bool,
    /// The server for a tool on this computer.
    pub host: Option<&'a Server>,
    /// Whether one can be mounted into a contained agent.
    pub contained: bool,
    /// What is started, when a batch file would garble some words (Windows).
    pub program: Option<&'a Path>,
}

/// Everything a launch of `tool` adds, never a reason not to start it: what
/// cannot be passed is left out and logged.
pub fn for_launch(
    tool: &AgentTool,
    launch: Launch<'_>,
    env_of: &dyn Fn(&str) -> Option<String>,
) -> Addition {
    let Launch {
        extra,
        on,
        as_account,
        host,
        contained,
        program,
    } = launch;
    let args: Vec<String> = tool.args.iter().chain(extra).cloned().collect();
    let in_container = contained.then(contained_server);
    let server = match tool.runtime {
        Runtime::Contained { .. } => in_container.as_ref(),
        _ => host,
    };
    let added = match route(tool, &args, on, as_account) {
        Ok(route) => match server {
            Some(server) => addition(route, server, env_of),
            None => return Addition::default(),
        },
        Err(Skip::Off) => Ok(addition_when_off(tool, &args, server)),
        Err(_) => return Addition::default(),
    };
    let added = added.and_then(|a| {
        let batch = program.is_some_and(term_core::pty::is_batch_file);
        match a
            .args
            .iter()
            .filter(|_| batch)
            .find_map(|w| term_core::pty::batch_unsafe_char(w))
        {
            Some(c) => Err(format!(
                "the path holds {c:?}, which a batch file does not pass on"
            )),
            None => Ok(a),
        }
    });
    added.unwrap_or_else(|why| {
        log::warn!(
            "[agent_mcp] \"{}\" starts without the app's MCP server: {why}",
            tool.name
        );
        Addition::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(v: &[&str]) -> Vec<String> {
        v.iter().map(|w| (*w).to_owned()).collect()
    }

    fn tool(kind: ToolType, args: &[&str]) -> AgentTool {
        let mut t = AgentTool::template(kind);
        t.args = words(args);
        t
    }

    fn server() -> Server {
        Server {
            command: "/app/chappa-ai-mcp".into(),
            file: "/data/agent-mcp.json".into(),
        }
    }

    fn go(t: &AgentTool, on: bool) -> Addition {
        let launch = Launch {
            on,
            host: Some(&server()),
            ..Launch::default()
        };
        for_launch(t, launch, &|_| None)
    }

    #[test]
    fn each_cli_gets_the_server_through_its_own_launch_option() {
        assert_eq!(
            go(&tool(ToolType::Claude, &[]), true).args,
            ["--mcp-config=/data/agent-mcp.json"],
            "one word: as two, the option would take the prompt too"
        );
        assert_eq!(
            go(&tool(ToolType::Copilot, &[]), true).args,
            ["--additional-mcp-config=@/data/agent-mcp.json"]
        );
        let codex = go(&tool(ToolType::Codex, &[]), true).args;
        assert_eq!(
            codex[..2],
            ["-c", "mcp_servers.chappa-ai.command='/app/chappa-ai-mcp'"]
        );
        assert_eq!(codex[3], "mcp_servers.chappa-ai.args=['--agent']");
        assert!(codex[5].contains("'CHAPPA_AI_CONTROL_TOKEN'"), "{codex:?}");
        assert_eq!(codex[7], "mcp_servers.chappa-ai.enabled=true");
        assert!(codex
            .iter()
            .all(|w| term_core::pty::batch_unsafe_char(w).is_none()));
        let env = go(&tool(ToolType::Opencode, &[]), true).env;
        let config: Value = serde_json::from_str(&env[0].1).unwrap();
        assert_eq!(
            config["mcp"]["chappa-ai"],
            json!({"type": "local", "command": ["/app/chappa-ai-mcp", "--agent"], "enabled": true})
        );
        for kind in [
            ToolType::Gemini,
            ToolType::Kimi,
            ToolType::Amp,
            ToolType::Custom,
        ] {
            assert_eq!(
                route(&tool(kind, &[]), &[], true, false),
                Err(Skip::Unsupported)
            );
            assert_eq!(go(&tool(kind, &[]), true), Addition::default());
        }
    }

    #[test]
    fn a_strict_tool_a_server_of_its_own_and_other_places_are_left_alone() {
        let skip = |t: &AgentTool, account| route(t, &t.args, true, account).unwrap_err();
        let strict = tool(
            ToolType::Claude,
            &["--strict-mcp-config", "--mcp-config", "m.json"],
        );
        assert_eq!(skip(&strict, false), Skip::Strict);
        assert_eq!(go(&strict, true), Addition::default());
        // In the prompt it is only a word.
        let prompt = tool(ToolType::Claude, &["--", "--strict-mcp-config"]);
        assert!(route(&prompt, &prompt.args, true, false).is_ok());
        let own = tool(
            ToolType::Codex,
            &["-c", "mcp_servers.chappa-ai.command=mine"],
        );
        assert_eq!(skip(&own, false), Skip::OwnServer);
        assert_eq!(skip(&tool(ToolType::Claude, &[]), true), Skip::Account);
        let mut docker = tool(ToolType::Claude, &[]);
        docker.runtime = Runtime::DockerExec {
            container: "c".into(),
            user: None,
            workdir: None,
            tty: true,
            max_busy_in_container: None,
        };
        assert_eq!(skip(&docker, false), Skip::Container);

        let mine = |v: &'static str| move |_: &str| Some(v.to_owned());
        for own in [
            r#"{"mcp":{"chappa-ai":{"type":"local","command":["x"]}}}"#,
            r#"{"mcp":{"servers":{"chappa-ai":{"type":"local","command":["x"]}}}}"#,
        ] {
            let a = addition(Route::OpencodeConfig, &server(), &mine(own)).unwrap();
            assert_eq!(a, Addition::default(), "{own}");
        }
        let a = addition(
            Route::OpencodeConfig,
            &server(),
            &mine(r#"{"model":"m","mcp":{"other":{"type":"remote","url":"u"}}}"#),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&a.env[0].1).unwrap();
        assert_eq!(v["model"], "m");
        assert_eq!(v["mcp"]["other"]["url"], "u");
        assert!(addition(Route::OpencodeConfig, &server(), &mine("nope")).is_err());
    }

    #[test]
    fn the_words_go_after_the_tools_options_and_never_into_the_prompt() {
        let add = || words(&["-c", "x=1"]);
        assert_eq!(with_words(&[], add()), ["-c", "x=1"]);
        assert_eq!(
            with_words(&words(&["@openai/codex", "-m", "m"]), add()),
            ["@openai/codex", "-m", "m", "-c", "x=1"]
        );
        assert_eq!(
            with_words(&words(&["-v", "--", "do it"]), add()),
            ["-v", "-c", "x=1", "--", "do it"]
        );
    }

    #[test]
    fn off_also_stops_a_registration_that_would_hide_the_agent_from_the_server() {
        assert_eq!(
            go(&tool(ToolType::Claude, &[]), false),
            Addition::default(),
            "a registered server gets the agent's environment here"
        );
        let codex = go(&tool(ToolType::Codex, &[]), false).args;
        assert_eq!(codex.last().unwrap(), "mcp_servers.chappa-ai.enabled=false");
        assert_eq!(
            go(&tool(ToolType::Copilot, &[]), false).args,
            ["--disable-mcp-server=chappa-ai"]
        );
    }

    #[test]
    fn the_mcp_file_names_the_agents_variables_and_never_holds_a_value() {
        let text = config_json("/app/chappa-ai-mcp");
        let v: Value = serde_json::from_str(&text).unwrap();
        let entry = &v["mcpServers"]["chappa-ai"];
        assert_eq!(entry["args"], json!(["--agent"]));
        assert_eq!(
            entry["env"]["CHAPPA_AI_CONTROL_TOKEN"],
            "${CHAPPA_AI_CONTROL_TOKEN:-}"
        );
        for (name, value) in entry["env"].as_object().unwrap() {
            assert_eq!(value, &json!(format!("${{{name}:-}}")));
        }
    }

    #[test]
    fn a_contained_agent_gets_the_server_mounted_for_it_or_none() {
        let mut t = tool(ToolType::Claude, &[]);
        t.runtime = Runtime::Contained {
            image: "i".into(),
            egress: Vec::new(),
            stack_host: None,
            tls_root: None,
            tty: true,
            worktree: Default::default(),
        };
        let with = |contained| {
            let launch = Launch {
                on: true,
                host: Some(&server()),
                contained,
                ..Launch::default()
            };
            for_launch(&t, launch, &|_| None).args
        };
        assert_eq!(with(true), ["--mcp-config=/opt/chappa/bin/agent-mcp.json"]);
        assert!(with(false).is_empty(), "never a path of this computer");
    }

    #[test]
    fn a_path_a_batch_file_would_garble_is_left_out() {
        let mut s = server();
        s.file = "C:/100%/agent-mcp.json".into();
        let t = tool(ToolType::Claude, &[]);
        let args = |program: &str| {
            let launch = Launch {
                on: true,
                host: Some(&s),
                program: Some(Path::new(program)),
                ..Launch::default()
            };
            for_launch(&t, launch, &|_| None).args
        };
        assert!(args("claude.cmd").is_empty());
        assert_eq!(args("claude.exe").len(), 1);
        s.command = "/it's/chappa-ai-mcp".into();
        assert!(codex(&s, true).is_err());
    }
}
