//! Custom stack actions: what a stack, or one of its components, offers
//! besides the fixed verbs (pull fresh images for one environment, refresh
//! data, rebuild one piece).
//!
//! ```yaml
//! stacks:
//!   app:
//!     actions:                              # the whole stack
//!       pull:
//!         label: Pull images
//!         say: Pull fresh images from the chosen environment's registry.
//!         run: [node, scripts/pull.js, "{param:env}"]
//!         params:
//!           env: { choices: [qa, staging], default: qa }
//!         timeout: 30m                      # default 15m
//!     components:
//!       api:
//!         actions:                          # one component
//!           reindex:
//!             label: Reindex
//!             run: [node, scripts/reindex.js, "{slot}"]
//!             agents: true                  # agents may ask for it
//! ```
//!
//! **What runs.** `run` is an argv, never a shell line, with the usual
//! placeholders (`{slot}`, `{instance}`, `{port:<c>}`, `{item}` …). It is
//! part of the stack definition, so the stack's trust covers it: a changed
//! action is a changed definition, and nothing runs until the person
//! trusts it again.
//!
//! **Parameters.** A parameter has a fixed list of `choices` (and may name
//! a `default` among them). It appears in `run` only as a whole word,
//! `"{param:<name>}"`, and the chosen value replaces that word as one argv
//! element: never inside a longer word, never split, never read by a shell.
//! A value that is not one of the choices is refused; there is no free
//! text. Each action has at most [`MAX_COMBINATIONS`] ways to run, so its
//! confirm can list every exact argv it may run.
//!
//! **Where it runs.** In the project folder, or for an action of a
//! component with a `cwd` in that folder, with the instance's environment
//! (and a script component's own `env:`).
//!
//! **Agents.** An agent may ask for an action only when it says
//! `agents: true`; each such run still waits for the person's approval.

use crate::yaml::Value as YamlValue;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::definition::{
    is_valid_key, parse_interval, Diagnostic, DriverKind, Rule, Severity, StackDef, KEY_MAX_LEN,
};
use crate::driver::ResolvedInstance;
use crate::jobs::RunBlock;
use crate::placeholders::{self, HostSide, Placeholder};
use crate::process::{env_name, instance_env};
use crate::script::{needs_interpreter, ScriptBinding, ITEM_ENV, WORKTREE_ENV_PREFIX};

/// What every custom action's id starts with, on the stack and on a
/// component: `action:<name>`.
pub const ID_PREFIX: &str = "action:";
/// Most choices one parameter may have.
pub const MAX_CHOICES: usize = 20;
/// Most ways one action may run (the product of its parameters' choices):
/// its confirm lists each one's exact argv.
pub const MAX_COMBINATIONS: usize = 12;
/// Most characters of one choice.
pub const CHOICE_CAP: usize = 100;
/// Most characters of a label.
pub const LABEL_CAP: usize = 60;
/// Most characters of a `say:` sentence.
pub const SAY_CAP: usize = 300;
/// How long an action may run when it names no `timeout`.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// The prefix of an input that carries a parameter's value.
pub const INPUT_PREFIX: &str = "param:";

/// One custom action, as the definition declares it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// One readable sentence: what the action does, shown first in its
    /// confirm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
    /// The argv it runs.
    #[serde(default)]
    pub run: Vec<String>,
    /// Its parameters, in the order they are asked for.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub params: IndexMap<String, ParamDef>,
    /// Agents may ask for it (each run waits for the person's approval).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agents: bool,
    /// How long it may run (`30m`); default [`DEFAULT_TIMEOUT`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    #[serde(default, flatten, skip_serializing_if = "IndexMap::is_empty")]
    pub unknown: IndexMap<String, YamlValue>,
}

/// One parameter: a fixed list of choices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamDef {
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, flatten, skip_serializing_if = "IndexMap::is_empty")]
    pub unknown: IndexMap<String, YamlValue>,
}

impl ActionDef {
    /// The label it is shown with: its own, else its name.
    pub fn label_or(&self, name: &str) -> String {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .unwrap_or(name)
            .to_string()
    }

    /// How long it may run.
    pub fn time_limit(&self) -> Duration {
        self.timeout
            .as_deref()
            .and_then(parse_interval)
            .filter(|d| !d.is_zero())
            .unwrap_or(DEFAULT_TIMEOUT)
    }

    /// The value each parameter takes when none is chosen: its default.
    pub fn defaults(&self) -> IndexMap<String, String> {
        self.params
            .iter()
            .filter_map(|(n, p)| p.default.clone().map(|d| (n.clone(), d)))
            .collect()
    }
}

/// `action:<name>`.
pub fn action_id(name: &str) -> String {
    format!("{ID_PREFIX}{name}")
}

/// The action name of an `action:<name>` id.
pub fn parse_id(id: &str) -> Option<&str> {
    id.strip_prefix(ID_PREFIX).filter(|n| is_valid_key(n))
}

/// The name of the input that carries parameter `name`.
pub fn input_name(name: &str) -> String {
    format!("{INPUT_PREFIX}{name}")
}

/// The parameter a whole argv word stands for, when it is exactly
/// `{param:<name>}`.
pub fn param_word(word: &str) -> Option<&str> {
    word.strip_prefix("{param:")?.strip_suffix('}')
}

/// The action `name` of the stack (`component` `None`) or of one component.
pub fn find<'a>(stack: &'a StackDef, component: Option<&str>, name: &str) -> Option<&'a ActionDef> {
    match component {
        None => stack.actions.get(name),
        Some(c) => stack.components.get(c)?.actions.get(name),
    }
}

fn mentions(word: &str, p: &dyn Fn(&Placeholder) -> bool) -> bool {
    placeholders::references(word).is_ok_and(|refs| refs.iter().any(p))
}

fn printable(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

/// Every way `def` may run: one value per parameter, in parameter order
/// (one empty map for an action without parameters).
pub fn combinations(def: &ActionDef) -> Vec<IndexMap<String, String>> {
    let mut out: Vec<IndexMap<String, String>> = vec![IndexMap::new()];
    for (name, p) in &def.params {
        let mut next = Vec::new();
        for partial in &out {
            for choice in &p.choices {
                let mut m = partial.clone();
                m.insert(name.clone(), choice.clone());
                next.push(m);
            }
        }
        out = next;
    }
    out
}

fn combination_count(def: &ActionDef) -> usize {
    def.params
        .values()
        .fold(1usize, |n, p| n.saturating_mul(p.choices.len().max(1)))
}

/// The findings for the actions at `path` (`stacks.app.actions`, or a
/// component's `….actions`).
pub fn validate(actions: &IndexMap<String, ActionDef>, path: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut push = |severity: Severity, rule: Rule, path: String, message: String| {
        out.push(Diagnostic {
            severity,
            rule,
            path,
            message,
        })
    };
    for (name, def) in actions {
        let apath = format!("{path}.{name}");
        if !is_valid_key(name) {
            push(
                Severity::Error,
                Rule::InvalidKey,
                apath.clone(),
                format!("action `{name}` must be [A-Za-z0-9._-], at most {KEY_MAX_LEN} characters"),
            );
        }
        if let Some(label) = &def.label {
            if label.trim().is_empty() || label.chars().count() > LABEL_CAP || !printable(label) {
                push(
                    Severity::Error,
                    Rule::OutOfRange,
                    format!("{apath}.label"),
                    format!("a label is one line of at most {LABEL_CAP} characters"),
                );
            }
        }
        if let Some(say) = &def.say {
            if say.trim().is_empty() || say.chars().count() > SAY_CAP || !printable(say) {
                push(
                    Severity::Error,
                    Rule::OutOfRange,
                    format!("{apath}.say"),
                    format!("`say` is one sentence of at most {SAY_CAP} characters, on one line"),
                );
            }
        }
        if def.run.first().is_none_or(|w| w.trim().is_empty()) {
            push(
                Severity::Error,
                Rule::ScriptArgv,
                format!("{apath}.run"),
                "the action runs nothing; give `run` an argv such as [node, scripts/pull.js]"
                    .into(),
            );
        } else if needs_interpreter(&def.run) {
            push(
                Severity::Warning,
                Rule::ScriptArgv,
                format!("{apath}.run"),
                format!(
                    "`{}` is a PowerShell script, which does not run on its own; name the interpreter first: [powershell, -NoProfile, -File, {}]",
                    def.run[0], def.run[0]
                ),
            );
        }
        let mut used: Vec<&str> = Vec::new();
        for (i, word) in def.run.iter().enumerate() {
            let wpath = format!("{apath}.run[{i}]");
            if let Some(p) = param_word(word) {
                if def.params.contains_key(p) {
                    used.push(p);
                } else {
                    push(
                        Severity::Error,
                        Rule::Placeholder,
                        wpath,
                        format!("`{word}` names no parameter of this action"),
                    );
                }
                continue;
            }
            if mentions(word, &|r| matches!(r, Placeholder::Param(_))) {
                push(
                    Severity::Error,
                    Rule::Placeholder,
                    wpath.clone(),
                    "a parameter is one whole argv word, `\"{param:<name>}\"`, never part of a longer word".into(),
                );
            }
            if mentions(word, &|r| matches!(r, Placeholder::Row | Placeholder::Rows)) {
                push(
                    Severity::Error,
                    Rule::Placeholder,
                    wpath,
                    "`{row}` and `{rows}` belong to a script's own verbs; an action runs once"
                        .into(),
                );
            }
        }
        for (pname, p) in &def.params {
            let ppath = format!("{apath}.params.{pname}");
            if !is_valid_key(pname) {
                push(
                    Severity::Error,
                    Rule::InvalidKey,
                    ppath.clone(),
                    format!("parameter `{pname}` must be [A-Za-z0-9._-], at most {KEY_MAX_LEN} characters"),
                );
            }
            if p.choices.is_empty() || p.choices.len() > MAX_CHOICES {
                push(
                    Severity::Error,
                    Rule::MissingField,
                    format!("{ppath}.choices"),
                    format!("a parameter needs a list of 1 to {MAX_CHOICES} `choices`; there is no free text"),
                );
            }
            for (i, c) in p.choices.iter().enumerate() {
                if c.trim().is_empty() || c.chars().count() > CHOICE_CAP || !printable(c) {
                    push(
                        Severity::Error,
                        Rule::OutOfRange,
                        format!("{ppath}.choices[{i}]"),
                        format!("a choice is printable text of 1 to {CHOICE_CAP} characters"),
                    );
                }
                if p.choices[..i].contains(c) {
                    push(
                        Severity::Error,
                        Rule::OutOfRange,
                        format!("{ppath}.choices[{i}]"),
                        format!("`{c}` is listed twice"),
                    );
                }
            }
            if let Some(d) = &p.default {
                if !p.choices.contains(d) {
                    push(
                        Severity::Error,
                        Rule::OutOfRange,
                        format!("{ppath}.default"),
                        format!("the default `{d}` is not one of the choices"),
                    );
                }
            }
            if !used.contains(&pname.as_str()) {
                push(
                    Severity::Warning,
                    Rule::UnknownKey,
                    ppath.clone(),
                    format!("`run` never uses `{{param:{pname}}}`, so this choice changes nothing"),
                );
            }
            for key in p.unknown.keys() {
                push(
                    Severity::Warning,
                    Rule::UnknownKey,
                    format!("{ppath}.{key}"),
                    format!("unknown key `{key}` (kept, ignored)"),
                );
            }
        }
        if combination_count(def) > MAX_COMBINATIONS {
            push(
                Severity::Error,
                Rule::OutOfRange,
                format!("{apath}.params"),
                format!(
                    "the parameters allow {} ways to run; at most {MAX_COMBINATIONS}, so the confirm can list each exact command",
                    combination_count(def)
                ),
            );
        }
        if let Some(t) = &def.timeout {
            match parse_interval(t) {
                None => push(
                    Severity::Error,
                    Rule::InvalidDuration,
                    format!("{apath}.timeout"),
                    format!(
                        "`{t}` is not a duration; write a whole number and s, m, h or d (`30m`)"
                    ),
                ),
                Some(d) if d.is_zero() => push(
                    Severity::Error,
                    Rule::OutOfRange,
                    format!("{apath}.timeout"),
                    "a limit of zero would stop the action at once".into(),
                ),
                Some(_) => {}
            }
        }
        for key in def.unknown.keys() {
            push(
                Severity::Warning,
                Rule::UnknownKey,
                format!("{apath}.{key}"),
                format!("unknown key `{key}` (kept, ignored)"),
            );
        }
    }
    out
}

/// The value of each parameter for one call: what the call's `params`
/// carry under [`input_name`], else the parameter's default. A value that
/// is not one of the choices, a parameter with neither, an input naming
/// no parameter, or a value that is not text is refused: nothing outside
/// the definition's lists ever reaches the argv.
pub fn choose(def: &ActionDef, given: &Value) -> Result<IndexMap<String, String>, String> {
    if let Some(o) = given.as_object() {
        if let Some(k) = o
            .keys()
            .filter_map(|k| k.strip_prefix(INPUT_PREFIX))
            .find(|k| !def.params.contains_key(*k))
        {
            return Err(format!("`{k}` is not a parameter of this action"));
        }
    }
    let mut out = IndexMap::new();
    for (name, p) in &def.params {
        let value = match given.get(input_name(name)) {
            None | Some(Value::Null) => p
                .default
                .clone()
                .ok_or_else(|| format!("choose a value for `{name}` ({})", p.choices.join(", ")))?,
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(format!("the value for `{name}` must be one of its choices")),
        };
        if !p.choices.contains(&value) {
            return Err(format!(
                "`{}` is not one of the choices for `{name}` ({})",
                value.chars().take(CHOICE_CAP).collect::<String>(),
                p.choices.join(", ")
            ));
        }
        out.insert(name.clone(), value);
    }
    Ok(out)
}

/// One custom action, resolved for one run: what is spawned, where, with
/// what added to the environment, and for how long at most.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionRun {
    pub action: String,
    /// The component it belongs to; `None` for the whole stack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    pub label: String,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    #[serde(default)]
    pub env: IndexMap<String, String>,
    pub timeout_secs: u64,
    /// The value each parameter took.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub params: IndexMap<String, String>,
}

impl ActionRun {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }

    /// The argv as spawned: a relative program path with a folder in it is
    /// taken from the working directory, as for a script's verbs.
    pub fn spawn_argv(&self) -> Vec<String> {
        let mut argv = self.argv.clone();
        if let Some(first) = argv.first_mut() {
            let p = Path::new(first.as_str());
            let has_folder = first.contains('/') || first.contains('\\');
            if has_folder && p.is_relative() {
                *first = self.cwd.join(p).display().to_string();
            }
        }
        argv
    }

    /// The run as a job step's run block.
    pub fn run_block(&self) -> RunBlock {
        let title = match &self.component {
            Some(c) => format!("{c}: {}", self.label),
            None => self.label.clone(),
        };
        RunBlock::new(self.spawn_argv(), &self.cwd)
            .with_env(self.env.clone())
            .titled(title)
    }

    /// The argv as one line for a confirm: words with spaces are quoted.
    pub fn command_line(&self) -> String {
        self.argv
            .iter()
            .map(|w| {
                if w.is_empty() || w.contains(char::is_whitespace) {
                    format!("\"{w}\"")
                } else {
                    w.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A relative path with no `..`.
fn stays_inside(p: &Path) -> bool {
    !p.as_os_str().is_empty()
        && p.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Resolve action `name` of the stack (`component` `None`) or of one
/// component for this instance, with `values` for its parameters (checked
/// against the choices again here). A parameter word becomes exactly its
/// value, as one argv element; the value is never read for placeholders.
#[allow(clippy::too_many_arguments)]
pub fn prepare(
    inst: &ResolvedInstance,
    stack: &StackDef,
    project_dir: &Path,
    component: Option<&str>,
    name: &str,
    values: &IndexMap<String, String>,
    binding: &ScriptBinding,
    images: &IndexMap<String, String>,
) -> Result<ActionRun, String> {
    let def = find(stack, component, name).ok_or_else(|| match component {
        Some(c) => format!("`{c}` has no action `{name}`"),
        None => format!("the stack has no action `{name}`"),
    })?;
    if def.run.first().is_none_or(|w| w.trim().is_empty()) {
        return Err(format!("the action `{name}` runs nothing"));
    }
    if needs_interpreter(&def.run) {
        return Err(format!(
            "`{0}` is a PowerShell script, which does not run on its own; name the interpreter first, as in [powershell, -NoProfile, -File, {0}]",
            def.run[0]
        ));
    }
    for (p, v) in values {
        let ok = def.params.get(p).is_some_and(|d| d.choices.contains(v));
        if !ok {
            return Err(format!("`{p}` cannot be `{v}` for the action `{name}`"));
        }
    }
    let mut ctx = inst.context_for(component.unwrap_or_default());
    // An action runs on the host, whatever engine its component uses.
    ctx.host = Some(HostSide::Host);
    ctx.images = images.clone();
    if binding.item.is_some() {
        ctx.item = binding.item.clone();
    }
    ctx.branches = binding.branches.clone();
    ctx.worktrees = binding
        .worktrees
        .iter()
        .map(|(r, p)| (r.clone(), p.display().to_string()))
        .collect();
    let mut argv: Vec<String> = Vec::new();
    for word in &def.run {
        if let Some(p) = param_word(word) {
            let v = values
                .get(p)
                .ok_or_else(|| format!("no value was chosen for `{p}`"))?;
            argv.push(v.clone());
            continue;
        }
        if mentions(word, &|r| {
            matches!(
                r,
                Placeholder::Param(_) | Placeholder::Row | Placeholder::Rows
            )
        }) {
            return Err(format!(
                "`{word}` uses a parameter or a row inside a longer word, which an action does not take"
            ));
        }
        argv.push(placeholders::resolve(word, &ctx).map_err(|e| e.to_string())?);
    }
    let owner = component.and_then(|c| stack.components.get(c));
    let script = owner.filter(|d| d.driver == DriverKind::Script);
    let cwd = match owner.and_then(|d| d.cwd.as_ref()) {
        None => project_dir.to_path_buf(),
        Some(rel) if stays_inside(rel) => project_dir.join(rel),
        Some(rel) => {
            return Err(format!(
                "its cwd `{}` is not a folder inside the project",
                rel.display()
            ))
        }
    };
    let mut env = instance_env(inst, stack, images);
    env.insert(ITEM_ENV.to_string(), ctx.item.clone().unwrap_or_default());
    for (repo, path) in &binding.worktrees {
        env.insert(
            format!("{WORKTREE_ENV_PREFIX}{}", env_name(repo)),
            path.display().to_string(),
        );
    }
    if let Some(d) = script {
        for (k, template) in &d.env {
            env.insert(
                k.clone(),
                placeholders::resolve(template, &ctx).map_err(|e| e.to_string())?,
            );
        }
    }
    Ok(ActionRun {
        action: name.to_string(),
        component: component.map(str::to_string),
        label: def.label_or(name),
        argv,
        cwd,
        env,
        timeout_secs: def.time_limit().as_secs().max(1),
        params: values.clone(),
    })
}

/// The confirm of an action: its `say:` sentence (else "Run <label>"), then
/// the exact command each way it may run would spawn. `runs` holds one
/// resolved run per combination of choices ([`combinations`]).
pub fn confirm(def: &ActionDef, name: &str, runs: &[ActionRun]) -> String {
    let mut text = match def.say.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if s.ends_with(['.', '!', '?']) => s.to_string(),
        Some(s) => format!("{s}."),
        None => format!("Run {}.", def.label_or(name)),
    };
    match runs {
        [] => {}
        [only] if def.params.is_empty() => {
            text.push_str(&format!("\nRuns: {}", only.command_line()));
        }
        many => {
            text.push_str("\nRuns, by what you choose:");
            for r in many {
                let chosen = r
                    .params
                    .iter()
                    .map(|(k, v)| format!("{k} {v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                text.push_str(&format!("\n  {chosen}: {}", r.command_line()));
            }
        }
    }
    text
}

/// The inputs a call asks for: one `choice` per parameter, its default
/// preselected.
pub fn inputs(def: &ActionDef) -> Value {
    Value::Array(
        def.params
            .iter()
            .map(|(name, p)| {
                let mut v = serde_json::json!({
                    "name": input_name(name),
                    "label": p.label.clone().unwrap_or_else(|| name.clone()),
                    "kind": "choice",
                    "required": true,
                    "options": p.choices.iter().map(|c| serde_json::json!({ "value": c, "label": c })).collect::<Vec<_>>(),
                });
                if let Some(d) = &p.default {
                    v["default"] = Value::String(d.clone());
                }
                v
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn def(yaml: &str) -> ActionDef {
        crate::yaml::from_str(yaml).unwrap()
    }

    fn pull() -> ActionDef {
        def("label: Pull images\nrun: [node, scripts/pull.js, \"{param:env}\", --tag, \"{param:tag}\"]\nparams:\n  env: { choices: [qa, staging], default: qa }\n  tag: { choices: [latest, \"two words\"] }\n")
    }

    fn errors(actions: &str) -> Vec<String> {
        let map: IndexMap<String, ActionDef> = crate::yaml::from_str(actions).unwrap();
        validate(&map, "stacks.app.actions")
            .into_iter()
            .filter(|d| d.severity == Severity::Error)
            .map(|d| format!("{}: {}", d.path, d.message))
            .collect()
    }

    /// A choice outside the declared list is refused, so nothing the caller
    /// types can reach the argv.
    #[test]
    fn choose_refuses_a_value_off_the_list_or_a_parameter_it_lacks() {
        let d = pull();
        let err = choose(&d, &json!({ "param:env": "prod", "param:tag": "latest" })).unwrap_err();
        assert!(err.contains("not one of the choices"), "{err}");
        let err = choose(
            &d,
            &json!({ "param:env": "qa", "param:tag": "latest; rm -rf /" }),
        )
        .unwrap_err();
        assert!(err.contains("not one of the choices"), "{err}");
        let err = choose(&d, &json!({ "param:env": 3, "param:tag": "latest" })).unwrap_err();
        assert!(err.contains("one of its choices"), "{err}");
        let err = choose(&d, &json!({ "param:other": "x", "param:tag": "latest" })).unwrap_err();
        assert!(err.contains("not a parameter"), "{err}");
        // No default and nothing chosen: refused, never guessed.
        let err = choose(&d, &json!({ "param:env": "qa" })).unwrap_err();
        assert!(err.contains("choose a value for `tag`"), "{err}");
        // The default fills what was not sent.
        let ok = choose(&d, &json!({ "param:tag": "latest" })).unwrap();
        assert_eq!(ok["env"], "qa");
    }

    /// A parameter value is one argv element exactly: a value with spaces
    /// stays one word, and a value is never read for placeholders.
    #[test]
    fn a_parameter_word_is_replaced_whole_and_only_whole() {
        let d = pull();
        let vals: IndexMap<String, String> = [("env", "staging"), ("tag", "two words")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut words = Vec::new();
        for w in &d.run {
            match param_word(w) {
                Some(p) => words.push(vals[p].clone()),
                None => words.push(w.clone()),
            }
        }
        assert_eq!(
            words,
            ["node", "scripts/pull.js", "staging", "--tag", "two words"]
        );
        assert_eq!(param_word("{param:env}"), Some("env"));
        assert_eq!(param_word("--env={param:env}"), None);
    }

    /// A parameter used inside a longer word, an unknown parameter, a
    /// default outside the choices, free text (no choices) and too many
    /// ways to run are definition errors.
    #[test]
    fn a_custom_action_parameter_must_be_a_whole_word_with_fixed_choices() {
        let e = errors("pull:\n  run: [node, pull.js, \"--env={param:env}\"]\n  params:\n    env: { choices: [qa] }\n");
        assert!(
            e.iter()
                .any(|m| m.contains("run[2]") && m.contains("whole argv word")),
            "{e:?}"
        );
        let e = errors("pull:\n  run: [node, pull.js, \"{param:nope}\"]\n");
        assert!(e.iter().any(|m| m.contains("names no parameter")), "{e:?}");
        let e = errors("pull:\n  run: [node, pull.js, \"{param:env}\"]\n  params:\n    env: { choices: [qa], default: prod }\n");
        assert!(e.iter().any(|m| m.contains("default `prod`")), "{e:?}");
        let e = errors("pull:\n  run: [node, pull.js, \"{param:env}\"]\n  params:\n    env: {}\n");
        assert!(e.iter().any(|m| m.contains("no free text")), "{e:?}");
        let e = errors("pull:\n  run: [node, pull.js, \"{param:a}\", \"{param:b}\"]\n  params:\n    a: { choices: [p, q, r, s] }\n    b: { choices: [x, y, z, w] }\n");
        assert!(e.iter().any(|m| m.contains("16 ways")), "{e:?}");
        let e = errors("pull:\n  run: []\n");
        assert!(e.iter().any(|m| m.contains("runs nothing")), "{e:?}");
        let e = errors("pull:\n  run: [node, pull.js, \"{row}\"]\n");
        assert!(e.iter().any(|m| m.contains("`{row}`")), "{e:?}");
        assert!(errors("pull:\n  label: Pull\n  run: [node, pull.js, \"{param:env}\"]\n  params:\n    env: { choices: [qa, staging], default: qa }\n").is_empty());
    }

    #[test]
    fn the_confirm_lists_every_exact_command_it_may_run() {
        let d = def("say: Pull fresh images\nrun: [node, pull.js, \"{param:env}\"]\nparams:\n  env: { choices: [qa, staging] }\n");
        let runs: Vec<ActionRun> = combinations(&d)
            .into_iter()
            .map(|vals| ActionRun {
                action: "pull".into(),
                component: None,
                label: "pull".into(),
                argv: vec!["node".into(), "pull.js".into(), vals["env"].clone()],
                cwd: PathBuf::from("/p"),
                env: IndexMap::new(),
                timeout_secs: 60,
                params: vals,
            })
            .collect();
        assert_eq!(
            confirm(&d, "pull", &runs),
            "Pull fresh images.\nRuns, by what you choose:\n  env qa: node pull.js qa\n  env staging: node pull.js staging"
        );
        assert_eq!(inputs(&d)[0]["name"], "param:env");
        assert_eq!(inputs(&d)[0]["kind"], "choice");
    }
}
