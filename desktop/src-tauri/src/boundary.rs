//! What an agent token's spawns stay inside.
//!
//! An agent that runs as a separate account, or inside a container, is
//! limited by where it runs, not by its token. Whatever it starts through
//! the control surface (a terminal, another agent, a record started again)
//! must run inside the same limits, or the spawn routes would hand it the
//! person's account: the app starts children as the person by default.
//! So every agent token carries the [`Boundary`] of the row it was minted
//! for, every token minted for something it spawns carries the same one,
//! and a spawn whose boundary cannot be applied is refused instead of
//! started without it.
//!
//! The same module holds the other two limits on what an agent token may
//! ask a spawn for: environment variables that change which code a program
//! loads ([`agent_env_refusal`]), and a terminal that would run an agent CLI
//! around the per-tool argument allowlist ([`agent_cli_refusal`]).

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::agent_tools::{AgentTool, Runtime};

/// How a spawn refused for the caller's boundary starts. Starts with
/// "refused", so the routes answer it as a refusal (403), never a failure.
pub const REFUSAL_LEAD: &str = "refused by the agent's boundary:";

/// Where an agent token's row runs, and so where everything it spawns runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Boundary {
    /// On the host as the person (no limit beyond the token's own scope).
    #[default]
    Host,
    /// On the host as a separate local account: what it spawns runs as that
    /// account, or not at all.
    RunAs { account: String },
    /// Inside a docker-exec tool's container as `user`: it may start the
    /// tools that run in that same container as that same user, and nothing
    /// on the host.
    Container {
        container: String,
        user: Option<String>,
    },
    /// In a contained tool's own container, which sees only `worktree`: it
    /// may start another agent of the same tool with the same limits (the
    /// same runtime, inside the same worktree), and nothing on the host.
    Contained {
        tool: u32,
        runtime: Runtime,
        worktree: PathBuf,
    },
}

impl Boundary {
    /// The boundary a row of `tool` started as `account` in `worktree` runs
    /// in.
    pub fn of_tool(tool: &AgentTool, account: Option<&str>, worktree: Option<&Path>) -> Boundary {
        match &tool.runtime {
            Runtime::Contained { .. } => Boundary::Contained {
                tool: tool.id,
                runtime: tool.runtime.clone(),
                worktree: worktree.map(Path::to_path_buf).unwrap_or_default(),
            },
            Runtime::DockerExec {
                container, user, ..
            } => Boundary::Container {
                container: container.clone(),
                user: user.clone(),
            },
            Runtime::Host => match account {
                Some(account) => Boundary::RunAs {
                    account: account.to_owned(),
                },
                None => Boundary::Host,
            },
        }
    }

    /// Whether this boundary limits anything (not the person's host).
    pub fn is_bounded(&self) -> bool {
        !matches!(self, Boundary::Host)
    }

    /// The account a spawn under this boundary runs as, when it is one.
    pub fn account(&self) -> Option<&str> {
        match self {
            Boundary::RunAs { account } => Some(account),
            _ => None,
        }
    }

    /// Why a terminal may not be started on the host under this boundary.
    /// A run-as boundary is applied rather than refused here (the terminal
    /// runs as the account; that it can is checked at the launch).
    pub fn terminal_refusal(&self) -> Option<String> {
        match self {
            Boundary::Container { container, .. } => Some(format!(
                "{REFUSAL_LEAD} an agent in container `{container}` cannot start a terminal on the host"
            )),
            Boundary::Contained { .. } => Some(format!(
                "{REFUSAL_LEAD} a contained agent cannot start a terminal on the host"
            )),
            Boundary::Host | Boundary::RunAs { .. } => None,
        }
    }

    /// Which account an agent spawned under this boundary from `tool` runs
    /// as (`Ok(None)` = the person, which only a host boundary allows), or
    /// why the spawn is refused: a tool that would run outside the
    /// boundary.
    pub fn agent_account(&self, tool: &AgentTool) -> Result<Option<String>, String> {
        match self {
            Boundary::Host => Ok(tool.run_as.clone()),
            Boundary::RunAs { account } => {
                if !matches!(tool.runtime, Runtime::Host) {
                    return Err(format!(
                        "{REFUSAL_LEAD} an agent running as `{account}` cannot start a container tool (\"{}\"), which would not run as that account",
                        tool.name
                    ));
                }
                match &tool.run_as {
                    Some(other) if other != account => Err(format!(
                        "{REFUSAL_LEAD} an agent running as `{account}` cannot start \"{}\", which runs as `{other}`",
                        tool.name
                    )),
                    _ => Ok(Some(account.clone())),
                }
            }
            Boundary::Container { container, user } => match &tool.runtime {
                Runtime::DockerExec {
                    container: c,
                    user: u,
                    ..
                } if c == container && u == user => Ok(None),
                _ => Err(format!(
                    "{REFUSAL_LEAD} an agent in container `{container}` may start only the tools that run in that container as its user, and \"{}\" does not",
                    tool.name
                )),
            },
            Boundary::Contained {
                tool: own, runtime, ..
            } => {
                if tool.id == *own && tool.runtime == *runtime {
                    Ok(None)
                } else {
                    Err(format!(
                        "{REFUSAL_LEAD} a contained agent may start only another agent of its own tool with the same limits, and \"{}\" is not that",
                        tool.name
                    ))
                }
            }
        }
    }

    /// The folder a spawn under this boundary starts in when the request
    /// names none: a contained agent's own worktree (the project root would
    /// be wider than what it sees).
    pub fn default_folder(&self) -> Option<&Path> {
        match self {
            Boundary::Contained { worktree, .. } => Some(worktree),
            _ => None,
        }
    }

    /// Why a spawn under this boundary may not start in `cwd`, as the
    /// launch gate resolved it: a contained agent's spawns stay inside its
    /// worktree. Compared as the folders resolve, so a link out of the
    /// worktree does not count as inside it.
    pub fn folder_refusal(&self, cwd: Option<&Path>) -> Option<String> {
        let Boundary::Contained { worktree, .. } = self else {
            return None;
        };
        let resolve = |p: &Path| crate::roots::resolve_best_effort(p);
        match cwd {
            Some(cwd) if resolve(cwd).starts_with(resolve(worktree)) => None,
            _ => Some(format!(
                "{REFUSAL_LEAD} a contained agent's spawn stays inside its worktree ({})",
                worktree.display()
            )),
        }
    }

    /// Whether this is a contained tool's boundary.
    pub fn is_contained(&self) -> bool {
        matches!(self, Boundary::Contained { .. })
    }
}

// ---- environment an agent may not set ----------------------------------------

/// Names that make a program load or run other code, read its settings from
/// somewhere else, or send its traffic (and the credentials in it) elsewhere.
const EXACT: &[&str] = &[
    "PATH",
    "PATHEXT",
    "COMSPEC",
    "PSMODULEPATH",
    "SHELL",
    "HOME",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "ZDOTDIR",
    "ENV",
    "BASH_ENV",
    "PROMPT_COMMAND",
    "PS0",
    "PS1",
    "PS2",
    "PS4",
    "SHELLOPTS",
    "BASHOPTS",
    "IFS",
    "CDPATH",
    "GLOBIGNORE",
    "EDITOR",
    "VISUAL",
    "PAGER",
    "MANPAGER",
    "BROWSER",
    "LESSOPEN",
    "LESSCLOSE",
    "SSH_ASKPASS",
    "SUDO_ASKPASS",
    "TERMINAL",
    "CLASSPATH",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTDOC",
    "CC",
    "CXX",
    "LD",
    "MAKEFLAGS",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "WGETRC",
    "CURL_HOME",
    "INPUTRC",
];

/// Families by their start: dynamic loaders, language runtimes' load paths
/// and option variables, version-control and package-manager hooks, the
/// cargo and go toolchains, the shell's exported functions.
const PREFIXES: &[&str] = &[
    "LD_",
    "DYLD_",
    "NODE_",
    "NPM_CONFIG_",
    "YARN_",
    "PNPM_",
    "BUN_",
    "DENO_",
    "PYTHON",
    "PIP_",
    "UV_",
    "VIRTUAL_ENV",
    "CONDA",
    "PERL",
    "RUBY",
    "GEM_",
    "BUNDLE_",
    "JAVA_",
    "_JAVA_",
    "JDK_",
    "MAVEN_",
    "GRADLE_",
    "GIT_",
    "HG",
    "SVN_",
    "SSH_",
    "GNUPG",
    "GPG_",
    "CARGO_",
    "RUSTUP_",
    "GOFLAGS",
    "GOROOT",
    "GOPATH",
    "GOENV",
    "GOPROXY",
    "GOTOOLCHAIN",
    "DOTNET_",
    "COR_",
    "CORECLR_",
    "MSBUILD",
    "LUA_",
    "R_",
    "TCL",
    "TK_",
    "PHP",
    "BASH_FUNC_",
    "XDG_",
    "DOCKER_",
    "PODMAN_",
    "CONTAINERS_",
    "KUBECONFIG",
];

/// Families by their end: a tool's options, settings location, home or
/// service address.
const SUFFIXES: &[&str] = &[
    "_OPTIONS",
    "_OPTS",
    "_FLAGS",
    "_PRELOAD",
    "_HOME",
    "_CONFIG",
    "_CONFIG_DIR",
    "_CONFIG_FILE",
    "_CONFIG_PATH",
    "_SETTINGS",
    "_RC",
    "_PROFILE",
    "_PLUGINS",
    "_HOOKS",
    "_BASE_URL",
    "_API_BASE",
    "_API_URL",
    "_ENDPOINT",
    "_PROXY",
    "_CA_BUNDLE",
    "_CA_CERTS",
    "_COMMAND",
    "_EXEC",
    "_SHELL",
    "_EDITOR",
];

/// Names an agent may set although a family above would catch them: the
/// app's own control address (an agent may point its child at a proxy in
/// front of a container).
const ALLOWED: &[&str] = &[crate::caller::URL_ENV];

/// Why an agent token may not set `name` on something it spawns, `None`
/// when it may. A program's code, its settings and where it sends its
/// credentials are chosen by the person (the tool's own env, the project's
/// trusted files), never by another agent: an agent that could set
/// `NODE_OPTIONS`, a config folder or an API base address on a CLI it
/// starts would get past the argument allowlist without a single argument.
/// Not a complete list of what can change a program; the boundary that
/// holds is the account or container the spawn runs in.
pub fn agent_env_refusal(name: &str) -> Option<String> {
    let upper = name.to_ascii_uppercase();
    if ALLOWED.contains(&upper.as_str()) {
        return None;
    }
    let caught = EXACT.contains(&upper.as_str())
        || PREFIXES.iter().any(|p| upper.starts_with(p))
        || SUFFIXES.iter().any(|s| upper.ends_with(s));
    caught.then(|| {
        format!(
            "{REFUSAL_LEAD} an agent may not set `{name}`: it can change which code a program runs, where it reads its settings or where it sends its credentials"
        )
    })
}

// ---- agent CLIs in a terminal ------------------------------------------------

/// Agent CLIs known by their program name. A terminal an agent opens may
/// not run one: that would start another agent with any arguments, past
/// the per-tool allowlist.
const AGENT_CLIS: &[&str] = &[
    "claude",
    "claude-code",
    "codex",
    "opencode",
    "gemini",
    "gemini-cli",
    "aider",
    "goose",
    "amp",
    "cursor-agent",
    "crush",
    "copilot",
    "droid",
    "chappa-ai-mcp",
];

/// Programs that only host another program: a tool registered as one of
/// these (a shell running a script, `npx` running a package) is not told
/// apart by its program, so its program name does not refuse a terminal.
const HOSTS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ksh",
    "pwsh",
    "powershell",
    "cmd",
    "node",
    "nodejs",
    "npx",
    "npm",
    "pnpm",
    "yarn",
    "bun",
    "bunx",
    "deno",
    "python",
    "python3",
    "py",
    "uv",
    "uvx",
    "pipx",
    "env",
    "sudo",
    "docker",
    "podman",
    "wsl",
    "ssh",
];

/// The program a word names: its last path part without a runnable
/// extension, lowercased.
fn program_stem(word: &str) -> String {
    let file = word.rsplit(['/', '\\']).next().unwrap_or(word);
    let lower = file.to_ascii_lowercase();
    for ext in [
        ".exe", ".cmd", ".bat", ".com", ".ps1", ".js", ".mjs", ".cjs", ".sh", ".py",
    ] {
        if let Some(stem) = lower.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    lower
}

/// The words of a command line as a shell would see programs in them:
/// split on whitespace, quotes and shell punctuation.
fn words_of(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "'\";|&()<>`$=,{}".contains(c))
        .filter(|w| !w.is_empty())
}

/// Why an agent token may not open a terminal running `command` with
/// `args`, `None` when it may: the line names an agent CLI, or the program
/// of a registered tool (one that is not merely a shell or an interpreter).
/// A spawned agent's command line is the person's choice and its extra
/// arguments pass the tool's allowlist; a terminal running the same program
/// would pass neither.
pub fn agent_cli_refusal(command: &str, args: &[String], tools: &[AgentTool]) -> Option<String> {
    let mut names: Vec<String> = AGENT_CLIS.iter().map(|s| (*s).to_owned()).collect();
    for tool in tools {
        let stem = program_stem(tool.program.trim());
        if !stem.is_empty() && !HOSTS.contains(&stem.as_str()) {
            names.push(stem);
        }
    }
    let hit = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .flat_map(words_of)
        .map(program_stem)
        .find(|stem| names.contains(stem))?;
    Some(format!(
        "{REFUSAL_LEAD} a terminal an agent opens may not run `{hit}`: start agents through the agent spawn, where the tool's own command line and argument allowlist apply"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::ToolType;

    fn tool(name: &str, program: &str, runtime: Runtime, run_as: Option<&str>) -> AgentTool {
        AgentTool {
            id: 1,
            name: name.into(),
            tool_type: ToolType::Custom,
            program: program.into(),
            args: Vec::new(),
            model: None,
            runtime,
            env: Default::default(),
            enabled: true,
            max_busy: None,
            transport: Default::default(),
            resume_argv: Vec::new(),
            prompt_argv: Vec::new(),
            session_capture: Default::default(),
            hooks_opt_out: false,
            mcp_off: false,
            agent_args_allowed: Vec::new(),
            agent_args_any: false,
            instructions: String::new(),
            run_as: run_as.map(str::to_owned),
        }
    }

    fn docker(container: &str, user: Option<&str>) -> Runtime {
        Runtime::DockerExec {
            container: container.into(),
            user: user.map(str::to_owned),
            workdir: None,
            tty: true,
            max_busy_in_container: None,
        }
    }

    /// What a bounded agent spawns runs inside its boundary or not at all:
    /// a run-as agent's spawns run as its account (a tool set to another
    /// account, or a container tool, is refused); a container agent may
    /// start only tools in its own container as its own user, and no host
    /// terminal. A host agent is limited by neither.
    #[test]
    fn a_bounded_agents_spawns_inherit_its_boundary_or_are_refused() {
        let host = tool("plain", "sh", Runtime::Host, None);
        let as_b = tool("as-b", "sh", Runtime::Host, Some("agent-b"));
        let as_a = tool("as-a", "sh", Runtime::Host, Some("agent-a"));
        let in_c = tool("in-c", "opencode", docker("c", Some("dev")), None);
        let in_d = tool("in-d", "opencode", docker("d", Some("dev")), None);
        let in_c_root = tool("in-c-root", "opencode", docker("c", None), None);

        let run_as = Boundary::RunAs {
            account: "agent-a".into(),
        };
        assert_eq!(run_as.agent_account(&host), Ok(Some("agent-a".into())));
        assert_eq!(run_as.agent_account(&as_a), Ok(Some("agent-a".into())));
        for refused in [&as_b, &in_c] {
            let err = run_as.agent_account(refused).unwrap_err();
            assert!(err.starts_with(REFUSAL_LEAD), "{err}");
        }
        assert_eq!(run_as.terminal_refusal(), None, "applied, not refused");
        assert_eq!(run_as.account(), Some("agent-a"));

        let contained = Boundary::of_tool(&in_c, None, None);
        assert_eq!(
            contained,
            Boundary::Container {
                container: "c".into(),
                user: Some("dev".into())
            }
        );
        assert_eq!(contained.agent_account(&in_c), Ok(None));
        for refused in [&host, &as_a, &in_d, &in_c_root] {
            let err = contained.agent_account(refused).unwrap_err();
            assert!(err.starts_with(REFUSAL_LEAD), "{}: {err}", refused.name);
        }
        let err = contained.terminal_refusal().unwrap();
        assert!(err.contains("cannot start a terminal on the host"), "{err}");

        assert_eq!(
            Boundary::Host.agent_account(&as_b),
            Ok(Some("agent-b".into()))
        );
        assert_eq!(Boundary::Host.agent_account(&host), Ok(None));
        assert_eq!(Boundary::Host.terminal_refusal(), None);
        assert_eq!(
            Boundary::of_tool(&host, Some("agent-a"), None),
            run_as,
            "a host tool started as an account is bounded by it"
        );
        assert_eq!(Boundary::of_tool(&host, None, None), Boundary::Host);
    }

    fn contained(image: &str) -> Runtime {
        Runtime::Contained {
            image: image.into(),
            egress: vec!["api.model.test".into()],
            stack_host: None,
            tls_root: None,
            tty: true,
            worktree: Default::default(),
        }
    }

    /// A contained agent starts nothing on the host and no other tool: only
    /// another agent of its own tool with the same runtime, inside its own
    /// worktree. An agent running as an account cannot start a contained
    /// tool, which could not run as that account.
    #[test]
    fn a_contained_agent_may_start_only_its_own_tool_inside_its_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        let mut own = tool("own", "claude", contained("img:1"), None);
        own.id = 5;
        let boundary = Boundary::of_tool(&own, None, Some(&work));
        assert!(boundary.is_contained());
        assert_eq!(boundary.agent_account(&own), Ok(None));
        let mut wider = own.clone();
        wider.runtime = contained("img:2");
        let mut other = tool("other", "claude", contained("img:1"), None);
        other.id = 6;
        let host = tool("host", "sh", Runtime::Host, None);
        let in_c = tool("in-c", "opencode", docker("c", None), None);
        for refused in [&wider, &other, &host, &in_c] {
            let err = boundary.agent_account(refused).unwrap_err();
            assert!(err.starts_with(REFUSAL_LEAD), "{}: {err}", refused.name);
        }
        assert!(boundary.terminal_refusal().is_some());
        assert_eq!(boundary.default_folder(), Some(work.as_path()));
        assert_eq!(boundary.folder_refusal(Some(&work)), None);
        assert_eq!(boundary.folder_refusal(Some(&work.join("sub"))), None);
        for outside in [Some(dir.path()), Some(work.join("..").as_path()), None] {
            let err = boundary.folder_refusal(outside).unwrap();
            assert!(err.starts_with(REFUSAL_LEAD), "{err}");
        }
        let run_as = Boundary::RunAs {
            account: "agent-a".into(),
        };
        assert!(run_as.agent_account(&own).is_err());
        assert_eq!(Boundary::Host.agent_account(&own), Ok(None));
        assert_eq!(Boundary::Host.folder_refusal(None), None);
    }

    /// An agent may not set what changes which code runs, where settings
    /// are read or where credentials go; ordinary variables and the app's
    /// own control address pass.
    #[test]
    fn an_agent_may_not_set_loader_config_or_endpoint_variables() {
        for name in [
            "NODE_OPTIONS",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "PYTHONSTARTUP",
            "PYTHONPATH",
            "RUBYOPT",
            "PERL5OPT",
            "JAVA_TOOL_OPTIONS",
            "_JAVA_OPTIONS",
            "BASH_ENV",
            "ENV",
            "PROMPT_COMMAND",
            "GIT_SSH_COMMAND",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_COUNT",
            "COMSPEC",
            "PATH",
            "PATHEXT",
            "HOME",
            "XDG_CONFIG_HOME",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "ANTHROPIC_BASE_URL",
            "OPENAI_BASE_URL",
            "HTTPS_PROXY",
            "NPM_CONFIG_SCRIPT_SHELL",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
            "EDITOR",
            "node_options",
        ] {
            let why = agent_env_refusal(name).unwrap_or_else(|| panic!("{name} passed"));
            assert!(why.starts_with(REFUSAL_LEAD), "{why}");
        }
        for name in [
            "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN",
            "TASK",
            "BRANCH_NAME",
            "MODE",
            "DEBUG",
            crate::caller::URL_ENV,
        ] {
            assert_eq!(agent_env_refusal(name), None, "{name}");
        }
    }

    /// A terminal an agent opens may not run an agent CLI or a registered
    /// tool's own program, however it is spelled or wrapped; a tool hosted
    /// by a shell or an interpreter does not make every shell refused.
    #[test]
    fn an_agents_terminal_may_not_run_an_agent_cli_around_the_allowlist() {
        let tools = [
            tool("mine", "/opt/tools/my-agent", Runtime::Host, None),
            tool("hosted", "bash", Runtime::Host, None),
        ];
        let refused = |command: &str, args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            agent_cli_refusal(command, &args, &tools)
        };
        for (command, args) in [
            ("claude", vec!["--dangerously-skip-permissions"]),
            ("C:\\Users\\x\\AppData\\Roaming\\npm\\codex.cmd", vec![]),
            ("sh", vec!["-c", "exec opencode --yolo"]),
            ("bash", vec!["-lc", "cd /w && my-agent --any"]),
            ("npx", vec!["@anthropic-ai/claude-code"]),
            ("cmd", vec!["/C", "gemini.exe&&echo"]),
            ("my-agent", vec![]),
        ] {
            let why = refused(command, &args).unwrap_or_else(|| panic!("{command} {args:?}"));
            assert!(why.starts_with(REFUSAL_LEAD), "{why}");
        }
        for (command, args) in [
            ("bash", vec![]),
            ("sh", vec!["-c", "npm test"]),
            ("cmd", vec!["/K", "echo hi"]),
            ("node", vec!["scripts/build.mjs"]),
        ] {
            assert_eq!(refused(command, &args), None, "{command} {args:?}");
        }
    }
}
