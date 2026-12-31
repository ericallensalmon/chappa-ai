//! The one serialisation every consumer shares, and its content hash.
//!
//! The canonical form is JSON with object keys sorted at every level and no
//! whitespace, written from the parsed definition: conditions in their
//! tagged stored form, sorted, defaults left out. So reformatting, key
//! order, comments and the shorthand a person wrote change nothing, and any
//! changed value changes the bytes. An approval binds to
//! [`content_hash`]; the diagram and the engine are handed the same bytes,
//! so what was shown is what was approved is what runs.

use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

use crate::model::{
    Automation, AutomationFile, Condition, Entry, Gate, Guard, Literal, Publish, RouteRow, Step,
    ValuesRow,
};

/// The format tag the hash is taken under. A change to what the canonical
/// form means gets a new tag, so an old approval cannot match a new
/// meaning.
pub const HASH_DOMAIN: &str = "chappa automation definition v1";

fn s(v: &str) -> Json {
    Json::String(v.to_owned())
}

fn literal(l: &Literal) -> Json {
    match l {
        Literal::Text(t) => s(t),
        Literal::Number(n) => Json::from(*n),
        Literal::Flag(b) => Json::Bool(*b),
        Literal::List(items) => Json::Array(items.iter().map(literal).collect()),
    }
}

fn condition(c: &Condition) -> Json {
    let body = match c {
        Condition::Compare(cmp) => {
            let mut m = Map::new();
            m.insert("field".into(), s(&cmp.field));
            m.insert("op".into(), s(cmp.op.as_str()));
            m.insert("value".into(), literal(&cmp.value));
            Json::Object(m)
        }
    };
    let mut m = Map::new();
    m.insert(c.kind().into(), body);
    Json::Object(m)
}

fn conditions(cs: &[Condition]) -> Json {
    Json::Array(cs.iter().map(condition).collect())
}

fn set(values: &std::collections::BTreeMap<String, String>) -> Json {
    Json::Object(values.iter().map(|(k, v)| (k.clone(), s(v))).collect())
}

fn values_row(r: &ValuesRow) -> Json {
    let mut m = Map::new();
    match &r.guard {
        Guard::Otherwise => {
            m.insert("otherwise".into(), set(&r.set));
        }
        Guard::When(cs) => {
            m.insert("when".into(), conditions(cs));
            m.insert("set".into(), set(&r.set));
        }
    }
    Json::Object(m)
}

fn route_row(r: &RouteRow) -> Json {
    let mut m = Map::new();
    match &r.guard {
        Guard::Otherwise => {
            m.insert("otherwise".into(), s(&r.goto));
        }
        Guard::When(cs) => {
            m.insert("when".into(), conditions(cs));
            m.insert("goto".into(), s(&r.goto));
        }
    }
    if let Some(ask) = &r.ask {
        m.insert("ask".into(), s(ask));
    }
    Json::Object(m)
}

fn opt(m: &mut Map<String, Json>, key: &str, v: &Option<String>) {
    if let Some(v) = v {
        m.insert(key.into(), s(v));
    }
}

/// A step as the canonical form holds it.
pub fn step_json(st: &Step) -> Json {
    step(st)
}

/// A `publish` section as the canonical form holds it. An empty
/// `branch_prefix` is left out, as every default is.
pub fn publish_json(p: &Publish) -> Json {
    let mut m = Map::new();
    m.insert("forge".into(), s(&p.forge));
    m.insert("repos".into(), s(&p.repos));
    if !p.branch_prefix.is_empty() {
        m.insert("branch_prefix".into(), s(&p.branch_prefix));
    }
    m.insert(
        "writes".into(),
        Json::Array(p.writes.iter().map(|w| s(w)).collect()),
    );
    Json::Object(m)
}

fn step(st: &Step) -> Json {
    let mut m = Map::new();
    m.insert("kind".into(), s(st.kind.as_str()));
    opt(&mut m, "label", &st.label);
    opt(&mut m, "run", &st.run);
    opt(&mut m, "role", &st.role);
    opt(&mut m, "prompt", &st.prompt);
    opt(&mut m, "produces", &st.produces);
    if st.fresh {
        m.insert("fresh".into(), Json::Bool(true));
    }
    opt(&mut m, "differs_from", &st.differs_from);
    if let Some(c) = &st.compare {
        let mut cm = Map::new();
        cm.insert("head".into(), s(&c.head));
        cm.insert("base".into(), s(&c.base));
        m.insert("compare".into(), Json::Object(cm));
    }
    if st.gate != Gate::None {
        m.insert("gate".into(), s(st.gate.as_str()));
    }
    if !st.values.is_empty() {
        m.insert(
            "values".into(),
            Json::Array(st.values.iter().map(values_row).collect()),
        );
    }
    if !st.next.is_empty() {
        m.insert(
            "next".into(),
            Json::Array(st.next.iter().map(route_row).collect()),
        );
    }
    Json::Object(m)
}

fn entry(e: &Entry) -> Json {
    let mut m = Map::new();
    m.insert("on".into(), s(e.on.as_str()));
    if !e.when.is_empty() {
        m.insert("when".into(), conditions(&e.when));
    }
    m.insert("at".into(), s(&e.at));
    Json::Object(m)
}

/// The definition as a JSON value, in canonical shape.
pub fn automation_json(a: &Automation) -> Json {
    let mut m = Map::new();
    opt(&mut m, "label", &a.label);
    opt(&mut m, "description", &a.description);
    // Left out when absent, like `publish`.
    opt(&mut m, "source", &a.source);
    if !a.entry.is_empty() {
        m.insert(
            "entry".into(),
            Json::Array(a.entry.iter().map(entry).collect()),
        );
    }
    if !a.steps.is_empty() {
        m.insert(
            "steps".into(),
            Json::Object(a.steps.iter().map(|(k, v)| (k.clone(), step(v))).collect()),
        );
    }
    // Left out when absent, so every definition without one keeps its
    // bytes and its hash.
    if let Some(p) = &a.publish {
        m.insert("publish".into(), publish_json(p));
    }
    Json::Object(m)
}

/// A file's `automations:` section as a JSON value.
pub fn file_json(f: &AutomationFile) -> Json {
    let mut m = Map::new();
    m.insert(
        "automations".into(),
        Json::Object(
            f.automations
                .iter()
                .map(|(k, v)| (k.clone(), automation_json(v)))
                .collect(),
        ),
    );
    Json::Object(m)
}

/// JSON text with object keys sorted at every level and no whitespace.
/// Written here rather than left to the JSON library, whose map order
/// depends on a feature another crate in the build may turn on.
pub fn canonical_text(v: &Json) -> String {
    let mut out = String::new();
    write(v, &mut out);
    out
}

fn write(v: &Json, out: &mut String) {
    match v {
        Json::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Json::String(k.clone()).to_string());
                out.push(':');
                write(&map[k], out);
            }
            out.push('}');
        }
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// The canonical bytes of one automation.
pub fn canonical_bytes(a: &Automation) -> Vec<u8> {
    canonical_text(&automation_json(a)).into_bytes()
}

/// sha256 (lowercase hex) of [`HASH_DOMAIN`], a NUL and the canonical bytes.
/// The automation's id is not part of it: an approval names the id beside
/// the hash.
pub fn content_hash(a: &Automation) -> String {
    let mut h = Sha256::new();
    h.update(HASH_DOMAIN.as_bytes());
    h.update([0u8]);
    h.update(canonical_bytes(a));
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A file's `automations:` section written as YAML, readable by
/// [`crate::parse::parse_file`] into the same definitions.
pub fn to_yaml(f: &AutomationFile) -> Result<String, stack_core::yaml::Error> {
    stack_core::yaml::to_string(&file_json(f))
}
