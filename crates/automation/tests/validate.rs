//! The validator: each malformed shape is rejected, and the samples pass.

use automation::parse::{parse_automation, parse_file};
use automation::validate::{has_errors, validate, Code, Location, Severity};

fn codes(body: &str) -> Vec<(Code, Location)> {
    let a = parse_automation(body).unwrap_or_else(|e| panic!("{e}\n{body}"));
    validate(&a).into_iter().map(|p| (p.code, p.at)).collect()
}

fn step(s: &str) -> Location {
    Location::Step(s.to_owned())
}

fn next(s: &str, i: usize) -> Location {
    Location::Next(s.to_owned(), i)
}

fn values(s: &str, i: usize) -> Location {
    Location::Values(s.to_owned(), i)
}

/// One script step `a` whose routing table is `rows`.
fn routing(rows: &str) -> String {
    format!(
        "entry: [{{ on: manual, at: a }}]\nsteps:\n  a:\n    kind: script\n    run: builtin:x\n    next: {rows}\n"
    )
}

/// One agent step `a` with values table `rows`, going to done.
fn valued(rows: &str) -> String {
    format!(
        "entry: [{{ on: manual, at: a }}]\nsteps:\n  a:\n    kind: agent\n    role: worker\n    values: {rows}\n    next: [{{ otherwise: done }}]\n"
    )
}

fn sample(name: &str) -> String {
    let path = format!("{}/tests/samples/{name}.yml", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn the_sample_automations_have_no_problems() {
    for name in ["item-to-pr", "review-queue", "my-pr-feedback"] {
        let file = parse_file(&sample(name)).unwrap();
        assert_eq!(file.automations.len(), 1);
        for (id, a) in &file.automations {
            assert_eq!(validate(a), vec![], "{id}");
        }
    }
}

#[test]
fn a_minimal_automation_has_no_problems() {
    assert_eq!(codes(&routing("[{ otherwise: done }]")), vec![]);
}

#[test]
fn an_automation_without_an_entry_is_rejected() {
    let body = "steps:\n  a: { kind: script, run: x, next: [{ otherwise: done }] }\n";
    let got = codes(body);
    assert!(
        got.contains(&(Code::NoEntry, Location::Automation)),
        "{got:?}"
    );
}

#[test]
fn unknown_step_targets_are_rejected() {
    let got = codes(&routing("[{ otherwise: nowhere }]"));
    assert_eq!(got, vec![(Code::UnknownStep, next("a", 0))]);

    let body = "entry: [{ on: manual, at: nowhere }]\nsteps:\n  a: { kind: script, run: x, next: [{ otherwise: done }] }\n";
    let got = codes(body);
    assert!(
        got.contains(&(Code::UnknownStep, Location::Entry(0))),
        "{got:?}"
    );

    // A reserved target is not a step to start at.
    let body = "entry: [{ on: manual, at: done }]\nsteps:\n  a: { kind: script, run: x, next: [{ otherwise: done }] }\n";
    assert!(codes(body).contains(&(Code::UnknownStep, Location::Entry(0))));
}

#[test]
fn a_reserved_target_cannot_name_a_step() {
    let body = "entry: [{ on: manual, at: done }]\nsteps:\n  done: { kind: script, run: x, next: [{ otherwise: park }] }\n";
    let got = codes(body);
    assert!(
        got.contains(&(Code::ReservedStepName, step("done"))),
        "{got:?}"
    );
}

#[test]
fn a_routing_table_without_otherwise_is_rejected() {
    let got = codes(&routing("[{ when: { result: pass }, goto: done }]"));
    assert_eq!(got, vec![(Code::MissingFallback, step("a"))]);
    let got = codes(&routing("[]"));
    assert_eq!(got, vec![(Code::MissingFallback, step("a"))]);
    // The negative control: the same table with its fallback passes.
    let got = codes(&routing(
        "[{ when: { result: pass }, goto: done }, { otherwise: park }]",
    ));
    assert_eq!(got, vec![]);
}

#[test]
fn rows_that_can_never_match_are_rejected() {
    let never = |rows: &str, row: usize| {
        let got = codes(&routing(rows));
        assert!(
            got.contains(&(Code::NeverMatches, next("a", row))),
            "{rows}: {got:?}"
        );
    };
    // After otherwise.
    never(
        "[{ otherwise: done }, { when: { result: fail }, goto: park }]",
        1,
    );
    // An earlier row always matches first.
    never(
        "[{ when: { result: fail }, goto: done }, { when: { result: fail, visits: { lt: 2 } }, goto: park }, { otherwise: done }]",
        1,
    );
    never(
        "[{ when: { result: fail }, goto: done }, { when: { result: fail }, goto: park }, { otherwise: done }]",
        1,
    );
    // Contradictions.
    never(
        "[{ when: { findings.blocking: { gt: 3, lt: 2 } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { findings.blocking: { ge: 2, le: 2, ne: 2 } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { findings.blocking: { lt: 0 } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { visits: { lt: 1 } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { findings.total: { in: [1, 2], gt: 2 } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { result: { eq: pass, ne: pass } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { result: { eq: pass, in: [fail] } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { item.repo: { in: [] } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { item.repo: { eq: acme/a, glob: \"other/*\" } }, goto: park }, { otherwise: done }]",
        0,
    );
    never(
        "[{ when: { item.assigned_to_me: { eq: true, ne: true } }, goto: park }, { otherwise: done }]",
        0,
    );
    // The negative controls: rows that can match pass.
    for rows in [
        "[{ when: { findings.blocking: { gt: 1, lt: 3 } }, goto: park }, { otherwise: done }]",
        "[{ when: { findings.blocking: { ge: 2, le: 3, ne: 2 } }, goto: park }, { otherwise: done }]",
        "[{ when: { result: { eq: pass, in: [pass, fail] } }, goto: park }, { otherwise: done }]",
        "[{ when: { item.repo: { eq: acme/a, glob: \"acme/*\" } }, goto: park }, { otherwise: done }]",
        "[{ when: { result: fail, visits: { lt: 2 } }, goto: done }, { when: { result: fail }, goto: park }, { otherwise: done }]",
    ] {
        assert_eq!(codes(&routing(rows)), vec![], "{rows}");
    }
}

#[test]
fn an_entry_that_an_earlier_one_always_takes_first_is_rejected() {
    let body = "entry:\n  - { on: pr, at: a }\n  - { on: pr, when: { pr.role: mine }, at: a }\n  - { on: work-item, at: a }\nsteps:\n  a: { kind: script, run: x, next: [{ otherwise: done }] }\n";
    assert_eq!(codes(body), vec![(Code::NeverMatches, Location::Entry(1))]);
}

#[test]
fn conditions_on_unknown_late_or_mistyped_facts_are_rejected() {
    let got = codes(&routing(
        "[{ when: { item.colour: red }, goto: park }, { otherwise: done }]",
    ));
    assert_eq!(got, vec![(Code::UnknownFact, next("a", 0))]);

    // A visit's report is not known when the item arrives, nor before the
    // step runs.
    let body = "entry: [{ on: manual, when: { result: pass }, at: a }]\nsteps:\n  a: { kind: script, run: x, next: [{ otherwise: done }] }\n";
    assert_eq!(
        codes(body),
        vec![(Code::FactNotKnownHere, Location::Entry(0))]
    );
    let body = "entry: [{ on: manual, when: { visits: 1 }, at: a }]\nsteps:\n  a: { kind: script, run: x, next: [{ otherwise: done }] }\n";
    assert_eq!(
        codes(body),
        vec![(Code::FactNotKnownHere, Location::Entry(0))]
    );
    let got = codes(&valued(
        "[{ when: { findings.total: { gt: 0 } }, set: { skill: a } }, { otherwise: { skill: b } }]",
    ));
    assert_eq!(got, vec![(Code::FactNotKnownHere, values("a", 0))]);

    for rows in [
        "[{ when: { item.age_days: { glob: \"1*\" } }, goto: park }, { otherwise: done }]",
        "[{ when: { item.age_days: old }, goto: park }, { otherwise: done }]",
        "[{ when: { item.labels: bug }, goto: park }, { otherwise: done }]",
        "[{ when: { item.repo: { gt: 3 } }, goto: park }, { otherwise: done }]",
        "[{ when: { item.assigned_to_me: { in: [true] } }, goto: park }, { otherwise: done }]",
        "[{ when: { item.age_days: { in: [one] } }, goto: park }, { otherwise: done }]",
        "[{ when: { item.age_days: { eq: [1] } }, goto: park }, { otherwise: done }]",
    ] {
        assert_eq!(
            codes(&routing(rows)),
            vec![(Code::WrongType, next("a", 0))],
            "{rows}"
        );
    }
}

#[test]
fn values_tables_are_checked() {
    let got = codes(&valued("[{ otherwise: { colour: red } }]"));
    assert_eq!(got, vec![(Code::UnknownValueName, values("a", 0))]);
    let got = codes(&valued("[{ otherwise: {} }]"));
    assert_eq!(got, vec![(Code::EmptyRow, values("a", 0))]);
    // Every value of row 2 is set first by a row that always matches.
    let got = codes(&valued(
        "[{ otherwise: { skill: a } }, { when: { item.repo: x/y }, set: { skill: b } }]",
    ));
    assert_eq!(got, vec![(Code::NeverMatches, values("a", 1))]);
    // A later row may still set what the earlier ones leave unset.
    let got = codes(&valued(
        "[{ otherwise: { skill: a } }, { when: { item.repo: x/y }, set: { skill: b, model: m } }]",
    ));
    assert_eq!(got, vec![]);
}

#[test]
fn ask_belongs_to_a_row_that_goes_to_needs_you() {
    let got = codes(&routing("[{ otherwise: done, ask: Why }]"));
    assert_eq!(got, vec![(Code::AskWithoutPerson, next("a", 0))]);
    assert_eq!(
        codes(&routing("[{ otherwise: needs-you, ask: Why }]")),
        vec![]
    );
}

#[test]
fn step_fields_must_fit_the_step_kind() {
    let body = "entry: [{ on: manual, at: a }]\nsteps:\n  a: { kind: script, next: [{ otherwise: b }] }\n  b: { kind: agent, next: [{ otherwise: c }] }\n  c: { kind: script, run: x, role: worker, fresh: true, next: [{ otherwise: d }] }\n  d: { kind: agent, role: r, differs_from: c, next: [{ otherwise: e }] }\n  e: { kind: agent, role: r, compare: { head: findings.total, base: run.nothing }, next: [{ otherwise: done }] }\n";
    let got = codes(body);
    for want in [
        (Code::MissingRun, step("a")),
        (Code::MissingRole, step("b")),
        (Code::NotForThisKind, step("c")),
        (Code::UnknownStep, step("d")),
        (Code::UnknownFact, step("e")),
    ] {
        assert!(got.contains(&want), "{want:?} missing from {got:?}");
    }
    assert_eq!(
        got.iter()
            .filter(|(c, _)| *c == Code::NotForThisKind)
            .count(),
        2,
        "role and fresh: {got:?}"
    );
    assert_eq!(
        got.iter().filter(|(c, _)| *c == Code::UnknownFact).count(),
        2,
        "head and base: {got:?}"
    );
}

#[test]
fn an_unreachable_step_is_a_warning_only() {
    let body = "entry: [{ on: manual, at: a }]\nsteps:\n  a: { kind: script, run: x, next: [{ otherwise: done }] }\n  b: { kind: script, run: x, next: [{ otherwise: done }] }\n";
    let a = parse_automation(body).unwrap();
    let problems = validate(&a);
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].code, Code::Unreachable);
    assert_eq!(problems[0].severity, Severity::Warning);
    assert!(!has_errors(&problems));
}

fn two_step_loop(b_rows: &str) -> String {
    format!(
        "entry: [{{ on: manual, at: a }}]\nsteps:\n  a: {{ kind: script, run: x, next: [{{ otherwise: b }}] }}\n  b:\n    kind: script\n    run: y\n    next: {b_rows}\n"
    )
}

#[test]
fn a_cycle_without_a_visit_limit_is_rejected_and_the_same_cycle_with_one_passes() {
    let limited = two_step_loop(
        "[{ when: { result: fail, visits: { lt: 3 } }, goto: a }, { when: { result: fail }, goto: needs-you }, { otherwise: done }]",
    );
    assert_eq!(codes(&limited), vec![]);
    let unlimited = two_step_loop("[{ when: { result: fail }, goto: a }, { otherwise: done }]");
    assert_eq!(codes(&unlimited), vec![(Code::UnboundedCycle, step("a"))]);
    // `le`, `eq` and `in` bound it too.
    for bound in ["{ le: 2 }", "{ eq: 1 }", "{ in: [1, 2] }"] {
        let rows = format!("[{{ when: {{ visits: {bound} }}, goto: a }}, {{ otherwise: done }}]");
        assert_eq!(codes(&two_step_loop(&rows)), vec![], "{bound}");
    }
}

#[test]
fn a_step_that_goes_to_itself_needs_a_visit_limit() {
    let got = codes(&routing(
        "[{ when: { result: fail }, goto: a }, { otherwise: done }]",
    ));
    assert_eq!(got, vec![(Code::UnboundedCycle, step("a"))]);
    let got = codes(&routing(
        "[{ when: { result: fail, visits: { lt: 5 } }, goto: a }, { otherwise: done }]",
    ));
    assert_eq!(got, vec![]);
}

#[test]
fn a_visit_bound_off_the_cycle_or_not_an_upper_bound_does_not_count() {
    // The bound is on the row that leaves the loop, not the one that goes
    // round.
    let off = two_step_loop(
        "[{ when: { visits: { ge: 3 } }, goto: done }, { when: { result: fail }, goto: a }, { otherwise: done }]",
    );
    assert_eq!(codes(&off), vec![(Code::UnboundedCycle, step("a"))]);
    for bound in ["{ ne: 2 }", "{ gt: 1 }", "{ ge: 1 }"] {
        let rows = format!("[{{ when: {{ visits: {bound} }}, goto: a }}, {{ otherwise: done }}]");
        assert_eq!(
            codes(&two_step_loop(&rows)),
            vec![(Code::UnboundedCycle, step("a"))],
            "{bound}"
        );
    }
    // A loop that only goes round through `otherwise` cannot be bounded.
    let always = "entry: [{ on: manual, at: a }]\nsteps:\n  a: { kind: script, run: x, next: [{ otherwise: b }] }\n  b: { kind: script, run: x, next: [{ when: { visits: { lt: 3 } }, goto: done }, { otherwise: a }] }\n";
    assert_eq!(codes(always), vec![(Code::UnboundedCycle, step("a"))]);
}

#[test]
fn a_sample_loses_its_validity_when_its_visit_limit_is_removed() {
    let text = sample("item-to-pr");
    let unlimited = text.replace(
        "when: { result: fail, visits: { lt: 3 } }",
        "when: { result: fail }",
    );
    assert_ne!(text, unlimited);
    let file = parse_file(&unlimited).unwrap();
    let got: Vec<Code> = validate(&file.automations["item-to-pr"])
        .into_iter()
        .map(|p| p.code)
        .collect();
    assert!(got.contains(&Code::UnboundedCycle), "{got:?}");
}

#[test]
fn feedback_batching_and_whose_feedback_take_only_the_known_values() {
    for ok in [
        "review-round",
        "comment",
        "window:30m",
        "window:90s",
        "window:2h",
    ] {
        assert_eq!(
            codes(&valued(&format!(
                "[{{ otherwise: {{ batching: \"{ok}\" }} }}]"
            ))),
            vec![],
            "{ok}"
        );
    }
    for bad in [
        "round",
        "window:",
        "window:5",
        "window:30s",
        "window:25h",
        "window:-1m",
    ] {
        assert_eq!(
            codes(&valued(&format!(
                "[{{ otherwise: {{ batching: \"{bad}\" }} }}]"
            ))),
            vec![(Code::BadValue, values("a", 0))],
            "{bad}"
        );
    }
    for ok in ["reviewers", "anyone"] {
        assert_eq!(
            codes(&valued(&format!(
                "[{{ otherwise: {{ feedback_from: {ok} }} }}]"
            ))),
            vec![]
        );
    }
    assert_eq!(
        codes(&valued("[{ otherwise: { feedback_from: everyone } }]")),
        vec![(Code::BadValue, values("a", 0))]
    );
}

#[test]
fn a_batching_value_reads_as_its_grouping() {
    use automation::model::Batching;
    assert_eq!(Batching::parse("review-round"), Ok(Batching::ReviewRound));
    assert_eq!(Batching::parse(" comment "), Ok(Batching::Comment));
    assert_eq!(
        Batching::parse("window:30m"),
        Ok(Batching::Window(1_800_000))
    );
    assert_eq!(
        Batching::parse("window:1h"),
        Ok(Batching::Window(3_600_000))
    );
    assert!(Batching::parse("window:24h").is_ok());
    assert!(Batching::parse("window:59s").is_err());
}
