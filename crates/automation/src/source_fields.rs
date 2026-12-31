//! Item fields a source declares of its own, read as `source.<name>` facts.
//!
//! A source's manifest may declare extra fields its work items and pull
//! requests carry (a stage, a holder, the result of its own checks), each
//! with a name and a type. Routing reads them as `source.<name>` facts of
//! the item, beside the fixed list in [`crate::facts::FACTS`].
//!
//! What a row sends is data, never instructions, and it is held to what was
//! declared:
//!
//! - a field the manifest does not declare is ignored;
//! - a value that is not of its declared type, or is over its size cap
//!   ([`TEXT_MAX`], [`LIST_MAX`], [`LIST_ITEM_MAX`]), is dropped with a
//!   note; it is never cut down into a value that looks valid;
//! - a note names the field and the rule, never the value it held.
//!
//! On the wire each field is a record, `{"value": …}`, so what is known
//! about a value later (who wrote it, which revision) joins it as further
//! keys without changing what a value is. Keys a record carries beside
//! `value` are ignored today.
//!
//! A source may also declare one **spend** field: what work it ran
//! elsewhere for the item has cost, in US dollars. It is not a routing
//! fact; the app records it on the automation runs the item starts and
//! counts it against the person's daily spend.

use std::collections::BTreeMap;

use serde_json::Value as Json;

use crate::facts::{FactType, FactValue, Facts};

/// What a source field's fact name starts with.
pub const SOURCE_PREFIX: &str = "source.";

/// The longest field name.
pub const NAME_MAX: usize = 32;
/// The most fields one manifest declares.
pub const FIELDS_MAX: usize = 32;
/// The longest text value, in bytes.
pub const TEXT_MAX: usize = 256;
/// The most entries of a list value.
pub const LIST_MAX: usize = 32;
/// The longest entry of a list value, in bytes.
pub const LIST_ITEM_MAX: usize = 64;
/// The largest spend one item reports, in US dollars.
pub const SPEND_MAX_USD: f64 = 1_000_000.0;
/// Millionths of a US dollar in one dollar: spend is kept in micros, like
/// the cost agent tools report.
pub const MICROS_PER_USD: f64 = 1_000_000.0;

/// Whether `name` is a field name: a lowercase ASCII letter, then up to
/// [`NAME_MAX`]` - 1` lowercase letters, digits and `_`.
pub fn is_field_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    name.len() <= NAME_MAX
        && first.is_ascii_lowercase()
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The field a fact name names, when it is a source field's (`source.<x>`
/// with `x` a field name).
pub fn field_of(fact: &str) -> Option<&str> {
    fact.strip_prefix(SOURCE_PREFIX)
        .filter(|f| is_field_name(f))
}

/// Whether a fact name is in the source field namespace at all, well formed
/// or not.
pub fn is_source_fact(fact: &str) -> bool {
    fact.starts_with(SOURCE_PREFIX)
}

/// What a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FieldType {
    /// A routing fact of this type.
    Fact(FactType),
    /// What the item's work cost elsewhere, in US dollars: not a fact.
    Spend,
}

impl FieldType {
    /// The name a manifest writes.
    pub fn as_str(self) -> &'static str {
        match self {
            FieldType::Fact(FactType::Text) => "text",
            FieldType::Fact(FactType::Number) => "number",
            FieldType::Fact(FactType::Flag) => "flag",
            FieldType::Fact(FactType::List) => "list",
            FieldType::Spend => "spend",
        }
    }

    pub fn parse(text: &str) -> Option<FieldType> {
        Some(match text {
            "text" => FieldType::Fact(FactType::Text),
            "number" => FieldType::Fact(FactType::Number),
            "flag" => FieldType::Fact(FactType::Flag),
            "list" => FieldType::Fact(FactType::List),
            "spend" => FieldType::Spend,
            _ => return None,
        })
    }
}

/// The fields one source declares, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declared {
    pub fields: BTreeMap<String, FieldType>,
}

impl Declared {
    /// Read a manifest's `fields`: `{"<name>": {"type": "<type>"}, …}`.
    /// Absent or null declares none. A bad name, an unknown type, more
    /// than [`FIELDS_MAX`] fields or a second spend field is refused, so a
    /// manifest is never half-read. Other keys of a declaration are
    /// ignored, like unknown manifest fields.
    pub fn from_json(v: Option<&Json>) -> Result<Declared, String> {
        let mut out = Declared::default();
        let map = match v {
            None | Some(Json::Null) => return Ok(out),
            Some(Json::Object(map)) => map,
            Some(_) => return Err("`fields` must be an object of field name to declaration".into()),
        };
        if map.len() > FIELDS_MAX {
            return Err(format!("`fields` declares more than {FIELDS_MAX} fields"));
        }
        for (name, decl) in map {
            if !is_field_name(name) {
                return Err(format!(
                    "`fields`: `{}` is not a field name (a lowercase letter, then lowercase letters, digits and _, at most {NAME_MAX} characters)",
                    name.escape_debug()
                ));
            }
            let ty = decl
                .get("type")
                .and_then(Json::as_str)
                .and_then(FieldType::parse)
                .ok_or_else(|| {
                    format!("`fields.{name}.type` must be text, number, flag, list or spend")
                })?;
            out.fields.insert(name.clone(), ty);
        }
        if out
            .fields
            .values()
            .filter(|t| **t == FieldType::Spend)
            .count()
            > 1
        {
            return Err("`fields` declares more than one spend field".into());
        }
        Ok(out)
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// The type of the routing fact `fact` (`source.<name>`), when this
    /// source declares it as one.
    pub fn fact_type(&self, fact: &str) -> Option<FactType> {
        match self.fields.get(field_of(fact)?)? {
            FieldType::Fact(t) => Some(*t),
            FieldType::Spend => None,
        }
    }

    /// The spend field's name, when one is declared.
    pub fn spend(&self) -> Option<&str> {
        self.fields
            .iter()
            .find(|(_, t)| **t == FieldType::Spend)
            .map(|(n, _)| n.as_str())
    }

    /// The canonical JSON the trust hash covers: `{"<name>":"<type>",…}`
    /// with the names sorted and no whitespace.
    pub fn canonical_json(&self) -> String {
        let parts: Vec<String> = self
            .fields
            .iter()
            .map(|(n, t)| {
                format!(
                    "{}:{}",
                    Json::String(n.clone()),
                    Json::String(t.as_str().to_owned())
                )
            })
            .collect();
        format!("{{{}}}", parts.join(","))
    }

    /// One line per field as the trust prompt lists them: `<name>: <type>`.
    pub fn lines(&self) -> Vec<String> {
        self.fields
            .iter()
            .map(|(n, t)| format!("{n}: {}", t.as_str()))
            .collect()
    }
}

/// What one row's fields gave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reading {
    /// `source.<name>` facts, each of its declared type.
    pub facts: Facts,
    /// Why each dropped value was dropped, by field (never the value).
    pub notes: Vec<String>,
    /// The spend field's value, in millionths of a US dollar.
    pub spend_micros: Option<i64>,
}

fn bounded_text(v: &Json, max: usize) -> Option<String> {
    v.as_str().filter(|s| s.len() <= max).map(str::to_owned)
}

/// The value `v` as a value of type `ty`, or why it is not one.
fn typed(ty: FactType, v: &Json) -> Result<FactValue, String> {
    match ty {
        FactType::Text => bounded_text(v, TEXT_MAX)
            .map(FactValue::Text)
            .ok_or_else(|| format!("it must be text of at most {TEXT_MAX} bytes")),
        FactType::Number => v
            .as_u64()
            .and_then(|n| i64::try_from(n).ok())
            .map(FactValue::Number)
            .ok_or_else(|| "it must be a whole number, not negative".to_owned()),
        FactType::Flag => v
            .as_bool()
            .map(FactValue::Flag)
            .ok_or_else(|| "it must be true or false".to_owned()),
        FactType::List => {
            let why = || {
                format!(
                    "it must be a list of at most {LIST_MAX} texts of at most {LIST_ITEM_MAX} bytes each"
                )
            };
            let items = v
                .as_array()
                .filter(|a| a.len() <= LIST_MAX)
                .ok_or_else(why)?;
            items
                .iter()
                .map(|i| bounded_text(i, LIST_ITEM_MAX).ok_or_else(why))
                .collect::<Result<Vec<_>, _>>()
                .map(FactValue::List)
        }
    }
}

/// A spend value in micros, or why it is not one.
fn spend_micros(v: &Json) -> Result<i64, String> {
    let usd = v
        .as_f64()
        .filter(|d| d.is_finite() && *d >= 0.0 && *d <= SPEND_MAX_USD)
        .ok_or_else(|| format!("it must be a number of US dollars, from 0 to {SPEND_MAX_USD}"))?;
    // In range by the filter above: at most 10^12 micros.
    Ok((usd * MICROS_PER_USD).round() as i64)
}

/// Read a row's `fields` (`{"<name>": {"value": …}, …}`) against what its
/// source declared.
pub fn read(declared: &Declared, fields: Option<&Json>) -> Reading {
    let mut out = Reading::default();
    let map = match fields {
        None | Some(Json::Null) => return out,
        Some(Json::Object(map)) => map,
        Some(_) => {
            if !declared.is_empty() {
                out.notes
                    .push("the item's `fields` were dropped: they must be an object".into());
            }
            return out;
        }
    };
    for (name, ty) in &declared.fields {
        let Some(record) = map.get(name) else {
            continue;
        };
        let fact = format!("{SOURCE_PREFIX}{name}");
        let value = match record {
            Json::Null => continue,
            Json::Object(r) => match r.get("value") {
                None | Some(Json::Null) => continue,
                Some(v) => v,
            },
            _ => {
                out.notes.push(format!(
                    "`{fact}` was dropped: a field is a record with a `value`"
                ));
                continue;
            }
        };
        let result = match ty {
            FieldType::Fact(t) => {
                typed(*t, value).and_then(|v| out.facts.set(&fact, v).map_err(|e| e.to_string()))
            }
            FieldType::Spend => match spend_micros(value) {
                Ok(m) => {
                    out.spend_micros = Some(m);
                    Ok(())
                }
                Err(why) => Err(why),
            },
        };
        if let Err(why) = result {
            out.notes.push(format!("`{fact}` was dropped: {why}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn declared() -> Declared {
        Declared::from_json(Some(&json!({
            "stage": {"type": "text"},
            "retries": {"type": "number"},
            "blocked": {"type": "flag"},
            "owners": {"type": "list"},
            "spent": {"type": "spend"},
        })))
        .unwrap()
    }

    #[test]
    fn field_names_are_lowercase_words_of_at_most_32_characters() {
        let longest = "a".repeat(NAME_MAX);
        let too_long = "a".repeat(NAME_MAX + 1);
        for ok in ["a", "stage", "owner_checks", "s2", longest.as_str()] {
            assert!(is_field_name(ok), "{ok}");
        }
        for bad in [
            "",
            "Stage",
            "2nd",
            "_x",
            "a-b",
            "a.b",
            "st age",
            "\u{e9}t\u{e9}",
            too_long.as_str(),
        ] {
            assert!(!is_field_name(bad), "{bad}");
        }
        assert_eq!(field_of("source.stage"), Some("stage"));
        assert_eq!(field_of("source.Stage"), None);
        assert_eq!(field_of("item.status"), None);
    }

    #[test]
    fn a_manifests_fields_are_read_or_refused_whole() {
        let d = declared();
        assert_eq!(d.fact_type("source.stage"), Some(FactType::Text));
        assert_eq!(d.fact_type("source.owners"), Some(FactType::List));
        assert_eq!(d.fact_type("source.spent"), None, "spend is not a fact");
        assert_eq!(d.fact_type("source.other"), None);
        assert_eq!(d.spend(), Some("spent"));
        assert_eq!(
            d.canonical_json(),
            r#"{"blocked":"flag","owners":"list","retries":"number","spent":"spend","stage":"text"}"#
        );
        assert!(Declared::from_json(None).unwrap().is_empty());
        assert!(Declared::from_json(Some(&Json::Null)).unwrap().is_empty());
        // Keys beside `type` are for later; they do not refuse.
        assert!(Declared::from_json(Some(&json!({"a": {"type": "text", "about": "x"}}))).is_ok());
        let too_many: serde_json::Map<String, Json> = (0..=FIELDS_MAX)
            .map(|i| (format!("f{i}"), json!({"type": "text"})))
            .collect();
        for bad in [
            json!([]),
            json!({"Stage": {"type": "text"}}),
            json!({"stage": {"type": "date"}}),
            json!({"stage": {}}),
            json!({"stage": "text"}),
            json!({"a": {"type": "spend"}, "b": {"type": "spend"}}),
            Json::Object(too_many),
        ] {
            assert!(Declared::from_json(Some(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_declared_source_field_is_read_as_a_fact_of_its_type() {
        let r = read(
            &declared(),
            Some(&json!({
                "stage": {"value": "review"},
                "retries": {"value": 2},
                "blocked": {"value": false},
                "owners": {"value": ["ana", "kim"], "author": "later"},
                "spent": {"value": 1.25},
            })),
        );
        assert_eq!(r.notes, Vec::<String>::new());
        assert_eq!(
            r.facts.get("source.stage"),
            Some(&FactValue::text("review"))
        );
        assert_eq!(r.facts.get("source.retries"), Some(&FactValue::Number(2)));
        assert_eq!(r.facts.get("source.blocked"), Some(&FactValue::Flag(false)));
        assert_eq!(
            r.facts.get("source.owners"),
            Some(&FactValue::list(&["ana", "kim"]))
        );
        assert_eq!(r.facts.get("source.spent"), None, "spend is not a fact");
        assert_eq!(r.spend_micros, Some(1_250_000));
        // At every cap exactly, a value is kept.
        let at_caps = read(
            &declared(),
            Some(&json!({
                "stage": {"value": "x".repeat(TEXT_MAX)},
                "owners": {"value": vec!["y".repeat(LIST_ITEM_MAX); LIST_MAX]},
                "spent": {"value": SPEND_MAX_USD},
            })),
        );
        assert!(at_caps.notes.is_empty(), "{:?}", at_caps.notes);
        assert_eq!(at_caps.facts.len(), 2);
        // A field without a value is simply not set.
        let none = read(
            &declared(),
            Some(&json!({"stage": {"value": null}, "retries": null})),
        );
        assert!(none.facts.is_empty() && none.notes.is_empty());
    }

    #[test]
    fn a_wrongly_typed_or_oversize_source_value_is_dropped_with_a_note() {
        let secret = "do-not-echo";
        let cases = [
            ("stage", json!(7)),
            ("stage", json!(format!("{secret}{}", "x".repeat(TEXT_MAX)))),
            ("retries", json!("2")),
            ("retries", json!(-1)),
            ("retries", json!(1.5)),
            ("blocked", json!("yes")),
            ("owners", json!(secret)),
            ("owners", json!([secret, 3])),
            ("owners", json!(vec![secret; LIST_MAX + 1])),
            (
                "owners",
                json!([format!("{secret}{}", "y".repeat(LIST_ITEM_MAX))]),
            ),
            ("spent", json!(-0.01)),
            ("spent", json!(SPEND_MAX_USD * 2.0)),
            ("spent", json!(secret)),
        ];
        for (name, value) in cases {
            let r = read(&declared(), Some(&json!({ name: {"value": value} })));
            assert!(r.facts.is_empty(), "{name} = {value}: {:?}", r.facts);
            assert_eq!(r.spend_micros, None, "{name} = {value}");
            assert_eq!(r.notes.len(), 1, "{name} = {value}");
            assert!(
                r.notes[0].contains(&format!("`source.{name}` was dropped")),
                "{}",
                r.notes[0]
            );
            assert!(
                !r.notes[0].contains(secret),
                "a note never echoes the value"
            );
        }
        // A field that is not a record is dropped too, and the others stay.
        let r = read(
            &declared(),
            Some(&json!({"stage": "review", "retries": {"value": 3}})),
        );
        assert_eq!(r.facts.get("source.retries"), Some(&FactValue::Number(3)));
        assert_eq!(r.facts.get("source.stage"), None);
        assert_eq!(r.notes.len(), 1);
        // Fields that are not an object at all are dropped with a note.
        let r = read(&declared(), Some(&json!(["stage"])));
        assert!(r.facts.is_empty());
        assert_eq!(r.notes.len(), 1);
    }

    #[test]
    fn an_undeclared_source_field_is_ignored() {
        let r = read(
            &declared(),
            Some(&json!({
                "holder": {"value": "ana"},
                "Stage": {"value": "review"},
                "stage ": {"value": "review"},
                "stage": {"value": "build"},
            })),
        );
        assert_eq!(
            r.facts.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            ["source.stage"]
        );
        assert!(r.notes.is_empty(), "ignored, not dropped: {:?}", r.notes);
        // A source that declares nothing gets nothing read.
        let none = read(
            &Declared::default(),
            Some(&json!({"stage": {"value": "x"}})),
        );
        assert!(none.facts.is_empty() && none.notes.is_empty() && none.spend_micros.is_none());
    }
}
