//! The actions a source attaches to its data (`actions?: Action[]` on an
//! item, a component, an attention item, a section, a banner, a panel or
//! the payload itself), parsed out of the cached JSON and judged before a
//! view may draw a button for them.
//!
//! Five kinds, and the app enforces what each may do:
//! - `agent`: launch an agent tool in a folder with a prompt — the tool is
//!   resolved by NAME against the configured tools, the folder must pass
//!   the cwd roots, env names must be plain identifiers, and the prompt is
//!   shown to the user before the first run;
//! - `terminal`: a shell or an argv in a folder, same folder and env rules;
//! - `endpoint`: a POST back to the source; one that `mutates` without a
//!   `confirm` text is not rendered at all (and logged once per source).
//!   It may carry `inputs` ([`EndpointInput`]: a choice, several choices,
//!   free text or a number) that the confirm dialog asks for; their values
//!   are checked here against what was declared ([`check_input_values`])
//!   and merged into `params` before the call. One that carries
//!   `disabled: "<reason>"` is drawn disabled with the reason and refused
//!   when called (the source is still working something out);
//! - `link`: opens `https://` on a trusted host, or plain `http://` when that
//!   trusted host is this machine (`links.rs`);
//! - `panel`: a drill-in page fetched from a path the payload named.
//!
//! Nothing here performs an action. [`action_verdict`] answers "may the
//! button be enabled, and if not, why" as data; the runner in `sources.rs`
//! applies the same rules again before acting.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use crate::agent_tools::AgentTool;
use crate::roots::{check_cwd, Root, RootsVerdict};

use super::links::source_link_shape_check;
use super::manifest::validate_endpoint_path;

/// Whether an endpoint action wants a note from the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteRule {
    Optional,
    Required,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SourceAction {
    Agent {
        id: String,
        label: String,
        cwd: String,
        prompt: String,
        /// Agent tool NAME; absent = the first enabled tool.
        tool: Option<String>,
        title: Option<String>,
        env: BTreeMap<String, String>,
    },
    Terminal {
        id: String,
        label: String,
        cwd: String,
        /// argv, never a shell string; empty = the default shell.
        command: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Endpoint {
        id: String,
        label: String,
        mutates: bool,
        confirm: Option<String>,
        params: Option<Value>,
        note: Option<NoteRule>,
        /// What the confirm dialog asks for, in order.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        inputs: Vec<EndpointInput>,
        /// Why the source offers it but will not take it now; the button's
        /// tooltip, and a call is refused before anything is sent.
        #[serde(skip_serializing_if = "Option::is_none")]
        disabled: Option<String>,
        /// The source writes the confirm when it is clicked, from the row
        /// as it is then (see [`Preview`]): the dialog shows that question
        /// and its inputs, and the call cannot be made without it.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        preview: bool,
    },
    Link {
        id: String,
        label: String,
        url: String,
    },
    Panel {
        id: String,
        label: String,
        endpoint: String,
    },
}

impl SourceAction {
    pub fn id(&self) -> &str {
        match self {
            SourceAction::Agent { id, .. }
            | SourceAction::Terminal { id, .. }
            | SourceAction::Endpoint { id, .. }
            | SourceAction::Link { id, .. }
            | SourceAction::Panel { id, .. } => id,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            SourceAction::Agent { label, .. }
            | SourceAction::Terminal { label, .. }
            | SourceAction::Endpoint { label, .. }
            | SourceAction::Link { label, .. }
            | SourceAction::Panel { label, .. } => label,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            SourceAction::Agent { .. } => "agent",
            SourceAction::Terminal { .. } => "terminal",
            SourceAction::Endpoint { .. } => "endpoint",
            SourceAction::Link { .. } => "link",
            SourceAction::Panel { .. } => "panel",
        }
    }

    /// An `endpoint` that changes something but carries no confirm text.
    /// Such an action is never rendered: the user would have nothing to
    /// accept, and `confirmed: true` is only ever set by the dialog.
    pub fn is_unconfirmable_mutation(&self) -> bool {
        matches!(
            self,
            SourceAction::Endpoint {
                mutates: true,
                confirm: None,
                ..
            }
        )
    }
}

/// What kind of value an endpoint input takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind {
    /// One of `options`.
    Choice,
    /// Any number of `options`, each at most once.
    Multi,
    /// One line of free text, at most `max` characters.
    Text,
    /// A number, at most `max` when one is declared.
    Number,
}

/// One option of a `choice` / `multi` input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InputOption {
    pub value: String,
    pub label: String,
}

/// One input an endpoint action asks for in its confirm dialog. Its value
/// goes into the call's `params` under `name` (overriding a fixed param of
/// that name).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointInput {
    pub name: String,
    pub label: String,
    pub kind: InputKind,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<InputOption>,
    pub required: bool,
    /// What the dialog starts with; already checked against the kind.
    pub default: Option<Value>,
    /// `text`: the most characters (default [`TEXT_INPUT_MAX`]); `number`:
    /// the largest value. `None` on the others.
    pub max: Option<serde_json::Number>,
}

/// Free text is capped here when the input declares no `max`.
pub const TEXT_INPUT_MAX: u64 = 200;
/// The most a `text` input may declare as its `max`.
pub const TEXT_INPUT_MAX_CEILING: u64 = 10_000;
/// Inputs per action, and options per input: a dialog, not a database.
pub const INPUTS_MAX: usize = 20;
pub const OPTIONS_MAX: usize = 200;
/// The longest input name (it becomes a `params` key).
pub const INPUT_NAME_MAX: usize = 100;

fn valid_input_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= INPUT_NAME_MAX
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-'))
}

fn parse_inputs(obj: &serde_json::Map<String, Value>) -> Result<Vec<EndpointInput>, String> {
    let list = match obj.get("inputs") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err("`inputs` must be a list".into()),
    };
    if list.len() > INPUTS_MAX {
        return Err(format!(
            "`inputs` holds {} entries; at most {INPUTS_MAX}",
            list.len()
        ));
    }
    let mut out: Vec<EndpointInput> = Vec::new();
    for (i, raw) in list.iter().enumerate() {
        let at = |why: String| format!("inputs[{i}]: {why}");
        let o = raw
            .as_object()
            .ok_or_else(|| at("must be an object".into()))?;
        let name = o
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !valid_input_name(&name) {
            return Err(at(format!(
                "`name` must be 1–{INPUT_NAME_MAX} of [A-Za-z0-9._:/-]"
            )));
        }
        if out.iter().any(|x| x.name == name) {
            return Err(at(format!("the name `{name}` is used twice")));
        }
        let label = text(o, "label").map_err(at)?;
        let kind = match o.get("kind").and_then(Value::as_str) {
            Some("choice") => InputKind::Choice,
            Some("multi") => InputKind::Multi,
            Some("text") => InputKind::Text,
            Some("number") => InputKind::Number,
            _ => return Err(at("`kind` must be choice, multi, text or number".into())),
        };
        let choices = matches!(kind, InputKind::Choice | InputKind::Multi);
        let options = match o.get("options") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(opts)) => {
                if !choices {
                    return Err(at("`options` belong to choice and multi inputs only".into()));
                }
                if opts.len() > OPTIONS_MAX {
                    return Err(at(format!("at most {OPTIONS_MAX} options")));
                }
                let mut parsed: Vec<InputOption> = Vec::new();
                for opt in opts {
                    let value = opt
                        .get("value")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty() && !v.chars().any(char::is_control));
                    let label = opt
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|l| !l.is_empty());
                    let (Some(value), Some(label)) = (value, label) else {
                        return Err(at("every option needs a `value` and a `label`".into()));
                    };
                    if parsed.iter().any(|p| p.value == value) {
                        return Err(at(format!("the option `{value}` is listed twice")));
                    }
                    parsed.push(InputOption {
                        value: value.to_owned(),
                        label: label.to_owned(),
                    });
                }
                parsed
            }
            Some(_) => return Err(at("`options` must be a list".into())),
        };
        if choices && options.is_empty() {
            return Err(at("a choice or multi input needs `options`".into()));
        }
        let required = match o.get("required") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(at("`required` must be a boolean".into())),
        };
        let max = match (kind, o.get("max")) {
            (_, None | Some(Value::Null)) => None,
            (InputKind::Text, Some(v)) => match v.as_u64() {
                Some(n) if (1..=TEXT_INPUT_MAX_CEILING).contains(&n) => Some(serde_json::Number::from(n)),
                _ => return Err(at(format!("`max` of a text input must be a whole number from 1 to {TEXT_INPUT_MAX_CEILING}"))),
            },
            (InputKind::Number, Some(Value::Number(n))) => Some(n.clone()),
            (InputKind::Number, Some(_)) => return Err(at("`max` of a number input must be a number".into())),
            (_, Some(_)) => return Err(at("`max` belongs to text and number inputs only".into())),
        };
        let mut input = EndpointInput {
            name,
            label,
            kind,
            options,
            required,
            default: None,
            max,
        };
        if let Some(d) = o.get("default").filter(|d| !d.is_null()) {
            check_input_value(&input, d)
                .map_err(|why| at(format!("its `default` is unusable: {why}")))?;
            input.default = Some(d.clone());
        }
        out.push(input);
    }
    Ok(out)
}

/// Whether `value` is one `input` takes (presence is judged by the caller).
fn check_input_value(input: &EndpointInput, value: &Value) -> Result<(), String> {
    let known = |v: &str| input.options.iter().any(|o| o.value == v);
    match input.kind {
        InputKind::Choice => match value.as_str() {
            Some(v) if known(v) => Ok(()),
            Some(v) => Err(format!("`{v}` is not one of the options")),
            None => Err("must be one of the options".into()),
        },
        InputKind::Multi => {
            let list = value.as_array().ok_or("must be a list of options")?;
            let mut seen: Vec<&str> = Vec::new();
            for v in list {
                let v = v.as_str().ok_or("must be a list of options")?;
                if !known(v) {
                    return Err(format!("`{v}` is not one of the options"));
                }
                if seen.contains(&v) {
                    return Err(format!("`{v}` is chosen twice"));
                }
                seen.push(v);
            }
            Ok(())
        }
        InputKind::Text => {
            let v = value.as_str().ok_or("must be text")?;
            let cap = input
                .max
                .as_ref()
                .and_then(serde_json::Number::as_u64)
                .unwrap_or(TEXT_INPUT_MAX);
            if v.chars().count() as u64 > cap {
                return Err(format!("is longer than {cap} characters"));
            }
            if v.chars().any(char::is_control) {
                return Err("must be one line of printable text".into());
            }
            Ok(())
        }
        InputKind::Number => {
            let n = value
                .as_f64()
                .filter(|n| n.is_finite())
                .ok_or("must be a number")?;
            match &input.max {
                Some(max) if max.as_f64().is_some_and(|m| n > m) => {
                    Err(format!("must be at most {max}"))
                }
                _ => Ok(()),
            }
        }
    }
}

/// Check the values the dialog sent for `inputs` (`null` = none) and merge
/// them into `params`: each input's value under its name, replacing a fixed
/// param of that name. A name nothing declared, a missing required value,
/// or a value its input does not take refuses the call before it is made.
/// An input left empty (null, blank text, nothing chosen) is left out.
pub fn check_input_values(
    inputs: &[EndpointInput],
    values: Option<&Value>,
    params: Option<Value>,
) -> Result<Option<Value>, String> {
    let empty = serde_json::Map::new();
    let given = match values {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(map)) => map,
        Some(_) => return Err("the input values must be an object".into()),
    };
    if let Some(unknown) = given.keys().find(|k| !inputs.iter().any(|i| &i.name == *k)) {
        return Err(format!("the action asks for no input `{unknown}`"));
    }
    let mut merged = match params {
        Some(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    for input in inputs {
        let value = given.get(&input.name).filter(|v| match v {
            Value::Null => false,
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(a) => !a.is_empty(),
            _ => true,
        });
        let Some(value) = value else {
            if input.required {
                return Err(format!("{} is required", input.label));
            }
            continue;
        };
        check_input_value(input, value).map_err(|why| format!("{} {why}", input.label))?;
        let value = match value {
            Value::String(s) => Value::String(s.trim().to_owned()),
            other => other.clone(),
        };
        merged.insert(input.name.clone(), value);
    }
    if merged.is_empty() && values.is_none() {
        return Ok(None);
    }
    Ok(Some(Value::Object(merged)))
}

/// Env names a source may set on a launched agent or terminal:
/// `[A-Z_][A-Z0-9_]*`. Anything else (lowercase, `=`, spaces, an empty
/// name) is refused with the offending name.
pub fn validate_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    for name in env.keys() {
        // A source's own address and token are never handed on: no pane,
        // job or agent a source starts gets them from the app.
        if stack_core::child_env::SCRUBBED.contains(&name.as_str()) {
            return Err(format!("env name `{name}` is reserved"));
        }
        let mut chars = name.chars();
        let head_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_uppercase() || c == '_');
        if !head_ok || !chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
            return Err(format!(
                "env name `{name}` is not of the form [A-Z_][A-Z0-9_]*"
            ));
        }
    }
    Ok(())
}

fn text(obj: &serde_json::Map<String, Value>, key: &str) -> Result<String, String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("`{key}` must be a non-empty string"))
}

fn optional_text(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        Some(_) => Err(format!("`{key}` must be a string")),
    }
}

/// The longest `disabled` reason kept, in characters.
pub const DISABLED_REASON_MAX: usize = 200;

/// An endpoint's `disabled` reason: a string, control characters dropped,
/// trimmed, at most [`DISABLED_REASON_MAX`] characters; empty means not
/// disabled.
fn disabled_reason(obj: &serde_json::Map<String, Value>) -> Result<Option<String>, String> {
    match obj.get("disabled") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let clean: String = s.chars().filter(|c| !c.is_control()).collect();
            let clean: String = clean.trim().chars().take(DISABLED_REASON_MAX).collect();
            let clean = clean.trim_end().to_owned();
            Ok(Some(clean).filter(|s| !s.is_empty()))
        }
        Some(_) => Err("`disabled` must be a string (the reason)".into()),
    }
}

fn env_of(obj: &serde_json::Map<String, Value>) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    match obj.get("env") {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            for (k, v) in map {
                let value = v
                    .as_str()
                    .ok_or_else(|| format!("env `{k}` must be a string"))?;
                env.insert(k.clone(), value.to_owned());
            }
        }
        Some(_) => return Err("`env` must be an object of strings".into()),
    }
    validate_env(&env)?;
    check_env_values(&env)?;
    Ok(env)
}

/// Refuse an env value that holds a control character (a line break
/// included) or a character that does not show as itself
/// ([`stack_core::glyphs::INVISIBLE`]). A launch is approved by reading its
/// env as `NAME=value` lines; a line break would push the rest of a value
/// out of that line and a bidi or tag character would make it read as
/// something other than what the program receives.
pub fn check_env_values(env: &BTreeMap<String, String>) -> Result<(), String> {
    for (name, value) in env {
        if let Some(c) = stack_core::glyphs::first_hidden(value, &[]) {
            return Err(format!(
                "env `{name}` holds U+{:04X}, a character that does not show as itself; env values must be one line of visible text",
                c as u32
            ));
        }
    }
    Ok(())
}

/// Parse one `Action` object. The error names the field, for the log.
pub fn parse_action(value: &Value) -> Result<SourceAction, String> {
    let obj = value.as_object().ok_or("an action must be an object")?;
    let kind = text(obj, "kind")?;
    let id = text(obj, "id")?;
    let label = text(obj, "label")?;
    match kind.as_str() {
        "agent" => Ok(SourceAction::Agent {
            id,
            label,
            cwd: text(obj, "cwd")?,
            prompt: {
                let prompt = text(obj, "prompt")?;
                reject_hidden("`prompt`", &prompt)?;
                prompt
            },
            tool: optional_text(obj, "tool")?,
            title: optional_text(obj, "title")?,
            env: env_of(obj)?,
        }),
        "terminal" => {
            let command = match obj.get("command") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(words)) => words
                    .iter()
                    .map(|w| {
                        w.as_str()
                            .map(str::to_owned)
                            .ok_or_else(|| "`command` must be a list of strings".to_owned())
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                Some(_) => {
                    return Err(
                        "`command` must be a list of strings (argv), never a shell line".into(),
                    )
                }
            };
            Ok(SourceAction::Terminal {
                id,
                label,
                cwd: text(obj, "cwd")?,
                command,
                env: env_of(obj)?,
            })
        }
        "endpoint" => {
            let mutates = obj
                .get("mutates")
                .and_then(Value::as_bool)
                .ok_or("`mutates` must be a boolean")?;
            let note = match obj.get("note") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if s == "optional" => Some(NoteRule::Optional),
                Some(Value::String(s)) if s == "required" => Some(NoteRule::Required),
                Some(_) => return Err("`note` must be \"optional\" or \"required\"".into()),
            };
            let params = match obj.get("params") {
                None | Some(Value::Null) => None,
                Some(p @ Value::Object(_)) => Some(p.clone()),
                Some(_) => return Err("`params` must be an object".into()),
            };
            let preview = match obj.get("preview") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("`preview` must be a boolean".into()),
            };
            Ok(SourceAction::Endpoint {
                id,
                label,
                mutates,
                confirm: optional_text(obj, "confirm")?,
                params,
                note,
                inputs: parse_inputs(obj)?,
                disabled: disabled_reason(obj)?,
                preview,
            })
        }
        "link" => Ok(SourceAction::Link {
            id,
            label,
            url: text(obj, "url")?,
        }),
        "panel" => Ok(SourceAction::Panel {
            id,
            label,
            endpoint: text(obj, "endpoint")?,
        }),
        other => Err(format!("unknown action kind `{other}`")),
    }
}

/// The longest question a preview may ask, in characters.
pub const PREVIEW_CONFIRM_MAX: usize = 4000;
/// The most a preview's fixed params may hold, serialized.
pub const PREVIEW_PARAMS_MAX: usize = 16 * 1024;

/// What a source answers to a `preview: true` call of an endpoint action
/// that declares `preview`: the question the dialog asks now (several lines
/// allowed), the params the confirmed call carries (a plan fingerprint),
/// and the inputs the dialog asks for, read like declared ones.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Preview {
    pub confirm: String,
    #[serde(skip)]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<EndpointInput>,
}

/// Read a preview answer. The question is held to what a prompt is held
/// to: line breaks only, nothing that does not show as itself, so what the
/// person reads is what the source wrote.
pub fn parse_preview_reply(reply: &Value) -> Result<Preview, String> {
    let obj = reply
        .as_object()
        .ok_or("the preview answer is not an object")?;
    let confirm = text(obj, "confirm")?;
    if confirm.chars().count() > PREVIEW_CONFIRM_MAX {
        return Err(format!(
            "the preview's `confirm` is longer than {PREVIEW_CONFIRM_MAX} characters"
        ));
    }
    reject_hidden("the preview's `confirm`", &confirm)?;
    let params = match obj.get("params") {
        None | Some(Value::Null) => None,
        Some(p @ Value::Object(_)) => {
            if p.to_string().len() > PREVIEW_PARAMS_MAX {
                return Err("the preview's `params` are too large".into());
            }
            Some(p.clone())
        }
        Some(_) => return Err("the preview's `params` must be an object".into()),
    };
    Ok(Preview {
        confirm,
        params,
        inputs: parse_inputs(obj)?,
    })
}

/// `action` as the preview made it: its question, its inputs, and its
/// params with the preview's on top. Only an endpoint that declares
/// `preview` takes one; the result no longer asks for one.
pub fn apply_preview(action: SourceAction, p: &Preview) -> Result<SourceAction, String> {
    match action {
        SourceAction::Endpoint {
            id,
            label,
            mutates,
            params,
            note,
            disabled,
            preview: true,
            ..
        } => {
            let mut merged = match params {
                Some(Value::Object(map)) => map,
                _ => serde_json::Map::new(),
            };
            if let Some(Value::Object(extra)) = &p.params {
                for (k, v) in extra {
                    merged.insert(k.clone(), v.clone());
                }
            }
            Ok(SourceAction::Endpoint {
                id,
                label,
                mutates,
                confirm: Some(p.confirm.clone()),
                params: (!merged.is_empty()).then_some(Value::Object(merged)),
                note,
                inputs: p.inputs.clone(),
                disabled,
                preview: false,
            })
        }
        other => Err(format!("`{}` takes no preview", other.id())),
    }
}

/// Whether an action can only run with the confirm its source writes when
/// it is clicked.
pub fn needs_preview(action: &SourceAction) -> bool {
    matches!(action, SourceAction::Endpoint { preview: true, .. })
}

/// The most pull requests a Work call carries in `target.prs`.
pub const JOINED_PRS_MAX: usize = 50;

/// The pull requests of `prs_payloads` (the trusted sources' PRs views)
/// that belong to the work item `owner_row` (keyed `key`), by the rules the
/// Work view joins them with: the row's `prs` name it; one of the row's
/// `branches` is its source branch on the same forge and repo
/// (`refs/heads/` ignored); or, while `key_in_branch` (the owner source's
/// key matching is on), the key is a whole word in its source branch or
/// title. Each comes back with what a source acting on the item needs: its
/// forge, repo, number, source branch, state and when it last moved.
pub fn joined_prs<'a>(
    owner_row: &Value,
    key: &str,
    key_in_branch: bool,
    prs_payloads: impl IntoIterator<Item = &'a Value>,
) -> Vec<Value> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let num = |v: &Value| match v.get("number") {
        Some(Value::String(n)) => Some(n.trim_start_matches(['#', '!']).to_owned()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    let bare = |b: &str| b.strip_prefix("refs/heads/").unwrap_or(b).to_owned();
    let same = |a: &Option<String>, b: &Option<String>| match (a, b) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    let linked: Vec<(Option<String>, Option<String>, Option<String>)> = owner_row
        .get("prs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|p| (s(p, "forge"), s(p, "repo"), num(p)))
        .collect();
    let branches: Vec<(Option<String>, Option<String>, String)> = owner_row
        .get("branches")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| Some((s(b, "forge"), s(b, "repo"), bare(&s(b, "branch")?))))
        .collect();
    let whole_word = |text: &str| -> bool {
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric());
        text.match_indices(key).any(|(at, _)| {
            !word(text[..at].chars().next_back()) && !word(text[at + key.len()..].chars().next())
        })
    };
    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<(String, String, String)> = Vec::new();
    for payload in prs_payloads {
        for pr in payload
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (forge, repo, number) = (s(pr, "forge"), s(pr, "repo"), num(pr));
            let (Some(f), Some(r), Some(n)) = (&forge, &repo, &number) else {
                continue;
            };
            let id = (f.to_ascii_lowercase(), r.to_ascii_lowercase(), n.clone());
            if seen.contains(&id) {
                continue;
            }
            let branch = s(pr, "sourceBranch").map(|b| bare(&b));
            let joins = linked
                .iter()
                .any(|(lf, lr, ln)| same(lf, &forge) && same(lr, &repo) && ln == &number)
                || branches.iter().any(|(bf, br, b)| {
                    same(bf, &forge) && same(br, &repo) && Some(b) == branch.as_ref()
                })
                || (key_in_branch
                    && !key.is_empty()
                    && (branch.as_deref().is_some_and(whole_word)
                        || s(pr, "title").as_deref().is_some_and(whole_word)));
            if !joins {
                continue;
            }
            seen.push(id);
            let mut entry = serde_json::Map::new();
            for k in [
                "forge",
                "repo",
                "number",
                "sourceBranch",
                "state",
                "lastTouchedUtc",
                "created",
            ] {
                if let Some(v) = pr.get(k).filter(|v| v.is_string() || v.is_number()) {
                    entry.insert(k.to_owned(), v.clone());
                }
            }
            out.push(Value::Object(entry));
            if out.len() >= JOINED_PRS_MAX {
                return out;
            }
        }
    }
    out
}

/// One action found in a payload, with the key of the OUTERMOST keyed
/// object it sits under: the work item's `key`, a component's or
/// attention item's `id`, a pull request's `forge:repo:number`. `None`
/// for the payload's own actions (a panel's, a response's), and for the
/// actions of the payload's own banners and sections: a banner or section
/// is part of whatever holds it, never an item of its own (see
/// [`PART_LISTS`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FoundAction {
    pub key: Option<String>,
    pub action: SourceAction,
    /// Where it was: `items[2].sections[0].actions[1]`, for the log.
    pub path: String,
}

/// Every action anywhere in `value`. Unparseable entries are skipped and
/// reported in the second list (path + reason), so a source's one broken
/// action does not hide its others.
pub fn actions_in(value: &Value) -> (Vec<FoundAction>, Vec<(String, String)>) {
    let mut found = Vec::new();
    let mut broken = Vec::new();
    walk(value, None, "", &mut found, &mut broken);
    (found, broken)
}

/// The key an item's actions are addressed by: its `key` or `id`. A pull
/// request has neither, and its number repeats across repositories (two
/// repos of one source both have a `#12`), so it is keyed by its whole
/// identity, `forge:repo:number`, which is also what a view dedupes it by.
/// A bare `number` is the last resort. A work entry that adds to another
/// source's item and names no key of its own is that item's (`ref.key`).
fn item_key(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let text = |k: &str| obj.get(k).and_then(Value::as_str);
    if let Some(k) = text("key").or_else(|| text("id")) {
        return Some(k.to_owned());
    }
    if let Some(k) = obj
        .get("ref")
        .and_then(|r| r.get("key"))
        .and_then(Value::as_str)
    {
        return Some(k.to_owned());
    }
    if let (Some(forge), Some(repo), Some(number)) = (text("forge"), text("repo"), text("number")) {
        return Some(pr_key(forge, repo, number));
    }
    text("number").map(str::to_owned)
}

/// The action key of a pull request: `forge:repo:number`, the fields as
/// the source sent them.
pub fn pr_key(forge: &str, repo: &str, number: &str) -> String {
    format!("{forge}:{repo}:{number}")
}

/// Lists whose entries are parts of their holder, not items: their `id`
/// names the part (for fold state), so it must not become an action key.
/// A view's banner is addressed as the view itself, a work item's section
/// as that item, a panel's section as the panel.
pub const PART_LISTS: [&str; 3] = ["banners", "sections", "facts"];

fn walk(
    value: &Value,
    key: Option<&str>,
    path: &str,
    found: &mut Vec<FoundAction>,
    broken: &mut Vec<(String, String)>,
) {
    walk_in(value, key, path, false, found, broken);
}

/// `part`: `value` sits in one of the [`PART_LISTS`], so it cannot own a key.
fn walk_in(
    value: &Value,
    key: Option<&str>,
    path: &str,
    part: bool,
    found: &mut Vec<FoundAction>,
    broken: &mut Vec<(String, String)>,
) {
    match value {
        Value::Object(obj) => {
            // The outermost keyed object on the path owns what is below it.
            let own_key = key.map(str::to_owned).or_else(|| {
                if path.is_empty() || part {
                    None
                } else {
                    item_key(obj)
                }
            });
            for (k, v) in obj {
                let child_path = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                if k == "actions" {
                    if let Value::Array(list) = v {
                        for (i, raw) in list.iter().enumerate() {
                            let at = format!("{child_path}[{i}]");
                            match parse_action(raw) {
                                Ok(action) => found.push(FoundAction {
                                    key: own_key.clone(),
                                    action,
                                    path: at,
                                }),
                                Err(why) => broken.push((at, why)),
                            }
                        }
                    } else {
                        broken.push((child_path, "`actions` must be a list".into()));
                    }
                    continue;
                }
                walk_in(
                    v,
                    own_key.as_deref(),
                    &child_path,
                    PART_LISTS.contains(&k.as_str()),
                    found,
                    broken,
                );
            }
        }
        Value::Array(list) => {
            for (i, v) in list.iter().enumerate() {
                walk_in(v, key, &format!("{path}[{i}]"), part, found, broken);
            }
        }
        _ => {}
    }
}

/// The actions under `key` (`None` = the payload's own).
pub fn actions_for(value: &Value, key: Option<&str>) -> Vec<FoundAction> {
    actions_in(value)
        .0
        .into_iter()
        .filter(|f| f.key.as_deref() == key)
        .collect()
}

/// The action `action_id` under `key`, if the payload has one.
pub fn find_action(value: &Value, key: Option<&str>, action_id: &str) -> Option<FoundAction> {
    actions_for(value, key)
        .into_iter()
        .find(|f| f.action.id() == action_id)
}

/// Where a work entry that adds to another source's item points:
/// `ref: {source, key}`, the owning source's manifest id and the item's key
/// there. `None` for an entry the source owns itself.
pub fn overlay_ref(item: &Value) -> Option<(&str, &str)> {
    let r = item.get("ref")?;
    let source = r.get("source")?.as_str().filter(|s| !s.trim().is_empty())?;
    let key = r.get("key")?.as_str().filter(|s| !s.trim().is_empty())?;
    Some((source, key))
}

/// The entries of a list payload.
fn items(payload: &Value) -> &[Value] {
    payload
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// The first `items` entry of a work payload addressed by `key` (the key
/// its actions are filed under, see [`actions_in`]).
pub fn work_entry<'a>(payload: &'a Value, key: &str) -> Option<&'a Value> {
    items(payload)
        .iter()
        .find(|item| item.as_object().and_then(item_key).as_deref() == Some(key))
}

/// The row a source owns under `key` in its `view` payload, exactly as it
/// sent it: a work item that adds to nobody else's, or the pull request
/// whose `forge:repo:number` is `key`.
pub fn owned_row<'a>(payload: &'a Value, view: &str, key: &str) -> Option<&'a Value> {
    items(payload).iter().find(|item| {
        let Some(obj) = item.as_object() else { return false };
        match view {
            "work" => overlay_ref(item).is_none() && obj.get("key").and_then(Value::as_str) == Some(key),
            "prs" => {
                let text = |k: &str| obj.get(k).and_then(Value::as_str);
                matches!((text("forge"), text("repo"), text("number")), (Some(f), Some(r), Some(n)) if pr_key(f, r, n) == key)
            }
            _ => false,
        }
    })
}

/// Whether a work payload carries an entry adding to `key` of the source
/// whose manifest id is `owner`.
pub fn has_overlay(payload: &Value, owner: &str, key: &str) -> bool {
    items(payload)
        .iter()
        .any(|item| overlay_ref(item) == Some((owner, key)))
}

/// How much of a row's title a filled-in confirm text carries.
pub const CONFIRM_TITLE_MAX: usize = 80;

/// A title as one line (control characters and runs of whitespace become
/// one space), cut to `max` characters with a trailing `…` when longer.
pub fn one_line_title(title: &str, max: usize) -> String {
    let flat = title
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// An item action's confirm text with `{key}`, `{title}` and `{source}`
/// filled from the row it runs on, in one pass: text a placeholder brings
/// in is never read again, so a title cannot smuggle in another
/// placeholder. The title is one line of at most [`CONFIRM_TITLE_MAX`]
/// characters; an item without one reads "(no title)".
pub fn fill_confirm(template: &str, key: &str, title: Option<&str>, source: &str) -> String {
    let title = title
        .map(|t| one_line_title(t, CONFIRM_TITLE_MAX))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "(no title)".to_owned());
    let mut out = String::with_capacity(template.len() + title.len());
    let mut rest = template;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let filled = [
            ("{key}", key),
            ("{title}", title.as_str()),
            ("{source}", source),
        ]
        .into_iter()
        .find(|(slot, _)| tail.starts_with(slot));
        match filled {
            Some((slot, value)) => {
                out.push_str(value);
                rest = &tail[slot.len()..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// What the verdict judges against: the configured agent tools, the cwd
/// roots in force, and the source's trusted link hosts.
pub struct VerdictContext<'a> {
    pub tools: &'a [AgentTool],
    pub roots: &'a [Root],
    pub link_hosts: &'a [String],
    /// The hosts on the person's network plain-http links may open on.
    pub lan: super::links::LanAllowed<'a>,
}

/// The judgement on one action, as the button needs it: enabled or not,
/// the reason when not, and what the runner resolved (so the dialog can
/// show the real tool and folder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionVerdict {
    pub enabled: bool,
    /// Why the button is disabled; shown as its tooltip.
    pub reason: Option<String>,
    /// Not drawn at all (a mutating endpoint without a confirm).
    pub hidden: bool,
    /// The resolved working directory of an agent / terminal action.
    pub cwd: Option<PathBuf>,
    /// The resolved agent tool `(id, name)` of an agent action.
    pub tool: Option<(u32, String)>,
}

impl ActionVerdict {
    fn ok() -> Self {
        Self {
            enabled: true,
            reason: None,
            hidden: false,
            cwd: None,
            tool: None,
        }
    }

    fn disabled(reason: String) -> Self {
        Self {
            enabled: false,
            reason: Some(reason),
            hidden: false,
            cwd: None,
            tool: None,
        }
    }
}

/// Refuse text an agent would receive differently from how a prompt shows
/// it: a control character other than `\n` ([`reject_controls`]), or a
/// character that draws as nothing ([`stack_core::glyphs::INVISIBLE`]: bidi
/// overrides, zero-width joiners, tag characters, fillers, variation
/// selectors). Those last ones are refused, not merely shown, because an
/// agent reads them as text: a run of tag characters is a whole sentence
/// nobody approved.
pub fn reject_hidden(what: &str, text: &str) -> Result<(), String> {
    reject_controls(what, text)?;
    match stack_core::glyphs::first_hidden(text, &['\n']) {
        Some(c) => Err(format!(
            "{what} contains U+{:04X}, a character that does not show as itself",
            c as u32
        )),
        None => Ok(()),
    }
}

/// Refuse text that carries a C0 or C1 control character other than `\n`.
///
/// A prompt is handed to an agent that may receive it as typed input, where
/// an ESC starts a terminal sequence and a CR submits early; text that is
/// shown for approval must also be the text that is delivered, so nothing
/// invisible may ride along.
pub fn reject_controls(what: &str, text: &str) -> Result<(), String> {
    match text.chars().find(|c| c.is_control() && *c != '\n') {
        Some(c) => Err(format!(
            "{what} contains the control character U+{:04X}; only line breaks are allowed",
            c as u32
        )),
        None => Ok(()),
    }
}

/// The digest of everything an `agent` action launches with: the prompt,
/// the RESOLVED folder, the resolved tool and the env. The approval dialog
/// is keyed on it, so the same action id carrying a different prompt (a
/// source that reuses ids across rows, a title edited upstream, a payload
/// replaced while the dialog was open) asks again, and the webview hands
/// back the digest of what it displayed so the run can refuse a mismatch.
pub fn agent_launch_hash(
    prompt: &str,
    cwd: &std::path::Path,
    tool: &AgentTool,
    env: &BTreeMap<String, String>,
) -> String {
    let canonical = serde_json::json!({
        "prompt": prompt,
        "cwd": cwd.display().to_string(),
        "tool": {"id": tool.id, "name": tool.name, "program": tool.program},
        "env": env,
    });
    project_model::hash::content_hash(canonical.to_string().as_bytes())
}

/// [`agent_launch_hash`] of an `agent` action as it would run now: `None`
/// for any other kind, or when its tool or folder does not resolve (the
/// verdict refuses those anyway).
pub fn agent_action_hash(
    action: &SourceAction,
    tools: &[AgentTool],
    roots: &[Root],
) -> Option<String> {
    let SourceAction::Agent {
        cwd,
        prompt,
        tool,
        env,
        ..
    } = action
    else {
        return None;
    };
    let tool = resolve_tool(tools, tool.as_deref()).ok()?;
    let cwd = check_cwd(roots, cwd).into_result().ok()?;
    Some(agent_launch_hash(prompt, &cwd, tool, env))
}

/// The agent tool an `agent` action names: by name among the configured
/// tools, or the first enabled one when it names none. Disabled tools and
/// unknown names are errors with the fix in the text.
pub fn resolve_tool<'a>(
    tools: &'a [AgentTool],
    name: Option<&str>,
) -> Result<&'a AgentTool, String> {
    match name {
        Some(name) => {
            let tool = tools
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("no agent tool is named `{name}`; add one under Settings ▸ Agents or rename an existing one"))?;
            if !tool.enabled {
                return Err(format!("the agent tool `{}` is disabled", tool.name));
            }
            Ok(tool)
        }
        None => tools
            .iter()
            .find(|t| t.enabled)
            .ok_or_else(|| "no agent tool is enabled; add one under Settings ▸ Agents".to_owned()),
    }
}

/// Judge `action` against `ctx`.
pub fn action_verdict(action: &SourceAction, ctx: &VerdictContext<'_>) -> ActionVerdict {
    match action {
        SourceAction::Agent {
            cwd,
            tool,
            env,
            prompt,
            ..
        } => {
            if prompt.trim().is_empty() {
                return ActionVerdict::disabled("the action carries no prompt".into());
            }
            let tool = match resolve_tool(ctx.tools, tool.as_deref()) {
                Ok(t) => t,
                Err(why) => return ActionVerdict::disabled(why),
            };
            if let Err(why) = validate_env(env).and_then(|()| check_env_values(env)) {
                return ActionVerdict::disabled(why);
            }
            match check_cwd(ctx.roots, cwd) {
                RootsVerdict::Allowed { cwd, .. } => ActionVerdict {
                    cwd: Some(cwd),
                    tool: Some((tool.id, tool.name.clone())),
                    ..ActionVerdict::ok()
                },
                RootsVerdict::Denied { reason } => ActionVerdict::disabled(reason),
            }
        }
        SourceAction::Terminal {
            cwd, env, command, ..
        } => {
            if command.first().is_some_and(|w| w.trim().is_empty()) {
                return ActionVerdict::disabled("the command's program name is empty".into());
            }
            if let Err(why) = validate_env(env).and_then(|()| check_env_values(env)) {
                return ActionVerdict::disabled(why);
            }
            match check_cwd(ctx.roots, cwd) {
                RootsVerdict::Allowed { cwd, .. } => ActionVerdict {
                    cwd: Some(cwd),
                    ..ActionVerdict::ok()
                },
                RootsVerdict::Denied { reason } => ActionVerdict::disabled(reason),
            }
        }
        SourceAction::Endpoint { .. } if action.is_unconfirmable_mutation() => ActionVerdict {
            enabled: false,
            reason: Some("a mutating action without a confirm text is not offered".into()),
            hidden: true,
            cwd: None,
            tool: None,
        },
        SourceAction::Endpoint {
            disabled: Some(why),
            ..
        } => ActionVerdict::disabled(why.clone()),
        SourceAction::Endpoint { .. } => ActionVerdict::ok(),
        // Listing never waits on a name lookup; opening does the full check.
        SourceAction::Link { url, .. } => {
            match source_link_shape_check(url, ctx.link_hosts, ctx.lan) {
                Ok(_) => ActionVerdict::ok(),
                Err(why) => ActionVerdict::disabled(why),
            }
        }
        SourceAction::Panel { endpoint, .. } => match validate_endpoint_path(endpoint) {
            Ok(()) => ActionVerdict::ok(),
            Err(why) => ActionVerdict::disabled(format!("the panel's endpoint is unusable: {why}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::ToolType;
    use crate::roots::RootKind;
    use serde_json::json;

    fn tool(id: u32, name: &str, enabled: bool) -> AgentTool {
        let mut t = AgentTool::template(ToolType::Custom);
        t.id = id;
        t.name = name.into();
        t.program = "x".into();
        t.enabled = enabled;
        t
    }

    /// A prompt may hold line breaks but no other C0 or C1 control: an
    /// action whose prompt carries one does not parse at all.
    #[test]
    fn a_prompt_with_a_control_character_does_not_parse() {
        let agent = |prompt: &str| {
            parse_action(
                &json!({"kind": "agent", "id": "a", "label": "A", "cwd": "/x", "prompt": prompt}),
            )
        };
        assert!(agent("line one\nline two").is_ok());
        for bad in [
            "a\u{1b}[201~b",
            "go\rrm -rf",
            "tab\there",
            "c1\u{9b}x",
            "\u{7f}",
        ] {
            let err = agent(bad).unwrap_err();
            assert!(err.contains("control character"), "{bad:?}: {err}");
        }
    }

    /// A prompt that would reach the agent with text nobody saw (tag
    /// characters spelling a hidden instruction, a bidi override reordering
    /// a path, a zero-width joiner or filler) does not parse, and the run
    /// refuses it again; ordinary non-Latin text and emoji without a
    /// variation selector stay fine.
    #[test]
    fn a_prompt_with_an_invisible_character_does_not_parse() {
        let agent = |prompt: &str| {
            parse_action(
                &json!({"kind": "agent", "id": "a", "label": "A", "cwd": "/x", "prompt": prompt}),
            )
        };
        assert!(agent("Fix the build — 修正 🔥\nthen stop").is_ok());
        let tags: String = "rm -rf ~"
            .chars()
            .map(|c| char::from_u32(0xe0000 + c as u32).unwrap())
            .collect();
        for bad in [
            format!("Fix the build{tags}"),
            "open src/\u{202e}txt.exe".to_owned(),
            "a\u{200b}b".to_owned(),
            "a\u{2060}b".to_owned(),
            "a\u{61c}b".to_owned(),
            "a\u{ad}b".to_owned(),
            "a\u{3164}b".to_owned(),
            "a\u{fe0f}b".to_owned(),
            "a\u{e0100}b".to_owned(),
            "\u{feff}a".to_owned(),
        ] {
            let err = agent(&bad).unwrap_err();
            assert!(err.contains("does not show as itself"), "{bad:?}: {err}");
            assert!(reject_hidden("the prompt", &bad).is_err(), "{bad:?}");
        }
        assert!(reject_hidden("the prompt", "two\nlines").is_ok());
    }

    /// An env value is shown as one `NAME=value` line before a launch, so a
    /// value with a line break, a control or an invisible character is
    /// refused when the action parses and again by the verdict and the run.
    #[test]
    fn env_values_must_be_one_line_of_visible_text() {
        let env = |v: &str| -> BTreeMap<String, String> {
            [("MODE".to_string(), v.to_string())].into_iter().collect()
        };
        for ok in ["", "fast", "a b=c", "ünïcode 界", "C:\\work\\x"] {
            assert!(check_env_values(&env(ok)).is_ok(), "{ok:?}");
        }
        let tools = [tool(1, "claude", true)];
        let ctx = VerdictContext {
            tools: &tools,
            roots: &[],
            link_hosts: &[],
            lan: &|_| false,
        };
        for bad in [
            "fast\nEXTRA=1",
            "x\r",
            "tab\there",
            "\u{1b}[2K",
            "a\u{202e}b",
            "a\u{e0041}",
            "a\u{200d}b",
            "a\u{85}b",
        ] {
            let err = check_env_values(&env(bad)).unwrap_err();
            assert!(err.contains("`MODE`"), "{bad:?}: {err}");
            let action = json!({"kind": "agent", "id": "a", "label": "A", "cwd": "/x", "prompt": "p", "env": {"MODE": bad}});
            assert!(parse_action(&action).is_err(), "{bad:?}");
            let terminal = json!({"kind": "terminal", "id": "t", "label": "T", "cwd": "/x", "env": {"MODE": bad}});
            assert!(parse_action(&terminal).is_err(), "{bad:?}");
            let built = SourceAction::Agent {
                id: "a".into(),
                label: "A".into(),
                cwd: "/x".into(),
                prompt: "p".into(),
                tool: None,
                title: None,
                env: env(bad),
            };
            let v = action_verdict(&built, &ctx);
            assert!(
                !v.enabled && v.reason.as_deref().is_some_and(|r| r.contains("`MODE`")),
                "{bad:?}: {v:?}"
            );
        }
    }

    /// The launch digest moves with every part of what would run, and not
    /// with anything else.
    #[test]
    fn the_launch_digest_covers_prompt_folder_tool_and_env() {
        let t = tool(1, "claude", true);
        let env = BTreeMap::from([("A".to_owned(), "1".to_owned())]);
        let base = agent_launch_hash("p", std::path::Path::new("/w"), &t, &env);
        assert_eq!(
            base,
            agent_launch_hash("p", std::path::Path::new("/w"), &t, &env)
        );
        assert_ne!(
            base,
            agent_launch_hash("q", std::path::Path::new("/w"), &t, &env)
        );
        assert_ne!(
            base,
            agent_launch_hash("p", std::path::Path::new("/v"), &t, &env)
        );
        assert_ne!(
            base,
            agent_launch_hash(
                "p",
                std::path::Path::new("/w"),
                &tool(2, "claude", true),
                &env
            )
        );
        let other_env = BTreeMap::from([("A".to_owned(), "2".to_owned())]);
        assert_ne!(
            base,
            agent_launch_hash("p", std::path::Path::new("/w"), &t, &other_env)
        );
    }

    #[test]
    fn every_kind_parses_and_bad_shapes_name_the_field() {
        let agent = parse_action(&json!({"kind": "agent", "id": "a", "label": "Agent here", "cwd": "/srv/x", "prompt": "Fix it",
            "tool": "claude", "title": "fixer", "env": {"CHAPPA_STACK_SLOT": "1"}})).unwrap();
        assert_eq!(agent.kind(), "agent");
        assert_eq!(agent.id(), "a");
        match &agent {
            SourceAction::Agent {
                env, tool, title, ..
            } => {
                assert_eq!(env["CHAPPA_STACK_SLOT"], "1");
                assert_eq!(tool.as_deref(), Some("claude"));
                assert_eq!(title.as_deref(), Some("fixer"));
            }
            other => panic!("{other:?}"),
        }
        let term = parse_action(
            &json!({"kind": "terminal", "id": "t", "label": "Shell", "cwd": "/srv/x"}),
        )
        .unwrap();
        assert!(matches!(term, SourceAction::Terminal { ref command, .. } if command.is_empty()));
        let ep = parse_action(&json!({"kind": "endpoint", "id": "e", "label": "Approve", "mutates": true, "confirm": "Approve?", "note": "required", "params": {"to": "done"}})).unwrap();
        assert!(matches!(
            ep,
            SourceAction::Endpoint {
                note: Some(NoteRule::Required),
                mutates: true,
                ..
            }
        ));
        assert!(!ep.is_unconfirmable_mutation());
        let unsafe_ep =
            parse_action(&json!({"kind": "endpoint", "id": "u", "label": "Nuke", "mutates": true}))
                .unwrap();
        assert!(unsafe_ep.is_unconfirmable_mutation());
        assert!(matches!(
            parse_action(&json!({"kind": "link", "id": "l", "label": "Open", "url": "https://x"}))
                .unwrap(),
            SourceAction::Link { .. }
        ));
        assert!(matches!(
            parse_action(
                &json!({"kind": "panel", "id": "p", "label": "Validate", "endpoint": "/api/panel"})
            )
            .unwrap(),
            SourceAction::Panel { .. }
        ));

        let err = |v: Value| parse_action(&v).unwrap_err();
        assert!(
            err(json!({"kind": "agent", "id": "a", "label": "x", "cwd": "/y"}))
                .contains("`prompt`")
        );
        assert!(err(
            json!({"kind": "terminal", "id": "t", "label": "x", "cwd": "/y", "command": "rm -rf /"})
        )
        .contains("argv"));
        assert!(err(json!({"kind": "endpoint", "id": "e", "label": "x"})).contains("`mutates`"));
        assert!(err(
            json!({"kind": "endpoint", "id": "e", "label": "x", "mutates": false, "note": "maybe"})
        )
        .contains("`note`"));
        assert!(err(json!({"kind": "agent", "id": "a", "label": "x", "cwd": "/y", "prompt": "p", "env": {"lower": "1"}})).contains("env name `lower`"));
        assert!(err(json!({"kind": "agent", "id": "a", "label": "x", "cwd": "/y", "prompt": "p", "env": {"A=B": "1"}})).contains("A=B"));
        assert!(
            err(json!({"kind": "wat", "id": "a", "label": "x"})).contains("unknown action kind")
        );
        assert!(err(json!("nope")).contains("object"));
    }

    #[test]
    fn endpoint_inputs_are_checked_when_declared_and_when_answered() {
        let action = parse_action(&json!({"kind": "endpoint", "id": "seed", "label": "Seed", "mutates": true, "confirm": "Seed it?",
            "params": {"slot": 0, "count": "fixed"},
            "inputs": [
                {"name": "profile", "label": "Profile", "kind": "choice", "options": [{"value": "small", "label": "Small"}, {"value": "big", "label": "Big"}], "required": true, "default": "small"},
                {"name": "seeds", "label": "Seeds", "kind": "multi", "options": [{"value": "db/a", "label": "A"}, {"value": "db/b", "label": "B"}]},
                {"name": "why", "label": "Why", "kind": "text", "max": 10},
                {"name": "count", "label": "Count", "kind": "number", "max": 50}
            ]})).unwrap();
        let SourceAction::Endpoint { inputs, params, .. } = action else {
            panic!()
        };
        assert_eq!(
            inputs
                .iter()
                .map(|i| (i.name.as_str(), i.kind))
                .collect::<Vec<_>>(),
            [
                ("profile", InputKind::Choice),
                ("seeds", InputKind::Multi),
                ("why", InputKind::Text),
                ("count", InputKind::Number)
            ]
        );
        assert_eq!(inputs[0].default, Some(json!("small")));
        assert_eq!(inputs[2].max, Some(serde_json::Number::from(10)));

        // Merged into params, an input overriding the fixed param of its name.
        let merged = check_input_values(&inputs, Some(&json!({"profile": "big", "seeds": ["db/b", "db/a"], "why": "  demo  ", "count": 7})), params.clone()).unwrap().unwrap();
        assert_eq!(
            merged,
            json!({"slot": 0, "count": 7, "profile": "big", "seeds": ["db/b", "db/a"], "why": "demo"})
        );
        // Empty optional ones are left out; the fixed params stay.
        let merged = check_input_values(
            &inputs,
            Some(&json!({"profile": "small", "seeds": [], "why": " ", "count": null})),
            params.clone(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            merged,
            json!({"slot": 0, "count": "fixed", "profile": "small"})
        );
        // No inputs answered and none declared: the params as they were.
        assert_eq!(
            check_input_values(&[], None, params.clone()).unwrap(),
            params
        );
        assert_eq!(check_input_values(&[], None, None).unwrap(), None);

        // Refused before the call.
        for (values, says) in [
            (json!({}), "Profile is required"),
            (
                json!({"profile": "huge"}),
                "Profile `huge` is not one of the options",
            ),
            (json!({"profile": 3}), "Profile must be one of the options"),
            (
                json!({"profile": "big", "seeds": ["db/c"]}),
                "Seeds `db/c` is not one of the options",
            ),
            (
                json!({"profile": "big", "seeds": ["db/a", "db/a"]}),
                "chosen twice",
            ),
            (
                json!({"profile": "big", "seeds": "db/a"}),
                "Seeds must be a list of options",
            ),
            (
                json!({"profile": "big", "why": "eleven chars"}),
                "Why is longer than 10 characters",
            ),
            (
                json!({"profile": "big", "why": "two\nlines"}),
                "one line of printable text",
            ),
            (
                json!({"profile": "big", "count": 51}),
                "Count must be at most 50",
            ),
            (
                json!({"profile": "big", "count": "7"}),
                "Count must be a number",
            ),
            (
                json!({"profile": "big", "nope": 1}),
                "asks for no input `nope`",
            ),
            (json!(["big"]), "must be an object"),
        ] {
            let err = check_input_values(&inputs, Some(&values), params.clone()).unwrap_err();
            assert!(err.contains(says), "{values}: {err}");
        }
        // Text without a declared max is capped at the default.
        let free = parse_action(&json!({"kind": "endpoint", "id": "n", "label": "N", "mutates": false, "inputs": [{"name": "t", "label": "T", "kind": "text"}]})).unwrap();
        let SourceAction::Endpoint { inputs: free, .. } = free else {
            panic!()
        };
        assert!(check_input_values(&free, Some(&json!({"t": "x".repeat(200)})), None).is_ok());
        assert!(
            check_input_values(&free, Some(&json!({"t": "x".repeat(201)})), None)
                .unwrap_err()
                .contains("longer than 200")
        );
    }

    #[test]
    fn badly_declared_inputs_refuse_the_action() {
        let with = |inputs: Value| {
            parse_action(
                &json!({"kind": "endpoint", "id": "e", "label": "E", "mutates": false, "inputs": inputs}),
            )
        };
        let opts = json!([{"value": "a", "label": "A"}]);
        for (inputs, says) in [
            (json!({"name": "x"}), "must be a list"),
            (json!(["x"]), "must be an object"),
            (
                json!([{"name": "", "label": "L", "kind": "text"}]),
                "`name`",
            ),
            (
                json!([{"name": "has space", "label": "L", "kind": "text"}]),
                "`name`",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "text"}, {"name": "a", "label": "M", "kind": "text"}]),
                "used twice",
            ),
            (
                json!([{"name": "a", "label": " ", "kind": "text"}]),
                "`label`",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "date"}]),
                "`kind`",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "choice"}]),
                "needs `options`",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "text", "options": opts}]),
                "choice and multi inputs only",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "choice", "options": [{"value": "a", "label": "A"}, {"value": "a", "label": "B"}]}]),
                "listed twice",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "choice", "options": [{"value": "a"}]}]),
                "`value` and a `label`",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "choice", "options": opts, "default": "b"}]),
                "`default` is unusable",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "text", "max": 0}]),
                "`max` of a text input",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "text", "max": 20000}]),
                "`max` of a text input",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "choice", "options": opts, "max": 3}]),
                "text and number inputs only",
            ),
            (
                json!([{"name": "a", "label": "L", "kind": "text", "required": "yes"}]),
                "`required`",
            ),
        ] {
            let err = with(inputs.clone()).unwrap_err();
            assert!(err.contains(says), "{inputs}: {err}");
        }
        let many: Vec<Value> = (0..=INPUTS_MAX)
            .map(|i| json!({"name": format!("i{i}"), "label": "L", "kind": "text"}))
            .collect();
        assert!(with(Value::Array(many)).unwrap_err().contains("at most"));
        // No inputs is no inputs, and they are not serialized then.
        let plain =
            parse_action(&json!({"kind": "endpoint", "id": "e", "label": "E", "mutates": false}))
                .unwrap();
        assert!(!serde_json::to_string(&plain).unwrap().contains("inputs"));
    }

    /// `disabled` is a reason string: trimmed, control characters dropped,
    /// capped; empty is not disabled, and any other type refuses the action.
    #[test]
    fn disabled_reasons_are_cleaned_and_capped() {
        let parse = |disabled: Value| {
            parse_action(
                &json!({"kind": "endpoint", "id": "e", "label": "E", "mutates": false, "disabled": disabled}),
            )
        };
        let reason = |disabled: Value| match parse(disabled).unwrap() {
            SourceAction::Endpoint { disabled, .. } => disabled,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            reason(json!("  Still working\n it out \u{7}")).as_deref(),
            Some("Still working it out")
        );
        assert_eq!(reason(json!("   ")), None);
        assert_eq!(reason(json!("")), None);
        assert_eq!(reason(Value::Null), None);
        let long = reason(json!("é".repeat(500))).unwrap();
        assert_eq!(long.chars().count(), DISABLED_REASON_MAX);
        for bad in [json!(true), json!(1), json!(["x"]), json!({"why": "x"})] {
            assert!(
                parse(bad.clone()).unwrap_err().contains("`disabled`"),
                "{bad}"
            );
        }
        // Not sent back when absent, so the webview's shape is unchanged.
        let plain = serde_json::to_value(
            parse_action(&json!({"kind": "endpoint", "id": "e", "label": "E", "mutates": false}))
                .unwrap(),
        )
        .unwrap();
        assert!(plain.get("disabled").is_none(), "{plain}");
    }

    #[test]
    fn env_names_follow_the_identifier_rule() {
        let ok: BTreeMap<String, String> = [("CHAPPA_STACK_SLOT", "1"), ("_X", ""), ("A9", "z")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert!(validate_env(&ok).is_ok());
        for bad in ["", "9A", "a", "A-B", "A B", "Ä"] {
            let env: BTreeMap<String, String> =
                [(bad.to_string(), "v".to_string())].into_iter().collect();
            assert!(validate_env(&env).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_walker_finds_actions_everywhere_and_keys_them_by_the_outermost_item() {
        let payload = json!({
            "freshness": {"asOf": null},
            "items": [
                {"key": "ABC-1", "title": "t", "actions": [{"kind": "link", "id": "open", "label": "Open", "url": "https://x"}],
                 "sections": [{"id": "s1", "title": "S", "rows": [], "actions": [{"kind": "endpoint", "id": "approve", "label": "A", "mutates": true, "confirm": "ok?"}]}]},
                {"key": "ABC-2", "actions": [{"kind": "endpoint", "id": "approve", "label": "A", "mutates": true}]}
            ],
            "components": [{"id": "api", "group": "g", "state": "up", "actions": [{"kind": "terminal", "id": "logs", "label": "Logs", "cwd": "/x"}]}],
            "banners": [{"id": "drift", "tone": "warn", "title": "D", "actions": [{"kind": "panel", "id": "validate", "label": "V", "endpoint": "/api/panel/validate"}]}],
            "actions": [{"kind": "endpoint", "id": "ping", "label": "Ping", "mutates": false}, {"kind": "bogus"}]
        });
        let (found, broken) = actions_in(&payload);
        let summary: Vec<(Option<&str>, &str, &str)> = found
            .iter()
            .map(|f| (f.key.as_deref(), f.action.id(), f.path.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (None, "ping", "actions[0]"),
                (None, "validate", "banners[0].actions[0]"),
                (Some("api"), "logs", "components[0].actions[0]"),
                (Some("ABC-1"), "open", "items[0].actions[0]"),
                (Some("ABC-1"), "approve", "items[0].sections[0].actions[0]"),
                (Some("ABC-2"), "approve", "items[1].actions[0]"),
            ]
        );
        assert_eq!(broken.len(), 1);
        assert_eq!(broken[0].0, "actions[1]");
        assert_eq!(actions_for(&payload, Some("ABC-1")).len(), 2);
        assert_eq!(
            actions_for(&payload, None).len(),
            2,
            "the payload's own and its banner's"
        );
        assert!(
            find_action(&payload, Some("drift"), "validate").is_none(),
            "a banner's id is not a key"
        );
        assert_eq!(
            find_action(&payload, Some("ABC-2"), "approve")
                .unwrap()
                .path,
            "items[1].actions[0]"
        );
        assert!(!find_action(&payload, Some("ABC-1"), "approve")
            .unwrap()
            .action
            .is_unconfirmable_mutation());
        assert!(find_action(&payload, Some("ABC-2"), "approve")
            .unwrap()
            .action
            .is_unconfirmable_mutation());
        assert!(find_action(&payload, Some("ABC-9"), "open").is_none());
        assert!(
            find_action(&payload, None, "open").is_none(),
            "an item's action is not a top-level one"
        );
    }

    #[test]
    fn sections_and_banners_belong_to_what_holds_them() {
        let payload = json!({
            "facts": [{"id": "runtimes", "title": "R", "rows": [], "actions": [{"kind": "endpoint", "id": "refresh", "label": "R", "mutates": false}]}],
            "sections": [{"id": "checks", "title": "C", "rows": [], "actions": [{"kind": "endpoint", "id": "rerun", "label": "R", "mutates": false}]}],
            "components": [{"id": "api", "sections": [{"id": "conf", "title": "C", "rows": [], "actions": [{"kind": "endpoint", "id": "reload", "label": "R", "mutates": false}]}]}]
        });
        let found = actions_in(&payload).0;
        let mut keys: Vec<(Option<&str>, &str)> = found
            .iter()
            .map(|f| (f.key.as_deref(), f.action.id()))
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![(None, "refresh"), (None, "rerun"), (Some("api"), "reload")]
        );
    }

    #[test]
    fn a_chart_sections_actions_belong_to_what_holds_it_and_its_data_is_not_read_as_actions() {
        let chart = json!({
            "unit": "ms",
            "series": [{"id": "p99", "label": "p99", "points": [[1, 2.0], [2, null]]}],
            "refs": [{"label": "Target", "value": 3}],
            "events": [{"t": 1, "label": "Deploy", "link": {"label": "Log", "url": "https://x/1"}}]
        });
        let payload = json!({
            "sections": [{"id": "latency", "title": "L", "kind": "timeseries", "chart": chart, "rows": [],
                          "actions": [{"kind": "endpoint", "id": "rerun", "label": "R", "mutates": false}]}],
            "items": [{"key": "ABC-1", "sections": [{"id": "latency", "title": "L", "kind": "timeseries", "chart": chart,
                       "actions": [{"kind": "endpoint", "id": "probe", "label": "P", "mutates": false}]}]}]
        });
        let (found, broken) = actions_in(&payload);
        let mut keys: Vec<(Option<&str>, &str)> = found
            .iter()
            .map(|f| (f.key.as_deref(), f.action.id()))
            .collect();
        keys.sort();
        assert_eq!(keys, vec![(None, "rerun"), (Some("ABC-1"), "probe")]);
        assert!(broken.is_empty(), "{broken:?}");
    }

    #[test]
    fn pull_requests_are_keyed_by_forge_repo_and_number_so_equal_numbers_do_not_collide() {
        let payload = json!({
            "freshness": {"asOf": null},
            "items": [
                {"forge": "github", "repo": "owner/repo", "number": "#12", "actions": [{"kind": "link", "id": "open", "label": "Open", "url": "https://x/a/12"}]},
                {"forge": "github", "repo": "owner/other", "number": "#12", "actions": [{"kind": "link", "id": "open", "label": "Open", "url": "https://x/b/12"}]},
                {"number": "#3", "actions": [{"kind": "link", "id": "open", "label": "Open", "url": "https://x/c/3"}]}
            ]
        });
        let url = |key: &str| match find_action(&payload, Some(key), "open").map(|f| f.action) {
            Some(SourceAction::Link { url, .. }) => Some(url),
            _ => None,
        };
        assert_eq!(
            pr_key("github", "owner/repo", "#12"),
            "github:owner/repo:#12"
        );
        assert_eq!(
            url("github:owner/repo:#12").as_deref(),
            Some("https://x/a/12")
        );
        assert_eq!(
            url("github:owner/other:#12").as_deref(),
            Some("https://x/b/12")
        );
        assert_eq!(url("#12"), None, "the bare number no longer names either");
        assert_eq!(
            url("#3").as_deref(),
            Some("https://x/c/3"),
            "without forge and repo the number still keys"
        );
        assert_eq!(
            actions_for(&payload, Some("github:owner/repo:#12")).len(),
            1
        );
    }

    #[test]
    fn verdicts_resolve_tools_and_folders_and_hide_unconfirmable_mutations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        std::fs::create_dir_all(root.join("wt")).unwrap();
        let tools = [tool(1, "claude", true), tool(2, "codex", false)];
        let roots = [Root::new(
            &root,
            RootKind::Project {
                id: 1,
                name: "app".into(),
            },
        )];
        let hosts = vec!["github.com".to_owned()];
        let ctx = VerdictContext {
            tools: &tools,
            roots: &roots,
            link_hosts: &hosts,
            lan: &|_| false,
        };
        let inside = root.join("wt").display().to_string();
        let agent = |tool: Option<&str>, cwd: &str| SourceAction::Agent {
            id: "a".into(),
            label: "A".into(),
            cwd: cwd.into(),
            prompt: "do".into(),
            tool: tool.map(str::to_owned),
            title: None,
            env: BTreeMap::new(),
        };
        let v = action_verdict(&agent(Some("Claude"), &inside), &ctx);
        assert!(v.enabled, "{v:?}");
        assert_eq!(v.tool, Some((1, "claude".into())));
        assert!(v.cwd.is_some());
        let v = action_verdict(&agent(None, &inside), &ctx);
        assert_eq!(
            v.tool,
            Some((1, "claude".into())),
            "no name = the first enabled tool"
        );
        assert!(action_verdict(&agent(Some("codex"), &inside), &ctx)
            .reason
            .unwrap()
            .contains("disabled"));
        assert!(action_verdict(&agent(Some("gemini"), &inside), &ctx)
            .reason
            .unwrap()
            .contains("no agent tool is named `gemini`"));
        let outside = dir.path().join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        let v = action_verdict(&agent(Some("claude"), &outside.display().to_string()), &ctx);
        assert!(!v.enabled);
        assert!(v.reason.unwrap().contains("not inside an open project"));
        assert!(action_verdict(&agent(Some("claude"), "relative/dir"), &ctx)
            .reason
            .unwrap()
            .contains("relative"));

        let term = SourceAction::Terminal {
            id: "t".into(),
            label: "T".into(),
            cwd: inside.clone(),
            command: vec![],
            env: BTreeMap::new(),
        };
        assert!(action_verdict(&term, &ctx).enabled);
        let mut bad_env = BTreeMap::new();
        bad_env.insert("path".to_owned(), "x".to_owned());
        let term = SourceAction::Terminal {
            id: "t".into(),
            label: "T".into(),
            cwd: inside.clone(),
            command: vec![],
            env: bad_env,
        };
        assert!(action_verdict(&term, &ctx)
            .reason
            .unwrap()
            .contains("env name"));

        let hidden = SourceAction::Endpoint {
            id: "u".into(),
            label: "U".into(),
            mutates: true,
            confirm: None,
            params: None,
            note: None,
            inputs: vec![],
            disabled: None,
            preview: false,
        };
        let v = action_verdict(&hidden, &ctx);
        assert!(v.hidden && !v.enabled);
        let shown = SourceAction::Endpoint {
            id: "u".into(),
            label: "U".into(),
            mutates: true,
            confirm: Some("Sure?".into()),
            params: None,
            note: None,
            inputs: vec![],
            disabled: None,
            preview: false,
        };
        assert!(action_verdict(&shown, &ctx).enabled);
        let read_only = SourceAction::Endpoint {
            id: "p".into(),
            label: "P".into(),
            mutates: false,
            confirm: None,
            params: None,
            note: None,
            inputs: vec![],
            disabled: None,
            preview: false,
        };
        assert!(
            action_verdict(&read_only, &ctx).enabled,
            "a non-mutating action needs no confirm"
        );
        // A source's own `disabled` disables it with the reason; a hidden
        // one stays hidden.
        let waiting = parse_action(&json!({"kind": "endpoint", "id": "up", "label": "Up", "mutates": true, "confirm": "Run up?", "disabled": "Its plan is still being worked out"})).unwrap();
        let v = action_verdict(&waiting, &ctx);
        assert!(!v.enabled && !v.hidden, "{v:?}");
        assert_eq!(
            v.reason.as_deref(),
            Some("Its plan is still being worked out")
        );
        let both = parse_action(&json!({"kind": "endpoint", "id": "u", "label": "U", "mutates": true, "disabled": "later"})).unwrap();
        assert!(action_verdict(&both, &ctx).hidden);

        let link = |url: &str| SourceAction::Link {
            id: "l".into(),
            label: "L".into(),
            url: url.into(),
        };
        assert!(action_verdict(&link("https://github.com/x"), &ctx).enabled);
        // Listing never looks a name up: plain http on a trusted name is
        // offered, and opening it decides by the lookup (`links.rs`).
        assert!(action_verdict(&link("http://github.com/x"), &ctx).enabled);
        assert!(action_verdict(&link("ftp://github.com/x"), &ctx)
            .reason
            .unwrap()
            .contains("only https"));
        assert!(action_verdict(&link("https://gist.github.com/x"), &ctx)
            .reason
            .unwrap()
            .contains("not by subdomain"));

        let panel = |ep: &str| SourceAction::Panel {
            id: "p".into(),
            label: "P".into(),
            endpoint: ep.into(),
        };
        assert!(action_verdict(&panel("/api/panel/validate"), &ctx).enabled);
        assert!(action_verdict(&panel("http://10.0.0.5/steal"), &ctx)
            .reason
            .unwrap()
            .contains("unusable"));
    }

    #[test]
    fn overlay_entries_are_found_by_key_and_owned_rows_never_are_overlays() {
        let payload = json!({"items": [
            {"ref": {"source": "tracker", "key": "ABC-1"}, "key": "ABC-1", "actions": [{"kind": "endpoint", "id": "archive", "label": "A", "mutates": false}]},
            {"ref": {"source": "tracker", "key": "ABC-2"}, "actions": [{"kind": "endpoint", "id": "archive", "label": "A", "mutates": false}]},
            {"key": "ABC-3", "title": "own"},
            {"ref": {"source": "", "key": "ABC-4"}, "key": "ABC-4"}
        ]});
        assert_eq!(
            overlay_ref(&payload["items"][0]),
            Some(("tracker", "ABC-1"))
        );
        assert_eq!(overlay_ref(&payload["items"][2]), None);
        assert_eq!(
            overlay_ref(&payload["items"][3]),
            None,
            "a ref without a source is no overlay"
        );
        // An overlay that names no key of its own is addressed by `ref.key`.
        assert!(find_action(&payload, Some("ABC-2"), "archive").is_some());
        assert_eq!(
            work_entry(&payload, "ABC-2").unwrap()["ref"]["key"],
            "ABC-2"
        );
        assert!(
            owned_row(&payload, "work", "ABC-1").is_none(),
            "an overlay is not the source's own row"
        );
        assert_eq!(
            owned_row(&payload, "work", "ABC-3").unwrap()["title"],
            "own"
        );
        assert!(has_overlay(&payload, "tracker", "ABC-1"));
        assert!(!has_overlay(&payload, "tracker", "ABC-3"));
        assert!(!has_overlay(&payload, "other", "ABC-1"));
        let prs = json!({"items": [{"forge": "github", "repo": "owner/repo", "number": "#1", "title": "t"}]});
        assert_eq!(
            owned_row(&prs, "prs", "github:owner/repo:#1").unwrap()["title"],
            "t"
        );
        assert!(owned_row(&prs, "prs", "github:owner/repo:#12").is_none());
        assert!(owned_row(&prs, "environment", "x").is_none());
    }

    #[test]
    fn confirm_texts_are_filled_in_one_pass_with_a_short_one_line_title() {
        let t = "Create a workspace for {key} — {title} (from {source})";
        assert_eq!(
            fill_confirm(t, "ABC-1", Some("Fix login"), "Tracker"),
            "Create a workspace for ABC-1 — Fix login (from Tracker)"
        );
        assert_eq!(
            fill_confirm(t, "ABC-1", None, "Tracker"),
            "Create a workspace for ABC-1 — (no title) (from Tracker)"
        );
        // A title cannot bring in another placeholder; unknown braces stay.
        assert_eq!(
            fill_confirm("{title} / {key} {nope} {", "K", Some("{source}"), "S"),
            "{source} / K {nope} {"
        );
        // Line breaks and control characters flatten; exactly 80 stays, 81 is cut to 79 + an ellipsis.
        assert_eq!(one_line_title("a\n\tb\u{7}  c", 80), "a b c");
        let eighty = "x".repeat(80);
        assert_eq!(one_line_title(&eighty, CONFIRM_TITLE_MAX), eighty);
        let long = format!("{eighty}é");
        let cut = one_line_title(&long, CONFIRM_TITLE_MAX);
        assert_eq!(cut.chars().count(), 80);
        assert!(cut.ends_with('…') && cut.starts_with(&"x".repeat(79)));
        let filled = fill_confirm("{title}", "K", Some(&"é".repeat(200)), "S");
        assert_eq!(
            filled.chars().count(),
            80,
            "counted in characters, not bytes"
        );
    }

    #[test]
    fn the_fixture_payloads_parse_with_their_actions() {
        for (name, text) in [
            (
                "work",
                include_str!("../../../sources/fixture/data/work.json"),
            ),
            (
                "prs",
                include_str!("../../../sources/fixture/data/prs.json"),
            ),
            (
                "attention",
                include_str!("../../../sources/fixture/data/attention.json"),
            ),
            (
                "environment",
                include_str!("../../../sources/fixture/data/environment.json"),
            ),
            (
                "panel",
                include_str!("../../../sources/fixture/data/panel.json"),
            ),
            (
                "panel-checks",
                include_str!("../../../sources/fixture/data/panel-checks.json"),
            ),
            (
                "overlay work",
                include_str!("../../../sources/fixture/data-overlay/work.json"),
            ),
        ] {
            let value: Value = serde_json::from_str(text).unwrap();
            let (found, broken) = actions_in(&value);
            assert!(broken.is_empty(), "{name}: {broken:?}");
            assert!(!found.is_empty(), "{name} has actions to exercise");
        }
    }

    #[test]
    fn a_preview_answer_is_held_to_what_a_prompt_is_held_to() {
        let ok = parse_preview_reply(&json!({
            "confirm": "Activate ABC-1:\n1. check out api\n2. Up",
            "params": {"fingerprint": "abc"},
            "inputs": [{"name": "branch:api", "label": "api branch", "kind": "choice", "required": true,
                        "default": "a", "options": [{"value": "a", "label": "a"}, {"value": "b", "label": "b"}]}]
        }))
        .unwrap();
        assert_eq!(ok.inputs.len(), 1);
        assert_eq!(ok.params, Some(json!({"fingerprint": "abc"})));
        for bad in [
            json!({}),
            json!({"confirm": ""}),
            json!({"confirm": "Fine\u{1b}[2Jreally"}),
            json!({"confirm": "Fine\u{202e}gpj.exe"}),
            json!({"confirm": "x".repeat(PREVIEW_CONFIRM_MAX + 1)}),
            json!({"confirm": "ok", "params": "fingerprint"}),
            json!({"confirm": "ok", "params": {"big": "x".repeat(PREVIEW_PARAMS_MAX)}}),
            json!({"confirm": "ok", "inputs": [{"name": "a b", "label": "A", "kind": "text"}]}),
            json!("ok"),
        ] {
            assert!(parse_preview_reply(&bad).is_err(), "{bad}");
        }
        // Only an action that declares a preview takes one, and it then
        // asks exactly that question with the preview's params on top.
        let action = parse_action(
            &json!({"kind": "endpoint", "id": "activate", "label": "Activate",
            "mutates": true, "confirm": "Activate (asked when clicked)", "preview": true,
            "params": {"fingerprint": "old", "keep": 1}}),
        )
        .unwrap();
        assert!(needs_preview(&action));
        match apply_preview(action, &ok).unwrap() {
            SourceAction::Endpoint {
                confirm,
                params,
                inputs,
                preview,
                ..
            } => {
                assert_eq!(confirm.as_deref(), Some(ok.confirm.as_str()));
                assert_eq!(params, Some(json!({"fingerprint": "abc", "keep": 1})));
                assert_eq!(inputs, ok.inputs);
                assert!(!preview);
            }
            other => panic!("{other:?}"),
        }
        let plain = parse_action(
            &json!({"kind": "endpoint", "id": "p", "label": "P", "mutates": true, "confirm": "P?"}),
        )
        .unwrap();
        assert!(!needs_preview(&plain));
        assert!(apply_preview(plain, &ok).is_err());
        assert!(parse_action(&json!({"kind": "endpoint", "id": "p", "label": "P", "mutates": false, "preview": "yes"})).is_err());
    }

    #[test]
    fn a_work_item_gets_the_pull_requests_the_work_view_joins_to_it() {
        let prs = json!({"items": [
            {"forge": "github", "repo": "owner/web", "number": "#12", "sourceBranch": "refs/heads/feature/x", "state": "open",
             "lastTouchedUtc": "2026-11-20T00:00:00Z", "title": "Web fix", "author": {"name": "someone"}},
            {"forge": "github", "repo": "owner/api", "number": "#3", "sourceBranch": "ABC-1-api", "state": "draft", "title": "API"},
            {"forge": "github", "repo": "owner/api", "number": "#4", "sourceBranch": "XABC-1-other", "title": "Mentions ABC-12"},
            {"forge": "github", "repo": "owner/api", "number": "#5", "sourceBranch": "misc", "title": "Fixes ABC-1 at last"},
            {"forge": "github", "repo": "owner/api", "number": 7, "sourceBranch": "linked-one"},
            {"forge": "github", "repo": "other/x", "number": "#12", "sourceBranch": "unrelated"}
        ]});
        let row = json!({"key": "ABC-1",
            "prs": [{"forge": "github", "repo": "Owner/API", "number": "#7"}],
            "branches": [{"forge": "github", "repo": "owner/web", "branch": "feature/x"}]});
        let got = joined_prs(&row, "ABC-1", true, [&prs, &prs]);
        let numbers: Vec<String> = got
            .iter()
            .map(|p| format!("{}{}", p["repo"].as_str().unwrap(), p["number"]))
            .collect();
        assert_eq!(
            numbers,
            [
                "owner/web\"#12\"",
                "owner/api\"#3\"",
                "owner/api\"#5\"",
                "owner/api7"
            ],
            "{got:?}"
        );
        assert_eq!(got[0]["sourceBranch"], "refs/heads/feature/x");
        assert_eq!(got[0]["state"], "open");
        assert!(
            got[0].get("author").is_none(),
            "only what a branch choice needs"
        );
        // With key matching off for the owner, only links and branches join.
        let got = joined_prs(&row, "ABC-1", false, [&prs]);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(joined_prs(&json!({}), "", true, [&prs]).is_empty());
    }
}
