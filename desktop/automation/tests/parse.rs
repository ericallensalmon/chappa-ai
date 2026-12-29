//! Parsing: shapes that are refused, and how literals are read.

use automation::model::{compare, Guard, Literal, Op};
use automation::parse::{parse_automation, parse_canonical, parse_file, Limits};

fn refused(body: &str) -> String {
    match parse_automation(body) {
        Ok(a) => panic!("accepted: {a:?}\n{body}"),
        Err(e) => e.to_string(),
    }
}

fn one_step(step: &str) -> String {
    format!("entry: [{{ on: manual, at: a }}]\nsteps:\n  a: {step}\n")
}

#[test]
fn an_unknown_key_is_refused_so_a_misspelt_gate_cannot_drop_the_gate() {
    let e = refused(&one_step(
        "{ kind: script, run: x, gaet: person, next: [{ otherwise: done }] }",
    ));
    assert!(
        e.contains("steps.a.gaet") && e.contains("unknown key"),
        "{e}"
    );
    // The negative control: spelt right, it reads, and the gate is there.
    let a = parse_automation(&one_step(
        "{ kind: script, run: x, gate: person, next: [{ otherwise: done }] }",
    ))
    .unwrap();
    assert_eq!(a.steps["a"].gate, automation::model::Gate::Person);

    for (body, says) in [
        ("{ kind: script, run: x, next: [{ otherwise: done, goto: b }] }", "either"),
        ("{ kind: script, run: x, next: [{ when: { result: pass }, goto: done, otherwise: park }] }", "either"),
        ("{ kind: script, run: x, next: [{ otherwise: done, why: b }] }", "unknown key `why`"),
        ("{ kind: script, run: x, values: [{ when: { result: pass }, set: { skill: a }, goto: b }], next: [{ otherwise: done }] }", "unknown key `goto`"),
        ("{ kind: script, run: x, values: [{ otherwise: { skill: a }, set: { model: b } }], next: [{ otherwise: done }] }", "either"),
    ] {
        let e = refused(&one_step(body));
        assert!(e.contains(says), "{body}: {e}");
    }
    let e = refused("entry: [{ on: manual, at: a, when2: {} }]\nsteps: {}\n");
    assert!(e.contains("when2"), "{e}");
    let e = parse_file("automation: {}\n").unwrap_err().to_string();
    assert!(e.contains("automation"), "{e}");
}

#[test]
fn an_unknown_condition_kind_is_refused_not_ignored() {
    let e = refused(&one_step(
        "{ kind: script, run: x, next: [{ when: [{ expr: \"visits < 3\" }], goto: a }, { otherwise: done }] }",
    ));
    assert!(e.contains("condition kind `expr` is not supported"), "{e}");
    // The negative control: the same slot with the known kind reads.
    let a = parse_automation(&one_step(
        "{ kind: script, run: x, next: [{ when: [{ compare: { field: visits, op: lt, value: 3 } }], goto: a }, { otherwise: done }] }",
    ))
    .unwrap();
    assert_eq!(
        a.steps["a"].next[0].guard,
        Guard::When(vec![compare("visits", Op::Lt, Literal::Number(3))])
    );
    // A condition with two kinds, or a known kind with extra keys, is
    // refused too.
    refused(&one_step(
        "{ kind: script, run: x, next: [{ when: [{ compare: { field: visits, op: lt, value: 3 }, expr: x }], goto: a }, { otherwise: done }] }",
    ));
    refused(&one_step(
        "{ kind: script, run: x, next: [{ when: [{ compare: { field: visits, op: lt, value: 3, not: true } }], goto: a }, { otherwise: done }] }",
    ));
}

#[test]
fn malformed_conditions_are_refused() {
    for (when, says) in [
        ("{}", "no conditions"),
        ("[]", "no conditions"),
        ("{ item.labels: [a, b] }", "ambiguous"),
        ("{ item.age_days: 1.5 }", "whole numbers"),
        ("{ item.age_days: { between: 1 } }", "unknown operator"),
        ("{ item.age_days: {} }", "no operator"),
        ("{ item.repo: { in: [[a]] } }", "found a list"),
        ("{ \"item..repo\": a }", "not a fact name"),
        ("pass", "expected a map or a list"),
    ] {
        let e = refused(&one_step(&format!(
            "{{ kind: script, run: x, next: [{{ when: {when}, goto: done }}, {{ otherwise: done }}] }}"
        )));
        assert!(e.contains(says), "{when}: {e}");
    }
}

#[test]
fn names_triggers_kinds_and_gates_are_checked() {
    for (body, says) in [
        (
            "entry: [{ on: email, at: a }]\nsteps: {}\n",
            "unknown trigger",
        ),
        ("steps:\n  \"a b\": { kind: script }\n", "not a valid name"),
        ("steps:\n  a: { kind: robot }\n", "unknown step kind"),
        (
            "steps:\n  a: { kind: script, gate: maybe }\n",
            "unknown gate",
        ),
        (
            "steps:\n  a: { kind: script, next: [{ otherwise: \"no where\" }] }\n",
            "not a valid name",
        ),
        (
            "steps:\n  a: { kind: agent, fresh: \"yes\" }\n",
            "expected true or false",
        ),
        ("steps:\n  a: { run: x }\n", "`kind` is required"),
    ] {
        let e = refused(body);
        assert!(e.contains(says), "{body}: {e}");
    }
}

#[test]
fn duplicate_keys_are_refused_in_yaml_and_in_the_canonical_bytes() {
    let e = refused("steps:\n  a: { kind: script }\n  a: { kind: agent }\n");
    assert!(e.to_lowercase().contains("duplicate"), "{e}");
    let e = parse_canonical(br#"{"steps":{"a":{"kind":"script"},"a":{"kind":"agent"}}}"#)
        .unwrap_err()
        .to_string();
    assert!(e.contains("duplicate"), "{e}");
}

#[test]
fn a_text_fact_reads_a_number_or_flag_literal_as_its_text() {
    let a = parse_automation(&one_step(
        "{ kind: script, run: x, next: [{ when: { item.repo: 123, result: true, item.labels: { has: 7 } }, goto: done }, { otherwise: done }] }",
    ))
    .unwrap();
    assert_eq!(
        a.steps["a"].next[0].guard,
        Guard::When(vec![
            compare("item.labels", Op::Has, Literal::text("7")),
            compare("item.repo", Op::Eq, Literal::text("123")),
            compare("result", Op::Eq, Literal::text("true")),
        ])
    );
    // A number fact keeps the number; `yes` stays text.
    let a = parse_automation(&one_step(
        "{ kind: script, run: x, next: [{ when: { visits: 2, item.status: yes }, goto: done }, { otherwise: done }] }",
    ))
    .unwrap();
    assert_eq!(
        a.steps["a"].next[0].guard,
        Guard::When(vec![
            compare("item.status", Op::Eq, Literal::text("yes")),
            compare("visits", Op::Eq, Literal::Number(2)),
        ])
    );
}

#[test]
fn oversized_definitions_are_refused() {
    let mut body = String::from("steps:\n");
    for i in 0..=Limits::MAX_STEPS {
        body.push_str(&format!("  s{i}: {{ kind: script }}\n"));
    }
    assert!(refused(&body).contains("more than"));
    let long = "x".repeat(Limits::MAX_TEXT + 1);
    let e = refused(&format!("steps:\n  a: {{ kind: agent, prompt: {long} }}\n"));
    assert!(e.contains("longer than"), "{e}");
}

#[test]
fn an_empty_file_has_no_automations() {
    assert!(parse_file("").unwrap().automations.is_empty());
    assert!(parse_file("automations:\n").unwrap().automations.is_empty());
}
