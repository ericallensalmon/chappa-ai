//! One visit limit: the dry run stops where the engine parks a run, so a
//! dry run predicts what the engine does with a long loop.

use automation::conformance::{Answers, Engine, Feed, InMemory, Scenario, Seen};
use automation::dry_run::{dry_run, End, Example};
use automation::facts::Facts;
use automation::level::BASE;
use automation::machine::{RunState, ScriptOutcome, VisitState, VISIT_LIMIT};
use automation::model::Trigger;
use automation::report::Outcome;

/// A loop that needs `n` visits of its one step to finish.
fn needing(n: usize) -> String {
    format!(
        "label: Loop\nentry: [{{ on: manual, at: again }}]\nsteps:\n  again:\n    kind: script\n    run: builtin:classify\n    next:\n      - when: {{ visits: {{ lt: {n} }} }}\n        goto: again\n      - otherwise: done\n"
    )
}

/// What the engine does with the loop: drives it until it ends.
fn engine_end(text: &'static str) -> (RunState, usize) {
    let s = Scenario {
        name: "loop",
        needs: BASE,
        definition: text,
        trigger: Trigger::Manual,
        facts: Vec::new(),
        answers: Answers::default(),
        backoff_ms: 0,
        steps: Vec::new(),
    };
    let mut e = InMemory::new();
    e.start(&s).unwrap();
    let answers = Answers::default();
    let pass = Feed::Script(ScriptOutcome::Done(Outcome::Pass));
    for _ in 0..(3 * VISIT_LIMIT + 3) {
        let state = e.journal().unwrap().run.state;
        if !state.is_live() {
            break;
        }
        e.feed(&Feed::Tick, &answers).unwrap();
        let started = e
            .journal()
            .unwrap()
            .visits
            .last()
            .is_some_and(|v| v.state == VisitState::Started);
        if started {
            e.feed(&pass, &answers).unwrap();
        }
    }
    let seen: Seen = e.seen().unwrap();
    let ran = seen
        .journal
        .visits
        .iter()
        .filter(|v| v.started_at.is_some())
        .count();
    (seen.journal.run.state, ran)
}

fn dry_end(text: &str) -> (End, usize) {
    let a = automation::parse_automation(text).unwrap();
    let run = dry_run(&a, &Example::new(Trigger::Manual, Facts::new())).unwrap();
    (run.end, run.visits.len())
}

#[test]
fn the_dry_run_stops_where_the_engine_parks_a_long_loop() {
    // Within the limit: both finish, after the same visits.
    let fits: &'static str = Box::leak(needing(VISIT_LIMIT - 1).into_boxed_str());
    assert_eq!(engine_end(fits), (RunState::Done, VISIT_LIMIT - 1));
    assert_eq!(dry_end(fits), (End::Done, VISIT_LIMIT - 1));
    // At the limit and past it: the engine parks the run before its last
    // visit starts, and the dry run reports the limit after the same
    // visits.
    for n in [VISIT_LIMIT, VISIT_LIMIT + 1] {
        let text: &'static str = Box::leak(needing(n).into_boxed_str());
        assert_eq!(engine_end(text), (RunState::Parked, VISIT_LIMIT - 1), "{n}");
        assert_eq!(dry_end(text), (End::VisitCap, VISIT_LIMIT - 1), "{n}");
    }
}
