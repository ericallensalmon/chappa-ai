//! The named facts conditions match on.
//!
//! One documented namespace, computed by the app before anything matches:
//! a definition can only name a fact listed in [`FACTS`], so a misspelt
//! name is a validation error rather than a row that silently never
//! matches. The list is versioned ([`FACTS_VERSION`]); a fact is added, not
//! renamed or retyped.
//!
//! Each fact has a type and a scope. The scope says when the fact is known:
//!
//! - [`FactScope::Item`]: as soon as the item arrives, so entry rules,
//!   values tables and routing tables may use it.
//! - [`FactScope::Run`]: once the automation run is under way (its branch,
//!   this step's visit count), so values and routing tables may use it.
//! - [`FactScope::Outcome`]: what the visit just reported, so only routing
//!   tables may use it.
//!
//! Facts an agent reports are typed fields of its report, never its free
//! text: routing reads what the app computed or parsed, so text in an
//! issue or a diff cannot name the next step.
//!
//! Beside the list, a source may declare item fields of its own; they are
//! the `source.<name>` facts ([`crate::source_fields`]), of the item's
//! scope, typed by the declaration of the source an automation names.

use std::collections::BTreeMap;
use std::fmt;

use stack_core::yaml::Value;

/// The version of the fact list below.
pub const FACTS_VERSION: u32 = 1;

/// A fact's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FactType {
    Text,
    /// A whole number, never negative.
    Number,
    Flag,
    /// A list of text.
    List,
}

impl FactType {
    pub fn as_str(self) -> &'static str {
        match self {
            FactType::Text => "text",
            FactType::Number => "number",
            FactType::Flag => "true/false",
            FactType::List => "list of text",
        }
    }
}

/// When a fact is known (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FactScope {
    Item,
    Run,
    Outcome,
}

/// One entry of the fact list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FactDef {
    pub name: &'static str,
    pub ty: FactType,
    pub scope: FactScope,
    pub about: &'static str,
}

const fn f(name: &'static str, ty: FactType, scope: FactScope, about: &'static str) -> FactDef {
    FactDef {
        name,
        ty,
        scope,
        about,
    }
}

use FactScope::{Item, Outcome, Run};
use FactType::{Flag, List, Number, Text};

/// Every fact a condition may name.
pub const FACTS: &[FactDef] = &[
    // The item.
    f("item.source", Text, Item, "the source the item came from"),
    f("item.kind", Text, Item, "work-item or pr"),
    f("item.repo", Text, Item, "the repository, as owner/name"),
    f("item.labels", List, Item, "the item's labels"),
    f("item.type", Text, Item, "the work item's type"),
    f("item.status", Text, Item, "the item's status in its source"),
    f(
        "item.age_days",
        Number,
        Item,
        "whole days since the item was created",
    ),
    f(
        "item.assigned_to_me",
        Flag,
        Item,
        "the source says the item is assigned to the person",
    ),
    // A pull request.
    f(
        "pr.role",
        Text,
        Item,
        "mine (the person wrote it) or reviewing (the person is asked to review it)",
    ),
    f("pr.author", Text, Item, "the pull request's author"),
    f("pr.state", Text, Item, "open, draft, merged or closed"),
    f("pr.target", Text, Item, "the branch it merges into"),
    f("pr.head", Text, Item, "the branch it merges from"),
    f("pr.checks", Text, Item, "pending, passing or failing"),
    f(
        "pr.threads.needs_me",
        Number,
        Item,
        "review threads waiting on the person",
    ),
    // Where a pull request came from.
    f(
        "origin.delegated",
        Flag,
        Item,
        "the pull request belongs to work this app handed to a delegate",
    ),
    f("origin.delegate", Text, Item, "the name of that delegate"),
    f("origin.run", Text, Item, "the automation run it belongs to"),
    // The change, once there is one.
    f("change.lines", Number, Item, "lines added and removed"),
    f("change.files", Number, Item, "files changed"),
    f("change.paths", List, Item, "the changed files' paths"),
    // The project's environments.
    f(
        "env.stale",
        Flag,
        Item,
        "an environment description is past its verify date",
    ),
    f(
        "env.kinds",
        List,
        Item,
        "the kinds of environment the project describes",
    ),
    // The automation run.
    f("run.branch", Text, Run, "the run's working branch"),
    f(
        "run.base",
        Text,
        Run,
        "the branch the run's work is based on",
    ),
    f(
        "run.executor",
        Text,
        Run,
        "where the step runs: local, or a delegate's name",
    ),
    f(
        "run.outcome",
        Text,
        Run,
        "how the previous step ended: ok, failed or stopped",
    ),
    f(
        "checks.failed",
        Number,
        Run,
        "how many checks failed on the run's pull request at its last `ci` gate",
    ),
    f(
        "checks.failing",
        List,
        Run,
        "the names of the checks that failed there",
    ),
    f(
        "visits",
        Number,
        Run,
        "how many times this step has run in this automation run, this visit included",
    ),
    // What the visit reported.
    f(
        "result",
        Text,
        Outcome,
        "a script or wait step's result: pass or fail",
    ),
    f(
        "findings.blocking",
        Number,
        Outcome,
        "open findings that block",
    ),
    f(
        "findings.questions",
        Number,
        Outcome,
        "open findings that are questions",
    ),
    f("findings.total", Number, Outcome, "all findings"),
    f(
        "verdicts.valid",
        Number,
        Outcome,
        "feedback comments judged valid",
    ),
    f(
        "verdicts.total",
        Number,
        Outcome,
        "feedback comments judged",
    ),
];

/// The fact named `name`, if there is one.
pub fn fact(name: &str) -> Option<&'static FactDef> {
    FACTS.iter().find(|d| d.name == name)
}

/// The smallest value a number fact can have: a visit count starts at 1.
pub fn number_floor(name: &str) -> i64 {
    if name == "visits" {
        1
    } else {
        0
    }
}

/// A fact's value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FactValue {
    Text(String),
    Number(i64),
    Flag(bool),
    List(Vec<String>),
}

impl FactValue {
    pub fn ty(&self) -> FactType {
        match self {
            FactValue::Text(_) => FactType::Text,
            FactValue::Number(_) => FactType::Number,
            FactValue::Flag(_) => FactType::Flag,
            FactValue::List(_) => FactType::List,
        }
    }

    pub fn text(s: &str) -> FactValue {
        FactValue::Text(s.to_owned())
    }

    pub fn list(items: &[&str]) -> FactValue {
        FactValue::List(items.iter().map(|s| (*s).to_owned()).collect())
    }
}

/// A fact that cannot be set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactError(pub String);

impl fmt::Display for FactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FactError {}

/// The facts of one moment of one automation run: only listed facts, each
/// of its listed type. A fact that is not set makes every condition on it
/// false.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts(BTreeMap<String, FactValue>);

impl Facts {
    pub fn new() -> Facts {
        Facts::default()
    }

    /// Set `name`, which must be a listed fact of `value`'s type, or a
    /// source field's fact (`source.<field>`, see
    /// [`crate::source_fields`]), whose type its source declared: the
    /// reading of a row checks it against the declaration before it is set.
    pub fn set(&mut self, name: &str, value: FactValue) -> Result<(), FactError> {
        if crate::source_fields::is_source_fact(name) {
            if crate::source_fields::field_of(name).is_none() {
                return Err(FactError(format!("`{name}` is not a source field")));
            }
        } else {
            let Some(def) = fact(name) else {
                return Err(FactError(format!("`{name}` is not a known fact")));
            };
            if def.ty != value.ty() {
                return Err(FactError(format!(
                    "`{name}` is {}, not {}",
                    def.ty.as_str(),
                    value.ty().as_str()
                )));
            }
        }
        if let FactValue::Number(n) = value {
            if n < number_floor(name) {
                return Err(FactError(format!(
                    "`{name}` cannot be below {}",
                    number_floor(name)
                )));
            }
        }
        self.0.insert(name.to_owned(), value);
        Ok(())
    }

    /// [`Facts::set`], chained.
    pub fn with(mut self, name: &str, value: FactValue) -> Result<Facts, FactError> {
        self.set(name, value)?;
        Ok(self)
    }

    pub fn get(&self, name: &str) -> Option<&FactValue> {
        self.0.get(name)
    }

    pub fn remove(&mut self, name: &str) -> Option<FactValue> {
        self.0.remove(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &FactValue)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The facts as a JSON object of fact name to value, as an automation
    /// run stores them.
    pub fn to_json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        for (k, v) in &self.0 {
            let v = match v {
                FactValue::Text(s) => serde_json::Value::String(s.clone()),
                FactValue::Number(n) => serde_json::Value::from(*n),
                FactValue::Flag(b) => serde_json::Value::Bool(*b),
                FactValue::List(items) => serde_json::Value::Array(
                    items
                        .iter()
                        .map(|s| serde_json::Value::String(s.clone()))
                        .collect(),
                ),
            };
            m.insert(k.clone(), v);
        }
        serde_json::Value::Object(m)
    }

    /// Read facts back from [`Facts::to_json`]'s form: listed facts only,
    /// each of its listed type.
    pub fn from_json(v: &serde_json::Value) -> Result<Facts, FactError> {
        let mut out = Facts::new();
        let Some(map) = v.as_object() else {
            return Err(FactError(
                "facts must be a map of fact name to value".into(),
            ));
        };
        for (name, v) in map {
            let value = match v {
                serde_json::Value::String(s) => FactValue::Text(s.clone()),
                serde_json::Value::Bool(b) => FactValue::Flag(*b),
                serde_json::Value::Number(n) => match n.as_i64() {
                    Some(i) => FactValue::Number(i),
                    None => return Err(FactError(format!("`{name}` must be a whole number"))),
                },
                serde_json::Value::Array(items) => FactValue::List(
                    items
                        .iter()
                        .map(|i| {
                            i.as_str().map(str::to_owned).ok_or_else(|| {
                                FactError(format!("`{name}` must be a list of text"))
                            })
                        })
                        .collect::<Result<_, _>>()?,
                ),
                _ => return Err(FactError(format!("`{name}` has no value"))),
            };
            out.set(name, value)?;
        }
        Ok(out)
    }

    /// Every fact of `other` set over these.
    pub fn merge(&mut self, other: &Facts) {
        for (k, v) in &other.0 {
            self.0.insert(k.clone(), v.clone());
        }
    }

    /// Read facts from a map of fact name to value (text, whole number,
    /// true/false, or a list of text). A text fact given a number or
    /// true/false reads it as its text, the way a typed field does.
    pub fn from_value(v: &Value) -> Result<Facts, FactError> {
        let mut out = Facts::new();
        if v.is_null() {
            return Ok(out);
        }
        let Some(map) = v.as_mapping() else {
            return Err(FactError(
                "facts must be a map of fact name to value".into(),
            ));
        };
        for (k, v) in map.iter() {
            let Some(name) = k.as_str() else {
                return Err(FactError("a fact name must be text".into()));
            };
            // A source field's type is its source's declaration; an example
            // gives it by the value it writes.
            let ty = match fact(name) {
                Some(def) => def.ty,
                None if crate::source_fields::is_source_fact(name) => match v {
                    Value::Number(_) => FactType::Number,
                    Value::Bool(_) => FactType::Flag,
                    Value::Sequence(_) => FactType::List,
                    _ => FactType::Text,
                },
                None => return Err(FactError(format!("`{name}` is not a known fact"))),
            };
            let value = match (ty, v) {
                (FactType::Text, Value::String(s)) => FactValue::Text(s.clone()),
                (FactType::Text, Value::Number(n)) => FactValue::Text(n.to_string()),
                (FactType::Text, Value::Bool(b)) => FactValue::Text(b.to_string()),
                (FactType::Number, Value::Number(n)) => match n.as_i64() {
                    Some(i) => FactValue::Number(i),
                    None => {
                        return Err(FactError(format!("`{name}` must be a whole number")));
                    }
                },
                (FactType::Flag, Value::Bool(b)) => FactValue::Flag(*b),
                (FactType::List, Value::Sequence(items)) => {
                    let mut list = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            Value::String(s) => list.push(s.clone()),
                            Value::Number(n) => list.push(n.to_string()),
                            Value::Bool(b) => list.push(b.to_string()),
                            _ => {
                                return Err(FactError(format!("`{name}` must be a list of text")));
                            }
                        }
                    }
                    FactValue::List(list)
                }
                (ty, _) => {
                    return Err(FactError(format!("`{name}` must be {}", ty.as_str())));
                }
            };
            out.set(name, value)?;
        }
        Ok(out)
    }
}
