//! The evaluator, table by table.

use automation::eval::{glob_match, holds, resolve, route_for, values_for};
use automation::facts::{FactValue, Facts};
use automation::model::{compare, Literal, Op};
use automation::parse_automation;

fn item() -> Facts {
    Facts::new()
        .with("item.repo", FactValue::text("acme/frontend"))
        .unwrap()
        .with("item.labels", FactValue::list(&["bug", "needs-design"]))
        .unwrap()
        .with("item.age_days", FactValue::Number(5))
        .unwrap()
        .with("item.assigned_to_me", FactValue::Flag(true))
        .unwrap()
        .with(
            "change.paths",
            FactValue::list(&["src/ui/a.ts", "docs/notes.md"]),
        )
        .unwrap()
}

fn t(s: &str) -> Literal {
    Literal::text(s)
}

fn n(v: i64) -> Literal {
    Literal::Number(v)
}

#[test]
fn every_operator_decides_as_its_table_says() {
    let cases = [
        // Text.
        ("item.repo", Op::Eq, t("acme/frontend"), true),
        ("item.repo", Op::Eq, t("acme/backend"), false),
        ("item.repo", Op::Ne, t("acme/backend"), true),
        ("item.repo", Op::Ne, t("acme/frontend"), false),
        (
            "item.repo",
            Op::In,
            Literal::List(vec![t("a/b"), t("acme/frontend")]),
            true,
        ),
        ("item.repo", Op::In, Literal::List(vec![t("a/b")]), false),
        ("item.repo", Op::In, Literal::List(vec![]), false),
        ("item.repo", Op::Glob, t("*/frontend"), true),
        ("item.repo", Op::Glob, t("acme/*"), true),
        ("item.repo", Op::Glob, t("*"), false),
        ("item.repo", Op::Glob, t("**"), true),
        ("item.repo", Op::Glob, t("*/back*"), false),
        // A list.
        ("item.labels", Op::Has, t("bug"), true),
        ("item.labels", Op::Has, t("feature"), false),
        ("item.labels", Op::Glob, t("needs-*"), true),
        ("item.labels", Op::Glob, t("x*"), false),
        ("change.paths", Op::Glob, t("src/**/*.ts"), true),
        ("change.paths", Op::Glob, t("**/*.md"), true),
        ("change.paths", Op::Glob, t("*.md"), false),
        ("change.paths", Op::Glob, t("src/*.ts"), false),
        // Numbers.
        ("item.age_days", Op::Gt, n(4), true),
        ("item.age_days", Op::Gt, n(5), false),
        ("item.age_days", Op::Ge, n(5), true),
        ("item.age_days", Op::Ge, n(6), false),
        ("item.age_days", Op::Lt, n(6), true),
        ("item.age_days", Op::Lt, n(5), false),
        ("item.age_days", Op::Le, n(5), true),
        ("item.age_days", Op::Le, n(4), false),
        ("item.age_days", Op::Eq, n(5), true),
        ("item.age_days", Op::Ne, n(5), false),
        (
            "item.age_days",
            Op::In,
            Literal::List(vec![n(1), n(5)]),
            true,
        ),
        ("item.age_days", Op::In, Literal::List(vec![n(1)]), false),
        // Flags.
        ("item.assigned_to_me", Op::Eq, Literal::Flag(true), true),
        ("item.assigned_to_me", Op::Eq, Literal::Flag(false), false),
        ("item.assigned_to_me", Op::Ne, Literal::Flag(false), true),
    ];
    let facts = item();
    for (field, op, value, want) in cases {
        let got = holds(&compare(field, op, value.clone()), &facts);
        assert_eq!(got, want, "{field} {op:?} {value:?}");
    }
}

#[test]
fn a_condition_on_a_missing_or_mistyped_fact_is_false() {
    let facts = item();
    let cases = [
        // Not set: neither equal nor unequal.
        ("item.status", Op::Eq, t("open")),
        ("item.status", Op::Ne, t("open")),
        ("item.status", Op::Glob, t("**")),
        ("findings.blocking", Op::Lt, n(100)),
        // Set, but the literal is of another type.
        ("item.age_days", Op::Eq, t("5")),
        ("item.age_days", Op::Ne, t("5")),
        ("item.repo", Op::Gt, n(1)),
        ("item.labels", Op::Eq, t("bug")),
        ("item.assigned_to_me", Op::Eq, t("true")),
    ];
    for (field, op, value) in cases {
        assert!(
            !holds(&compare(field, op, value.clone()), &facts),
            "{field} {op:?} {value:?} held"
        );
    }
    // The negative control: the same shapes hold once the fact is there
    // with its own type.
    let set = facts
        .clone()
        .with("item.status", FactValue::text("open"))
        .unwrap();
    assert!(holds(&compare("item.status", Op::Eq, t("open")), &set));
    assert!(holds(&compare("item.age_days", Op::Eq, n(5)), &facts));
}

#[test]
fn facts_refuse_unknown_names_wrong_types_and_impossible_numbers() {
    let mut f = Facts::new();
    assert!(f.set("item.colour", FactValue::text("red")).is_err());
    assert!(f.set("item.repo", FactValue::Number(1)).is_err());
    assert!(f.set("item.labels", FactValue::text("bug")).is_err());
    assert!(f.set("visits", FactValue::Number(0)).is_err());
    assert!(f.set("change.lines", FactValue::Number(-1)).is_err());
    assert!(f.is_empty());
    f.set("visits", FactValue::Number(1)).unwrap();
    assert_eq!(f.len(), 1);
}

#[test]
fn globs_match_as_documented() {
    let cases: &[(&str, &str, bool)] = &[
        ("a*c", "abc", true),
        ("a*c", "ac", true),
        ("a*c", "a/c", false),
        ("a**c", "a/b/c", true),
        ("src/**/a.ts", "src/a.ts", true),
        ("src/**/a.ts", "src/x/y/a.ts", true),
        ("src/**/a.ts", "srca.ts", false),
        ("**/x", "x", true),
        ("**/x", "a/b/x", true),
        ("**/x", "ax", false),
        ("?", "a", true),
        ("?", "/", false),
        ("?", "", false),
        ("", "", true),
        ("", "a", false),
        ("*", "", true),
        ("[ab]", "[ab]", true),
        ("[ab]", "a", false),
        ("a\\b", "a\\b", true),
        ("a\\b", "a/b", false),
        ("ü*", "über", true),
    ];
    for (p, s, want) in cases {
        assert_eq!(glob_match(p, s), *want, "{p:?} on {s:?}");
    }
}

#[test]
fn a_pattern_built_to_backtrack_still_answers_quickly() {
    let text = "a".repeat(2000);
    let pattern = format!("{}b", "*a".repeat(40));
    let start = std::time::Instant::now();
    assert!(!glob_match(&pattern, &text));
    assert!(glob_match(&format!("{}a", "*a".repeat(40)), &text));
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
}

const TABLES: &str = r#"
entry: [{ on: pr, at: review }]
steps:
  review:
    kind: agent
    role: reviewer
    values:
      - when: { origin.delegated: true }
        set: { address_to: delegate-user }
      - when: { item.repo: { glob: "*/frontend" } }
        set: { skill: /frontend-reviewer, model: big }
      - otherwise: { skill: /reviewer, model: small }
    next:
      - when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }
        goto: review
      - when: { findings.blocking: { gt: 0 } }
        goto: needs-you
        ask: Still blocking
      - otherwise: done
"#;

#[test]
fn each_value_comes_from_the_first_matching_row_that_sets_it() {
    let a = parse_automation(TABLES).unwrap();
    let cases: [(Facts, Vec<(&str, &str)>); 3] = [
        (
            Facts::new()
                .with("origin.delegated", FactValue::Flag(true))
                .unwrap()
                .with("item.repo", FactValue::text("acme/frontend"))
                .unwrap(),
            vec![
                ("address_to", "delegate-user"),
                ("model", "big"),
                ("skill", "/frontend-reviewer"),
            ],
        ),
        (
            Facts::new()
                .with("item.repo", FactValue::text("acme/backend"))
                .unwrap(),
            vec![("model", "small"), ("skill", "/reviewer")],
        ),
        (
            Facts::new(),
            vec![("model", "small"), ("skill", "/reviewer")],
        ),
    ];
    for (facts, want) in cases {
        let got = values_for(&a, "review", &facts).unwrap();
        let got: Vec<(&str, &str)> = got.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(got, want, "{facts:?}");
    }
}

#[test]
fn the_first_matching_routing_row_decides_where_the_item_goes() {
    let a = parse_automation(TABLES).unwrap();
    let at = |blocking: i64, visits: i64| {
        Facts::new()
            .with("findings.blocking", FactValue::Number(blocking))
            .unwrap()
            .with("visits", FactValue::Number(visits))
            .unwrap()
    };
    let cases = [
        (at(2, 1), 0, "review", None),
        (at(2, 2), 0, "review", None),
        (at(2, 3), 1, "needs-you", Some("Still blocking")),
        (at(0, 1), 2, "done", None),
        (Facts::new(), 2, "done", None),
    ];
    for (facts, row, goto, ask) in cases {
        let r = route_for(&a, "review", &facts).unwrap();
        assert_eq!(
            (r.row, r.goto.as_str(), r.ask.as_deref()),
            (row, goto, ask),
            "{facts:?}"
        );
    }
    let both = resolve(&a, "review", &at(0, 1)).unwrap();
    assert_eq!(both.route.goto, "done");
    assert_eq!(both.values["skill"], "/reviewer");
    assert!(resolve(&a, "nowhere", &Facts::new()).is_err());
}
