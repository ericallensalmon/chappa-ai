//! Dry runs of the three sample automations.

use automation::dry_run::{dry_run, DryRunError, End, Example, VISIT_CAP};
use automation::facts::{FactValue, Facts};
use automation::model::{Automation, Gate, Trigger};
use automation::parse::{parse_automation, parse_file};
use stack_core::yaml;

fn sample(name: &str) -> Automation {
    let path = format!("{}/tests/samples/{name}.yml", env!("CARGO_MANIFEST_DIR"));
    let file = parse_file(&std::fs::read_to_string(path).unwrap()).unwrap();
    file.automations[name].clone()
}

fn facts(pairs: &[(&str, FactValue)]) -> Facts {
    let mut f = Facts::new();
    for (k, v) in pairs {
        f.set(k, v.clone()).unwrap();
    }
    f
}

fn blocking(n: i64) -> Facts {
    facts(&[("findings.blocking", FactValue::Number(n))])
}

#[test]
fn a_work_item_goes_through_one_fix_round_to_a_draft_pull_request() {
    let a = sample("item-to-pr");
    let ex = Example::new(
        Trigger::WorkItem,
        facts(&[
            ("item.repo", FactValue::text("acme/frontend")),
            ("item.labels", FactValue::list(&["bug"])),
        ]),
    )
    .then("review", blocking(2))
    .then("review", blocking(0))
    .then("validate", facts(&[("result", FactValue::text("pass"))]));
    let run = dry_run(&a, &ex).unwrap();
    assert_eq!(run.entry, Some(0));
    assert_eq!(
        run.path(),
        ["intake", "project", "plan", "build", "review", "fix", "review", "validate", "publish"]
    );
    assert_eq!(run.end, End::Done);
    let plan = &run.visits[2];
    assert_eq!(plan.values["skill"], "/frontend-planner");
    let second_review = &run.visits[6];
    assert_eq!(
        (second_review.step.as_str(), second_review.visit),
        ("review", 2)
    );
    let publish = run.visits.last().unwrap();
    assert_eq!(publish.gate, Gate::Person);
    assert_eq!(publish.values["mode"], "draft");
}

#[test]
fn a_review_that_keeps_blocking_stops_at_its_visit_limit_and_asks_a_person() {
    let a = sample("item-to-pr");
    let ex = Example::new(
        Trigger::WorkItem,
        facts(&[("item.repo", FactValue::text("acme/backend"))]),
    )
    .then("review", blocking(1));
    let run = dry_run(&a, &ex).unwrap();
    assert_eq!(
        run.path(),
        ["intake", "project", "plan", "build", "review", "fix", "review", "fix", "review"]
    );
    assert_eq!(
        run.end,
        End::NeedsYou(Some("Still blocking after 3 rounds".into()))
    );
    assert_eq!(run.visits[2].values["skill"], "/planner");

    // A label sends it to a person before anything else happens.
    let ex = Example::new(
        Trigger::WorkItem,
        facts(&[("item.labels", FactValue::list(&["needs-design"]))]),
    );
    let run = dry_run(&a, &ex).unwrap();
    assert_eq!(run.path(), ["intake"]);
    assert_eq!(
        run.end,
        End::NeedsYou(Some("Needs design before planning".into()))
    );
}

#[test]
fn a_delegated_pull_request_gets_a_review_addressed_to_the_delegate() {
    let a = sample("review-queue");
    let ex = Example::new(
        Trigger::Pr,
        facts(&[
            ("pr.role", FactValue::text("reviewing")),
            ("origin.delegated", FactValue::Flag(true)),
            ("item.repo", FactValue::text("acme/frontend")),
        ]),
    );
    let run = dry_run(&a, &ex).unwrap();
    assert_eq!(run.path(), ["review", "post"]);
    assert_eq!(run.end, End::Done);
    let values = &run.visits[0].values;
    assert_eq!(values["address_to"], "delegate-user");
    assert_eq!(values["skill"], "/frontend-reviewer");
    assert!(values["prompt_add"].starts_with("Write each comment"));
    assert_eq!(run.visits[1].gate, Gate::Person);

    // The person's own pull request does not enter this automation.
    let ex = Example::new(Trigger::Pr, facts(&[("pr.role", FactValue::text("mine"))]));
    let run = dry_run(&a, &ex).unwrap();
    assert_eq!((run.entry, run.end), (None, End::NoEntry));
    assert!(run.visits.is_empty());
    // Nor does a work item.
    let run = dry_run(&a, &Example::new(Trigger::WorkItem, Facts::new())).unwrap();
    assert_eq!(run.end, End::NoEntry);
}

#[test]
fn feedback_on_my_pull_request_is_fixed_pushed_and_answered() {
    let a = sample("my-pr-feedback");
    let mine = facts(&[("pr.role", FactValue::text("mine"))]);
    let ex = Example::new(Trigger::PrFeedback, mine.clone())
        .then("triage", facts(&[("verdicts.valid", FactValue::Number(2))]))
        .then("recheck", blocking(1))
        .then("recheck", blocking(0));
    let run = dry_run(&a, &ex).unwrap();
    assert_eq!(
        run.path(),
        ["triage", "fix", "recheck", "fix", "recheck", "push", "reply"]
    );
    assert_eq!(run.end, End::Done);
    assert_eq!(run.visits[5].gate, Gate::PersonKey);
    assert_eq!(run.visits[0].values["batching"], "review-round");

    // Nothing valid: straight to the replies.
    let ex = Example::new(Trigger::PrFeedback, mine)
        .then("triage", facts(&[("verdicts.valid", FactValue::Number(0))]));
    let run = dry_run(&a, &ex).unwrap();
    assert_eq!(run.path(), ["triage", "reply"]);
}

#[test]
fn an_example_reads_from_yaml() {
    let v: yaml::Value = yaml::from_str(
        "on: pr-feedback\nfacts: { pr.role: mine }\noutcomes:\n  triage: [{ verdicts.valid: 0 }]\n",
    )
    .unwrap();
    let ex = Example::from_value(&v).unwrap();
    let run = dry_run(&sample("my-pr-feedback"), &ex).unwrap();
    assert_eq!(run.path(), ["triage", "reply"]);

    for bad in [
        "on: email\n",
        "on: pr\nfacts: { item.colour: red }\n",
        "on: pr\nfacts: { item.age_days: soon }\n",
        "on: pr\nextra: 1\n",
        "on: pr\noutcomes: { review: { findings.total: 1 } }\n",
    ] {
        let v: yaml::Value = yaml::from_str(bad).unwrap();
        assert!(Example::from_value(&v).is_err(), "{bad}");
    }
}

#[test]
fn a_dry_run_refuses_a_definition_with_errors_or_an_example_it_cannot_take() {
    let unbounded = parse_automation(
        "entry: [{ on: manual, at: a }]\nsteps:\n  a: { kind: script, run: x, next: [{ when: { result: fail }, goto: a }, { otherwise: done }] }\n",
    )
    .unwrap();
    let ex = Example::new(Trigger::Manual, Facts::new());
    assert!(matches!(
        dry_run(&unbounded, &ex),
        Err(DryRunError::Invalid(_))
    ));

    let a = sample("review-queue");
    // A visit's report is an outcome, not an item fact.
    let ex = Example::new(Trigger::Pr, blocking(1));
    assert!(matches!(dry_run(&a, &ex), Err(DryRunError::Example(_))));
    // Outcomes for a step that does not exist.
    let ex = Example::new(Trigger::Pr, Facts::new()).then("nowhere", blocking(1));
    assert!(matches!(dry_run(&a, &ex), Err(DryRunError::Example(_))));
    // The run counts visits itself.
    let ex = Example::new(Trigger::Pr, Facts::new())
        .then("review", facts(&[("visits", FactValue::Number(9))]));
    assert!(matches!(dry_run(&a, &ex), Err(DryRunError::Example(_))));
}

#[test]
fn a_long_but_bounded_loop_stops_at_the_dry_run_cap() {
    let a = parse_automation(
        "entry: [{ on: manual, at: a }]\nsteps:\n  a: { kind: script, run: x, next: [{ when: { visits: { lt: 100000 } }, goto: a }, { otherwise: done }] }\n",
    )
    .unwrap();
    let run = dry_run(&a, &Example::new(Trigger::Manual, Facts::new())).unwrap();
    assert_eq!(run.end, End::VisitCap);
    assert_eq!(run.visits.len(), VISIT_CAP);
}
