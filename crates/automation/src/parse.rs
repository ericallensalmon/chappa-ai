//! Reading a definition, from YAML or from its canonical JSON.
//!
//! Parsing checks shape only: keys, types, names, sizes. Whether the
//! definition makes sense (targets exist, a fallback row is there, facts
//! are known, loops are bounded) is [`crate::validate`]'s job, so a person
//! sees every such problem at once instead of the first.
//!
//! Unknown keys are refused, so a misspelt `gate:` is an error instead of a
//! step that runs ungated.

use std::collections::BTreeMap;
use std::fmt;

use stack_core::yaml::{self, Mapping, Value};

use crate::facts::{self, FactType};
use crate::model::{
    Automation, AutomationFile, Compare, Comparison, Condition, Entry, Gate, Guard, Literal, Op,
    Publish, RouteRow, Step, StepKind, Trigger, ValuesRow,
};

/// Size caps on a definition. A definition may come from an agent or a
/// shared template, so its size is bounded before anything walks it.
pub struct Limits;

impl Limits {
    pub const MAX_AUTOMATIONS: usize = 256;
    pub const MAX_STEPS: usize = 256;
    pub const MAX_ENTRIES: usize = 64;
    /// Rows in one values or routing table.
    pub const MAX_ROWS: usize = 256;
    /// Conditions in one row.
    pub const MAX_CONDITIONS: usize = 64;
    /// Values set by one values row.
    pub const MAX_SET: usize = 32;
    /// Elements of an `in` list.
    pub const MAX_LIST: usize = 256;
    /// Bytes of one text value (a prompt, a command, a literal).
    pub const MAX_TEXT: usize = 16 * 1024;
    /// Characters of an id (automation, step, role, value name).
    pub const MAX_NAME: usize = 64;
}

/// A definition that does not have the right shape, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Where, as `automations.<id>.steps.<step>.next[1].goto`; empty for
    /// the document itself.
    pub path: String,
    pub message: String,
}

impl ParseError {
    fn at(path: &str, message: impl Into<String>) -> ParseError {
        ParseError {
            path: path.to_owned(),
            message: message.into(),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

impl std::error::Error for ParseError {}

/// Read a file holding an `automations:` section.
pub fn parse_file(text: &str) -> Result<AutomationFile, ParseError> {
    if text.trim().is_empty() {
        return Ok(AutomationFile::default());
    }
    let v: Value = yaml::from_str(text).map_err(|e| ParseError::at("", e.to_string()))?;
    file_from_value(&v)
}

/// Read one automation (its body, without the `automations:` wrapper).
pub fn parse_automation(text: &str) -> Result<Automation, ParseError> {
    let v: Value = yaml::from_str(text).map_err(|e| ParseError::at("", e.to_string()))?;
    automation_from_value(&v, "")
}

/// Read one automation from its canonical bytes
/// ([`crate::canonical::canonical_bytes`]). Duplicate keys are refused here
/// too.
pub fn parse_canonical(bytes: &[u8]) -> Result<Automation, ParseError> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| ParseError::at("", e.to_string()))?;
    automation_from_value(&v, "")
}

/// A file's `automations:` section from an untyped value.
pub fn file_from_value(v: &Value) -> Result<AutomationFile, ParseError> {
    let mut out = AutomationFile::default();
    if v.is_null() {
        return Ok(out);
    }
    let m = mapping(v, "")?;
    only_keys(m, &["automations"], "")?;
    let Some(all) = m.get("automations") else {
        return Ok(out);
    };
    if all.is_null() {
        return Ok(out);
    }
    let all = mapping(all, "automations")?;
    if all.len() > Limits::MAX_AUTOMATIONS {
        return Err(ParseError::at(
            "automations",
            format!("more than {} automations", Limits::MAX_AUTOMATIONS),
        ));
    }
    for (id, body) in keyed(all, "automations")? {
        let path = join("automations", id);
        name(id, &path)?;
        out.automations
            .insert(id.to_owned(), automation_from_value(body, &path)?);
    }
    Ok(out)
}

/// One automation from an untyped value; `path` prefixes error paths.
pub fn automation_from_value(v: &Value, path: &str) -> Result<Automation, ParseError> {
    let m = mapping(v, path)?;
    only_keys(
        m,
        &[
            "label",
            "description",
            "source",
            "entry",
            "steps",
            "publish",
        ],
        path,
    )?;
    let label = opt_text(m, "label", path)?;
    let description = opt_text(m, "description", path)?;
    let source = opt_name(m, "source", path)?;

    let entry_path = join(path, "entry");
    let mut entry = Vec::new();
    if let Some(list) = m.get("entry") {
        let items = sequence(list, &entry_path, Limits::MAX_ENTRIES)?;
        for (i, item) in items.iter().enumerate() {
            entry.push(entry_from_value(item, &index(&entry_path, i))?);
        }
    }

    let steps_path = join(path, "steps");
    let mut steps = BTreeMap::new();
    if let Some(all) = m.get("steps") {
        let all = mapping(all, &steps_path)?;
        if all.len() > Limits::MAX_STEPS {
            return Err(ParseError::at(
                &steps_path,
                format!("more than {} steps", Limits::MAX_STEPS),
            ));
        }
        for (id, body) in keyed(all, &steps_path)? {
            let p = join(&steps_path, id);
            name(id, &p)?;
            steps.insert(id.to_owned(), step_from_value(body, &p)?);
        }
    }

    let publish = m
        .get("publish")
        .map(|v| publish_from_value(v, &join(path, "publish")))
        .transpose()?;

    Ok(Automation {
        label,
        description,
        source,
        entry,
        steps,
        publish,
    })
}

/// The keys a `publish` section takes. Nothing else is expressible: no
/// target branch, no merge, no list of protected branches to skip.
const PUBLISH_KEYS: [&str; 4] = ["forge", "repos", "branch_prefix", "writes"];

fn publish_from_value(v: &Value, path: &str) -> Result<Publish, ParseError> {
    let m = mapping(v, path)?;
    only_keys(m, &PUBLISH_KEYS, path)?;
    let forge = text(required(m, "forge", path)?, &join(path, "forge"))?;
    let repos = text(required(m, "repos", path)?, &join(path, "repos"))?;
    let branch_prefix = match m.get("branch_prefix") {
        Some(b) => text(b, &join(path, "branch_prefix"))?,
        None => String::new(),
    };
    let wp = join(path, "writes");
    let mut writes = Vec::new();
    for (i, w) in sequence(required(m, "writes", path)?, &wp, Limits::MAX_LIST)?
        .iter()
        .enumerate()
    {
        let p = index(&wp, i);
        let t = text(w, &p)?;
        if t.len() > Limits::MAX_NAME {
            return Err(ParseError::at(&p, "not a write operation"));
        }
        writes.push(t);
    }
    writes.sort();
    writes.dedup();
    Ok(Publish {
        forge,
        repos,
        branch_prefix,
        writes,
    })
}

fn entry_from_value(v: &Value, path: &str) -> Result<Entry, ParseError> {
    let m = mapping(v, path)?;
    only_keys(m, &["on", "when", "at"], path)?;
    let on_path = join(path, "on");
    let on = required(m, "on", path)?;
    let on_text = text(on, &on_path)?;
    let on = Trigger::parse(&on_text).ok_or_else(|| {
        ParseError::at(
            &on_path,
            format!(
                "unknown trigger `{on_text}` (known: {})",
                Trigger::ALL.map(Trigger::as_str).join(", ")
            ),
        )
    })?;
    let when = match m.get("when") {
        Some(w) => conditions(w, &join(path, "when"))?,
        None => Vec::new(),
    };
    let at_path = join(path, "at");
    let at = text(required(m, "at", path)?, &at_path)?;
    name(&at, &at_path)?;
    Ok(Entry { on, when, at })
}

const STEP_KEYS: [&str; 12] = [
    "kind",
    "label",
    "run",
    "role",
    "prompt",
    "produces",
    "fresh",
    "differs_from",
    "compare",
    "gate",
    "values",
    "next",
];

fn step_from_value(v: &Value, path: &str) -> Result<Step, ParseError> {
    let m = mapping(v, path)?;
    only_keys(m, &STEP_KEYS, path)?;
    let kind_path = join(path, "kind");
    let kind_text = text(required(m, "kind", path)?, &kind_path)?;
    let kind = StepKind::parse(&kind_text).ok_or_else(|| {
        ParseError::at(
            &kind_path,
            format!(
                "unknown step kind `{kind_text}` (known: {})",
                StepKind::ALL.map(StepKind::as_str).join(", ")
            ),
        )
    })?;
    let mut step = Step::new(kind);
    step.label = opt_text(m, "label", path)?;
    step.run = opt_text(m, "run", path)?;
    step.role = opt_name(m, "role", path)?;
    step.prompt = opt_text(m, "prompt", path)?;
    step.produces = opt_name(m, "produces", path)?;
    if let Some(f) = m.get("fresh") {
        step.fresh = flag(f, &join(path, "fresh"))?;
    }
    step.differs_from = opt_name(m, "differs_from", path)?;
    if let Some(c) = m.get("compare") {
        let p = join(path, "compare");
        let cm = mapping(c, &p)?;
        only_keys(cm, &["head", "base"], &p)?;
        step.compare = Some(Compare {
            head: field_name(required(cm, "head", &p)?, &join(&p, "head"))?,
            base: field_name(required(cm, "base", &p)?, &join(&p, "base"))?,
        });
    }
    if let Some(g) = m.get("gate") {
        let p = join(path, "gate");
        let g = text(g, &p)?;
        step.gate = Gate::parse(&g).ok_or_else(|| {
            ParseError::at(
                &p,
                format!(
                    "unknown gate `{g}` (known: {})",
                    Gate::ALL.map(Gate::as_str).join(", ")
                ),
            )
        })?;
    }
    if let Some(rows) = m.get("values") {
        let p = join(path, "values");
        for (i, row) in sequence(rows, &p, Limits::MAX_ROWS)?.iter().enumerate() {
            step.values.push(values_row(row, &index(&p, i))?);
        }
    }
    if let Some(rows) = m.get("next") {
        let p = join(path, "next");
        for (i, row) in sequence(rows, &p, Limits::MAX_ROWS)?.iter().enumerate() {
            step.next.push(route_row(row, &index(&p, i))?);
        }
    }
    Ok(step)
}

fn values_row(v: &Value, path: &str) -> Result<ValuesRow, ParseError> {
    let m = mapping(v, path)?;
    if let Some(set) = m.get("otherwise") {
        if m.contains_key("when") || m.contains_key("set") {
            return Err(ParseError::at(
                path,
                "a row is either `when` with `set`, or `otherwise`",
            ));
        }
        only_keys(m, &["otherwise"], path)?;
        return Ok(ValuesRow {
            guard: Guard::Otherwise,
            set: set_map(set, &join(path, "otherwise"))?,
        });
    }
    only_keys(m, &["when", "set"], path)?;
    let when = conditions(required(m, "when", path)?, &join(path, "when"))?;
    let set = set_map(required(m, "set", path)?, &join(path, "set"))?;
    Ok(ValuesRow {
        guard: Guard::When(when),
        set,
    })
}

fn set_map(v: &Value, path: &str) -> Result<BTreeMap<String, String>, ParseError> {
    let m = mapping(v, path)?;
    if m.len() > Limits::MAX_SET {
        return Err(ParseError::at(
            path,
            format!("more than {} values", Limits::MAX_SET),
        ));
    }
    let mut out = BTreeMap::new();
    for (k, val) in keyed(m, path)? {
        let p = join(path, k);
        name(k, &p)?;
        out.insert(k.to_owned(), scalar_text(val, &p)?);
    }
    Ok(out)
}

fn route_row(v: &Value, path: &str) -> Result<RouteRow, ParseError> {
    let m = mapping(v, path)?;
    let ask = opt_text(m, "ask", path)?;
    if let Some(target) = m.get("otherwise") {
        if m.contains_key("when") || m.contains_key("goto") {
            return Err(ParseError::at(
                path,
                "a row is either `when` with `goto`, or `otherwise`",
            ));
        }
        only_keys(m, &["otherwise", "ask"], path)?;
        let p = join(path, "otherwise");
        let goto = text(target, &p)?;
        name(&goto, &p)?;
        return Ok(RouteRow {
            guard: Guard::Otherwise,
            goto,
            ask,
        });
    }
    only_keys(m, &["when", "goto", "ask"], path)?;
    let when = conditions(required(m, "when", path)?, &join(path, "when"))?;
    let p = join(path, "goto");
    let goto = text(required(m, "goto", path)?, &p)?;
    name(&goto, &p)?;
    Ok(RouteRow {
        guard: Guard::When(when),
        goto,
        ask,
    })
}

/// A `when`: either a map of fact to test (`{item.repo: a}` is `eq`;
/// `{visits: {lt: 3}}` names the operator), or the stored form, a list of
/// conditions each tagged by its kind (`[{compare: {field, op, value}}]`).
/// The result is sorted with duplicates removed. Public so a rule outside a
/// definition (which items start which automation) reads its `when` the
/// same way a definition does.
pub fn conditions(v: &Value, path: &str) -> Result<Vec<Condition>, ParseError> {
    let mut out = Vec::new();
    match v {
        Value::Mapping(m) => {
            for (field, test) in keyed(m, path)? {
                let p = join(path, field);
                let field = field_name_text(field, &p)?;
                match test {
                    Value::Mapping(ops) => {
                        if ops.is_empty() {
                            return Err(ParseError::at(&p, "no operator given"));
                        }
                        for (op, lit) in keyed(ops, &p)? {
                            let op_path = join(&p, op);
                            let op = parse_op(op, &op_path)?;
                            let value = literal(lit, &op_path, true)?;
                            out.push(comparison(&field, op, value));
                        }
                    }
                    Value::Sequence(_) => {
                        return Err(ParseError::at(
                            &p,
                            "a list here is ambiguous: write `{in: [...]}` or `{has: ...}`",
                        ));
                    }
                    other => {
                        let value = literal(other, &p, false)?;
                        out.push(comparison(&field, Op::Eq, value));
                    }
                }
            }
        }
        Value::Sequence(items) => {
            for (i, item) in items.iter().enumerate() {
                out.push(tagged_condition(item, &index(path, i))?);
            }
        }
        other => {
            return Err(ParseError::at(
                path,
                format!(
                    "expected a map or a list of conditions, found {}",
                    kind(other)
                ),
            ));
        }
    }
    if out.is_empty() {
        return Err(ParseError::at(
            path,
            "no conditions: write `otherwise` for a row that always applies",
        ));
    }
    if out.len() > Limits::MAX_CONDITIONS {
        return Err(ParseError::at(
            path,
            format!("more than {} conditions", Limits::MAX_CONDITIONS),
        ));
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// One condition in its stored form: a map with one key, the kind.
fn tagged_condition(v: &Value, path: &str) -> Result<Condition, ParseError> {
    let m = mapping(v, path)?;
    let pairs = keyed(m, path)?;
    let [(kind_name, body)] = pairs.as_slice() else {
        return Err(ParseError::at(
            path,
            "a condition is a map with one key, its kind (for example `compare`)",
        ));
    };
    match *kind_name {
        "compare" => {
            let p = join(path, "compare");
            let cm = mapping(body, &p)?;
            only_keys(cm, &["field", "op", "value"], &p)?;
            let field = field_name(required(cm, "field", &p)?, &join(&p, "field"))?;
            let op_path = join(&p, "op");
            let op = parse_op(&text(required(cm, "op", &p)?, &op_path)?, &op_path)?;
            let value = literal(required(cm, "value", &p)?, &join(&p, "value"), true)?;
            Ok(comparison(&field, op, value))
        }
        other => Err(ParseError::at(
            path,
            format!("condition kind `{other}` is not supported by this version (known: compare)"),
        )),
    }
}

/// A comparison, with a number or true/false literal read as its text when
/// the fact is text (or a list of text), the way a typed field reads it.
fn comparison(field: &str, op: Op, value: Literal) -> Condition {
    let as_text = matches!(
        facts::fact(field).map(|d| d.ty),
        Some(FactType::Text | FactType::List)
    );
    let value = if as_text { to_text(value) } else { value };
    Condition::Compare(Comparison {
        field: field.to_owned(),
        op,
        value,
    })
}

fn to_text(v: Literal) -> Literal {
    match v {
        Literal::Number(n) => Literal::Text(n.to_string()),
        Literal::Flag(b) => Literal::Text(b.to_string()),
        Literal::List(items) => Literal::List(items.into_iter().map(to_text).collect()),
        t @ Literal::Text(_) => t,
    }
}

fn parse_op(op: &str, path: &str) -> Result<Op, ParseError> {
    Op::parse(op).ok_or_else(|| {
        ParseError::at(
            path,
            format!(
                "unknown operator `{op}` (known: {})",
                Op::ALL.map(Op::as_str).join(", ")
            ),
        )
    })
}

fn literal(v: &Value, path: &str, list_ok: bool) -> Result<Literal, ParseError> {
    match v {
        Value::String(s) => Ok(Literal::Text(bounded_text(s, path)?)),
        Value::Bool(b) => Ok(Literal::Flag(*b)),
        Value::Number(n) => n
            .as_i64()
            .map(Literal::Number)
            .ok_or_else(|| ParseError::at(path, "only whole numbers are allowed")),
        Value::Sequence(items) if list_ok => {
            if items.len() > Limits::MAX_LIST {
                return Err(ParseError::at(
                    path,
                    format!("more than {} values", Limits::MAX_LIST),
                ));
            }
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                out.push(literal(item, &index(path, i), false)?);
            }
            Ok(Literal::List(out))
        }
        other => Err(ParseError::at(
            path,
            format!(
                "expected text, a whole number or true/false, found {}",
                kind(other)
            ),
        )),
    }
}

// ------------------------------------------------------------- helpers

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "nothing",
        Value::Bool(_) => "true/false",
        Value::Number(_) => "a number",
        Value::String(_) => "text",
        Value::Sequence(_) => "a list",
        Value::Mapping(_) => "a map",
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn index(path: &str, i: usize) -> String {
    format!("{path}[{i}]")
}

fn mapping<'a>(v: &'a Value, path: &str) -> Result<&'a Mapping, ParseError> {
    v.as_mapping()
        .ok_or_else(|| ParseError::at(path, format!("expected a map, found {}", kind(v))))
}

fn sequence<'a>(v: &'a Value, path: &str, max: usize) -> Result<&'a Vec<Value>, ParseError> {
    let items = v
        .as_sequence()
        .ok_or_else(|| ParseError::at(path, format!("expected a list, found {}", kind(v))))?;
    if items.len() > max {
        return Err(ParseError::at(path, format!("more than {max} entries")));
    }
    Ok(items)
}

/// A map's entries, every key text.
fn keyed<'a>(m: &'a Mapping, path: &str) -> Result<Vec<(&'a str, &'a Value)>, ParseError> {
    m.iter()
        .map(|(k, v)| {
            k.as_str().map(|k| (k, v)).ok_or_else(|| {
                ParseError::at(path, format!("a key must be text, found {}", kind(k)))
            })
        })
        .collect()
}

fn only_keys(m: &Mapping, allowed: &[&str], path: &str) -> Result<(), ParseError> {
    for (k, _) in keyed(m, path)? {
        if !allowed.contains(&k) {
            return Err(ParseError::at(
                &join(path, k),
                format!("unknown key `{k}` (expected: {})", allowed.join(", ")),
            ));
        }
    }
    Ok(())
}

fn required<'a>(m: &'a Mapping, key: &str, path: &str) -> Result<&'a Value, ParseError> {
    m.get(key)
        .ok_or_else(|| ParseError::at(path, format!("`{key}` is required")))
}

fn bounded_text(s: &str, path: &str) -> Result<String, ParseError> {
    if s.len() > Limits::MAX_TEXT {
        return Err(ParseError::at(
            path,
            format!("longer than {} bytes", Limits::MAX_TEXT),
        ));
    }
    Ok(s.to_owned())
}

fn text(v: &Value, path: &str) -> Result<String, ParseError> {
    match v {
        Value::String(s) => bounded_text(s, path),
        other => Err(ParseError::at(
            path,
            format!("expected text, found {}", kind(other)),
        )),
    }
}

/// Text, with a number or true/false read as its text (a typed text field).
fn scalar_text(v: &Value, path: &str) -> Result<String, ParseError> {
    match v {
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        other => text(other, path),
    }
}

fn opt_text(m: &Mapping, key: &str, path: &str) -> Result<Option<String>, ParseError> {
    m.get(key).map(|v| text(v, &join(path, key))).transpose()
}

fn opt_name(m: &Mapping, key: &str, path: &str) -> Result<Option<String>, ParseError> {
    let p = join(path, key);
    match m.get(key) {
        None => Ok(None),
        Some(v) => {
            let t = text(v, &p)?;
            name(&t, &p)?;
            Ok(Some(t))
        }
    }
}

fn flag(v: &Value, path: &str) -> Result<bool, ParseError> {
    v.as_bool()
        .ok_or_else(|| ParseError::at(path, format!("expected true or false, found {}", kind(v))))
}

/// Whether `s` is an id: 1 to [`Limits::MAX_NAME`] characters of ASCII
/// letters, digits, `-` and `_`, starting with a letter or digit.
pub fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    s.len() <= Limits::MAX_NAME
        && first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn name(s: &str, path: &str) -> Result<(), ParseError> {
    if is_name(s) {
        Ok(())
    } else {
        Err(ParseError::at(
            path,
            format!(
                "`{s}` is not a valid name (letters, digits, - and _, at most {} characters)",
                Limits::MAX_NAME
            ),
        ))
    }
}

/// A fact name's syntax: names joined by `.`. Whether it is a known fact
/// is the validator's question.
fn field_name_text(s: &str, path: &str) -> Result<String, ParseError> {
    if s.len() <= 4 * Limits::MAX_NAME && !s.is_empty() && s.split('.').all(is_name) {
        Ok(s.to_owned())
    } else {
        Err(ParseError::at(path, format!("`{s}` is not a fact name")))
    }
}

fn field_name(v: &Value, path: &str) -> Result<String, ParseError> {
    field_name_text(&text(v, path)?, path)
}
