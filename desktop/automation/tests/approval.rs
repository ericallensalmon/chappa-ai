//! The approval document: what the key signs over and the screen draws.

use std::collections::BTreeMap;

use automation::approval::{commands, document, document_hash, roles_used, tools_named};
use automation::canonical::{canonical_bytes, canonical_text};
use automation::parse::{parse_automation, parse_canonical};
use serde_json::{json, Value};

const DEF: &str = r#"
entry: [{ on: manual, at: plan }]
steps:
  plan:
    kind: agent
    role: planner
    prompt: Plan the change.
    values:
      - when: { item.repo: { glob: "*/big" } }
        set: { tool: heavy }
      - otherwise: { skill: /plan }
    next: [{ otherwise: build }]
  build:
    kind: script
    run: builtin:open-pr
    next: [{ otherwise: done }]
"#;

fn roles(tool: Value) -> BTreeMap<String, Value> {
    BTreeMap::from([("planner".to_owned(), tool)])
}

fn tools() -> BTreeMap<String, Value> {
    BTreeMap::from([("heavy".to_owned(), json!({"id": 4, "program": "agent"}))])
}

fn planner() -> Value {
    json!({"id": 2, "name": "planner", "program": "claude", "args": ["--plan"]})
}

#[test]
fn the_document_names_the_roles_tools_and_commands_it_covers() {
    let a = parse_automation(DEF).unwrap();
    assert_eq!(roles_used(&a).into_iter().collect::<Vec<_>>(), ["planner"]);
    assert_eq!(tools_named(&a).into_iter().collect::<Vec<_>>(), ["heavy"]);
    assert_eq!(
        commands(&a),
        [("build".to_owned(), "builtin:open-pr".to_owned())]
    );
    let doc = document("ship", &a, &roles(planner()), &tools());
    let v: Value = serde_json::from_str(&doc.bytes).unwrap();
    assert_eq!(v["roles"]["planner"], planner());
    assert_eq!(v["tools"]["heavy"]["id"], 4);
    assert_eq!(
        v["commands"],
        json!([{"step": "build", "run": "builtin:open-pr"}])
    );
    // Canonical: writing what was read changes nothing, and the hash is
    // over exactly those bytes.
    assert_eq!(canonical_text(&v), doc.bytes);
    assert_eq!(doc.hash, document_hash(doc.bytes.as_bytes()));
}

/// The diagram is drawn from the document itself: the definition sits in it
/// as its own canonical bytes, and reads back as the same automation.
#[test]
fn the_definition_in_the_document_is_its_canonical_form() {
    let a = parse_automation(DEF).unwrap();
    let doc = document("ship", &a, &roles(planner()), &tools());
    let v: Value = serde_json::from_str(&doc.bytes).unwrap();
    let inner = canonical_text(&v["automations"]["ship"]);
    assert_eq!(inner.as_bytes(), canonical_bytes(&a).as_slice());
    assert_eq!(parse_canonical(inner.as_bytes()).unwrap(), a);
}

/// One character of a prompt is a new document; the same definition read
/// again (reformatted, keys reordered) is the same one.
#[test]
fn one_prompt_character_changes_the_approval_hash_and_a_reformat_does_not() {
    let a = parse_automation(DEF).unwrap();
    let before = document("ship", &a, &roles(planner()), &tools());
    // Negative control: the same definition, written differently.
    let same =
        parse_automation(&DEF.replace("{ otherwise: build }", "{otherwise:   build}")).unwrap();
    assert_eq!(
        document("ship", &same, &roles(planner()), &tools()).hash,
        before.hash
    );
    let edited = parse_automation(&DEF.replace("Plan the change.", "Plan the change!")).unwrap();
    assert_ne!(
        document("ship", &edited, &roles(planner()), &tools()).hash,
        before.hash
    );
}

#[test]
fn the_resolved_tools_and_the_id_are_covered_and_unused_mappings_are_not() {
    let a = parse_automation(DEF).unwrap();
    let base = document("ship", &a, &roles(planner()), &tools()).hash;
    let mut other = planner();
    other["args"] = json!(["--plan", "--yolo"]);
    assert_ne!(document("ship", &a, &roles(other), &tools()).hash, base);
    assert_ne!(
        document("ship", &a, &roles(Value::Null), &tools()).hash,
        base
    );
    assert_ne!(
        document("ship", &a, &roles(planner()), &BTreeMap::new()).hash,
        base
    );
    assert_ne!(
        document("ship2", &a, &roles(planner()), &tools()).hash,
        base
    );
    let mut extra = roles(planner());
    extra.insert("reviewer".into(), json!({"id": 9}));
    assert_eq!(document("ship", &a, &extra, &tools()).hash, base);
}

/// The hash the window checks is this one: the same vector is in the UI's
/// tests.
#[test]
fn the_document_hash_is_the_documented_one() {
    assert_eq!(
        document_hash(br#"{"a":1}"#),
        "86399d784ccc807e6ca581d22b25eed46ddb1e55c90e9ecdf449be21a5c58f1f"
    );
}
