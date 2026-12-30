//! Round trips, and the canonical bytes and hash every consumer shares.

use std::collections::BTreeSet;

use automation::canonical::{canonical_bytes, canonical_text, content_hash, to_yaml};
use automation::parse::{parse_automation, parse_canonical, parse_file};

fn sample(name: &str) -> String {
    let path = format!("{}/tests/samples/{name}.yml", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap()
}

const SAMPLES: [&str; 3] = ["item-to-pr", "review-queue", "my-pr-feedback"];

#[test]
fn definitions_round_trip_through_yaml_and_the_canonical_bytes() {
    for name in SAMPLES {
        let file = parse_file(&sample(name)).unwrap();
        let written = to_yaml(&file).unwrap();
        let again = parse_file(&written).unwrap_or_else(|e| panic!("{name}: {e}\n{written}"));
        assert_eq!(again, file, "{name} through YAML");
        for (id, a) in &file.automations {
            let bytes = canonical_bytes(a);
            let back = parse_canonical(&bytes).unwrap();
            assert_eq!(&back, a, "{id} through its canonical bytes");
            assert_eq!(canonical_bytes(&back), bytes);
        }
    }
}

#[test]
fn the_canonical_bytes_are_sorted_json_without_whitespace() {
    let a = parse_automation(SMALL).unwrap();
    let text = String::from_utf8(canonical_bytes(&a)).unwrap();
    assert_eq!(
        text,
        r#"{"entry":[{"at":"a","on":"manual"}],"steps":{"a":{"kind":"script","next":[{"goto":"a","when":[{"compare":{"field":"result","op":"eq","value":"fail"}},{"compare":{"field":"visits","op":"lt","value":2}}]},{"otherwise":"done"}],"run":"builtin:x"}}}"#
    );
    // Writing what was read changes nothing.
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(canonical_text(&v), text);
    // The hash is the documented one over those bytes.
    assert_eq!(
        content_hash(&a),
        "dd8664aa693e2d9bb2ed9aa8fe5f7e7ded8ac4d6acad71a4fa6ef51623eaddd0"
    );
}

const SMALL: &str = r#"
entry: [{ on: manual, at: a }]
steps:
  a:
    kind: script
    run: builtin:x
    next:
      - when: { visits: { lt: 2 }, result: fail }
        goto: a
      - otherwise: done
"#;

/// The same definition as [`SMALL`], written other ways: keys reordered,
/// block and flow styles, comments, the stored condition list in another
/// order, explicit defaults, JSON.
const SMALL_AGAIN: [&str; 5] = [
    r#"
# A comment.
steps:
  a:
    next:
      - goto: a
        when:
          result: fail
          visits: { lt: 2 }
      - otherwise: done
    run: "builtin:x"
    kind: script
    gate: none
    fresh: false
entry:
  - at: a
    on: manual
"#,
    r#"{entry: [{at: a, on: manual}], steps: {a: {kind: script, run: 'builtin:x', next: [{when: {result: {eq: fail}, visits: {lt: 2}}, goto: a}, {otherwise: done}]}}}"#,
    r#"
entry: [{ on: manual, at: a }]
steps:
  a:
    kind: script
    run: builtin:x
    next:
      - when:
          - compare: { field: visits, op: lt, value: 2 }
          - compare: { field: result, op: eq, value: fail }
        goto: a
      - otherwise: done
"#,
    r#"
entry: [{ on: manual, at: a }]
steps:
  a:
    kind: script
    run: builtin:x
    values: []
    next:
      - when: { result: fail, visits: { lt: 2 } }
        goto: a
      - otherwise: done
"#,
    "{\n  \"steps\": { \"a\": { \"run\": \"builtin:x\", \"kind\": \"script\",\n    \"next\": [ { \"when\": { \"visits\": { \"lt\": 2 }, \"result\": \"fail\" }, \"goto\": \"a\" },\n              { \"otherwise\": \"done\" } ] } },\n  \"entry\": [ { \"on\": \"manual\", \"at\": \"a\" } ]\n}\n",
];

#[test]
fn the_canonical_bytes_and_hash_ignore_key_order_whitespace_and_shorthand() {
    let base = parse_automation(SMALL).unwrap();
    for (i, text) in SMALL_AGAIN.iter().enumerate() {
        let a = parse_automation(text).unwrap_or_else(|e| panic!("variant {i}: {e}"));
        assert_eq!(a, base, "variant {i}");
        assert_eq!(canonical_bytes(&a), canonical_bytes(&base), "variant {i}");
        assert_eq!(content_hash(&a), content_hash(&base), "variant {i}");
    }
}

#[test]
fn a_changed_value_anywhere_changes_the_content_hash() {
    let base = sample("item-to-pr");
    let edits: [(&str, &str); 12] = [
        (
            "visits: { lt: 3 } }\n            goto: fix",
            "visits: { lt: 4 } }\n            goto: fix",
        ),
        ("gate: person\n", "gate: person-key\n"),
        ("        gate: person\n", ""),
        ("mode: draft", "mode: ready"),
        ("{ has: needs-design }", "{ glob: needs-design }"),
        ("run: env:check", "run: env:check-all"),
        ("on: work-item", "on: manual"),
        ("ask: Needs design before planning", "ask: Needs design"),
        ("        fresh: true\n", ""),
        ("        differs_from: build\n", ""),
        ("role: planner", "role: worker"),
        ("label: Work item to pull request", "label: Work item to PR"),
    ];
    let hash_of = |text: &str| {
        let file = parse_file(text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        content_hash(&file.automations["item-to-pr"])
    };
    let mut seen = BTreeSet::from([hash_of(&base)]);
    for (from, to) in edits {
        assert!(base.contains(from), "the sample has no `{from}`");
        let edited = base.replacen(from, to, 1);
        assert!(
            seen.insert(hash_of(&edited)),
            "`{from}` -> `{to}` kept a hash"
        );
    }
    // Row order is meaning: swapping two routing rows changes it.
    let swapped = base.replacen(
        "          - when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }\n            goto: fix\n          - when: { findings.blocking: { gt: 0 } }\n            goto: needs-you\n            ask: Still blocking after 3 rounds\n",
        "          - when: { findings.blocking: { gt: 0 } }\n            goto: needs-you\n            ask: Still blocking after 3 rounds\n          - when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }\n            goto: fix\n",
        1,
    );
    assert_ne!(swapped, base);
    assert!(seen.insert(hash_of(&swapped)), "swapped rows kept a hash");
    // Every hash is 64 lowercase hex digits.
    for h in &seen {
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')), "{h}");
    }
}

#[test]
fn text_that_looks_like_another_type_survives_a_round_trip() {
    let body = r#"
label: "yes"
entry: [{ on: manual, when: { item.repo: "123", item.status: "null" }, at: a }]
steps:
  a:
    kind: script
    run: "0755"
    values: [{ otherwise: { model: "true", mode: "1.5" } }]
    next: [{ otherwise: done }]
"#;
    let a = parse_automation(body).unwrap();
    let mut file = automation::AutomationFile::default();
    file.automations.insert("x".into(), a.clone());
    let written = to_yaml(&file).unwrap();
    let again = parse_file(&written).unwrap_or_else(|e| panic!("{e}\n{written}"));
    assert_eq!(again.automations["x"], a, "{written}");
    assert_eq!(parse_canonical(&canonical_bytes(&a)).unwrap(), a);
}
