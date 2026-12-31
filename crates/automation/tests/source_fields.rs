//! Item fields a source declares: what a definition bound to that source
//! may name, how the validator is told the declarations, and how a field
//! read from a row routes like any other fact.

use automation::canonical::{canonical_bytes, content_hash};
use automation::eval::{entry_for, resolve};
use automation::facts::{FactValue, Facts};
use automation::model::Trigger;
use automation::parse::{parse_automation, parse_canonical};
use automation::source_fields::{read, Declared};
use automation::validate::{has_errors, validate, validate_with, Code};
use serde_json::json;

/// A work item routed on its source's `stage` field, from `tracker`.
const STAGED: &str = r#"
label: Staged
source: tracker
entry:
  - on: work-item
    when: { source.stage: review }
    at: look
steps:
  look:
    kind: script
    run: builtin:classify
    values:
      - when: { source.owners: { has: ana } }
        set: { prompt_add: Ana owns it }
    next:
      - when: { source.retries: { gt: 2 } }
        goto: needs-you
        ask: Retried too often
      - when: { source.blocked: true }
        goto: park
      - otherwise: done
"#;

fn declared() -> Declared {
    Declared::from_json(Some(&json!({
        "stage": {"type": "text"},
        "owners": {"type": "list"},
        "retries": {"type": "number"},
        "blocked": {"type": "flag"},
        "spent": {"type": "spend"},
    })))
    .unwrap()
}

fn codes(a: &automation::Automation, fields: Option<&Declared>) -> Vec<Code> {
    validate_with(a, fields)
        .into_iter()
        .filter(|p| p.severity == automation::validate::Severity::Error)
        .map(|p| p.code)
        .collect()
}

fn item_facts(source: &str, fields: serde_json::Value) -> Facts {
    let mut f = Facts::new()
        .with("item.source", FactValue::text(source))
        .unwrap()
        .with("item.kind", FactValue::text("work-item"))
        .unwrap();
    f.merge(&read(&declared(), Some(&fields)).facts);
    f
}

#[test]
fn a_bound_definition_reads_and_round_trips_with_its_source() {
    let a = parse_automation(STAGED).unwrap();
    assert_eq!(a.source.as_deref(), Some("tracker"));
    assert_eq!(parse_canonical(&canonical_bytes(&a)).unwrap(), a);
    assert!(String::from_utf8(canonical_bytes(&a))
        .unwrap()
        .contains(r#""source":"tracker""#));
    // A definition without one keeps its bytes: `source` is left out.
    let mut unbound = a.clone();
    unbound.source = None;
    assert!(!String::from_utf8(canonical_bytes(&unbound))
        .unwrap()
        .contains(r#""source""#));
    assert_ne!(content_hash(&a), content_hash(&unbound));
    // A source id is a name.
    assert!(parse_automation(&STAGED.replace("source: tracker", "source: \"a b\"")).is_err());
}

#[test]
fn a_definition_naming_a_declared_source_field_has_no_problems() {
    let a = parse_automation(STAGED).unwrap();
    assert_eq!(codes(&a, Some(&declared())), vec![]);
}

#[test]
fn a_definition_naming_an_undeclared_source_field_is_refused() {
    let a = parse_automation(STAGED).unwrap();
    // The source declares none of them.
    let none = codes(&a, Some(&Declared::default()));
    assert_eq!(none, vec![Code::UnknownFact; 4], "{none:?}");
    // The source is not known now (not trusted, not running).
    assert_eq!(codes(&a, None), vec![Code::UnknownFact; 4]);
    assert!(has_errors(&validate(&a)), "no declarations: refused");
    // One field missing is one problem, where it is named.
    let mut partial = declared();
    partial.fields.remove("retries");
    let problems = validate_with(&a, Some(&partial));
    let unknown: Vec<_> = problems
        .iter()
        .filter(|p| p.code == Code::UnknownFact)
        .collect();
    assert_eq!(unknown.len(), 1, "{problems:?}");
    assert!(unknown[0].message.contains("`source.retries`"));
    assert!(unknown[0].message.contains("`tracker`"));
    // A spend field is not a routing fact.
    let spend =
        parse_automation(&STAGED.replace("source.stage: review", "source.spent: 1")).unwrap();
    assert_eq!(codes(&spend, Some(&declared())), vec![Code::UnknownFact]);
    // Without `source:`, no source's fields can be named, whatever is
    // declared.
    let mut unbound = a.clone();
    unbound.source = None;
    let problems = validate_with(&unbound, Some(&declared()));
    assert!(problems
        .iter()
        .all(|p| p.code != Code::UnknownFact || p.message.contains("source: <id>")));
    assert_eq!(
        codes(&unbound, Some(&declared())),
        vec![Code::UnknownFact; 4]
    );
}

#[test]
fn a_source_field_is_checked_against_its_declared_type() {
    let a = parse_automation(STAGED).unwrap();
    let mut retyped = declared();
    retyped.fields.insert(
        "stage".into(),
        automation::source_fields::FieldType::Fact(automation::facts::FactType::Number),
    );
    assert_eq!(codes(&a, Some(&retyped)), vec![Code::WrongType]);
}

#[test]
fn an_automation_bound_to_a_source_takes_only_that_sources_items() {
    let a = parse_automation(STAGED).unwrap();
    let stage = json!({"stage": {"value": "review"}});
    assert!(entry_for(&a, Trigger::WorkItem, &item_facts("tracker", stage.clone())).is_some());
    // Another source with a field of the same name does not start it.
    assert!(entry_for(&a, Trigger::WorkItem, &item_facts("other", stage.clone())).is_none());
    assert!(entry_for(&a, Trigger::WorkItem, &Facts::new()).is_none());
    // Unbound, the same entry takes the item from anywhere.
    let mut unbound = a.clone();
    unbound.source = None;
    assert!(entry_for(&unbound, Trigger::WorkItem, &item_facts("other", stage)).is_some());
}

#[test]
fn a_declared_source_field_is_readable_as_a_fact() {
    let a = parse_automation(STAGED).unwrap();
    let facts = item_facts(
        "tracker",
        json!({
            "stage": {"value": "review"},
            "owners": {"value": ["ana"]},
            "retries": {"value": 3},
            "blocked": {"value": false},
            "holder": {"value": "kim"},
        }),
    );
    assert!(entry_for(&a, Trigger::WorkItem, &facts).is_some());
    let r = resolve(&a, "look", &facts).unwrap();
    assert_eq!(r.values["prompt_add"], "Ana owns it");
    assert_eq!(r.route.goto, "needs-you");
    // Another value of the same field routes elsewhere.
    let blocked = item_facts(
        "tracker",
        json!({"stage": {"value": "review"}, "blocked": {"value": true}}),
    );
    assert_eq!(resolve(&a, "look", &blocked).unwrap().route.goto, "park");
    // A value dropped as the wrong type is not set, so its condition fails.
    let wrong = item_facts("tracker", json!({"stage": {"value": 7}}));
    assert!(entry_for(&a, Trigger::WorkItem, &wrong).is_none());
    // The facts are kept with a run and read back as they were.
    assert_eq!(Facts::from_json(&facts.to_json()).unwrap(), facts);
    assert!(Facts::new()
        .with("source.Bad", FactValue::text("x"))
        .is_err());
}
