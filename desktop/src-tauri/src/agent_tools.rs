//! Agent-tool registry: `agent_tools.json` in the Tauri
//! app-config dir, the same missing-file / unknown-field / out-of-range
//! tolerance as settings.json, atomic writes.
//!
//! Agent tools live in chappa-ai's own store; there is no shared file, so
//! the only outside contract is the tool NAMES on the MCP surface
//! (`list_agent_tools`, `spawn_agent`).
//!
//! Model, in one sentence: an [`AgentTool`] is structured fields (program,
//! verbatim argv, model, runtime, env) and the command line is DERIVED from
//! them for display ([`AgentTool::command_line`]) — never stored, never parsed
//! back except through the explicit command-string importer
//! ([`parse_command_line`]) behind the "Add from command…" paste box. Field
//! notes: downstream attribution parses NAMES today; here the name is
//! free text and model/runtime/container are fields.
//!
//! Wire shape (snake_case — it doubles as the MCP `list_agent_tools` row):
//!
//! ```json
//! {"id": 3, "name": "fast agent", "tool_type": "opencode",
//!  "program": "opencode", "args": ["-m", "gateway/model-fast"],
//!  "model": "model-fast",
//!  "runtime": {"kind": "docker_exec", "container": "dev-worker",
//!              "user": "dev", "workdir": "/workspace/app", "tty": true,
//!              "max_busy_in_container": 1},
//!  "env": {"CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN": "1"},
//!  "enabled": true, "max_busy": null, "transport": "tty",
//!  "resume_argv": ["-s", "{session_id}"], "session_capture": {"kind": "json"},
//!  "prompt_argv": []}
//! ```
//!
//! First prompt: `prompt_argv` is the argv that hands a CLI its first prompt
//! on the command line — `{prompt}` is substituted and the words go LAST,
//! after the tool's own args and any extra args (`claude "<prompt>"`,
//! `codex "<prompt>"`). A tool with one never has its first prompt typed
//! into the pty, so the prompt cannot land on a startup question (a
//! folder-trust or permission dialog) and answer it by accident. Empty =
//! the prompt is typed once the TUI is ready, held back while a known
//! startup question is on screen.
//!
//! Resume: `session_capture` says how the app learns the id of the
//! conversation a run is having (the machine-mode adapter, a regex over the
//! printed output, only what the process announces itself, or nothing), and
//! `resume_argv` is the argv that continues a saved id — `{session_id}` is
//! substituted, the words go on the command line before the tool's own
//! args. Both are user-editable per tool, so a CLI the templates do not
//! know can still be resumed.
//!
//! Claude Code in the terminal prints its session id nowhere, so for a
//! claude tool on the `tty` transport the app supplies the announcer. At
//! startup it writes `<app-config>/claude-hooks.json` (owner-only, rewritten
//! only when its content would change):
//!
//! ```json
//! {"hooks": {
//!   "SessionStart": [{"hooks": [
//!     {"type": "command", "command": "\"/abs/path/chappa-ai-mcp\" session-hook", "timeout": 2}]}],
//!   "UserPromptSubmit": [{"hooks": [
//!     {"type": "command", "command": "\"/abs/path/chappa-ai-mcp\" session-hook", "timeout": 2}]}]}}
//! ```
//!
//! and such a tool runs with `--settings <that file>` at the front of its
//! args and `session_capture: announced`. Claude merges a `--settings` file
//! with the user's own settings (hooks from every source run) and fires
//! `SessionStart` on launch, `--resume`, `/clear` and compaction; the hook
//! reports the id to `POST /processes/{id}/hook_report` for the process
//! named by `CHAPPA_AI_PROCESS_ID`, and each report replaces the last. The
//! same command, run as the `UserPromptSubmit` hook, reports each prompt
//! Claude accepts, which is how a message the app typed into the session is
//! known to have been sent. The app answers those reports before it handles
//! them, so the hook is done in well under a second even when the app is
//! busy. The flag is
//! ordinary visible argv: the store adds it once to a host-runtime claude
//! tty tool still on the `json` capture (which captures nothing on a tty),
//! on load and when such a tool is first saved, and a tool whose
//! `--settings` the user removed is marked `hooks_opt_out` and left alone
//! from then on. The command names the `chappa-ai-mcp` binary beside the
//! app's executable (else the first one on `PATH`) by its absolute path, so
//! a bundled install works with its folder off `PATH`; with none found the
//! file holds no hooks, no tool is changed, and Settings ▸ Agents says that
//! nothing was found.
//!
//! At launch a host claude tool's one `--settings` (this file, the
//! person's own, or none for a tool opted out of the hook) is replaced by a
//! settings file made for that launch: the same settings object plus deny
//! rules for the app's folders and the other open projects (see
//! [`crate::launch_deny`]). The stored args never change for it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use project_model::words::quote_word;
pub use project_model::words::shell_words;
use serde::{Deserialize, Serialize};
use tauri::State;
use term_core::session::SessionMatcher;

pub const FILE_NAME: &str = "agent_tools.json";

/// The placeholder in `resume_argv` that the saved session id replaces.
pub const SESSION_ID_SLOT: &str = "{session_id}";
/// The placeholder in `prompt_argv` that the first prompt replaces.
pub const PROMPT_SLOT: &str = "{prompt}";

/// The tool types with known launch conventions, plus `custom` for the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolType {
    Claude,
    Opencode,
    Codex,
    Gemini,
    Copilot,
    Kimi,
    Amp,
    #[default]
    Custom,
}

impl ToolType {
    pub const ALL: [ToolType; 8] = [
        ToolType::Claude,
        ToolType::Opencode,
        ToolType::Codex,
        ToolType::Gemini,
        ToolType::Copilot,
        ToolType::Kimi,
        ToolType::Amp,
        ToolType::Custom,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ToolType::Claude => "claude",
            ToolType::Opencode => "opencode",
            ToolType::Codex => "codex",
            ToolType::Gemini => "gemini",
            ToolType::Copilot => "copilot",
            ToolType::Kimi => "kimi",
            ToolType::Amp => "amp",
            ToolType::Custom => "custom",
        }
    }

    /// The bare program name for a type (what the importer uses to classify
    /// a program token; the template seeds [`ToolType::default_program`]).
    fn program(self) -> &'static str {
        match self {
            ToolType::Custom => "",
            other => other.as_str(),
        }
    }

    /// Types whose Windows install is an npm shim: `<name>.cmd` beside a
    /// POSIX sh script of the bare name. The others ship a real `.exe`.
    fn npm_shipped(self) -> bool {
        matches!(
            self,
            ToolType::Claude
                | ToolType::Codex
                | ToolType::Gemini
                | ToolType::Copilot
                | ToolType::Amp
        )
    }

    /// The program a new tool of this type runs. On Windows the npm-shipped
    /// CLIs name their `.cmd` shim: the process spawner resolves a bare name
    /// to the sh script beside it and fails with error 193 ("not a valid
    /// Win32 application"), where a shell would have picked the shim.
    pub fn default_program(self, windows: bool) -> String {
        let bare = self.program();
        if windows && self.npm_shipped() {
            format!("{bare}.cmd")
        } else {
            bare.to_owned()
        }
    }

    /// Classify a program token (`claude`, `/usr/bin/claude`, `claude.exe`).
    fn from_program(program: &str) -> ToolType {
        let base = program
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(program)
            .trim_end_matches(".exe")
            .trim_end_matches(".cmd");
        ToolType::ALL
            .into_iter()
            .find(|t| *t != ToolType::Custom && t.program() == base)
            .unwrap_or(ToolType::Custom)
    }
}

/// Where the agent CLI runs. Internally tagged on `kind` so the UI's
/// Host/Docker segmented picker maps one-to-one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Runtime {
    #[default]
    Host,
    DockerExec {
        container: String,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
        /// `-it` (default true). False = `-i` only.
        #[serde(default = "default_true")]
        tty: bool,
        /// Shared across every tool naming this container.
        #[serde(default)]
        max_busy_in_container: Option<u32>,
    },
    /// A new rootless container per spawn (see [`crate::contained`]): only
    /// the agent's worktree mounted, an internal network whose one peer is
    /// a gateway the app controls, the app and the credential broker
    /// through per-agent sockets. The only runtime the docs call a
    /// boundary.
    Contained {
        /// The agent CLI's image.
        image: String,
        /// Hosts the gateway's proxy reaches: the model API and package
        /// registries (`name`, or `*.domain`). Nothing else goes out.
        #[serde(default)]
        egress: Vec<String>,
        /// The stack's hostname, resolved to the gateway inside.
        #[serde(default)]
        stack_host: Option<String>,
        /// The stack's TLS root certificate (never its key), mounted as
        /// trusted.
        #[serde(default)]
        tls_root: Option<String>,
        /// `-it` (default true). False = `-i` only.
        #[serde(default = "default_true")]
        tty: bool,
        /// How the agent's worktree is mounted. `read-only` suits a
        /// reviewer: it reads the code and writes nothing of the host. Only
        /// tightens what the agent can do, so saving it asks for no key.
        #[serde(default)]
        worktree: WorktreeAccess,
    },
}

/// How a contained agent's worktree is mounted into its container.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeAccess {
    /// The agent may change its worktree (the default).
    #[default]
    Writable,
    /// The agent may only read it.
    ReadOnly,
}

fn default_true() -> bool {
    true
}

impl Runtime {
    /// The docker-exec container this runtime runs in (a contained tool's
    /// containers are made per spawn and have no fixed name).
    pub fn container(&self) -> Option<&str> {
        match self {
            Runtime::DockerExec { container, .. } => Some(container),
            Runtime::Host | Runtime::Contained { .. } => None,
        }
    }

    pub fn is_docker(&self) -> bool {
        matches!(self, Runtime::DockerExec { .. })
    }

    pub fn is_contained(&self) -> bool {
        matches!(self, Runtime::Contained { .. })
    }
}

/// One registered agent tool. Field-level `default` on purpose (the
/// settings.rs lesson): one half-written entry in a hand-edited file must
/// degrade alone, never reset the whole registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgentTool {
    /// Stable, never reused.
    pub id: u32,
    /// Display only — NEVER parsed.
    pub name: String,
    pub tool_type: ToolType,
    /// The agent CLI, e.g. `claude`.
    pub program: String,
    /// Verbatim argv, never re-split.
    pub args: Vec<String>,
    /// Attribution field.
    pub model: Option<String>,
    pub runtime: Runtime,
    /// Merged into the spawn env (document order).
    pub env: IndexMap<String, String>,
    pub enabled: bool,
    /// Per-tool concurrency.
    pub max_busy: Option<u32>,
    /// `tty` (default — a pty + VT parsing, the terminal panel) or
    /// `json` (the CLI's machine mode over pipes, typed `agent://event`s,
    /// the transcript view). Only tool types with a machine mode
    /// (`agent_json::machine_mode`) can spawn as `json`.
    pub transport: Transport,
    /// The argv that continues a saved session, with [`SESSION_ID_SLOT`]
    /// where the id goes (`["--resume", "{session_id}"]`). Inserted before
    /// the tool's own args (after the machine-mode flags for a json tool).
    /// Empty = this tool offers no resume.
    pub resume_argv: Vec<String>,
    /// The argv that passes the first prompt on the command line, with
    /// [`PROMPT_SLOT`] where the text goes (`["{prompt}"]`). Appended after
    /// every other argument. Empty = the prompt is typed into the pty once
    /// the program is ready.
    pub prompt_argv: Vec<String>,
    /// How the session id of a run is learned.
    pub session_capture: SessionCapture,
    /// The user took the session-hook `--settings` flag off this tool, so
    /// the store never adds it back. Set by the store, not the edit form.
    pub hooks_opt_out: bool,
    /// The words an agent may put in `extra_args` when it spawns this
    /// tool (an exact match each). Empty by default, so an agent adds
    /// nothing to the command line the person set up; a permission-bypass
    /// flag is never on a default list.
    pub agent_args_allowed: Vec<String>,
    /// The person lets agents pass any `extra_args` to this tool (Settings,
    /// off by default).
    pub agent_args_any: bool,
    /// The local account the CLI runs as; `None` = the person (default).
    /// A named account must pass the separate-user check at every launch
    /// (see [`crate::run_as`]); a host tool only.
    pub run_as: Option<String>,
    /// The tool's standing instructions (its role prompt), passed to the
    /// CLI at every launch the way it supports ([`crate::tool_instructions`]).
    /// Empty = none.
    pub instructions: String,
    /// The person switched the app's own MCP server off for this tool
    /// ([`crate::agent_mcp`]); on by default.
    pub mcp_off: bool,
}

/// How a refused `extra_args` from an agent starts (a 400).
pub const AGENT_ARGS_REFUSAL_LEAD: &str = "extra_args refused:";

impl AgentTool {
    /// Why an agent may not pass `extra` to this tool, `None` when it may:
    /// every word must be on [`AgentTool::agent_args_allowed`] unless the
    /// person turned on [`AgentTool::agent_args_any`].
    pub fn agent_args_refusal(&self, extra: &[String]) -> Option<String> {
        let granted = self.agent_args_granted();
        if granted && self.agent_args_any {
            return None;
        }
        let refused: Vec<&str> = extra
            .iter()
            .filter(|w| !granted || !self.agent_args_allowed.iter().any(|a| a == *w))
            .map(String::as_str)
            .collect();
        if refused.is_empty() {
            return None;
        }
        Some(format!(
            "{AGENT_ARGS_REFUSAL_LEAD} an agent may pass only the words this tool allows agents              (Settings > Agents > \"{}\"), and {} {} not among them",
            self.name,
            refused
                .iter()
                .map(|w| format!("`{w}`"))
                .collect::<Vec<_>>()
                .join(", "),
            if refused.len() == 1 { "is" } else { "are" },
        ))
    }

    /// Whether this tool lets agents pass anything beyond the default
    /// (nothing): any arguments, or a non-empty list.
    pub fn agent_args_widened(&self) -> bool {
        self.agent_args_any || !self.agent_args_allowed.is_empty()
    }

    /// What the person's key approves for this tool's agent arguments: the
    /// program they reach and exactly which words (or any).
    pub fn agent_args_hash(&self) -> String {
        crate::touch_gate::content_hash(&(
            &self.program,
            self.agent_args_any,
            &self.agent_args_allowed,
        ))
    }

    /// Whether the agent-argument setting counts. The default (nothing)
    /// always does; anything wider only with the person's signed grant for
    /// exactly this setting while the security key gate is on, so a tools
    /// file edited by hand widens nothing.
    pub fn agent_args_granted(&self) -> bool {
        !self.agent_args_widened()
            || crate::touch_gate::granted(
                person_gate::grant::ActionKind::ToolArgs,
                &self.name,
                &self.agent_args_hash(),
            )
    }
}

/// How the app learns the id of the conversation a run is having.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionCapture {
    /// The machine-mode adapter's typed id (json transport of a tool type
    /// with a machine mode). A tty spawn of such a tool has no adapter and
    /// captures nothing automatically.
    Json,
    /// A regex with exactly ONE capture group, run over every plain-text
    /// line the process prints; the latest match wins, so an id printed at
    /// exit is the one kept.
    Regex { pattern: String },
    /// Only what the process announces itself (`OSC 777;session;<id>`, or
    /// `set_session` over the control surface).
    Announced,
    /// No automatic capture and no resume offered.
    #[default]
    None,
}

impl SessionCapture {
    /// The template per tool type: the two machine-mode CLIs name their
    /// session in their event stream; everything else starts at `none`.
    pub fn template(tool_type: ToolType) -> Self {
        match tool_type {
            ToolType::Claude | ToolType::Opencode => SessionCapture::Json,
            _ => SessionCapture::None,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            SessionCapture::Json => "json",
            SessionCapture::Regex { .. } => "regex",
            SessionCapture::Announced => "announced",
            SessionCapture::None => "none",
        }
    }
}

/// The per-type resume template: claude and opencode continue a session
/// from their command line; nothing is assumed for the rest.
pub fn resume_argv_template(tool_type: ToolType) -> Vec<String> {
    match tool_type {
        ToolType::Claude => vec![format!("--resume={SESSION_ID_SLOT}")],
        ToolType::Opencode => vec!["-s".into(), SESSION_ID_SLOT.into()],
        _ => Vec::new(),
    }
}

/// `template` with every [`SESSION_ID_SLOT`] replaced by `session_id`
/// (inside a word too, so `--resume={session_id}` works).
pub fn resume_args(template: &[String], session_id: &str) -> Vec<String> {
    template
        .iter()
        .map(|word| word.replace(SESSION_ID_SLOT, session_id))
        .collect()
}

/// The per-type first-prompt template: claude and codex take the prompt as
/// a positional argument, after `--` so a prompt that starts with `-` is
/// still the prompt (both CLIs end their options there); nothing is
/// assumed for the rest.
pub fn prompt_argv_template(tool_type: ToolType) -> Vec<String> {
    match tool_type {
        ToolType::Claude | ToolType::Codex => vec!["--".into(), PROMPT_SLOT.into()],
        _ => Vec::new(),
    }
}

/// `template` with every [`PROMPT_SLOT`] replaced by `prompt` (inside a
/// word too, so `--prompt={prompt}` works). The prompt stays ONE argument
/// however many spaces or newlines it holds.
///
/// A prompt that starts with `-` in a word of its own would be read by the
/// program as an option (a source's text could otherwise switch a flag
/// on), so it is refused unless the word before it is `--`, the end of
/// options.
pub fn prompt_args(template: &[String], prompt: &str) -> Result<Vec<String>, String> {
    for (i, word) in template.iter().enumerate() {
        let after_end_of_options = i > 0 && template[i - 1] == "--";
        if word == PROMPT_SLOT && prompt.starts_with('-') && !after_end_of_options {
            return Err(
                "the prompt starts with '-', which this tool would read as an option; \
                 reword it, or put `--` before {prompt} in the tool's prompt argv"
                    .into(),
            );
        }
    }
    Ok(template
        .iter()
        .map(|word| word.replace(PROMPT_SLOT, prompt))
        .collect())
}

/// Compile a `regex` capture pattern: one capture group, the id. Errors are
/// user-facing (the edit modal shows them).
pub fn compile_session_pattern(pattern: &str) -> Result<regex::Regex, String> {
    let re =
        regex::Regex::new(pattern).map_err(|e| format!("session pattern does not compile: {e}"))?;
    if re.captures_len() != 2 {
        return Err(format!(
            "session pattern must have exactly one capture group (the id); this one has {}",
            re.captures_len() - 1
        ));
    }
    Ok(re)
}

/// How an agent's bytes reach the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    #[default]
    Tty,
    Json,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Transport::Tty => "tty",
            Transport::Json => "json",
        }
    }
}

/// The env var that keeps Claude Code in normal scrollback (
/// forensics). Shipped ONLY as a template default — spawn code knows nothing
/// about claude, and the user can delete the row.
pub const CLAUDE_ALT_SCREEN_ENV: (&str, &str) = ("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1");

impl AgentTool {
    /// Seed defaults for a new tool of `tool_type`. The claude template ships
    /// `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1` VISIBLE in the env rows and
    /// deletable — the var is the documented control and may vanish upstream,
    /// so it must be a user-editable default, never hardcoded in spawn code.
    pub fn template(tool_type: ToolType) -> AgentTool {
        let mut env = IndexMap::new();
        if tool_type == ToolType::Claude {
            env.insert(
                CLAUDE_ALT_SCREEN_ENV.0.to_owned(),
                CLAUDE_ALT_SCREEN_ENV.1.to_owned(),
            );
        }
        AgentTool {
            id: 0,
            name: match tool_type {
                ToolType::Custom => String::new(),
                other => other.as_str().to_owned(),
            },
            tool_type,
            program: tool_type.default_program(cfg!(windows)),
            args: Vec::new(),
            model: None,
            runtime: Runtime::Host,
            env,
            enabled: true,
            max_busy: None,
            // Always tty by default; the Agents pane OFFERS json for the
            // types that have a machine mode (claude, opencode).
            transport: Transport::Tty,
            resume_argv: resume_argv_template(tool_type),
            prompt_argv: prompt_argv_template(tool_type),
            session_capture: SessionCapture::template(tool_type),
            hooks_opt_out: false,
            agent_args_allowed: Vec::new(),
            agent_args_any: false,
            instructions: String::new(),
            run_as: None,
            mcp_off: false,
        }
    }

    /// Whether the store should give this tool the session hook: a claude
    /// tool on the host and the tty transport, still on the `json` capture
    /// (which has no adapter to read on a tty), without a `--settings` of
    /// its own, and not opted out. A docker-exec tool is left alone: the
    /// hooks file and the hook binary are host paths.
    pub fn wants_session_hook(&self) -> bool {
        self.tool_type == ToolType::Claude
            && self.transport == Transport::Tty
            && matches!(self.runtime, Runtime::Host)
            && self.session_capture == SessionCapture::Json
            && !has_settings_flag(&self.args)
            && !self.hooks_opt_out
            // Another account cannot read the app's hook file.
            && self.run_as.is_none()
    }

    /// Take the app's own session-hook `--settings` back off a tool that
    /// now runs as another account (that account cannot read the file).
    fn remove_session_hook(&mut self, hooks_file: &str) {
        if self.args.len() >= 2 && self.args[0] == SETTINGS_FLAG && self.args[1] == hooks_file {
            self.args.drain(0..2);
            if self.session_capture == SessionCapture::Announced {
                self.session_capture = SessionCapture::template(self.tool_type);
            }
        }
    }

    /// `--settings <hooks_file>` at the front of the args; the hook announces
    /// the id, so the capture becomes `announced`.
    fn add_session_hook(&mut self, hooks_file: &str) {
        self.args
            .splice(0..0, [SETTINGS_FLAG.to_owned(), hooks_file.to_owned()]);
        self.session_capture = SessionCapture::Announced;
    }

    /// The line recognizer for a `regex` capture, `None` for every other
    /// kind (or a pattern that no longer compiles — the store validated it
    /// on save, so that is a hand edit).
    pub fn session_matcher(&self) -> Option<SessionMatcher> {
        let SessionCapture::Regex { pattern } = &self.session_capture else {
            return None;
        };
        let re = compile_session_pattern(pattern).ok()?;
        Some(SessionMatcher::new(move |line| {
            re.captures(line)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().trim().to_owned())
                .filter(|id| !id.is_empty())
        }))
    }

    /// The tool listing's `command` string: `docker exec -u U -it -w W [-e K=V…]
    /// CONTAINER program args…`, or `program args…` for Host. Display only.
    pub fn command_line(&self) -> String {
        self.command_line_as(EnvFlags::WithValues)
    }

    /// [`AgentTool::command_line`] with `-e K` instead of `-e K=V`: the
    /// spelling for anything served beyond the app's own settings pane.
    pub fn command_line_without_env_values(&self) -> String {
        self.command_line_as(EnvFlags::NamesOnly)
    }

    fn command_line_as(&self, env: EnvFlags) -> String {
        let mut words: Vec<String> = Vec::new();
        if self.runtime.is_docker() {
            words.push("docker".into());
            words.extend(docker_exec_prefix(&self.runtime, &self.env, env));
        }
        if let Runtime::Contained { image, .. } = &self.runtime {
            // The real line names per-spawn folders and networks; this is
            // the shape, for people.
            words.extend(["podman".into(), "run".into(), "(contained)".into()]);
            words.push(image.clone());
        }
        words.push(self.program.clone());
        words.extend(self.args.iter().cloned());
        // Shown to people: a credential written into the tool's args is masked.
        stack_core::credentials::mask_argv(&words)
            .iter()
            .map(|w| quote_word(w))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Prune what the lenient parse let through and clamp the limits (0 = no
    /// limit is expressed as `None`, never as a zero that refuses everything).
    fn normalize(&mut self) {
        self.name = self.name.trim().to_owned();
        self.program = self.program.trim().to_owned();
        if self.max_busy == Some(0) {
            self.max_busy = None;
        }
        if let Runtime::DockerExec {
            container,
            user,
            workdir,
            max_busy_in_container,
            ..
        } = &mut self.runtime
        {
            *container = container.trim().to_owned();
            if user.as_deref().is_some_and(|u| u.trim().is_empty()) {
                *user = None;
            }
            if workdir.as_deref().is_some_and(|w| w.trim().is_empty()) {
                *workdir = None;
            }
            if *max_busy_in_container == Some(0) {
                *max_busy_in_container = None;
            }
        }
        if let Runtime::Contained {
            image,
            egress,
            stack_host,
            tls_root,
            ..
        } = &mut self.runtime
        {
            *image = image.trim().to_owned();
            egress.iter_mut().for_each(|h| *h = h.trim().to_owned());
            egress.retain(|h| !h.is_empty());
            for field in [stack_host, tls_root] {
                *field = field
                    .take()
                    .map(|v| v.trim().to_owned())
                    .filter(|v| !v.is_empty());
            }
        }
        if self.model.as_deref().is_some_and(|m| m.trim().is_empty()) {
            self.model = None;
        }
        self.env.retain(|k, _| !k.trim().is_empty());
        self.resume_argv.retain(|w| !w.trim().is_empty());
        self.prompt_argv.retain(|w| !w.trim().is_empty());
        if let SessionCapture::Regex { pattern } = &mut self.session_capture {
            *pattern = pattern.trim().to_owned();
        }
        self.run_as = self
            .run_as
            .take()
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty());
        self.instructions = crate::tool_instructions::normalize(&self.instructions);
    }

    /// An entry that can neither be listed nor spawned.
    fn is_usable(&self) -> bool {
        !self.program.is_empty()
            && match &self.runtime {
                Runtime::Host => true,
                Runtime::DockerExec { container, .. } => !container.is_empty(),
                Runtime::Contained { image, .. } => !image.is_empty(),
            }
    }
}

/// How [`docker_exec_prefix`] spells an env entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvFlags {
    /// `-e K=V`: the display line, which the paste box parses back.
    WithValues,
    /// `-e K`: the real spawn. docker copies the value from its own
    /// environment (the spawn plan sets every entry there), so a secret
    /// never sits on the `docker` argv, where any local user can read it
    /// through the process list.
    NamesOnly,
}

/// The `docker exec` words after `docker`: `exec [-u U] -it|-i [-w W] [-e K[=V]…]
/// CONTAINER`. The ONE spelling shared by the display command line and the
/// real spawn plan (`agents::build_spawn_plan`), so what the Agents pane
/// shows is what runs — apart from env values, which the spawn passes by
/// name only (see [`EnvFlags`]). Empty for a Host runtime.
pub fn docker_exec_prefix(
    runtime: &Runtime,
    env: &IndexMap<String, String>,
    env_flags: EnvFlags,
) -> Vec<String> {
    let Runtime::DockerExec {
        container,
        user,
        workdir,
        tty,
        ..
    } = runtime
    else {
        return Vec::new();
    };
    let mut words: Vec<String> = vec!["exec".into()];
    if let Some(user) = user {
        words.push("-u".into());
        words.push(user.clone());
    }
    words.push(if *tty { "-it" } else { "-i" }.into());
    if let Some(workdir) = workdir {
        words.push("-w".into());
        words.push(workdir.clone());
    }
    for (k, v) in env {
        words.push("-e".into());
        words.push(match env_flags {
            EnvFlags::WithValues => format!("{k}={v}"),
            EnvFlags::NamesOnly => k.clone(),
        });
    }
    words.push(container.clone());
    words
}

/// What the importer could and could not classify.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParsedCommand {
    pub tool: AgentTool,
    /// True when a `docker exec` prefix was recognised.
    pub docker_detected: bool,
    /// Human-readable caveats for the UI ("could not detect container").
    pub warnings: Vec<String>,
}

/// Parse a command-style string into structured fields. Shell-words
/// split, then recognise `docker exec` flags `-u/-w/-i/-t/-it/-e` up to the
/// container token; anything the parser can't classify becomes
/// `Runtime::Host` with the whole string as program + args, flagged.
pub fn parse_command_line(line: &str) -> ParsedCommand {
    let words = shell_words(line);
    let mut warnings = Vec::new();
    let mut tool = AgentTool::template(ToolType::Custom);
    if words.is_empty() {
        warnings.push("empty command".to_owned());
        return ParsedCommand {
            tool,
            docker_detected: false,
            warnings,
        };
    }
    let mut docker_detected = false;
    let mut rest: &[String] = &words;
    if words.len() >= 2 && words[0] == "docker" && words[1] == "exec" {
        let mut user = None;
        let mut workdir = None;
        // `-i` is implied by every spawn (the pty IS stdin); only `-t` is a
        // field, so the interactive flag is recognised and dropped.
        let mut tty = false;
        let mut env = IndexMap::new();
        let mut i = 2;
        let mut container: Option<String> = None;
        let mut unknown_flags = Vec::new();
        while i < words.len() {
            let w = words[i].as_str();
            match w {
                "-u" | "--user" => {
                    user = words.get(i + 1).cloned();
                    i += 2;
                }
                "-w" | "--workdir" => {
                    workdir = words.get(i + 1).cloned();
                    i += 2;
                }
                "-e" | "--env" => {
                    if let Some(kv) = words.get(i + 1) {
                        match kv.split_once('=') {
                            Some((k, v)) => {
                                env.insert(k.to_owned(), v.to_owned());
                            }
                            None => {
                                warnings.push(format!("env `{kv}` without a value was dropped"))
                            }
                        }
                    }
                    i += 2;
                }
                "-i" | "--interactive" => {
                    i += 1;
                }
                "-t" | "--tty" | "-it" | "-ti" => {
                    tty = true;
                    i += 1;
                }
                f if f.starts_with("--user=") => {
                    user = Some(f["--user=".len()..].to_owned());
                    i += 1;
                }
                f if f.starts_with("--workdir=") => {
                    workdir = Some(f["--workdir=".len()..].to_owned());
                    i += 1;
                }
                f if f.starts_with('-') => {
                    // `--privileged`, `-d`, … : recorded, then skipped. A flag
                    // we do not model cannot be rendered back, so say so.
                    unknown_flags.push(f.to_owned());
                    i += 1;
                }
                _ => {
                    container = Some(w.to_owned());
                    i += 1;
                    break;
                }
            }
        }
        match container {
            Some(container) if i <= words.len() && !words[i..].is_empty() => {
                docker_detected = true;
                if !unknown_flags.is_empty() {
                    warnings.push(format!(
                        "unsupported docker flags dropped: {}",
                        unknown_flags.join(" ")
                    ));
                }
                tool.runtime = Runtime::DockerExec {
                    container,
                    user,
                    workdir,
                    tty,
                    max_busy_in_container: None,
                };
                tool.env = env;
                rest = &words[i..];
            }
            _ => {
                warnings.push("could not detect container".to_owned());
                rest = &words;
            }
        }
    }
    let program = rest[0].clone();
    tool.tool_type = ToolType::from_program(&program);
    tool.resume_argv = resume_argv_template(tool.tool_type);
    tool.prompt_argv = prompt_argv_template(tool.tool_type);
    tool.session_capture = SessionCapture::template(tool.tool_type);
    tool.program = program;
    tool.args = rest[1..].to_vec();
    tool.model = detect_model(&tool.args);
    tool.name = match tool.tool_type {
        ToolType::Custom => tool.program.clone(),
        other => other.as_str().to_owned(),
    };
    if let Some(model) = &tool.model {
        tool.name = format!("{} · {}", tool.name, model);
    }
    ParsedCommand {
        tool,
        docker_detected,
        warnings,
    }
}

/// `-m X` / `--model X` / `--model=X` → the attribution field, with a
/// provider prefix (anything before the last `/`) stripped for display.
fn detect_model(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let raw = if a == "-m" || a == "--model" {
            i += 1;
            args.get(i).cloned()
        } else {
            a.strip_prefix("--model=").map(str::to_owned)
        };
        if let Some(raw) = raw {
            let trimmed = raw.rsplit('/').next().unwrap_or(&raw).to_owned();
            return Some(trimmed);
        }
        i += 1;
    }
    None
}

// ---- claude session hook ----------------------------------------------------

/// The hooks settings file the app writes into its config dir.
pub const CLAUDE_HOOKS_FILE: &str = "claude-hooks.json";
/// Claude Code's flag for an additional settings file.
pub const SETTINGS_FLAG: &str = "--settings";
/// The hook's timeout in seconds, as Claude Code enforces it: Claude holds
/// the prompt until the hook is done, so a hook that hangs can cost the
/// person no more than this. The hook itself gives up within a second. A
/// hooks file written with another value is rewritten at the next start
/// (see [`write_claude_hooks`]).
pub const SESSION_HOOK_TIMEOUT_S: u64 = 2;

/// Whether `args` point Claude at the app's own hooks file (`--settings`
/// followed by a path named [`CLAUDE_HOOKS_FILE`]).
pub fn carries_session_hook(args: &[String]) -> bool {
    args.windows(2).any(|w| {
        w[0] == SETTINGS_FLAG
            && std::path::Path::new(&w[1])
                .file_name()
                .is_some_and(|name| name == CLAUDE_HOOKS_FILE)
    })
}

/// Whether `args` already carry a `--settings` (either spelling).
pub fn has_settings_flag(args: &[String]) -> bool {
    args.iter().any(|a| {
        a == SETTINGS_FLAG
            || a.strip_prefix(SETTINGS_FLAG)
                .is_some_and(|rest| rest.starts_with('='))
    })
}

/// The MCP server's name, without the platform's executable suffix: what a
/// config names when no binary was found (a shell resolves it on `PATH`
/// when it runs, `.exe` included on Windows).
pub const MCP_BINARY_NAME: &str = "chappa-ai-mcp";

/// The `chappa-ai-mcp` binary: beside `exe_dir` (the app's own executable;
/// a cargo build puts both in one target dir, and every bundle ships it
/// there, where `PATH` usually does not reach), else the first absolute
/// `PATH` entry holding it. `None` when neither exists.
pub fn find_mcp_binary(
    exe_dir: Option<&std::path::Path>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let name = format!("{MCP_BINARY_NAME}{}", std::env::consts::EXE_SUFFIX);
    let beside = exe_dir.map(|d| d.join(&name)).filter(|p| p.is_file());
    beside.or_else(|| {
        std::env::split_paths(path_var?)
            .filter(|d| d.is_absolute())
            .map(|d| d.join(&name))
            .find(|p| p.is_file())
    })
}

/// The hook's command line. Claude Code runs it through a shell, so the
/// binary path is quoted: on Windows double-quoted with forward slashes,
/// which cmd.exe and Git Bash both read as one literal word (a path holding
/// a character either shell expands inside double quotes, `"` `%` `$` or a
/// backtick, gets no hook); elsewhere single-quoted for sh. `None` = no safe
/// spelling.
pub fn session_hook_command(binary: &std::path::Path, windows: bool) -> Option<String> {
    let path = binary.to_str()?;
    if path.chars().any(char::is_control) {
        return None;
    }
    let quoted = if windows {
        if path.chars().any(|c| matches!(c, '"' | '%' | '$' | '`')) {
            return None;
        }
        format!("\"{}\"", path.replace('\\', "/"))
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    };
    Some(format!("{quoted} session-hook"))
}

/// The hooks file's content: `command` as the `SessionStart` hook (which
/// conversation the session is) and the `UserPromptSubmit` hook (each prompt
/// it accepts), or no hooks at all without one (the file still exists, so a
/// tool carrying `--settings` keeps starting cleanly).
pub fn claude_hooks_json(command: Option<&str>) -> String {
    let value = match command {
        Some(command) => {
            let hook = serde_json::json!([{"hooks": [
                {"type": "command", "command": command, "timeout": SESSION_HOOK_TIMEOUT_S}
            ]}]);
            serde_json::json!({"hooks": {"SessionStart": hook, "UserPromptSubmit": hook}})
        }
        None => serde_json::json!({"hooks": {}}),
    };
    serde_json::to_string_pretty(&value).unwrap_or_default()
}

/// Write `<config_dir>/claude-hooks.json` for `binary` (only when the content
/// would change) and return the file path as the `--settings` argument.
/// `None` when there is no hook to point at, or when the path cannot travel
/// as one argument: a claude program is usually an npm `.cmd` shim, and the
/// spawn refuses arguments cmd.exe would interpret.
pub fn write_claude_hooks(
    config_dir: &std::path::Path,
    binary: Option<&std::path::Path>,
) -> Option<String> {
    let path = config_dir.join(CLAUDE_HOOKS_FILE);
    let command = binary.and_then(|b| session_hook_command(b, cfg!(windows)));
    let text = claude_hooks_json(command.as_deref());
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
        if let Err(err) =
            project_model::atomic::write_private_text_atomic(&path, &text, "hooks.tmp")
        {
            log::error!("[agent_tools] cannot write {}: {err}", path.display());
            return None;
        }
    }
    command?;
    let arg = path.to_str()?.to_owned();
    if term_core::pty::batch_unsafe_char(&arg).is_some() {
        return None;
    }
    Some(arg)
}

// ---- store ------------------------------------------------------------------

/// On-disk shape: the tools plus the never-reused id counter.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct FileShape {
    next_id: u32,
    tools: Vec<AgentTool>,
}

/// JSON store over an injected path (tests: tempdir). Loads on construction,
/// persists atomically on every mutation.
#[derive(Debug, Clone)]
pub struct AgentToolStore {
    path: PathBuf,
    next_id: u32,
    tools: Vec<AgentTool>,
    /// The `--settings` argument for the claude session hook, when the app
    /// has a hook to point at.
    claude_hooks: Option<String>,
}

impl AgentToolStore {
    /// Missing / unreadable / unparseable → empty registry, never an error.
    /// Unknown fields are ignored; a half-written entry degrades alone.
    pub fn new(path: PathBuf) -> Self {
        Self::with_claude_hooks(path, None)
    }

    /// [`AgentToolStore::new`] with the claude session hook available: each
    /// loaded tool that [wants it](AgentTool::wants_session_hook) gets it,
    /// and the file is saved once if any did.
    pub fn with_claude_hooks(path: PathBuf, claude_hooks: Option<String>) -> Self {
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        let mut next_id = 1;
        let mut tools = Vec::new();
        if let Some(value) = parsed {
            next_id = value
                .get("next_id")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .unwrap_or(1)
                .max(1);
            if let Some(list) = value.get("tools").and_then(|v| v.as_array()) {
                for raw in list {
                    if let Ok(mut tool) = serde_json::from_value::<AgentTool>(raw.clone()) {
                        // A file written before the resume fields existed:
                        // the type's template, not "no resume" — an absent
                        // key is not a choice the user made.
                        if raw.get("session_capture").is_none() {
                            tool.session_capture = SessionCapture::template(tool.tool_type);
                        }
                        if raw.get("resume_argv").is_none() {
                            tool.resume_argv = resume_argv_template(tool.tool_type);
                        }
                        if raw.get("prompt_argv").is_none() {
                            tool.prompt_argv = prompt_argv_template(tool.tool_type);
                        }
                        tool.normalize();
                        if tool.id == 0 || !tool.is_usable() {
                            continue;
                        }
                        if tools.iter().any(|t: &AgentTool| t.id == tool.id) {
                            continue; // duplicate id: first wins
                        }
                        tools.push(tool);
                    }
                }
            }
        }
        // The counter must sit above every stored id even if the file's
        // counter was hand-edited backwards: ids are never reused.
        let max_id = tools.iter().map(|t| t.id).max().unwrap_or(0);
        if next_id <= max_id {
            next_id = max_id + 1;
        }
        let mut store = Self {
            path,
            next_id,
            tools,
            claude_hooks,
        };
        if let Some(hooks) = store.claude_hooks.clone() {
            let mut changed = false;
            for tool in store.tools.iter_mut().filter(|t| t.wants_session_hook()) {
                tool.add_session_hook(&hooks);
                changed = true;
            }
            if changed {
                if let Err(err) = store.save() {
                    log::error!("[agent_tools] cannot save the session-hook upgrade: {err}");
                }
            }
        }
        store
    }

    pub fn list(&self) -> &[AgentTool] {
        &self.tools
    }

    pub fn get(&self, id: u32) -> Option<&AgentTool> {
        self.tools.iter().find(|t| t.id == id)
    }

    /// `tool` exactly as [`AgentToolStore::upsert`] would store it (but for
    /// the id a new one gets), or why it would refuse it. Stores nothing and
    /// asks for no approval. Preparing a prepared tool changes nothing.
    pub fn prepare(&self, mut tool: AgentTool) -> Result<AgentTool, String> {
        tool.normalize();
        if tool.program.is_empty() {
            return Err("program is required".to_owned());
        }
        if tool.transport == Transport::Json
            && crate::agent_json::machine_mode(tool.tool_type).is_none()
        {
            return Err(format!(
                "tool type \"{}\" has no machine mode — the json transport needs one of: {}",
                tool.tool_type.as_str(),
                crate::agent_json::MACHINE_MODE_TYPES
                    .iter()
                    .map(|t| t.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        match &tool.session_capture {
            SessionCapture::Json if crate::agent_json::machine_mode(tool.tool_type).is_none() => {
                return Err(format!(
                    "tool type \"{}\" has no machine mode — json session capture needs one of: {}; use a regex or the announce path",
                    tool.tool_type.as_str(),
                    crate::agent_json::MACHINE_MODE_TYPES
                        .iter()
                        .map(|t| t.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            SessionCapture::Regex { pattern } => {
                compile_session_pattern(pattern)?;
            }
            _ => {}
        }
        if let Runtime::DockerExec { container, .. } = &tool.runtime {
            if container.is_empty() {
                return Err("container is required for a docker-exec runtime".to_owned());
            }
        }
        if let Runtime::Contained { .. } = &tool.runtime {
            crate::contained::validate_runtime(&tool.runtime)?;
            if tool.run_as.is_some() {
                return Err(
                    "a contained tool cannot also run as another account: the container decides its user"
                        .to_owned(),
                );
            }
            if tool.transport == Transport::Json {
                return Err("a contained tool uses the terminal transport".to_owned());
            }
        }
        if tool.name.is_empty() {
            tool.name = tool.program.clone();
        }
        if let Some(account) = &tool.run_as {
            crate::run_as::validate_account(account, cfg!(windows))?;
            if tool.runtime.is_docker() {
                return Err(
                    "a docker-exec tool cannot run as another account: the container decides its user"
                        .to_owned(),
                );
            }
            if cfg!(windows) && tool.transport == Transport::Json {
                return Err(
                    "on Windows a tool that runs as another account uses the terminal transport"
                        .to_owned(),
                );
            }
            if let Some(hooks) = self.claude_hooks.as_deref() {
                tool.remove_session_hook(hooks);
            }
        }
        crate::tool_instructions::check(&tool)?;
        if tool.id == 0 {
            if let Some(hooks) = self.claude_hooks.as_deref() {
                if tool.wants_session_hook() {
                    tool.add_session_hook(hooks);
                }
            }
        } else {
            let stored = self
                .get(tool.id)
                .ok_or_else(|| format!("no such agent tool: {}", tool.id))?;
            // The edit form does not carry the opt-out, so it is kept from
            // the stored tool; an edit that drops `--settings` sets it.
            tool.hooks_opt_out = tool.hooks_opt_out
                || stored.hooks_opt_out
                || (has_settings_flag(&stored.args) && !has_settings_flag(&tool.args));
        }
        Ok(tool)
    }

    /// Insert (`id == 0`) or replace (`id` known). Returns the stored tool
    /// with its id assigned. Errors: blank program/container, unknown id.
    pub fn upsert(&mut self, tool: AgentTool) -> Result<AgentTool, String> {
        let tool = self.prepare(tool)?;
        // Letting agents pass more than nothing needs the person's key, for
        // exactly this program and these words; an unchanged setting that
        // was approved before asks nothing.
        if !tool.agent_args_granted() {
            let what = if tool.agent_args_any {
                "any arguments".to_owned()
            } else {
                tool.agent_args_allowed.join(" ")
            };
            crate::touch_gate::require(&crate::touch_gate::Action {
                kind: person_gate::grant::ActionKind::ToolArgs,
                target: &tool.name,
                content_hash: &tool.agent_args_hash(),
                description: &format!("Let agents pass {what} to the tool \"{}\"", tool.name),
            })?;
        }
        let tool = self.put(tool);
        self.save()?;
        Ok(tool)
    }

    /// Store a prepared tool, giving a new one its id.
    fn put(&mut self, mut tool: AgentTool) -> AgentTool {
        if tool.id == 0 {
            tool.id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
        }
        match self.tools.iter_mut().find(|t| t.id == tool.id) {
            Some(slot) => *slot = tool.clone(),
            None => self.tools.push(tool.clone()),
        }
        tool
    }

    /// Store every reviewed tool in one write, or none of them. Each comes
    /// with the stored tool it was reviewed against (`None`: a new tool):
    /// one that changed since, or a tool that would not be stored exactly as
    /// reviewed, refuses the lot.
    pub fn save_reviewed(
        &mut self,
        tools: &[(Option<AgentTool>, AgentTool)],
    ) -> Result<Vec<AgentTool>, String> {
        let mut next = self.clone();
        let mut stored = Vec::new();
        for (base, tool) in tools {
            let same_base = match base {
                Some(b) => b.id == tool.id && self.get(b.id) == Some(b),
                None => tool.id == 0,
            };
            if !same_base || self.prepare(tool.clone())? != *tool {
                return Err(format!(
                    "the agent tool \"{}\" changed since you opened this page; review it again",
                    tool.name
                ));
            }
            // Never a way to widen what agents may pass: that has its own
            // approval.
            let unchanged_args = base
                .as_ref()
                .is_some_and(|b| b.agent_args_hash() == tool.agent_args_hash());
            if tool.agent_args_widened() && !unchanged_args {
                return Err(format!(
                    "what agents may pass to \"{}\" is approved on its own, in Settings",
                    tool.name
                ));
            }
            stored.push(next.put(tool.clone()));
        }
        next.save()?;
        *self = next;
        Ok(stored)
    }

    pub fn delete(&mut self, id: u32) -> Result<(), String> {
        let before = self.tools.len();
        self.tools.retain(|t| t.id != id);
        if self.tools.len() == before {
            return Err(format!("no such agent tool: {id}"));
        }
        self.save()
    }

    fn save(&self) -> Result<(), String> {
        project_model::atomic::write_json_atomic(
            &self.path,
            &FileShape {
                next_id: self.next_id,
                tools: self.tools.clone(),
            },
        )
    }
}

/// Managed state: the store, initialized once from setup (the SettingsState
/// shape — `Option` because `Default` must work before the path is known).
#[derive(Clone, Default)]
pub struct AgentToolsState {
    inner: Arc<Mutex<Option<AgentToolStore>>>,
    /// The MCP server binary found at startup (`None`: nothing resolved),
    /// shown in Settings so the person knows the path to register.
    mcp_server: Arc<Mutex<Option<PathBuf>>>,
    /// The app's data folder, where the agents' MCP config file goes.
    data_dir: Arc<Mutex<Option<PathBuf>>>,
}

impl AgentToolsState {
    /// Load the store, writing the claude hooks file first so the load can
    /// point tools at it.
    pub fn init(&self, config_dir: PathBuf) {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(PathBuf::from));
        let binary = find_mcp_binary(exe_dir.as_deref(), std::env::var_os("PATH").as_deref());
        if binary.is_none() {
            log::warn!(
                "[agent_tools] no chappa-ai-mcp binary beside the app or on PATH; claude tty \
                 tools get no session hook"
            );
        }
        // Nothing found: no hook at all. A bare name would fail on every
        // agent start; Settings ▸ Agents says that nothing was found.
        let hooks = write_claude_hooks(&config_dir, binary.as_deref());
        let store = AgentToolStore::with_claude_hooks(config_dir.join(FILE_NAME), hooks);
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some(store);
        }
        self.set_mcp_server(binary, config_dir);
    }

    /// Hand agents the MCP server at `binary` (`None`: there is none),
    /// through a config file in `data_dir`.
    pub fn set_mcp_server(&self, binary: Option<PathBuf>, data_dir: PathBuf) {
        if let Ok(mut guard) = self.mcp_server.lock() {
            *guard = binary;
        }
        if let Ok(mut guard) = self.data_dir.lock() {
            *guard = Some(data_dir);
        }
    }

    /// The MCP server for a launch on this computer, its config file
    /// written again if anything changed it. `None`: no server, or no file
    /// (logged), and the agent starts without one.
    pub fn agent_mcp(&self) -> Option<crate::agent_mcp::Server> {
        let command = self.mcp_server()?.to_str()?.to_owned();
        let dir = self.data_dir.lock().ok()?.clone()?;
        match crate::agent_mcp::write_config(&dir, &command) {
            Ok(file) => Some(crate::agent_mcp::Server {
                command,
                file: file.to_str()?.to_owned(),
            }),
            Err(err) => {
                log::error!("[agent_tools] cannot write the agents' MCP config: {err}");
                None
            }
        }
    }

    /// The MCP server binary found at startup, `None` when nothing resolved.
    pub fn mcp_server(&self) -> Option<PathBuf> {
        self.mcp_server.lock().ok().and_then(|g| g.clone())
    }

    /// Tests: a store over an explicit file.
    pub fn with_path(path: PathBuf) -> Self {
        let state = Self::default();
        if let Ok(mut guard) = state.inner.lock() {
            *guard = Some(AgentToolStore::new(path));
        }
        state
    }

    pub fn list(&self) -> Vec<AgentTool> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.list().to_vec()))
            .unwrap_or_default()
    }

    pub fn get(&self, id: u32) -> Option<AgentTool> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.as_ref().and_then(|s| s.get(id).cloned()))
    }

    pub fn upsert(&self, tool: AgentTool) -> Result<AgentTool, String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "agent tools state poisoned".to_owned())?;
        guard
            .as_mut()
            .ok_or_else(|| "agent tools store not initialized".to_owned())?
            .upsert(tool)
    }

    /// The settings file the store adds to a claude tool itself.
    pub fn session_hook_file(&self) -> Option<String> {
        self.inner.lock().ok()?.as_ref()?.claude_hooks.clone()
    }

    /// [`AgentToolStore::prepare`].
    pub fn prepare(&self, tool: AgentTool) -> Result<AgentTool, String> {
        self.inner
            .lock()
            .map_err(|_| "agent tools state poisoned".to_owned())?
            .as_ref()
            .ok_or_else(|| "agent tools store not initialized".to_owned())?
            .prepare(tool)
    }

    /// [`AgentToolStore::save_reviewed`].
    pub fn save_reviewed(
        &self,
        tools: &[(Option<AgentTool>, AgentTool)],
    ) -> Result<Vec<AgentTool>, String> {
        self.inner
            .lock()
            .map_err(|_| "agent tools state poisoned".to_owned())?
            .as_mut()
            .ok_or_else(|| "agent tools store not initialized".to_owned())?
            .save_reviewed(tools)
    }

    pub fn delete(&self, id: u32) -> Result<(), String> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| "agent tools state poisoned".to_owned())?;
        guard
            .as_mut()
            .ok_or_else(|| "agent tools store not initialized".to_owned())?
            .delete(id)
    }
}

/// Refuse a delete while a live agent references the tool — the error NAMES
/// the processes. Pure over the registry's agent rows so the tests need no
/// pty.
pub fn delete_refusal(id: u32, live: &[crate::registry::AgentRow]) -> Option<String> {
    let names: Vec<String> = live
        .iter()
        .filter(|r| r.tool_id == id && r.child_alive)
        .map(|r| format!("{} (process {})", r.name, r.id))
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(format!(
            "agent tool {id} is in use by a live agent: {} — close it first",
            names.join(", ")
        ))
    }
}

// ---- commands ---------------------------------------------------------------

/// What the webview's `list_agent_tools` answers: the rows plus the tool
/// types with a machine mode (the Transport picker offers `json` only for
/// those) — ONE Rust source, no frontend copy — and the absolute path of the
/// MCP server binary the app found (`null`: none beside the app or on
/// `PATH`), which Settings shows as the path to register with an agent CLI.
#[derive(Debug, Clone, Serialize)]
pub struct AgentToolsListing {
    pub tools: Vec<AgentTool>,
    pub machine_mode_types: Vec<ToolType>,
    pub mcp_server: Option<String>,
    /// Per tool id: whether its CLI is told to refuse the app's folders and
    /// other projects at launch ([`crate::launch_deny::protection`]).
    pub protection: std::collections::BTreeMap<u32, crate::launch_deny::ToolProtection>,
}

#[tauri::command]
pub fn list_agent_tools(tools: State<'_, AgentToolsState>) -> Result<AgentToolsListing, String> {
    let list = tools.list();
    let cwd = std::env::current_dir().unwrap_or_default();
    let protection = list
        .iter()
        .map(|t| (t.id, crate::launch_deny::protection(t, &cwd)))
        .collect();
    Ok(AgentToolsListing {
        tools: list,
        machine_mode_types: crate::agent_json::MACHINE_MODE_TYPES.to_vec(),
        mcp_server: tools.mcp_server().map(|p| p.display().to_string()),
        protection,
    })
}

/// The person's own save, from the settings form in the main window. An
/// agent's tools never come this way: they wait as a proposal
/// ([`crate::tool_proposals`]) and are stored by its review only.
#[tauri::command]
pub fn upsert_agent_tool(
    window: tauri::Window,
    tools: State<'_, AgentToolsState>,
    tool: AgentTool,
) -> Result<AgentTool, String> {
    crate::sources::main_window_only(&window)?;
    tools.upsert(tool)
}

#[tauri::command]
pub fn delete_agent_tool(
    tools: State<'_, AgentToolsState>,
    registry: State<'_, crate::registry::Registry>,
    id: u32,
) -> Result<(), String> {
    if let Some(reason) = delete_refusal(id, &registry.agent_rows()) {
        return Err(reason);
    }
    tools.delete(id)
}

/// The paste box: a command-style string → prefilled tool + caveats.
#[tauri::command]
pub fn parse_agent_command(line: String) -> ParsedCommand {
    parse_command_line(&line)
}

/// A new tool's defaults for the edit modal (the claude alt-screen env row
/// among them).
#[tauri::command]
pub fn agent_tool_template(tool_type: ToolType) -> AgentTool {
    AgentTool::template(tool_type)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docker(container: &str, user: Option<&str>, workdir: Option<&str>, tty: bool) -> Runtime {
        Runtime::DockerExec {
            container: container.into(),
            user: user.map(str::to_owned),
            workdir: workdir.map(str::to_owned),
            tty,
            max_busy_in_container: None,
        }
    }

    fn tool(program: &str, args: &[&str], runtime: Runtime, env: &[(&str, &str)]) -> AgentTool {
        let mut t = AgentTool::template(ToolType::from_program(program));
        t.program = program.into();
        t.args = args.iter().map(|s| s.to_string()).collect();
        t.runtime = runtime;
        t.env = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        t.model = detect_model(&t.args);
        t.name = match t.tool_type {
            ToolType::Custom => t.program.clone(),
            other => other.as_str().to_owned(),
        };
        if let Some(m) = &t.model {
            t.name = format!("{} · {}", t.name, m);
        }
        t
    }

    /// `parse(render(t)) == t` over fixtures covering every docker flag
    /// combination, a non-docker string, and quoted spaces.
    #[test]
    fn parse_render_round_trips_every_docker_flag_combination() {
        let fixtures = vec![
            tool("claude", &[], Runtime::Host, &[]),
            tool(
                "opencode",
                &["-m", "gateway/model-fast"],
                docker("dev-worker", Some("dev"), Some("/workspace/app"), true),
                &[],
            ),
            tool(
                "opencode",
                &["-m", "gateway/model-large"],
                docker("dev-worker", None, Some("/workspace/app"), true),
                &[],
            ),
            tool("kimi", &[], docker("box", Some("root"), None, true), &[]),
            tool("codex", &[], docker("box", None, None, true), &[]),
            tool("gemini", &[], docker("box", None, None, false), &[]),
            tool(
                "claude",
                &[],
                docker("box", Some("me"), Some("/w"), false),
                &[
                    ("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1"),
                    ("FOO", "bar baz"),
                ],
            ),
            tool(
                "amp",
                &["--prompt", "two words here"],
                docker("box", Some("u"), Some("/w"), true),
                &[],
            ),
            tool(
                "/usr/local/bin/my tool",
                &["--flag", "a \"quoted\" arg"],
                Runtime::Host,
                &[],
            ),
        ];
        for t in fixtures {
            let rendered = t.command_line();
            let parsed = parse_command_line(&rendered);
            assert_eq!(parsed.tool, t, "round trip of {rendered:?}");
            assert_eq!(
                parsed.docker_detected,
                t.runtime.is_docker(),
                "{rendered:?}"
            );
            assert!(
                parsed.warnings.is_empty(),
                "{rendered:?}: {:?}",
                parsed.warnings
            );
        }
    }

    #[test]
    fn command_string_populates_fields_and_model() {
        let p = parse_command_line(
            "docker exec -u dev -it -w /workspace/app dev-worker opencode -m gateway/model-fast",
        );
        assert_eq!(p.tool.tool_type, ToolType::Opencode);
        assert_eq!(p.tool.program, "opencode");
        assert_eq!(p.tool.args, vec!["-m", "gateway/model-fast"]);
        assert_eq!(p.tool.model.as_deref(), Some("model-fast"));
        assert_eq!(
            p.tool.runtime,
            docker("dev-worker", Some("dev"), Some("/workspace/app"), true)
        );
        assert!(p.docker_detected);
        assert_eq!(
            p.tool.command_line(),
            "docker exec -u dev -it -w /workspace/app dev-worker opencode -m gateway/model-fast"
        );
    }

    #[test]
    fn unclassifiable_docker_string_falls_back_to_host_and_flags_it() {
        // No program after the container token → cannot tell container from program.
        let p = parse_command_line("docker exec -it dev-worker");
        assert!(!p.docker_detected);
        assert_eq!(p.tool.runtime, Runtime::Host);
        assert_eq!(p.tool.program, "docker");
        assert_eq!(p.tool.args, vec!["exec", "-it", "dev-worker"]);
        assert!(p
            .warnings
            .iter()
            .any(|w| w.contains("could not detect container")));
        // A non-docker string is Host with a bare program.
        let p = parse_command_line("claude --dangerously-skip-permissions");
        assert_eq!(p.tool.runtime, Runtime::Host);
        assert_eq!(p.tool.tool_type, ToolType::Claude);
        assert_eq!(p.tool.args, vec!["--dangerously-skip-permissions"]);
        assert!(p.warnings.is_empty());
    }

    #[test]
    fn shell_words_handles_quotes_and_escapes() {
        assert_eq!(
            shell_words(r#"a "b c" 'd e' f\ g"#),
            vec!["a", "b c", "d e", "f\\", "g"]
        );
        assert_eq!(
            shell_words(r#""with \"inner\" quotes""#),
            vec![r#"with "inner" quotes"#]
        );
        assert_eq!(shell_words("   "), Vec::<String>::new());
        assert_eq!(shell_words("x \"\" y"), vec!["x", "", "y"]);
    }

    /// Review fix: a bare backslash is LITERAL outside quotes (this is not a
    /// POSIX shell) — a pasted Windows path must survive the importer and
    /// the display round-trip byte for byte.
    #[test]
    fn backslashes_survive_paste_and_round_trip() {
        let line = r"D:\tools\npm\claude.cmd --flag";
        assert_eq!(
            shell_words(line),
            vec![r"D:\tools\npm\claude.cmd", "--flag"]
        );
        let parsed = parse_command_line(line);
        assert_eq!(parsed.tool.program, r"D:\tools\npm\claude.cmd");
        assert_eq!(parsed.tool.args, vec!["--flag"]);
        assert_eq!(parsed.tool.tool_type, ToolType::Claude);
        assert_eq!(
            parsed.tool.command_line(),
            line,
            "render → parse → render is the identity"
        );
        // A backslash INSIDE quotes still escapes only `"` and `\`; a spaced
        // path is quoted with its backslashes doubled and comes back intact.
        let spaced = r"C:\Program Files\x y\tool.exe";
        assert_eq!(quote_word(spaced), r#""C:\\Program Files\\x y\\tool.exe""#);
        assert_eq!(shell_words(&quote_word(spaced)), vec![spaced]);
        assert_eq!(
            shell_words(r#""C:\Program Files\tool.exe" -v"#),
            vec![r"C:\Program Files\tool.exe", "-v"]
        );
        // The docker prefix is one spelling for the display line and the spawn.
        let tool =
            parse_command_line("docker exec -u dev -it -w /workspace/app dev-worker opencode").tool;
        assert_eq!(
            docker_exec_prefix(&tool.runtime, &tool.env, EnvFlags::WithValues),
            vec![
                "exec",
                "-u",
                "dev",
                "-it",
                "-w",
                "/workspace/app",
                "dev-worker"
            ]
        );
        assert!(
            docker_exec_prefix(&Runtime::Host, &IndexMap::new(), EnvFlags::NamesOnly).is_empty()
        );
    }

    #[test]
    fn claude_template_ships_the_alt_screen_env_visibly() {
        let t = AgentTool::template(ToolType::Claude);
        assert_eq!(
            t.env
                .get("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(t.program, ToolType::Claude.default_program(cfg!(windows)));
        assert!(t.enabled);
        // Other templates carry no such default — it is claude's, not spawn's.
        assert!(AgentTool::template(ToolType::Opencode).env.is_empty());
        assert!(AgentTool::template(ToolType::Custom).program.is_empty());
    }

    /// The resume fields: claude / opencode templates carry their resume
    /// flag and the json capture, everything else starts at none; the
    /// substitution fills the slot wherever it sits in a word; the importer
    /// seeds the detected type's template.
    #[test]
    fn resume_templates_and_substitution() {
        let claude = AgentTool::template(ToolType::Claude);
        assert_eq!(claude.resume_argv, vec!["--resume={session_id}"]);
        assert_eq!(claude.session_capture, SessionCapture::Json);
        let opencode = AgentTool::template(ToolType::Opencode);
        assert_eq!(opencode.resume_argv, vec!["-s", "{session_id}"]);
        assert_eq!(opencode.session_capture, SessionCapture::Json);
        for t in [ToolType::Codex, ToolType::Gemini, ToolType::Custom] {
            let tool = AgentTool::template(t);
            assert!(tool.resume_argv.is_empty(), "{t:?}");
            assert_eq!(tool.session_capture, SessionCapture::None, "{t:?}");
        }
        assert_eq!(
            resume_args(
                &[
                    "--resume".into(),
                    "{session_id}".into(),
                    "--session={session_id}".into()
                ],
                "ses-1"
            ),
            vec!["--resume", "ses-1", "--session=ses-1"]
        );
        assert!(resume_args(&[], "ses-1").is_empty());
        let pasted = parse_command_line("claude --dangerously-skip-permissions").tool;
        assert_eq!(pasted.resume_argv, vec!["--resume={session_id}"]);
        assert_eq!(
            parse_command_line("mytool -x").tool.session_capture,
            SessionCapture::None
        );
        // The wire shape of the capture kinds.
        assert_eq!(
            serde_json::to_value(SessionCapture::Json).unwrap(),
            serde_json::json!({"kind": "json"})
        );
        assert_eq!(
            serde_json::to_value(SessionCapture::Regex {
                pattern: r"id (\S+)".into()
            })
            .unwrap(),
            serde_json::json!({"kind": "regex", "pattern": r"id (\S+)"})
        );
        assert_eq!(
            serde_json::from_str::<SessionCapture>(r#"{"kind":"announced"}"#).unwrap(),
            SessionCapture::Announced
        );
    }

    /// A contained tool saved before the worktree option reads as writable;
    /// `read-only` is stored as written and read back.
    #[test]
    fn a_contained_tools_worktree_is_writable_unless_it_says_read_only() {
        let old: Runtime =
            serde_json::from_str(r#"{"kind":"contained","image":"img:1","egress":[],"tty":true}"#)
                .unwrap();
        let Runtime::Contained { worktree, .. } = &old else {
            panic!("{old:?}")
        };
        assert_eq!(*worktree, WorktreeAccess::Writable);
        let ro: Runtime =
            serde_json::from_str(r#"{"kind":"contained","image":"img:1","worktree":"read-only"}"#)
                .unwrap();
        let Runtime::Contained { worktree, .. } = &ro else {
            panic!("{ro:?}")
        };
        assert_eq!(*worktree, WorktreeAccess::ReadOnly);
        assert_eq!(
            serde_json::to_value(&ro).unwrap()["worktree"],
            serde_json::json!("read-only")
        );
        assert!(serde_json::from_str::<Runtime>(
            r#"{"kind":"contained","image":"img:1","worktree":"sometimes"}"#
        )
        .is_err());
    }

    /// The regex capture: one capture group, trimmed, empty matches
    /// ignored; other kinds have no matcher.
    #[test]
    fn session_matcher_captures_the_one_group() {
        let mut tool = AgentTool::template(ToolType::Custom);
        tool.session_capture = SessionCapture::Regex {
            pattern: r"^Session(?: ID)?: (\S+)".into(),
        };
        let m = tool.session_matcher().expect("a matcher");
        assert_eq!(m.matches("Session ID: ses_abc "), Some("ses_abc".into()));
        assert_eq!(m.matches("Session: 42"), Some("42".into()));
        assert_eq!(m.matches("no session here"), None);
        tool.session_capture = SessionCapture::Announced;
        assert!(tool.session_matcher().is_none());
        assert!(compile_session_pattern("no group").is_err());
        assert!(compile_session_pattern("(a)(b)").is_err());
        assert!(compile_session_pattern("(").is_err());
        assert!(compile_session_pattern(r"id=(\w+)").is_ok());
    }

    /// Saving validates the capture: a bad regex and a json capture on a
    /// type without a machine mode are refused with a user-facing message;
    /// a file from before the fields existed loads the type's template.
    #[test]
    fn store_validates_capture_and_migrates_absent_resume_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.json");
        let mut store = AgentToolStore::new(path.clone());
        let mut t = AgentTool::template(ToolType::Custom);
        t.program = "x".into();
        t.session_capture = SessionCapture::Regex {
            pattern: "(".into(),
        };
        assert!(store
            .upsert(t.clone())
            .unwrap_err()
            .contains("does not compile"));
        t.session_capture = SessionCapture::Regex {
            pattern: "nogroup".into(),
        };
        assert!(store
            .upsert(t.clone())
            .unwrap_err()
            .contains("one capture group"));
        t.session_capture = SessionCapture::Json;
        assert!(store
            .upsert(t.clone())
            .unwrap_err()
            .contains("no machine mode"));
        t.session_capture = SessionCapture::Regex {
            pattern: r" id (\w+) ".into(),
        };
        t.resume_argv = vec!["--resume".into(), "  ".into(), "{session_id}".into()];
        let stored = store.upsert(t).unwrap();
        assert_eq!(
            stored.session_capture,
            SessionCapture::Regex {
                pattern: r"id (\w+)".into()
            }
        );
        assert_eq!(
            stored.resume_argv,
            vec!["--resume", "{session_id}"],
            "blank words are dropped"
        );

        // An older file: no resume keys at all → the type's template; an
        // explicit `none` on a claude tool is kept (the user's choice).
        std::fs::write(
            &path,
            serde_json::json!({"next_id": 3, "tools": [
                {"id": 1, "name": "claude", "tool_type": "claude", "program": "claude", "enabled": true},
                {"id": 2, "name": "quiet", "tool_type": "claude", "program": "claude", "enabled": true,
                 "resume_argv": [], "session_capture": {"kind": "none"}}
            ]})
            .to_string(),
        )
        .unwrap();
        let store = AgentToolStore::new(path);
        assert_eq!(store.get(1).unwrap().session_capture, SessionCapture::Json);
        assert_eq!(
            store.get(1).unwrap().resume_argv,
            vec!["--resume={session_id}"]
        );
        assert_eq!(store.get(2).unwrap().session_capture, SessionCapture::None);
        assert!(store.get(2).unwrap().resume_argv.is_empty());
    }

    /// The first-prompt argv: claude and codex templates pass the prompt as
    /// one positional argument, the others type it; the substitution keeps
    /// a multi-word prompt in ONE word; a file without the key loads the
    /// type's template while an explicit empty list is kept.
    #[test]
    fn prompt_argv_templates_substitution_and_backfill() {
        assert_eq!(
            AgentTool::template(ToolType::Claude).prompt_argv,
            vec!["--", "{prompt}"]
        );
        assert_eq!(
            AgentTool::template(ToolType::Codex).prompt_argv,
            vec!["--", "{prompt}"]
        );
        for t in [ToolType::Opencode, ToolType::Gemini, ToolType::Custom] {
            assert!(AgentTool::template(t).prompt_argv.is_empty(), "{t:?}");
        }
        assert_eq!(
            prompt_args(
                &["--prompt={prompt}".into(), "{prompt}".into()],
                "fix the\nfailing test"
            )
            .unwrap(),
            vec!["--prompt=fix the\nfailing test", "fix the\nfailing test"]
        );
        assert!(prompt_args(&[], "x").unwrap().is_empty());
        // A prompt that reads as an option: after `--` it stays the prompt,
        // inside a word it is harmless, as a word of its own it is refused.
        assert_eq!(
            prompt_args(&["--".into(), "{prompt}".into()], "--help").unwrap(),
            vec!["--", "--help"]
        );
        assert_eq!(
            prompt_args(&["--prompt={prompt}".into()], "-x").unwrap(),
            vec!["--prompt=-x"]
        );
        assert!(
            prompt_args(&["{prompt}".into()], "--dangerously-skip-permissions")
                .unwrap_err()
                .contains("option")
        );
        assert!(prompt_args(&["-p".into(), "{prompt}".into()], "-x").is_err());
        assert_eq!(
            parse_command_line("claude --verbose").tool.prompt_argv,
            vec!["--", "{prompt}"]
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.json");
        std::fs::write(
            &path,
            serde_json::json!({"next_id": 4, "tools": [
                {"id": 1, "name": "claude", "tool_type": "claude", "program": "claude", "enabled": true},
                {"id": 2, "name": "typed", "tool_type": "claude", "program": "claude", "enabled": true, "prompt_argv": []},
                {"id": 3, "name": "oc", "tool_type": "opencode", "program": "opencode", "enabled": true}
            ]})
            .to_string(),
        )
        .unwrap();
        let mut store = AgentToolStore::new(path);
        assert_eq!(
            store.get(1).unwrap().prompt_argv,
            vec!["--", "{prompt}"],
            "absent key: the template"
        );
        assert!(
            store.get(2).unwrap().prompt_argv.is_empty(),
            "an explicit empty list is the user's choice"
        );
        assert!(store.get(3).unwrap().prompt_argv.is_empty());
        let mut t = store.get(3).unwrap().clone();
        t.prompt_argv = vec!["run".into(), " ".into(), "{prompt}".into()];
        assert_eq!(
            store.upsert(t).unwrap().prompt_argv,
            vec!["run", "{prompt}"],
            "blank words are dropped"
        );
    }

    #[test]
    fn windows_templates_name_the_npm_cmd_shim() {
        // npm-installed CLIs: the .cmd shim on Windows, the bare name elsewhere.
        assert_eq!(ToolType::Claude.default_program(true), "claude.cmd");
        assert_eq!(ToolType::Gemini.default_program(true), "gemini.cmd");
        assert_eq!(ToolType::Claude.default_program(false), "claude");
        // A real .exe resolves from its bare name; custom stays empty.
        assert_eq!(ToolType::Opencode.default_program(true), "opencode");
        assert_eq!(ToolType::Kimi.default_program(true), "kimi");
        assert_eq!(ToolType::Custom.default_program(true), "");
        // The shim still classifies as its type when pasted back in.
        assert_eq!(ToolType::from_program("claude.cmd"), ToolType::Claude);
        assert_eq!(
            ToolType::from_program(r"D:\tools\npm\gemini.cmd"),
            ToolType::Gemini
        );
    }

    #[test]
    fn store_round_trips_json_and_tolerates_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent_tools.json");
        let mut store = AgentToolStore::new(path.clone());
        assert!(store.list().is_empty(), "missing file = empty registry");
        let mut t = AgentTool::template(ToolType::Claude);
        t.name = "claude · host".into();
        t.model = Some("opus".into());
        t.max_busy = Some(2);
        let stored = store.upsert(t.clone()).unwrap();
        assert_eq!(stored.id, 1);
        let mut d = parse_command_line(
            "docker exec -u dev -it -w /workspace/app dev-worker opencode -m gateway/model-fast",
        )
        .tool;
        if let Runtime::DockerExec {
            max_busy_in_container,
            ..
        } = &mut d.runtime
        {
            *max_busy_in_container = Some(1);
        }
        let stored2 = store.upsert(d.clone()).unwrap();
        assert_eq!(stored2.id, 2);

        // Reload: identical.
        let reopened = AgentToolStore::new(path.clone());
        assert_eq!(reopened.list(), store.list());
        assert_eq!(
            reopened
                .get(1)
                .unwrap()
                .env
                .get("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
                .unwrap(),
            "1"
        );
        assert_eq!(reopened.next_id, 3);

        // Unknown fields (a future version's / a hand edit) are ignored; a
        // half-written entry degrades alone; ids are never reused.
        let text = std::fs::read_to_string(&path).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["tools"][0]["future_field"] = serde_json::json!({"x": 1});
        value["tools"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id": 7, "name": "broken"}));
        value["next_id"] = serde_json::json!(1);
        std::fs::write(&path, value.to_string()).unwrap();
        let mut reopened = AgentToolStore::new(path.clone());
        assert_eq!(
            reopened.list().len(),
            2,
            "the broken entry is pruned, the rest survive"
        );
        assert_eq!(reopened.list()[0], store.list()[0]);
        let fresh = reopened
            .upsert(AgentTool {
                program: "x".into(),
                ..AgentTool::default()
            })
            .unwrap();
        assert_eq!(fresh.id, 3, "counter re-derived above the max stored id");

        // Delete + edit.
        reopened.delete(1).unwrap();
        assert!(reopened.get(1).is_none());
        assert!(reopened.delete(1).is_err());
        let mut edited = reopened.get(2).unwrap().clone();
        edited.enabled = false;
        reopened.upsert(edited).unwrap();
        assert!(!AgentToolStore::new(path).get(2).unwrap().enabled);

        // Corrupt file = empty, never an error.
        let corrupt = dir.path().join("corrupt.json");
        std::fs::write(&corrupt, "{not json").unwrap();
        assert!(AgentToolStore::new(corrupt).list().is_empty());
    }

    #[test]
    fn upsert_rejects_unusable_tools() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = AgentToolStore::new(dir.path().join("t.json"));
        assert!(store.upsert(AgentTool::default()).is_err(), "blank program");
        let mut t = AgentTool::template(ToolType::Claude);
        t.runtime = docker("", None, None, true);
        assert!(store.upsert(t).is_err(), "blank container");
        let mut t = AgentTool::template(ToolType::Claude);
        t.id = 99;
        assert!(store.upsert(t).is_err(), "unknown id");
    }

    #[test]
    fn delete_refusal_names_live_processes() {
        use crate::registry::AgentRow;
        let rows = vec![
            AgentRow {
                id: 4,
                name: "worker · build".into(),
                tool_id: 2,
                container: Some("dev-worker".into()),
                child_alive: true,
                last_output_at: Some(1),
                spawned_at_ms: 0,
                spawn_uuid: "u4".into(),
            },
            AgentRow {
                id: 5,
                name: "old".into(),
                tool_id: 2,
                container: None,
                child_alive: false,
                last_output_at: None,
                spawned_at_ms: 0,
                spawn_uuid: "u5".into(),
            },
            AgentRow {
                id: 6,
                name: "other".into(),
                tool_id: 3,
                container: None,
                child_alive: true,
                last_output_at: None,
                spawned_at_ms: 0,
                spawn_uuid: "u6".into(),
            },
        ];
        let reason = delete_refusal(2, &rows).expect("refused");
        assert!(reason.contains("worker · build (process 4)"), "{reason}");
        assert!(!reason.contains("old"), "an exited agent does not block");
        assert!(delete_refusal(3, &rows).is_some());
        assert!(delete_refusal(9, &rows).is_none());
    }

    #[test]
    fn the_hook_command_quotes_the_binary_for_the_shell() {
        assert_eq!(
            session_hook_command(
                Path::new(r"C:\Program Files\chappa ai\chappa-ai-mcp.exe"),
                true
            )
            .as_deref(),
            Some(r#""C:/Program Files/chappa ai/chappa-ai-mcp.exe" session-hook"#)
        );
        for bad in [
            r"C:\100%\m.exe",
            r"C:\a$b\m.exe",
            r"C:\a`b\m.exe",
            "C:\\a\"b\\m.exe",
            "C:\\a\nb\\m.exe",
        ] {
            assert_eq!(session_hook_command(Path::new(bad), true), None, "{bad:?}");
        }
        assert_eq!(
            session_hook_command(Path::new("/opt/chappa ai/chappa-ai-mcp"), false).as_deref(),
            Some("'/opt/chappa ai/chappa-ai-mcp' session-hook")
        );
        assert_eq!(
            session_hook_command(Path::new("/opt/it's/chappa-ai-mcp"), false).as_deref(),
            Some(r"'/opt/it'\''s/chappa-ai-mcp' session-hook")
        );
        assert!(has_settings_flag(&["--settings".into(), "f".into()]));
        assert!(has_settings_flag(&["-p".into(), "--settings=f".into()]));
        assert!(!has_settings_flag(&[
            "--settingsx".into(),
            "--setting".into()
        ]));
    }

    #[test]
    fn the_hooks_file_names_the_binary_and_is_rewritten_only_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let name = format!("chappa-ai-mcp{}", std::env::consts::EXE_SUFFIX);
        let binary = bin_dir.join(&name);
        std::fs::write(&binary, "").unwrap();

        let file = dir.path().join(CLAUDE_HOOKS_FILE);
        let arg = write_claude_hooks(dir.path(), Some(&binary)).expect("a --settings argument");
        assert_eq!(Path::new(&arg), file);
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let hook = &value["hooks"]["SessionStart"][0]["hooks"][0];
        assert_eq!(hook["type"], "command");
        assert_eq!(hook["timeout"], 2);
        assert_eq!(
            hook["command"],
            session_hook_command(&binary, cfg!(windows))
                .unwrap()
                .as_str()
        );
        // The same command reports each prompt Claude accepts.
        assert_eq!(value["hooks"]["UserPromptSubmit"][0]["hooks"][0], *hook);
        assert!(carries_session_hook(&[
            "-p".into(),
            SETTINGS_FLAG.into(),
            arg.clone()
        ]));
        assert!(!carries_session_hook(&[
            SETTINGS_FLAG.into(),
            "settings/my-settings.json".into()
        ]));
        assert!(!carries_session_hook(std::slice::from_ref(&arg)));

        // Same content: the file is left untouched (a marker survives).
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, &text).unwrap();
        let before = std::fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_claude_hooks(dir.path(), Some(&binary)).unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().modified().unwrap(),
            before
        );

        // A file an earlier version wrote with a longer timeout is brought
        // up to date at the next start.
        let longer = text.replace("\"timeout\": 2", "\"timeout\": 5");
        assert_ne!(longer, text);
        std::fs::write(&file, &longer).unwrap();
        write_claude_hooks(dir.path(), Some(&binary)).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        // No binary: the file stays (a tool carrying --settings still
        // starts) but holds no hooks, and there is nothing to point at.
        assert_eq!(write_claude_hooks(dir.path(), None), None);
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"hooks": {}}));

        // The binary beside the app wins over PATH; relative PATH entries
        // are never used; nothing found = None.
        let path_dir = dir.path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::write(path_dir.join(&name), "").unwrap();
        let path_var = std::env::join_paths([Path::new("bin"), path_dir.as_path()]).unwrap();
        assert_eq!(
            find_mcp_binary(Some(&bin_dir), Some(&path_var)),
            Some(binary.clone())
        );
        assert_eq!(
            find_mcp_binary(Some(dir.path()), Some(&path_var)),
            Some(path_dir.join(&name))
        );
        let relative_only = std::env::join_paths([Path::new("bin")]).unwrap();
        assert_eq!(
            find_mcp_binary(Some(dir.path()), Some(&relative_only)),
            None
        );
        assert_eq!(find_mcp_binary(None, None), None);
    }

    #[test]
    fn configs_name_the_resolved_binary_by_its_absolute_path_and_write_no_hook_without_one() {
        let dir = tempfile::tempdir().unwrap();
        // A folder with a space, as an install folder often has.
        let app_dir = dir.path().join("chappa ai");
        std::fs::create_dir_all(&app_dir).unwrap();
        let name = format!("chappa-ai-mcp{}", std::env::consts::EXE_SUFFIX);
        let beside = app_dir.join(&name);
        std::fs::write(&beside, "").unwrap();
        // The bundle folder is not on PATH; another copy is.
        let path_dir = dir.path().join("elsewhere");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::write(path_dir.join(&name), "").unwrap();
        let path_var = std::env::join_paths([path_dir.as_path()]).unwrap();

        let found = find_mcp_binary(Some(&app_dir), Some(&path_var));
        assert_eq!(found.as_deref(), Some(beside.as_path()));
        let binary = found.expect("the copy beside the app");
        assert!(binary.is_absolute());
        write_claude_hooks(dir.path(), Some(&binary)).expect("a --settings argument");
        let value: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join(CLAUDE_HOOKS_FILE)).unwrap(),
        )
        .unwrap();
        let command = value["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .to_owned();
        // The whole path, spaces and all, as one quoted word.
        let shown = if cfg!(windows) {
            format!("\"{}\"", beside.display().to_string().replace('\\', "/"))
        } else {
            format!("'{}'", beside.display())
        };
        assert_eq!(command, format!("{shown} session-hook"));

        // Nothing beside the app: the PATH copy, still absolute.
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(
            find_mcp_binary(Some(&empty), Some(&path_var)),
            Some(path_dir.join(&name))
        );

        // Nothing anywhere: no hook, rather than a bare name that would fail
        // on every agent start.
        let none = find_mcp_binary(Some(&empty), None);
        assert_eq!(none, None);
        assert_eq!(write_claude_hooks(dir.path(), none.as_deref()), None);
        let text = std::fs::read_to_string(dir.path().join(CLAUDE_HOOKS_FILE)).unwrap();
        assert!(!text.contains("session-hook"), "{text}");
    }

    use std::path::Path;

    const HOOKS: &str = "/cfg/claude-hooks.json";

    fn claude_tty() -> AgentTool {
        AgentTool::template(ToolType::Claude)
    }

    /// The load-time upgrade touches exactly the stale combination, once.
    #[test]
    fn stored_claude_tty_tools_get_the_session_hook_once_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent_tools.json");
        let mut json_transport = claude_tty();
        json_transport.transport = Transport::Json;
        let mut docker_tool = claude_tty();
        docker_tool.runtime = docker("box", None, None, true);
        let mut own_settings = claude_tty();
        own_settings.args = vec!["--settings=mine.json".into()];
        let mut opted_out = claude_tty();
        opted_out.hooks_opt_out = true;
        let mut capture_none = claude_tty();
        capture_none.session_capture = SessionCapture::None;
        let mut with_args = claude_tty();
        with_args.args = vec!["--model".into(), "opus".into()];
        let tools = [
            claude_tty(),
            json_transport,
            docker_tool,
            own_settings,
            opted_out,
            capture_none,
            with_args,
            AgentTool::template(ToolType::Opencode),
        ];
        {
            let mut store = AgentToolStore::new(path.clone());
            for t in tools {
                store.upsert(t).unwrap();
            }
            assert!(
                store
                    .list()
                    .iter()
                    .all(|t| !has_settings_flag(&t.args) || t.id == 4),
                "no hooks without a hook file"
            );
        }
        let store = AgentToolStore::with_claude_hooks(path.clone(), Some(HOOKS.into()));
        let upgraded = store.get(1).unwrap();
        assert_eq!(upgraded.args, vec!["--settings", HOOKS]);
        assert_eq!(upgraded.session_capture, SessionCapture::Announced);
        assert_eq!(
            store.get(7).unwrap().args,
            vec!["--settings", HOOKS, "--model", "opus"],
            "user args kept after the flag"
        );
        for id in [2, 3, 4, 5, 6, 8] {
            let t = store.get(id).unwrap();
            assert!(
                !t.args.iter().any(|a| a == HOOKS),
                "tool {id} untouched: {:?}",
                t.args
            );
        }
        assert_eq!(
            store.get(2).unwrap().session_capture,
            SessionCapture::Json,
            "json transport keeps its capture"
        );

        // Saved once; a second load changes nothing (the flag is there now).
        let saved = std::fs::read_to_string(&path).unwrap();
        let again = AgentToolStore::with_claude_hooks(path.clone(), Some(HOOKS.into()));
        assert_eq!(again.list(), store.list());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);
        let reread = AgentToolStore::new(path);
        assert_eq!(reread.get(1).unwrap().args, vec!["--settings", HOOKS]);
    }

    /// A new claude tty tool gets the hook when first saved; an edit that
    /// drops the flag opts the tool out for good, even though the edit form
    /// never sends the opt-out itself.
    /// An agent adds to a tool's command line only words on its allowlist
    /// (exact matches), unless the person opened the tool up; the default
    /// list is empty.
    #[test]
    fn an_agent_passes_only_allowed_extra_args() {
        let mut tool = AgentTool::template(ToolType::Claude);
        assert!(tool.agent_args_allowed.is_empty() && !tool.agent_args_any);
        assert_eq!(tool.agent_args_refusal(&[]), None);
        let why = tool
            .agent_args_refusal(&["--dangerously-skip-permissions".into()])
            .expect("refused");
        assert!(why.starts_with(AGENT_ARGS_REFUSAL_LEAD), "{why}");
        assert!(why.contains("`--dangerously-skip-permissions`"), "{why}");
        tool.agent_args_allowed = vec!["--verbose".into()];
        assert_eq!(tool.agent_args_refusal(&["--verbose".into()]), None);
        assert!(tool
            .agent_args_refusal(&["--verbose".into(), "--verbose=1".into()])
            .is_some());
        tool.agent_args_any = true;
        assert_eq!(
            tool.agent_args_refusal(&["--dangerously-skip-permissions".into()]),
            None
        );
    }

    #[test]
    fn a_removed_session_hook_stays_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent_tools.json");
        let mut store = AgentToolStore::with_claude_hooks(path.clone(), Some(HOOKS.into()));
        let stored = store.upsert(claude_tty()).unwrap();
        assert_eq!(stored.args, vec!["--settings", HOOKS]);
        assert_eq!(stored.session_capture, SessionCapture::Announced);
        assert!(!stored.hooks_opt_out);

        // An unrelated edit keeps the flag and the tool stays opted in.
        let mut edit = stored.clone();
        edit.name = "renamed".into();
        assert!(!store.upsert(edit).unwrap().hooks_opt_out);

        // The user deletes the two words and puts the capture back to json.
        let mut edit = store.get(stored.id).unwrap().clone();
        edit.args.clear();
        edit.session_capture = SessionCapture::Json;
        assert!(store.upsert(edit).unwrap().hooks_opt_out);
        // A later form save (opt-out absent, so false) does not clear it.
        let mut edit = store.get(stored.id).unwrap().clone();
        edit.hooks_opt_out = false;
        assert!(store.upsert(edit).unwrap().hooks_opt_out);

        let reloaded = AgentToolStore::with_claude_hooks(path, Some(HOOKS.into()));
        let t = reloaded.get(stored.id).unwrap();
        assert!(t.args.is_empty(), "{:?}", t.args);
        assert_eq!(t.session_capture, SessionCapture::Json);
        assert!(t.hooks_opt_out);
    }
}
