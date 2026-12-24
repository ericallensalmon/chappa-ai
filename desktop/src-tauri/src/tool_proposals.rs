//! Agent tools an agent proposes: the person reviews them on one page and
//! saves them together, with the security key.
//!
//! An agent decides nothing here. What it sends is a set of agent tool
//! definitions (new ones, or changes to saved ones by id) and its reason:
//!
//! - nothing of a proposal is in the tool registry, so nothing in it can be
//!   started, until the person saves it; saving starts nothing either;
//! - the review page is built here, not in the window: every field of every
//!   tool, for a change the stored value beside it, and the things a
//!   reader must not miss ([`callouts`]). The page's hash covers all of it;
//! - saving names the hash of the page the person is looking at. It is
//!   computed again from the proposal and the registry as they are now, the
//!   key approves exactly it ([`ActionKind::AgentToolProposal`], one use),
//!   and it is computed once more before anything is written: a tool edited
//!   on the page, a newer proposal or a registry that moved on each need
//!   the page to be read again;
//! - what agents may pass on a tool's command line is never set this way: it
//!   has an approval of its own, as the model servers a contained agent may
//!   reach do. The page says what is left to do;
//! - a contained agent cannot propose: a tool runs with the person's rights
//!   unless they say otherwise, and what is inside a container has no say
//!   in what runs outside it;
//! - the proposing agent alone reads what became of its proposal. Another
//!   caller, the person's own token included, gets 404.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stack_core::{credentials, glyphs};

use crate::agent_tools::{AgentTool, AgentToolsState, Runtime, SessionCapture, ToolType};
use crate::control_http::{json as reply, ControlState, Params, Resp};
use crate::registry::TermId;

/// The event the window refreshes its waiting proposals on.
pub const CHANGED_EVENT: &str = "tool-proposals-changed";
/// The largest proposal, as sent.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// The most tools in one proposal.
pub const MAX_TOOLS: usize = 8;
/// The longest reason or note.
pub const MAX_NOTE_BYTES: usize = 4 * 1024;
/// The longest name of a proposed tool.
pub const MAX_NAME_CHARS: usize = 100;
/// The most proposals one agent makes in its life.
pub const MAX_PER_AGENT: u32 = 20;
/// The most proposals waiting at once, all agents together.
pub const MAX_WAITING: usize = 10;
/// Settled proposals whose outcome is still answered.
const MAX_SETTLED: usize = 200;
/// The longest a request for a proposal's state waits.
const POLL_WAIT_MAX_MS: u64 = 5_000;

const NO_SUCH: &str = "that proposal is no longer waiting";
const CHANGED: &str =
    "the proposal changed since this page was shown; read it again before you save";

/// A saved tool, as the proposing agent is told of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedTool {
    pub id: u32,
    pub name: String,
}

/// What became of a proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum State {
    Waiting,
    Saved {
        tools: Vec<SavedTool>,
    },
    /// Saved, but not as proposed: a tool was edited or left out.
    SavedWithEdits {
        tools: Vec<SavedTool>,
    },
    Declined {
        note: Option<String>,
    },
    /// A newer proposal of the same agent took its place.
    Replaced,
}

/// Who proposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposer {
    /// The agent's row; `None` for a caller with the person's own token.
    pub process_id: Option<TermId>,
    pub name: String,
}

/// One proposed tool.
#[derive(Debug, Clone)]
struct Item {
    proposed: AgentTool,
    /// With the person's edits.
    tool: AgentTool,
    included: bool,
    /// What agents may pass was asked for, and left out.
    wanted_args: bool,
}

struct Proposal {
    id: String,
    by: Proposer,
    reason: String,
    created: Instant,
    /// Empty once settled.
    items: Vec<Item>,
    state: State,
}

/// Why a proposal was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Bad(String),
    TooMany(String),
}

/// One waiting proposal, as Needs you lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingDto {
    pub id: String,
    pub agent: String,
    pub process_id: Option<TermId>,
    pub tools: Vec<String>,
    /// The agent's own words, unverified.
    pub reason: String,
    pub age_secs: u64,
}

/// One field of a tool: each value on a line of its own, none = not set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub value: Vec<String>,
    /// For a change of a saved tool: what is stored now.
    pub before: Option<Vec<String>>,
}

/// What a callout is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalloutKind {
    NewProgram,
    Bypass,
    AgentArgs,
    Outside,
    Network,
    Secret,
    Environment,
    Hidden,
}

/// Something in a tool the reader must not miss.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Callout {
    pub kind: CalloutKind,
    pub text: String,
}

/// One tool on the review page.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDto {
    pub index: usize,
    /// The saved tool it would replace; `None` for a new one.
    pub base: Option<AgentTool>,
    /// The tool as it would be stored.
    pub tool: AgentTool,
    pub included: bool,
    pub edited: bool,
    /// Why it cannot be saved as it is.
    pub problem: Option<String>,
    pub callouts: Vec<Callout>,
    pub fields: Vec<Field>,
    pub left_to_do: Vec<String>,
}

/// A proposal as the review page shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewDto {
    pub id: String,
    pub agent: String,
    pub process_id: Option<TermId>,
    pub reason: String,
    pub items: Vec<ItemDto>,
    /// Over everything above.
    pub hash: String,
}

// ---- what a proposal may say --------------------------------------------------

/// A definition's own keys. The store's private marks are not among them.
const TOOL_KEYS: &[&str] = &[
    "id",
    "name",
    "tool_type",
    "program",
    "args",
    "model",
    "runtime",
    "env",
    "enabled",
    "max_busy",
    "transport",
    "resume_argv",
    "prompt_argv",
    "session_capture",
    "agent_args_allowed",
    "agent_args_any",
    "run_as",
    "instructions",
];

/// The tool `patch` describes: over the saved tool its `id` names, or over
/// the template of its type. A key the app does not know is refused, not
/// dropped, at the top and one level down: the person would never see it.
fn tool_of(patch: &Value, tools: &[AgentTool]) -> Result<AgentTool, String> {
    let patch = patch.as_object().ok_or("each tool is an object")?;
    if let Some(key) = patch.keys().find(|k| !TOOL_KEYS.contains(&k.as_str())) {
        return Err(format!("a tool has no field `{key}`"));
    }
    let id = match patch.get("id") {
        None | Some(Value::Null) => 0,
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or("`id` is a saved tool's number")?,
    };
    let base = if id == 0 {
        for key in ["name", "program"] {
            if !patch.get(key).is_some_and(Value::is_string) {
                return Err(format!("a new tool needs its `{key}`"));
            }
        }
        let kind: ToolType = match patch.get("tool_type") {
            Some(v) => serde_json::from_value(v.clone()).map_err(|e| format!("tool_type: {e}"))?,
            None => ToolType::Custom,
        };
        AgentTool::template(kind)
    } else {
        tools
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .ok_or_else(|| format!("no such agent tool: {id}"))?
    };
    let mut full = serde_json::to_value(&base).map_err(|e| e.to_string())?;
    for (k, v) in patch {
        full[k] = v.clone();
    }
    full["id"] = json!(id);
    let tool: AgentTool = serde_json::from_value(full).map_err(|e| format!("bad tool: {e}"))?;
    let read = serde_json::to_value(&tool).map_err(|e| e.to_string())?;
    for key in ["runtime", "session_capture"] {
        let Some(given) = patch.get(key).and_then(Value::as_object) else {
            continue;
        };
        if let Some(unknown) = given.keys().find(|k| read[key].get(k.as_str()).is_none()) {
            return Err(format!("`{key}` has no field `{unknown}` here"));
        }
    }
    if tool.name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("a name is at most {MAX_NAME_CHARS} characters"));
    }
    Ok(tool)
}

/// What agents may pass to a tool is approved on its own, never as part of
/// a proposal: a wider setting than the saved tool's (for the same program)
/// is taken out. Whether one was.
fn limit_agent_args(base: Option<&AgentTool>, tool: &mut AgentTool) -> bool {
    let (any, allowed) = base
        .filter(|b| b.program == tool.program)
        .map(|b| (b.agent_args_any, b.agent_args_allowed.clone()))
        .unwrap_or_default();
    if !tool.agent_args_widened()
        || (tool.agent_args_any == any && tool.agent_args_allowed == allowed)
    {
        return false;
    }
    tool.agent_args_any = any;
    tool.agent_args_allowed = allowed;
    true
}

// ---- what the page shows ------------------------------------------------------

type Row = (&'static str, &'static str, Vec<String>);

/// Every field of `tool`. Taken apart by name, so a field added to a tool
/// cannot be stored without being shown here.
fn rows(tool: &AgentTool) -> Vec<Row> {
    let AgentTool {
        id: _,
        name,
        tool_type,
        program,
        args,
        model,
        runtime,
        env,
        enabled,
        max_busy,
        transport,
        resume_argv,
        prompt_argv,
        session_capture,
        hooks_opt_out,
        agent_args_allowed,
        agent_args_any,
        run_as,
        instructions,
        mcp_off,
    } = tool;
    let opt = |v: &Option<String>| v.iter().cloned().collect::<Vec<_>>();
    let num = |v: &Option<u32>| v.iter().map(u32::to_string).collect::<Vec<_>>();
    let yes = |v: bool| vec![if v { "yes" } else { "no" }.to_owned()];
    let word = |v: Value| vec![v.as_str().unwrap_or_default().to_owned()];
    let mut out: Vec<Row> = vec![
        ("name", "Name", vec![name.clone()]),
        ("tool_type", "Type", vec![tool_type.as_str().to_owned()]),
        ("program", "Program", vec![program.clone()]),
        ("args", "Args", args.clone()),
    ];
    match runtime {
        Runtime::Host => out.push(("runtime", "Runs", vec!["on this computer".to_owned()])),
        Runtime::DockerExec {
            container,
            user,
            workdir,
            tty,
            max_busy_in_container,
        } => out.extend([
            (
                "runtime",
                "Runs",
                vec!["in an existing container".to_owned()],
            ),
            ("container", "Container", vec![container.clone()]),
            ("user", "Container user", opt(user)),
            ("workdir", "Container folder", opt(workdir)),
            ("tty", "TTY", yes(*tty)),
            (
                "max_busy_in_container",
                "Max busy in container",
                num(max_busy_in_container),
            ),
        ]),
        Runtime::Contained {
            image,
            egress,
            stack_host,
            tls_root,
            tty,
            worktree,
        } => out.extend([
            (
                "runtime",
                "Runs",
                vec!["contained, in a new container each time".to_owned()],
            ),
            ("image", "Image", vec![image.clone()]),
            ("egress", "Outside hosts it reaches", egress.clone()),
            ("stack_host", "Stack host", opt(stack_host)),
            ("tls_root", "Stack TLS root", opt(tls_root)),
            ("tty", "TTY", yes(*tty)),
            ("worktree", "Worktree", word(json!(worktree))),
        ]),
    }
    let lines = instructions.strip_suffix('\n').unwrap_or(instructions);
    out.extend([
        ("run_as", "Runs as account", opt(run_as)),
        (
            "env",
            "Environment",
            env.iter().map(|(k, v)| format!("{k}={v}")).collect(),
        ),
        (
            "instructions",
            "Instructions",
            if instructions.is_empty() {
                Vec::new()
            } else {
                lines.split('\n').map(str::to_owned).collect()
            },
        ),
        ("prompt_argv", "First prompt args", prompt_argv.clone()),
        ("resume_argv", "Resume args", resume_argv.clone()),
        (
            "session_capture",
            "Session capture",
            vec![match session_capture {
                SessionCapture::Regex { pattern } => format!("regex: {pattern}"),
                other => json!(other)["kind"].as_str().unwrap_or_default().to_owned(),
            }],
        ),
        (
            "agent_args_any",
            "Agents pass any args",
            yes(*agent_args_any),
        ),
        (
            "agent_args_allowed",
            "Args agents may pass",
            agent_args_allowed.clone(),
        ),
        ("model", "Model (a label)", opt(model)),
        ("transport", "Transport", word(json!(transport))),
        ("max_busy", "Max busy", num(max_busy)),
        ("enabled", "Enabled", yes(*enabled)),
        (
            "hooks_opt_out",
            "Session hook left off",
            yes(*hooks_opt_out),
        ),
        ("mcp_off", "App's MCP server left off", yes(*mcp_off)),
    ]);
    out
}

/// The page's fields: `tool`'s, and for a change the stored values beside
/// them, with what only the stored tool has at the end.
fn fields(tool: &AgentTool, base: Option<&AgentTool>) -> Vec<Field> {
    let mut before = base.map(rows).unwrap_or_default();
    let mut out: Vec<Field> = rows(tool)
        .into_iter()
        .map(|(key, label, value)| {
            let at = before.iter().position(|r| r.0 == key);
            Field {
                key,
                label,
                value,
                before: base.map(|_| at.map(|i| before.remove(i).2).unwrap_or_default()),
            }
        })
        .collect();
    out.extend(before.into_iter().map(|(key, label, value)| Field {
        key,
        label,
        value: Vec::new(),
        before: Some(value),
    }));
    out
}

/// What reads like letting an agent act without the person's word, in any
/// CLI: matched anywhere in a word, so it is found inside a shell line too.
const BYPASS: &[&str] = &[
    "dangerous",
    "danger-",
    "yolo",
    "bypass",
    "permission",
    "allow-all",
    "allow_all",
    "allow-tool",
    "allowedtools",
    "allowed-tools",
    "auto-approve",
    "auto_approve",
    "autoapprove",
    "full-auto",
    "no-sandbox",
    "approval",
    "sandbox_mode",
    "trust-all",
    "trust_all",
];

/// The short spellings of the same, a word each.
fn short_bypass(kind: ToolType, word: &str) -> bool {
    match kind {
        ToolType::Codex => word == "-a" || word.starts_with("-a=") || word == "-anever",
        ToolType::Gemini | ToolType::Kimi | ToolType::Copilot => word == "-y",
        _ => false,
    }
}

/// Options that load settings, servers or plugins a tool then follows.
const LOADS: &[&str] = &[
    "--settings",
    "--mcp-config",
    "--plugin-dir",
    "--additional-mcp-config",
];

/// What the reader of `tool` must not miss. `saved`: the registry now.
/// `hook`: the app's own settings file, which it adds itself.
pub fn callouts(tool: &AgentTool, saved: &[AgentTool], hook: Option<&str>) -> Vec<Callout> {
    let mut out = Vec::new();
    let mut add = |kind, text: String| out.push(Callout { kind, text });
    let quoted = |s: &str| format!("`{}`", stack_core::trust::visible(s));

    if !saved.iter().any(|t| t.program == tool.program) {
        add(
            CalloutKind::NewProgram,
            format!(
                "Runs {}, a program none of your saved tools runs.",
                quoted(&tool.program)
            ),
        );
    }
    let place_known = saved.iter().any(|t| match (&tool.runtime, &t.runtime) {
        (Runtime::Contained { image, .. }, Runtime::Contained { image: known, .. }) => {
            image == known
        }
        (a, b) => a.container() == b.container() && a.is_contained() == b.is_contained(),
    });
    match &tool.runtime {
        Runtime::DockerExec { container, .. } if !place_known => add(
            CalloutKind::NewProgram,
            format!(
                "Runs in {}, a container none of your saved tools uses.",
                quoted(container)
            ),
        ),
        Runtime::Contained { image, .. } if !place_known => add(
            CalloutKind::NewProgram,
            format!(
                "Runs the image {}, which none of your saved tools uses.",
                quoted(image)
            ),
        ),
        _ => {}
    }

    let argv = [&tool.args, &tool.resume_argv, &tool.prompt_argv];
    for list in argv {
        for (i, word) in list.iter().enumerate() {
            let next = list.get(i + 1).map(String::as_str);
            let low = word.to_lowercase();
            if BYPASS.iter().any(|b| low.contains(b)) || short_bypass(tool.tool_type, word) {
                let value = next
                    .filter(|n| word.starts_with('-') && !word.contains('=') && !n.starts_with('-'))
                    .map(|n| format!(" {n}"))
                    .unwrap_or_default();
                add(
                    CalloutKind::Bypass,
                    format!(
                        "May act without asking you: {}.",
                        quoted(&format!("{word}{value}"))
                    ),
                );
            }
            let flag = word.split('=').next().unwrap_or_default();
            let app_own = word == "--settings" && hook.is_some() && next == hook;
            if LOADS.contains(&flag) && !app_own {
                add(
                    CalloutKind::Bypass,
                    format!(
                        "Loads settings or servers of its own with {}: they can change what it may do.",
                        quoted(flag)
                    ),
                );
            }
        }
    }

    if tool.agent_args_any {
        add(
            CalloutKind::AgentArgs,
            "Agents that start it may pass any arguments (as the saved tool allows now)."
                .to_owned(),
        );
    } else if tool.agent_args_widened() {
        add(
            CalloutKind::AgentArgs,
            format!(
                "Agents that start it may add {} (as the saved tool allows now).",
                quoted(&tool.agent_args_allowed.join(" "))
            ),
        );
    }
    match (&tool.runtime, &tool.run_as) {
        (_, Some(account)) => add(
            CalloutKind::Outside,
            format!(
                "Runs on this computer as the account {}, outside a container.",
                quoted(account)
            ),
        ),
        (Runtime::Host, None) => add(
            CalloutKind::Outside,
            "Runs on this computer as you, outside a container: it can reach what you can."
                .to_owned(),
        ),
        (Runtime::DockerExec { .. }, None) => add(
            CalloutKind::Outside,
            "Runs in a container the app does not isolate: it can reach what that container can."
                .to_owned(),
        ),
        (Runtime::Contained { .. }, None) => {}
    }
    if let Runtime::Contained { egress, .. } = &tool.runtime {
        if !egress.is_empty() {
            add(
                CalloutKind::Network,
                format!(
                    "Reaches these outside hosts: {}.",
                    quoted(&egress.join(" "))
                ),
            );
        }
    }

    for (name, value) in &tool.env {
        let low = format!("{name}={value}").to_lowercase();
        if BYPASS.iter().any(|b| low.contains(b)) {
            add(
                CalloutKind::Bypass,
                format!("May act without asking you: the variable {}.", quoted(name)),
            );
        }
        if let Some(kind) = credentials::detect_env(name, value) {
            add(
                CalloutKind::Secret,
                format!(
                    "The variable {} looks like {}; it would be stored with the tool.",
                    quoted(name),
                    kind.describe()
                ),
            );
        }
        if crate::boundary::agent_env_refusal(name).is_some() {
            add(
                CalloutKind::Environment,
                format!(
                    "Sets {}, which can change which code the program runs, where it reads its \
                     settings or where it sends its credentials.",
                    quoted(name)
                ),
            );
        }
    }
    for list in argv {
        for (i, kind) in credentials::detect_argv(list) {
            add(
                CalloutKind::Secret,
                format!("Argument {} looks like {}.", i + 1, kind.describe()),
            );
        }
    }
    if let Some(kind) = credentials::detect(&tool.instructions) {
        add(
            CalloutKind::Secret,
            format!("The instructions hold what looks like {}.", kind.describe()),
        );
    }

    for (key, label, values) in rows(tool) {
        // The instructions are split at their line breaks, so only a tab is
        // left that belongs there.
        let allowed: &[char] = if key == "instructions" { &['\t'] } else { &[] };
        if values
            .iter()
            .any(|v| glyphs::first_hidden(v, allowed).is_some())
        {
            add(
                CalloutKind::Hidden,
                format!("{label} holds hidden or control characters, drawn as marks below."),
            );
        }
        if ["name", "program", "container", "image", "run_as"].contains(&key)
            && values.iter().any(|v| !glyphs::mixed_scripts(v).is_empty())
        {
            add(
                CalloutKind::Hidden,
                format!("{label} mixes alphabets whose letters look alike."),
            );
        }
    }
    out
}

fn left_to_do(item: &Item) -> Vec<String> {
    let mut out = Vec::new();
    if item.wanted_args {
        out.push(
            "Letting agents pass arguments to it was asked for and is not part of this: \
             set it in Settings, Agents, after saving, with an approval of its own."
                .to_owned(),
        );
    }
    if item.tool.runtime.is_contained() {
        out.push(
            "Model servers on your network are not part of this: \
             allow them in Settings, Agents, after saving, with an approval of its own."
                .to_owned(),
        );
    }
    out
}

/// The page for `p` over the registry as it is now.
fn build(p: &Proposal, tools: &AgentToolsState) -> ReviewDto {
    let saved = tools.list();
    let hook = tools.session_hook_file();
    let items: Vec<ItemDto> = p
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let base = saved.iter().find(|t| t.id == item.tool.id).cloned();
            let (tool, problem) = match tools.prepare(item.tool.clone()) {
                Ok(t) => (t, None),
                Err(e) => (item.tool.clone(), Some(e)),
            };
            ItemDto {
                index,
                callouts: callouts(&tool, &saved, hook.as_deref()),
                fields: fields(&tool, base.as_ref()),
                left_to_do: left_to_do(item),
                included: item.included,
                edited: item.tool != item.proposed,
                problem,
                base,
                tool,
            }
        })
        .collect();
    let hash = crate::touch_gate::content_hash(&(
        "agent-tool-proposal",
        &p.id,
        &p.by.name,
        &p.reason,
        &items,
    ));
    ReviewDto {
        id: p.id.clone(),
        agent: p.by.name.clone(),
        process_id: p.by.process_id,
        reason: p.reason.clone(),
        items,
        hash,
    }
}

/// What the security key is asked to approve, in words. Text that came
/// from the agent is made visible character for character.
pub fn gate_description(r: &ReviewDto) -> String {
    let part = crate::touch_gate::prompt_part;
    let list: Vec<String> = r
        .items
        .iter()
        .filter(|i| i.included)
        .map(|i| match &i.base {
            Some(b) => format!("change \"{}\"", part(&b.name)),
            None => format!("add \"{}\"", part(&i.tool.name)),
        })
        .collect();
    format!(
        "Save the agent tools proposed by \"{}\": {}",
        part(&r.agent),
        list.join(", ")
    )
}

// ---- the proposals ------------------------------------------------------------

#[derive(Default)]
struct Inner {
    proposals: Vec<Proposal>,
    made: HashMap<Option<TermId>, u32>,
}

type Listener = Box<dyn Fn() + Send + Sync>;
/// The gate's check of one action: `Ok` to go ahead.
pub type Approve<'a> = &'a dyn Fn(&crate::touch_gate::Action<'_>) -> Result<(), String>;

/// The proposals of this run of the app.
#[derive(Default)]
pub struct ToolProposals {
    inner: Mutex<Inner>,
    listener: Mutex<Option<Listener>>,
}

static PROPOSALS: OnceLock<ToolProposals> = OnceLock::new();

/// This process's proposals.
pub fn proposals() -> &'static ToolProposals {
    PROPOSALS.get_or_init(ToolProposals::default)
}

/// Tell the window when the waiting proposals change.
pub fn install(app: tauri::AppHandle) {
    proposals().set_listener(Box::new(move || {
        use tauri::Emitter;
        let _ = app.emit(CHANGED_EVENT, ());
    }));
}

fn waiting_mut<'a>(inner: &'a mut Inner, id: &str) -> Result<&'a mut Proposal, String> {
    inner
        .proposals
        .iter_mut()
        .find(|p| p.id == id && p.state == State::Waiting)
        .ok_or_else(|| NO_SUCH.to_owned())
}

/// Settle `p`: what it proposed is dropped, its outcome kept.
fn settle(p: &mut Proposal, state: State) {
    p.state = state;
    p.items = Vec::new();
    p.reason = String::new();
}

impl ToolProposals {
    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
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

    /// `by` proposes the tools `patches` describe. Its waiting proposal, if
    /// any, is replaced. The new proposal's id.
    pub fn propose(
        &self,
        by: Proposer,
        patches: &[Value],
        reason: &str,
        tools: &AgentToolsState,
    ) -> Result<String, Refusal> {
        let bad = Refusal::Bad;
        if patches.is_empty() || patches.len() > MAX_TOOLS {
            return Err(bad(format!("a proposal holds 1 to {MAX_TOOLS} tools")));
        }
        if reason.len() > MAX_NOTE_BYTES {
            return Err(bad(format!("`reason` is at most {MAX_NOTE_BYTES} bytes")));
        }
        let saved = tools.list();
        let mut items: Vec<Item> = Vec::new();
        for (i, patch) in patches.iter().enumerate() {
            let at = |e: String| bad(format!("tool {}: {e}", i + 1));
            let mut tool = tool_of(patch, &saved).map_err(at)?;
            if tool.id != 0 && items.iter().any(|x| x.tool.id == tool.id) {
                return Err(at(format!("tool id {} is named twice", tool.id)));
            }
            let base = saved.iter().find(|t| t.id == tool.id);
            let wanted_args = limit_agent_args(base, &mut tool);
            let tool = tools.prepare(tool).map_err(at)?;
            items.push(Item {
                proposed: tool.clone(),
                tool,
                included: true,
                wanted_args,
            });
        }
        let id = crate::control_http::random_hex(12).map_err(|e| bad(e.to_string()))?;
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
            for older in inner
                .proposals
                .iter_mut()
                .filter(|p| p.state == State::Waiting && p.by.process_id == by.process_id)
            {
                settle(older, State::Replaced);
            }
            inner.proposals.push(Proposal {
                id: id.clone(),
                by,
                reason: reason.to_owned(),
                created: Instant::now(),
                items,
                state: State::Waiting,
            });
            let settled = |p: &Proposal| p.state != State::Waiting;
            if inner.proposals.iter().filter(|p| settled(p)).count() > MAX_SETTLED {
                if let Some(i) = inner.proposals.iter().position(settled) {
                    inner.proposals.remove(i);
                }
            }
        }
        self.changed();
        Ok(id)
    }

    /// The state of proposal `id` for exactly the caller that made it.
    pub fn state_for(&self, id: &str, caller: Option<TermId>) -> Option<State> {
        self.inner()
            .proposals
            .iter()
            .find(|p| p.id == id && p.by.process_id == caller)
            .map(|p| p.state.clone())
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
                process_id: p.by.process_id,
                tools: p.items.iter().map(|i| i.tool.name.clone()).collect(),
                reason: p.reason.clone(),
                age_secs: p.created.elapsed().as_secs(),
            })
            .collect()
    }

    /// The review page of waiting proposal `id`.
    pub fn review(&self, id: &str, tools: &AgentToolsState) -> Result<ReviewDto, String> {
        let mut inner = self.inner();
        let p = waiting_mut(&mut inner, id)?;
        Ok(build(p, tools))
    }

    /// The person's edit of tool `index`, checked as a save would be. The
    /// page to read before saving.
    pub fn edit(
        &self,
        id: &str,
        index: usize,
        mut tool: AgentTool,
        tools: &AgentToolsState,
    ) -> Result<ReviewDto, String> {
        let mut inner = self.inner();
        let p = waiting_mut(&mut inner, id)?;
        let item = p.items.get_mut(index).ok_or(NO_SUCH)?;
        // Which saved tool it changes is not the form's to say.
        tool.id = item.tool.id;
        let base = tools.get(tool.id);
        let wanted = limit_agent_args(base.as_ref(), &mut tool);
        item.tool = tools.prepare(tool)?;
        item.wanted_args |= wanted;
        Ok(build(p, tools))
    }

    /// Leave tool `index` out of the save, or take it back in.
    pub fn include(
        &self,
        id: &str,
        index: usize,
        included: bool,
        tools: &AgentToolsState,
    ) -> Result<ReviewDto, String> {
        let mut inner = self.inner();
        let p = waiting_mut(&mut inner, id)?;
        p.items.get_mut(index).ok_or(NO_SUCH)?.included = included;
        Ok(build(p, tools))
    }

    /// The person's Save on the page whose hash is `shown`: the page must
    /// still be exactly that one, the key approves exactly it, and it must
    /// be it once more when the tools are written, all in one go.
    pub fn save(
        &self,
        id: &str,
        shown: &str,
        tools: &AgentToolsState,
        approve: Approve<'_>,
    ) -> Result<Vec<SavedTool>, String> {
        let page = self.review(id, tools)?;
        if page.hash != shown {
            return Err(CHANGED.to_owned());
        }
        if !page.items.iter().any(|i| i.included) {
            return Err("every tool is left out; decline the proposal instead".to_owned());
        }
        for item in page.items.iter().filter(|i| i.included) {
            if let Some(why) = &item.problem {
                return Err(format!("\"{}\" cannot be saved: {why}", item.tool.name));
            }
        }
        approve(&crate::touch_gate::Action {
            kind: ActionKind::AgentToolProposal,
            target: &format!("agent-tool-proposal {id}"),
            content_hash: &page.hash,
            description: &gate_description(&page),
        })?;
        let saved = {
            let mut inner = self.inner();
            let p = waiting_mut(&mut inner, id)?;
            // The registry or the proposal may have moved on while the
            // person was at the key.
            let now = build(p, tools);
            if now.hash != page.hash {
                return Err(CHANGED.to_owned());
            }
            let as_proposed = now.items.iter().all(|i| i.included && !i.edited);
            let writes: Vec<(Option<AgentTool>, AgentTool)> = now
                .items
                .into_iter()
                .filter(|i| i.included)
                .map(|i| (i.base, i.tool))
                .collect();
            let saved: Vec<SavedTool> = tools
                .save_reviewed(&writes)?
                .into_iter()
                .map(|t| SavedTool {
                    id: t.id,
                    name: t.name,
                })
                .collect();
            let tools = saved.clone();
            let state = if as_proposed {
                State::Saved { tools }
            } else {
                State::SavedWithEdits { tools }
            };
            settle(p, state);
            saved
        };
        self.changed();
        Ok(saved)
    }

    /// The person declines proposal `id`, with a note the agent reads.
    pub fn decline(&self, id: &str, note: &str) -> Result<(), String> {
        if note.len() > MAX_NOTE_BYTES {
            return Err(format!("the note is at most {MAX_NOTE_BYTES} bytes"));
        }
        let note = Some(note.trim().to_owned()).filter(|n| !n.is_empty());
        {
            let mut inner = self.inner();
            settle(waiting_mut(&mut inner, id)?, State::Declined { note });
        }
        self.changed();
        Ok(())
    }
}

// ---- control surface ---------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeBody {
    tools: Vec<Value>,
    #[serde(default)]
    reason: String,
}

/// `POST /agent_tool_proposals`.
pub fn route_propose(state: &ControlState, params: &Params, _: &str, body: &str) -> Resp {
    let grant = params.caller.grant();
    if grant.is_some_and(|g| g.boundary.is_contained()) {
        return reply(
            403,
            json!({"error": "forbidden: a contained agent cannot propose agent tools"}),
        );
    }
    if body.len() > MAX_BODY_BYTES {
        return reply(
            413,
            json!({"error": format!("a proposal is at most {MAX_BODY_BYTES} bytes")}),
        );
    }
    let body: ProposeBody = match serde_json::from_str(body) {
        Ok(b) => b,
        Err(e) => return reply(400, json!({"error": format!("bad body: {e}")})),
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
    match proposals().propose(by, &body.tools, &body.reason, &state.agent_tools) {
        Ok(id) => reply(202, json!({"id": id, "state": "waiting"})),
        Err(Refusal::Bad(e)) => reply(400, json!({"error": e})),
        Err(Refusal::TooMany(e)) => reply(429, json!({"error": e})),
    }
}

/// `GET /agent_tool_proposals/{name}`.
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

// ---- the window's commands -----------------------------------------------------

/// The proposals waiting for the person.
#[tauri::command]
pub fn tool_proposals_waiting(window: tauri::Window) -> Result<Vec<WaitingDto>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(proposals().waiting())
}

/// The review page of proposal `id`.
#[tauri::command]
pub fn tool_proposal_open(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
) -> Result<ReviewDto, String> {
    crate::sources::main_window_only(&window)?;
    proposals().review(&id, &tools)
}

/// The person's edit of one proposed tool, from the form.
#[tauri::command]
pub fn tool_proposal_edit(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
    index: usize,
    tool: AgentTool,
) -> Result<ReviewDto, String> {
    crate::sources::main_window_only(&window)?;
    proposals().edit(&id, index, tool, &tools)
}

/// Leave one proposed tool out of the save, or take it back in.
#[tauri::command]
pub fn tool_proposal_include(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
    index: usize,
    included: bool,
) -> Result<ReviewDto, String> {
    crate::sources::main_window_only(&window)?;
    proposals().include(&id, index, included, &tools)
}

/// Save every tool of the page whose hash is `hash`. Gated: the first
/// answer is the gate's "touch required" for exactly that page, the window
/// has the person approve it, then asks again.
#[tauri::command]
pub async fn tool_proposal_save(
    window: tauri::Window,
    tools: tauri::State<'_, AgentToolsState>,
    id: String,
    hash: String,
) -> Result<Vec<SavedTool>, String> {
    crate::sources::main_window_only(&window)?;
    let tools = tools.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        proposals().save(&id, &hash, &tools, &|a| {
            crate::touch_gate::require_signed(a, &crate::touch_gate::Requester::Window, false)
                .map(|_| ())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Decline proposal `id`, with an optional note the agent reads.
#[tauri::command]
pub fn tool_proposal_decline(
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

    fn kinds(t: &AgentTool, saved: &[AgentTool]) -> Vec<CalloutKind> {
        callouts(t, saved, Some("/app/hooks.json"))
            .into_iter()
            .map(|c| c.kind)
            .collect()
    }

    /// A tool with nothing to call out: contained, in an image a saved tool
    /// uses, running a program a saved tool runs, no way out.
    fn quiet() -> AgentTool {
        let mut t = AgentTool::template(ToolType::Custom);
        t.id = 1;
        t.name = "worker".into();
        t.program = "agent".into();
        t.runtime = Runtime::Contained {
            image: "img:1".into(),
            egress: Vec::new(),
            stack_host: None,
            tls_root: None,
            tty: true,
            worktree: Default::default(),
        };
        t
    }

    #[test]
    fn a_proposed_tool_calls_out_everything_that_widens_what_it_can_do() {
        use CalloutKind::*;
        let saved = [quiet()];
        assert!(kinds(&quiet(), &saved).is_empty());
        let with = |change: &dyn Fn(&mut AgentTool)| {
            let mut t = quiet();
            change(&mut t);
            kinds(&t, &saved)
        };
        assert_eq!(with(&|t| t.program = "other".into()), [NewProgram]);
        assert_eq!(kinds(&quiet(), &[]), [NewProgram, NewProgram]);
        for flag in [
            "--dangerously-skip-permissions",
            "--permission-mode=bypassPermissions",
            "--yolo",
            "--dangerously-bypass-approvals-and-sandbox",
            "--ask-for-approval",
            "--full-auto",
            "--allow-all-tools",
            "--approval-mode",
            "sh -c 'agent --YOLO'",
            "--settings=/x.json",
            "--mcp-config",
        ] {
            assert_eq!(with(&|t| t.args = vec![flag.into()]), [Bypass], "{flag}");
        }
        assert_eq!(
            with(&|t| t.resume_argv = vec!["--yolo".into(), "{session_id}".into()]),
            [Bypass]
        );
        assert_eq!(
            with(&|t| {
                t.tool_type = ToolType::Codex;
                t.args = vec!["-a".into(), "never".into()];
            }),
            [Bypass]
        );
        let env = |name: &str, value: &str| {
            with(&|t| {
                t.env.insert(name.into(), value.into());
            })
        };
        assert!(env("AGENT_PERMISSION", "allow").contains(&Bypass));
        assert!(env("DB_PASSWORD", "hunter2hunter2").contains(&Secret));
        assert!(env("NODE_OPTIONS", "--require /x.js").contains(&Environment));
        assert!(env("LANG", "C").is_empty());
        assert_eq!(with(&|t| t.agent_args_any = true), [AgentArgs]);
        assert_eq!(
            with(&|t| t.agent_args_allowed = vec!["--x".into()]),
            [AgentArgs]
        );
        assert_eq!(with(&|t| t.runtime = Runtime::Host), [Outside]);
        assert_eq!(
            with(&|t| {
                t.runtime = Runtime::Host;
                t.run_as = Some("agents".into());
            }),
            [Outside]
        );
        assert_eq!(
            with(&|t| {
                if let Runtime::Contained { egress, .. } = &mut t.runtime {
                    egress.push("api.example.com".into());
                }
            }),
            [Network]
        );
        assert!(with(&|t| t.instructions = "You review.\n\tIn detail.\n".into()).is_empty());
        assert_eq!(
            with(&|t| t.instructions = "You review\u{202e}.".into()),
            [Hidden]
        );
        assert_eq!(with(&|t| t.args = vec!["a\nb".into()]), [Hidden]);
        assert_eq!(with(&|t| t.name = "w\u{43e}rker".into()), [Hidden]);
    }

    /// The app's own session hook is not the agent's doing; another file is.
    #[test]
    fn only_the_apps_own_settings_file_goes_without_a_callout() {
        let mut t = quiet();
        t.args = vec!["--settings".into(), "/app/hooks.json".into()];
        assert!(kinds(&t, &[quiet()]).is_empty());
        t.args[1] = "/tmp/hooks.json".into();
        assert_eq!(kinds(&t, &[quiet()]), [CalloutKind::Bypass]);
    }

    #[test]
    fn a_change_shows_each_stored_value_beside_the_new_one() {
        let base = quiet();
        let mut t = base.clone();
        t.args = vec!["--x".into()];
        t.runtime = Runtime::Host;
        let f = fields(&t, Some(&base));
        let of = |key: &str| f.iter().find(|x| x.key == key).unwrap();
        assert_eq!(of("args").value, ["--x"]);
        assert_eq!(of("args").before, Some(vec![]));
        // What only the stored tool has is still shown.
        assert!(of("image").value.is_empty());
        assert_eq!(of("image").before, Some(vec!["img:1".to_owned()]));
        assert!(fields(&t, None).iter().all(|x| x.before.is_none()));
    }

    #[test]
    fn a_definition_with_a_field_the_app_does_not_know_is_refused() {
        let ok = json!({"name": "a", "program": "b"});
        assert_eq!(tool_of(&ok, &[]).unwrap().program, "b");
        for bad in [
            json!({"name": "a"}),
            json!({"program": "b"}),
            json!({"name": "a", "program": "b", "extra": 1}),
            json!({"name": "a", "program": "b", "hooks_opt_out": true}),
            json!({"name": "a", "program": "b", "runtime": {"kind": "host", "mount": "/"}}),
            json!({"name": "a", "program": "b", "session_capture": {"kind": "none", "x": 1}}),
            json!({"name": "a", "program": "b", "args": "one string"}),
            json!({"name": "a", "program": "b", "id": 7}),
            json!({"name": "x".repeat(MAX_NAME_CHARS + 1), "program": "b"}),
            json!("a"),
        ] {
            assert!(tool_of(&bad, &[]).is_err(), "{bad}");
        }
        // A change keeps every field it does not name.
        let mut stored = quiet();
        stored.env.insert("A".into(), "1".into());
        let t = tool_of(
            &json!({"id": 1, "program": "c"}),
            std::slice::from_ref(&stored),
        )
        .unwrap();
        stored.program = "c".into();
        assert_eq!(t, stored);
    }
}
