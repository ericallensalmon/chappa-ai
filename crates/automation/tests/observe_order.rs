//! The order in which a visit's start asks the world, and that nothing is
//! asked after the first answer that settles it: no checks are listed for
//! a run whose approval does not stand, no limits are asked before the
//! environment is settled, no model is checked before the limits let the
//! visit start.

use automation::conformance::{start_journal, Answers, Scenario, Scripted};
use automation::facts::FactValue;
use automation::level::BASE;
use automation::machine::{
    decide, Admit, Budgets, Ctx, EnvAnswer, Event, GateView, Journal, Transition,
};
use automation::model::Trigger;

const NOW: i64 = 1_000_000_000;

fn scenario(definition: &'static str) -> Scenario {
    Scenario {
        name: "order",
        needs: BASE,
        definition,
        trigger: Trigger::WorkItem,
        facts: vec![("item.repo", FactValue::text("acme/app"))],
        answers: Answers::default(),
        backoff_ms: 0,
        steps: Vec::new(),
    }
}

/// What one tick asks, in order, and what it decided.
fn ask(j: &Journal, answers: &Answers) -> (Vec<String>, Transition) {
    let obs = Scripted::new(answers, &j.run.automation_hash);
    let t = decide(
        j,
        &Event::Tick {
            now: NOW,
            launch_as: "launch-1".into(),
        },
        &obs,
        &Ctx::default(),
    )
    .unwrap();
    (obs.take(), t)
}

const CI: &str = r#"
label: Checks
entry: [{ on: work-item, at: checks }]
steps:
  checks:
    kind: script
    run: builtin:classify
    gate: ci
    next: [{ otherwise: done }]
  publish:
    kind: script
    run: builtin:publish-pr
    next: [{ otherwise: done }]
"#;

const GATED_AGENT: &str = r#"
label: Gated agent
entry: [{ on: work-item, at: work }]
steps:
  work:
    kind: agent
    role: worker
    gate: person
    values:
      - otherwise: { model: big-model, env: staging }
    next: [{ otherwise: done }]
"#;

fn with_project(mut j: Journal) -> Journal {
    j.run.project_id = Some(3);
    j
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn the_world_is_asked_in_order_and_not_after_the_first_settling_answer() {
    let ci = start_journal(&scenario(CI)).unwrap();

    // The approval does not stand: nothing else is asked, no checks listed.
    let a = Answers {
        approval: Err("not approved".into()),
        ..Answers::default()
    };
    let (asked, t) = ask(&ci, &a);
    assert_eq!(asked, names(&["approval"]));
    assert!(t.moved());

    // Over its run budget: parked before any gate is looked at.
    let a = Answers {
        budgets: Budgets {
            run_spend_micros: Some(0),
            ..Budgets::default()
        },
        ..Answers::default()
    };
    let (asked, _) = ask(&ci, &a);
    assert_eq!(asked, names(&["approval", "budgets"]));

    // No pull request posted: the checks are not asked for.
    let (asked, _) = ask(&ci, &Answers::default());
    assert_eq!(asked, names(&["approval", "budgets", "posted-pr"]));

    let gated = with_project(start_journal(&scenario(GATED_AGENT)).unwrap());

    // The person gate opens: neither the environment nor the limits are
    // asked.
    let (asked, t) = ask(&gated, &Answers::default());
    assert_eq!(asked, names(&["approval", "budgets"]));
    assert!(t.moved());

    // While it is open, the tick asks the same and writes nothing.
    let mut open = gated.clone();
    open.gates.push(GateView {
        id: 1,
        visit_id: 1,
        step: "work".into(),
        kind: "step".into(),
        needs_key: false,
        open: true,
        resolution: None,
    });
    let (asked, t) = ask(&open, &Answers::default());
    assert_eq!(asked, names(&["approval", "budgets"]));
    assert!(!t.moved());

    // Continued: the environment, and only once it is settled the limits.
    let mut continued = open.clone();
    continued.gates[0].open = false;
    continued.gates[0].resolution = Some("continued".into());
    let a = Answers {
        environment: EnvAnswer::Wait("waits while staging is verified".into()),
        ..Answers::default()
    };
    let (asked, _) = ask(&continued, &a);
    assert_eq!(
        asked,
        names(&["approval", "budgets", "env-summary", "environment"])
    );

    // The limits hold it: the model is not checked.
    let a = Answers {
        admit: Admit::Wait("waits for an agent slot".into()),
        ..Answers::default()
    };
    let (asked, _) = ask(&continued, &a);
    assert_eq!(
        asked,
        names(&["approval", "budgets", "env-summary", "environment", "admit"])
    );

    // Everything lets it start: the model is checked last.
    let (asked, t) = ask(&continued, &Answers::default());
    assert_eq!(
        asked,
        names(&[
            "approval",
            "budgets",
            "env-summary",
            "environment",
            "admit",
            "env-summary",
            "model-refusal",
        ])
    );
    assert!(t.moved());
    assert!(!t.after.is_empty(), "{t:?}");
}
