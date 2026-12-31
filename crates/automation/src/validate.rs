//! The validator: everything wrong with a parsed definition, at once.
//!
//! Errors make a definition unusable (the engine refuses it, an approval is
//! not offered); warnings are shown but do not block.
//!
//! What it finds:
//!
//! - an entry or a row naming a step that does not exist;
//! - a routing table without an `otherwise` row;
//! - rows that can never match: a row after `otherwise`, a row whose
//!   conditions contradict each other, a row that an earlier row always
//!   matches first (its conditions include all of the earlier row's), and
//!   in a values table a row whose every value an earlier such row sets;
//! - a condition on a fact that is not listed, not known yet where it is
//!   used, or of another type than the operator needs; a `source.<field>`
//!   fact counts as listed only when the automation names its source
//!   (`source:`) and the caller says that source declares the field
//!   ([`validate_with`]), with the type it declares;
//! - any cycle of steps that can go round without a visit limit;
//! - step fields that do not fit the step's kind.
//!
//! **Cycles.** A routing row is limited when it carries an upper bound on
//! `visits` (`lt`, `le`, `eq` or `in`): it can be taken only while the step
//! has run fewer than that many times, so at most that many times in one
//! automation run. Every cycle must pass through at least one limited row.
//! Equivalently, the steps joined by unlimited rows alone form no cycle,
//! which is what is checked: any endless walk would, after its limited rows
//! ran out, go round unlimited rows forever.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::eval::glob_match;
use crate::facts::{self, FactScope, FactType};
use crate::model::{
    is_value_name, publishing_builtin, Automation, Batching, Comparison, Condition, Gate, Guard,
    Literal, Op, Publish, StepKind, DRAFT_REPLIES, FEEDBACK_FROM, MODE_BRANCH_ONLY, MODE_DRAFT,
    POST_REVIEW, PUBLISH_MODES, PUBLISH_PR, PUBLISH_WRITES, PUSH_BRANCH, RESERVED_TARGETS,
    WRITE_OPEN_PR, WRITE_PUSH, WRITE_REPLY, WRITE_REVIEW_COMMENTS,
};
use crate::source_fields::{self, Declared};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
}

/// What kind of problem, for a caller that reacts to some differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Code {
    NoEntry,
    UnknownStep,
    ReservedStepName,
    MissingFallback,
    NeverMatches,
    UnknownFact,
    FactNotKnownHere,
    WrongType,
    UnknownValueName,
    EmptyRow,
    AskWithoutPerson,
    UnboundedCycle,
    MissingRun,
    MissingRole,
    NotForThisKind,
    Unreachable,
    /// The `publish` section, or a publishing step, is not usable as
    /// written.
    Publish,
    /// Something an automation can never do: merge, or push onto a
    /// default or protected branch.
    NotExpressible,
    /// A gate this automation cannot use as written.
    GateUnavailable,
    /// A value a values row sets that its name does not take.
    BadValue,
    /// The definition needs a higher feature level than the engine runs.
    EngineLevel,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::NoEntry => "no-entry",
            Code::UnknownStep => "unknown-step",
            Code::ReservedStepName => "reserved-step-name",
            Code::MissingFallback => "missing-fallback",
            Code::NeverMatches => "never-matches",
            Code::UnknownFact => "unknown-fact",
            Code::FactNotKnownHere => "fact-not-known-here",
            Code::WrongType => "wrong-type",
            Code::UnknownValueName => "unknown-value-name",
            Code::EmptyRow => "empty-row",
            Code::AskWithoutPerson => "ask-without-person",
            Code::UnboundedCycle => "unbounded-cycle",
            Code::MissingRun => "missing-run",
            Code::MissingRole => "missing-role",
            Code::NotForThisKind => "not-for-this-kind",
            Code::Unreachable => "unreachable",
            Code::Publish => "publish",
            Code::NotExpressible => "not-expressible",
            Code::GateUnavailable => "gate-unavailable",
            Code::BadValue => "bad-value",
            Code::EngineLevel => "engine-level",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Code::Unreachable => Severity::Warning,
            _ => Severity::Error,
        }
    }
}

/// Where in the definition.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Location {
    Automation,
    /// An entry, by index.
    Entry(usize),
    Step(String),
    /// A values row: step, row index.
    Values(String, usize),
    /// A routing row: step, row index.
    Next(String, usize),
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::Automation => f.write_str("automation"),
            Location::Entry(i) => write!(f, "entry {}", i + 1),
            Location::Step(s) => write!(f, "step `{s}`"),
            Location::Values(s, i) => write!(f, "step `{s}`, values row {}", i + 1),
            Location::Next(s, i) => write!(f, "step `{s}`, routing row {}", i + 1),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub severity: Severity,
    pub code: Code,
    pub at: Location,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.at, self.message)
    }
}

/// Whether any problem is an error.
pub fn has_errors(problems: &[Problem]) -> bool {
    problems.iter().any(|p| p.severity == Severity::Error)
}

struct Out(Vec<Problem>);

impl Out {
    fn push(&mut self, code: Code, at: Location, message: impl Into<String>) {
        self.0.push(Problem {
            severity: code.severity(),
            code,
            at,
            message: message.into(),
        });
    }
}

/// Every problem with `a` for an engine running feature level `engine`:
/// what [`validate`] finds, and a refusal when the definition needs a
/// higher level ([`crate::level`]).
pub fn for_engine(a: &Automation, engine: crate::level::Level) -> Vec<Problem> {
    for_engine_with(a, engine, None)
}

/// [`for_engine`], told the fields `a`'s source declares ([`validate_with`]).
pub fn for_engine_with(
    a: &Automation,
    engine: crate::level::Level,
    fields: Option<&Declared>,
) -> Vec<Problem> {
    let mut out = Out(validate_with(a, fields));
    if let Some(why) = crate::level::refusal(crate::level::needed(a), engine) {
        out.push(Code::EngineLevel, Location::Automation, why);
    }
    out.0
}

/// Every problem with `a`, errors and warnings, in definition order. No
/// source is known to declare anything, so every `source.<field>`
/// condition is refused.
pub fn validate(a: &Automation) -> Vec<Problem> {
    validate_with(a, None)
}

/// The fact names conditions may use: the listed facts, and the fields the
/// automation's source declares.
struct Known<'a> {
    source: Option<&'a str>,
    fields: Option<&'a Declared>,
}

impl Known<'_> {
    /// A fact's type and scope, or why it cannot be named.
    fn fact(&self, name: &str) -> Result<(FactType, FactScope), String> {
        if !source_fields::is_source_fact(name) {
            return facts::fact(name)
                .map(|d| (d.ty, d.scope))
                .ok_or_else(|| format!("`{name}` is not a known fact"));
        }
        let Some(source) = self.source else {
            return Err(format!(
                "`{name}` is a source's field: name the source with `source: <id>` at the top of the automation"
            ));
        };
        let Some(fields) = self.fields else {
            return Err(format!(
                "`{name}`: the fields of source `{source}` are not known (it is not trusted and running now)"
            ));
        };
        fields
            .fact_type(name)
            .map(|t| (t, FactScope::Item))
            .ok_or_else(|| format!("`{name}` is not a field source `{source}` declares"))
    }
}

/// Every problem with `a`, told `fields`: what `a`'s source (`source:`)
/// declares, `None` when it is not known.
pub fn validate_with(a: &Automation, fields: Option<&Declared>) -> Vec<Problem> {
    let mut out = Out(Vec::new());
    let known = Known {
        source: a.source.as_deref(),
        fields,
    };

    if a.entry.is_empty() {
        out.push(
            Code::NoEntry,
            Location::Automation,
            "there is no entry: nothing can start this automation",
        );
    }
    for id in a.steps.keys() {
        if RESERVED_TARGETS.contains(&id.as_str()) {
            out.push(
                Code::ReservedStepName,
                Location::Step(id.clone()),
                format!("`{id}` is a reserved target and cannot name a step"),
            );
        }
    }
    let is_step = |name: &str| a.steps.contains_key(name) && !RESERVED_TARGETS.contains(&name);

    // Entries.
    for (i, e) in a.entry.iter().enumerate() {
        let at = Location::Entry(i);
        if !is_step(&e.at) {
            out.push(
                Code::UnknownStep,
                at.clone(),
                format!("starts at `{}`, which is not a step", e.at),
            );
        }
        let typed = check_conditions(&known, &e.when, FactScope::Item, &at, &mut out);
        if typed && !satisfiable(&e.when) {
            out.push(
                Code::NeverMatches,
                at.clone(),
                "its conditions contradict each other",
            );
        } else if let Some(j) =
            (0..i).find(|&j| a.entry[j].on == e.on && subset(&a.entry[j].when, &e.when))
        {
            out.push(
                Code::NeverMatches,
                at,
                format!(
                    "entry {} takes every `{}` item this one would",
                    j + 1,
                    e.on.as_str()
                ),
            );
        }
    }

    for (id, st) in a.steps.iter() {
        let at = Location::Step(id.clone());
        match st.kind {
            StepKind::Script if st.run.is_none() => {
                out.push(Code::MissingRun, at.clone(), "a script step needs `run`");
            }
            StepKind::Agent if st.role.is_none() => {
                out.push(Code::MissingRole, at.clone(), "an agent step needs `role`");
            }
            _ => {}
        }
        if st.kind != StepKind::Agent {
            let agent_only = [
                ("role", st.role.is_some()),
                ("prompt", st.prompt.is_some()),
                ("fresh", st.fresh),
                ("differs_from", st.differs_from.is_some()),
            ];
            for (field, set) in agent_only {
                if set {
                    out.push(
                        Code::NotForThisKind,
                        at.clone(),
                        format!("`{field}` is only for agent steps"),
                    );
                }
            }
        }
        if let Some(other) = &st.differs_from {
            match a.steps.get(other) {
                Some(o) if o.kind == StepKind::Agent && other != id => {}
                _ => out.push(
                    Code::UnknownStep,
                    at.clone(),
                    format!("`differs_from: {other}` must name another agent step"),
                ),
            }
        }
        if let Some(c) = &st.compare {
            for f in [&c.head, &c.base] {
                match facts::fact(f) {
                    Some(d) if d.ty == FactType::Text && d.scope != FactScope::Outcome => {}
                    _ => out.push(
                        Code::UnknownFact,
                        at.clone(),
                        format!(
                            "`compare` names `{f}`, which is not a text fact of the item or run"
                        ),
                    ),
                }
            }
        }

        // Values.
        for (i, row) in st.values.iter().enumerate() {
            let at = Location::Values(id.clone(), i);
            if row.set.is_empty() {
                out.push(Code::EmptyRow, at.clone(), "the row sets nothing");
                continue;
            }
            for (k, v) in &row.set {
                if !is_value_name(k) {
                    out.push(
                        Code::UnknownValueName,
                        at.clone(),
                        format!("`{k}` is not a value a step takes"),
                    );
                }
                if let Some(why) = value_refusal(k, v) {
                    out.push(Code::BadValue, at.clone(), why);
                }
            }
            let conds = row.guard.conditions();
            let typed = check_conditions(&known, conds, FactScope::Run, &at, &mut out);
            if typed && !satisfiable(conds) {
                out.push(
                    Code::NeverMatches,
                    at,
                    "its conditions contradict each other",
                );
                continue;
            }
            // Every value it sets is set first by an earlier row that
            // always matches when this one does.
            let covered = row.set.keys().all(|k| {
                st.values[..i]
                    .iter()
                    .any(|e| e.set.contains_key(k) && subset(e.guard.conditions(), conds))
            });
            if covered {
                out.push(
                    Code::NeverMatches,
                    at,
                    "earlier rows always set every value this row sets",
                );
            }
        }

        // Routing.
        let next_at = |i: usize| Location::Next(id.clone(), i);
        if !st.next.iter().any(|r| r.guard.is_otherwise()) {
            out.push(
                Code::MissingFallback,
                at.clone(),
                "the routing table has no `otherwise` row, so an item could match no row",
            );
        }
        for (i, row) in st.next.iter().enumerate() {
            let at = next_at(i);
            if !RESERVED_TARGETS.contains(&row.goto.as_str()) && !is_step(&row.goto) {
                out.push(
                    Code::UnknownStep,
                    at.clone(),
                    format!("goes to `{}`, which is not a step", row.goto),
                );
            }
            if row.ask.is_some() && row.goto != crate::model::NEEDS_YOU {
                out.push(
                    Code::AskWithoutPerson,
                    at.clone(),
                    "`ask` is only shown when the row goes to needs-you",
                );
            }
            let conds = row.guard.conditions();
            let typed = check_conditions(&known, conds, FactScope::Outcome, &at, &mut out);
            if typed && !satisfiable(conds) {
                out.push(
                    Code::NeverMatches,
                    at,
                    "its conditions contradict each other",
                );
            } else if let Some(j) = (0..i).find(|&j| subset(st.next[j].guard.conditions(), conds)) {
                let msg = if st.next[j].guard.is_otherwise() {
                    "it comes after `otherwise`".to_owned()
                } else {
                    format!("row {} always matches first", j + 1)
                };
                out.push(Code::NeverMatches, at, msg);
            }
        }
    }

    publishing(a, &mut out);
    unbounded_cycles(a, &mut out);
    unreachable_steps(a, &mut out);
    out.0
}

/// First parts of branch names forges keep as a default or protect. A
/// branch prefix starting with one could push onto such a branch's
/// namespace, so it is not expressible; a push to the remote's actual
/// default branch is refused again when it is made.
pub const PROTECTED_BRANCH_NAMES: [&str; 17] = [
    "main",
    "master",
    "trunk",
    "default",
    "develop",
    "development",
    "dev",
    "release",
    "releases",
    "production",
    "prod",
    "stable",
    "staging",
    "hotfix",
    "hotfixes",
    "gh-pages",
    "head",
];

/// Why `value` is not one `name` takes, for the names whose values are a
/// fixed set: how feedback is grouped, and whose feedback is acted on.
fn value_refusal(name: &str, value: &str) -> Option<String> {
    match name {
        "batching" => Batching::parse(value).err(),
        "feedback_from" if !FEEDBACK_FROM.contains(&value.trim()) => Some(format!(
            "`feedback_from: {value}` is not whose feedback to act on (known: {})",
            FEEDBACK_FROM.join(", ")
        )),
        _ => None,
    }
}

/// The modes a publishing step's values can give it: every `mode` its
/// values rows set, and the default (`draft`) when a fact could leave it
/// unset (no `otherwise` row sets it).
pub fn publish_modes(st: &crate::model::Step) -> BTreeSet<String> {
    let mut modes: BTreeSet<String> = st
        .values
        .iter()
        .filter_map(|r| r.set.get("mode").cloned())
        .collect();
    let always_set = st
        .values
        .iter()
        .any(|r| r.guard.is_otherwise() && r.set.contains_key("mode"));
    if !always_set {
        modes.insert(MODE_DRAFT.to_owned());
    }
    modes
}

/// The write operations a publishing step needs, given the modes it can
/// publish in.
pub fn writes_needed(builtin: &str, modes: &BTreeSet<String>) -> Vec<&'static str> {
    match builtin {
        PUBLISH_PR => {
            if modes.iter().all(|m| m == MODE_BRANCH_ONLY) {
                vec![WRITE_PUSH]
            } else {
                vec![WRITE_PUSH, WRITE_OPEN_PR]
            }
        }
        PUSH_BRANCH => vec![WRITE_PUSH],
        POST_REVIEW => vec![WRITE_REVIEW_COMMENTS],
        DRAFT_REPLIES => vec![WRITE_REPLY],
        _ => Vec::new(),
    }
}

/// Whether `p` is a repository pattern: `owner/name`, each part letters,
/// digits, `-`, `_`, `.` and the wildcards `*` and `?`.
pub fn valid_repo_pattern(p: &str) -> bool {
    let part = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '*' | '?'))
    };
    matches!(p.split_once('/'), Some((o, r)) if part(o) && part(r))
}

/// Why `prefix` cannot be a branch prefix, if it cannot.
pub fn branch_prefix_refusal(prefix: &str) -> Option<(Code, String)> {
    let shape = |why: &str| Some((Code::Publish, format!("`branch_prefix: {prefix}` {why}")));
    if prefix.is_empty() {
        return shape("is empty");
    }
    if !prefix.ends_with('/') {
        return shape("must end with `/`, so the branches it allows are a namespace of their own");
    }
    if prefix.len() > 100
        || prefix.starts_with(['/', '-', '.'])
        || prefix.contains("..")
        || prefix.contains("//")
        || !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
    {
        return shape("is not the start of a branch name (letters, digits, `-`, `_`, `.` and `/`)");
    }
    let first = prefix
        .split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if first == "refs" || PROTECTED_BRANCH_NAMES.contains(&first.as_str()) {
        return Some((
            Code::NotExpressible,
            format!(
                "`branch_prefix: {prefix}` could name a default or protected branch; an automation pushes only to branches of its own"
            ),
        ));
    }
    None
}

fn check_publish_section(p: &Publish, out: &mut Out) {
    let at = Location::Automation;
    if !crate::parse::is_name(&p.forge) {
        out.push(
            Code::Publish,
            at.clone(),
            format!("`publish.forge: {}` must name a source by its id", p.forge),
        );
    }
    if !valid_repo_pattern(&p.repos) {
        out.push(
            Code::Publish,
            at.clone(),
            format!(
                "`publish.repos: {}` must be a repository pattern, owner/name (`*` and `?` allowed)",
                p.repos
            ),
        );
    }
    if p.writes.is_empty() {
        out.push(
            Code::Publish,
            at.clone(),
            "`publish.writes` allows nothing; list the writes it may make",
        );
    }
    for w in &p.writes {
        if w.to_ascii_lowercase().contains("merge") {
            out.push(
                Code::NotExpressible,
                at.clone(),
                format!("`{w}`: an automation never merges; a person does"),
            );
        } else if !PUBLISH_WRITES.contains(&w.as_str()) {
            out.push(
                Code::Publish,
                at.clone(),
                format!(
                    "`{w}` is not a write an automation can make (known: {})",
                    PUBLISH_WRITES.join(", ")
                ),
            );
        }
    }
    let pushes = p
        .writes
        .iter()
        .any(|w| w == WRITE_PUSH || w == WRITE_OPEN_PR);
    if pushes || !p.branch_prefix.is_empty() {
        if let Some((code, why)) = branch_prefix_refusal(&p.branch_prefix) {
            out.push(code, at, why);
        }
    }
}

/// The `publish` section, the publishing steps, and the gates that need a
/// published draft.
fn publishing(a: &Automation, out: &mut Out) {
    if let Some(p) = &a.publish {
        check_publish_section(p, out);
    }
    let mut draft_publishers = BTreeSet::new();
    for (id, st) in &a.steps {
        let Some(builtin) = publishing_builtin(st) else {
            continue;
        };
        let at = Location::Step(id.clone());
        let modes = publish_modes(st);
        if builtin == PUBLISH_PR {
            for m in &modes {
                if !PUBLISH_MODES.contains(&m.as_str()) {
                    out.push(
                        Code::Publish,
                        at.clone(),
                        format!(
                            "`mode: {m}` is not a way to publish (known: {})",
                            PUBLISH_MODES.join(", ")
                        ),
                    );
                }
            }
            if modes.contains(MODE_DRAFT) {
                draft_publishers.insert(id.clone());
            }
        }
        if let Some(p) = &a.publish {
            for need in writes_needed(builtin, &modes) {
                if !p.writes.iter().any(|w| w == need) {
                    out.push(
                        Code::Publish,
                        at.clone(),
                        format!("`publish.writes` does not allow `{need}`, which this step needs"),
                    );
                }
            }
        }
    }
    for (id, st) in &a.steps {
        if st.gate != Gate::Ci {
            continue;
        }
        if !draft_publishers.iter().any(|d| d != id) {
            out.push(
                Code::GateUnavailable,
                Location::Step(id.clone()),
                "the `ci` gate needs another step that publishes a draft pull request (`builtin:publish-pr` with `mode: draft`)",
            );
        }
    }
}

/// Check every comparison's fact, scope and types; whether all were fine
/// (so the row's satisfiability can be judged).
fn check_conditions(
    known: &Known<'_>,
    conds: &[Condition],
    scope: FactScope,
    at: &Location,
    out: &mut Out,
) -> bool {
    let mut ok = true;
    for c in conds {
        let Condition::Compare(cmp) = c;
        let (ty, fact_scope) = match known.fact(&cmp.field) {
            Ok(found) => found,
            Err(why) => {
                out.push(Code::UnknownFact, at.clone(), why);
                ok = false;
                continue;
            }
        };
        if fact_scope > scope {
            let here = match scope {
                FactScope::Item => "when an item arrives",
                FactScope::Run => "before the step runs",
                FactScope::Outcome => "here",
            };
            out.push(
                Code::FactNotKnownHere,
                at.clone(),
                format!("`{}` is not known {here}", cmp.field),
            );
            ok = false;
        }
        if let Err(why) = type_check(ty, cmp) {
            out.push(
                Code::WrongType,
                at.clone(),
                format!("`{}`: {why}", cmp.field),
            );
            ok = false;
        }
    }
    ok
}

fn type_check(ty: FactType, c: &Comparison) -> Result<(), String> {
    let scalar_of = |l: &Literal| match l {
        Literal::Text(_) => Some(FactType::Text),
        Literal::Number(_) => Some(FactType::Number),
        Literal::Flag(_) => Some(FactType::Flag),
        Literal::List(_) => None,
    };
    let want = |t: FactType| -> Result<(), String> {
        if scalar_of(&c.value) == Some(t) {
            Ok(())
        } else {
            Err(format!("`{}` needs {}", c.op.as_str(), t.as_str()))
        }
    };
    let want_list = |t: FactType| -> Result<(), String> {
        match &c.value {
            Literal::List(items) if items.iter().all(|i| scalar_of(i) == Some(t)) => Ok(()),
            _ => Err(format!("`in` needs a list of {}", t.as_str())),
        }
    };
    let not_for = || -> Result<(), String> {
        Err(format!(
            "`{}` does not apply to {}",
            c.op.as_str(),
            ty.as_str()
        ))
    };
    match (ty, c.op) {
        (FactType::Text, Op::Eq | Op::Ne | Op::Glob) => want(FactType::Text),
        (FactType::Text, Op::In) => want_list(FactType::Text),
        (FactType::Number, Op::Eq | Op::Ne | Op::Gt | Op::Lt | Op::Ge | Op::Le) => {
            want(FactType::Number)
        }
        (FactType::Number, Op::In) => want_list(FactType::Number),
        (FactType::Flag, Op::Eq | Op::Ne) => want(FactType::Flag),
        (FactType::List, Op::Has | Op::Glob) => want(FactType::Text),
        _ => not_for(),
    }
}

/// Whether every condition of `a` is also one of `b`'s (so whenever `b`
/// holds, `a` does). Both are sorted.
fn subset(a: &[Condition], b: &[Condition]) -> bool {
    a.iter().all(|c| b.binary_search(c).is_ok())
}

/// Whether some facts satisfy every condition. Exact for numbers, flags and
/// text compared by `eq`, `ne` and `in`; text patterns are checked against
/// the candidates those give, and otherwise assumed satisfiable.
fn satisfiable(conds: &[Condition]) -> bool {
    let mut by_field: BTreeMap<&str, Vec<&Comparison>> = BTreeMap::new();
    for c in conds {
        let Condition::Compare(cmp) = c;
        by_field.entry(cmp.field.as_str()).or_default().push(cmp);
    }
    by_field.into_iter().all(|(field, cs)| {
        match facts::fact(field).map(|d| d.ty) {
            Some(FactType::Number) => numbers_satisfiable(field, &cs),
            Some(FactType::Text) => text_satisfiable(&cs),
            Some(FactType::Flag) => flags_satisfiable(&cs),
            // A list can hold any elements at once.
            Some(FactType::List) | None => true,
        }
    })
}

fn intersect<T: Ord + Clone>(acc: Option<BTreeSet<T>>, with: BTreeSet<T>) -> Option<BTreeSet<T>> {
    Some(match acc {
        None => with,
        Some(a) => a.intersection(&with).cloned().collect(),
    })
}

fn numbers_satisfiable(field: &str, cs: &[&Comparison]) -> bool {
    let mut lo = facts::number_floor(field);
    let mut hi = i64::MAX;
    let mut allowed: Option<BTreeSet<i64>> = None;
    let mut excluded = BTreeSet::new();
    for c in cs {
        let list: BTreeSet<i64> = match &c.value {
            Literal::List(items) => items
                .iter()
                .filter_map(|i| match i {
                    Literal::Number(n) => Some(*n),
                    _ => None,
                })
                .collect(),
            _ => BTreeSet::new(),
        };
        let Literal::Number(v) = c.value else {
            if c.op == Op::In {
                allowed = intersect(allowed, list);
            }
            continue;
        };
        match c.op {
            Op::Eq => allowed = intersect(allowed, BTreeSet::from([v])),
            Op::Ne => {
                excluded.insert(v);
            }
            Op::Gt => match v.checked_add(1) {
                Some(n) => lo = lo.max(n),
                None => return false,
            },
            Op::Ge => lo = lo.max(v),
            Op::Lt => match v.checked_sub(1) {
                Some(n) => hi = hi.min(n),
                None => return false,
            },
            Op::Le => hi = hi.min(v),
            _ => {}
        }
    }
    if lo > hi {
        return false;
    }
    match allowed {
        Some(a) => a
            .iter()
            .any(|x| lo <= *x && *x <= hi && !excluded.contains(x)),
        None => {
            let size = hi as i128 - lo as i128 + 1;
            let gone = excluded.iter().filter(|x| lo <= **x && **x <= hi).count() as i128;
            size > gone
        }
    }
}

fn text_satisfiable(cs: &[&Comparison]) -> bool {
    let mut allowed: Option<BTreeSet<&str>> = None;
    let mut excluded = BTreeSet::new();
    let mut patterns = Vec::new();
    for c in cs {
        match (c.op, &c.value) {
            (Op::Eq, Literal::Text(t)) => {
                allowed = intersect(allowed, BTreeSet::from([t.as_str()]));
            }
            (Op::In, Literal::List(items)) => {
                let set = items
                    .iter()
                    .filter_map(|i| match i {
                        Literal::Text(t) => Some(t.as_str()),
                        _ => None,
                    })
                    .collect();
                allowed = intersect(allowed, set);
            }
            (Op::Ne, Literal::Text(t)) => {
                excluded.insert(t.as_str());
            }
            (Op::Glob, Literal::Text(p)) => patterns.push(p.as_str()),
            _ => {}
        }
    }
    match allowed {
        Some(a) => a
            .iter()
            .any(|t| !excluded.contains(t) && patterns.iter().all(|p| glob_match(p, t))),
        None => true,
    }
}

fn flags_satisfiable(cs: &[&Comparison]) -> bool {
    [false, true].into_iter().any(|x| {
        cs.iter().all(|c| match (c.op, &c.value) {
            (Op::Eq, Literal::Flag(b)) => x == *b,
            (Op::Ne, Literal::Flag(b)) => x != *b,
            _ => true,
        })
    })
}

/// Whether a routing row carries an upper bound on `visits`.
fn limited(guard: &Guard) -> bool {
    guard.conditions().iter().any(|c| {
        let Condition::Compare(cmp) = c;
        cmp.field == "visits" && matches!(cmp.op, Op::Lt | Op::Le | Op::Eq | Op::In)
    })
}

fn unbounded_cycles(a: &Automation, out: &mut Out) {
    let ids: Vec<&str> = a.steps.keys().map(String::as_str).collect();
    let pos = |s: &str| ids.binary_search(&s).ok();
    // Unlimited edges between steps.
    let mut edges: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); ids.len()];
    for (i, st) in a.steps.values().enumerate() {
        for row in &st.next {
            if limited(&row.guard) {
                continue;
            }
            if let Some(j) = pos(&row.goto) {
                edges[i].insert(j);
            }
        }
    }
    // reach[i]: steps reachable from i over one or more unlimited edges.
    let reach: Vec<BTreeSet<usize>> = (0..ids.len())
        .map(|start| {
            let mut seen = BTreeSet::new();
            let mut stack: Vec<usize> = edges[start].iter().copied().collect();
            while let Some(n) = stack.pop() {
                if seen.insert(n) {
                    stack.extend(edges[n].iter().copied());
                }
            }
            seen
        })
        .collect();
    let mut reported = BTreeSet::new();
    for i in 0..ids.len() {
        if !reach[i].contains(&i) || reported.contains(&i) {
            continue;
        }
        // The steps that go round with this one.
        let group: Vec<usize> = (0..ids.len())
            .filter(|&j| reach[i].contains(&j) && reach[j].contains(&i))
            .collect();
        reported.extend(group.iter().copied());
        let names: Vec<&str> = group.iter().map(|&j| ids[j]).collect();
        let message = if names.len() == 1 {
            format!(
                "`{}` can go to itself forever: add a row with a visit limit, for example `visits: {{lt: 3}}`",
                names[0]
            )
        } else {
            format!(
                "steps {} can go round forever: give one of their rows that goes round a visit limit, for example `visits: {{lt: 3}}`",
                names
                    .iter()
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        out.push(
            Code::UnboundedCycle,
            Location::Step(ids[i].to_owned()),
            message,
        );
    }
}

fn unreachable_steps(a: &Automation, out: &mut Out) {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<&str> = a.entry.iter().map(|e| e.at.as_str()).collect();
    while let Some(s) = stack.pop() {
        let Some(st) = a.steps.get(s) else {
            continue;
        };
        if seen.insert(s) {
            stack.extend(st.next.iter().map(|r| r.goto.as_str()));
        }
    }
    for id in a.steps.keys() {
        if !seen.contains(id.as_str()) {
            out.push(
                Code::Unreachable,
                Location::Step(id.clone()),
                "no entry or row leads here",
            );
        }
    }
}
