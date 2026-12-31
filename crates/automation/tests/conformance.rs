//! The conformance suite on the in-memory engine: the decisions and a
//! journal kept in memory.

use automation::conformance::{
    replay, replay_with_restarts, restart_cases, scenarios, Cases, Engine, InMemory, Origin, Replay,
};
use automation::level::BASE;

#[test]
fn every_scenario_replays_on_the_in_memory_engine() {
    let all = scenarios();
    assert!(all.len() >= 20, "{} scenarios", all.len());
    let mut failed = Vec::new();
    for s in &all {
        assert_eq!(s.needs, BASE, "{}", s.name);
        match replay(s, &mut InMemory::new()) {
            Ok(Replay::Passed) => {}
            Ok(Replay::Refused(why)) => failed.push(format!("refused: {why}")),
            Err(e) => failed.push(e),
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
}

#[test]
fn scenario_names_are_unique_and_every_definition_is_valid() {
    let all = scenarios();
    let mut names: Vec<_> = all.iter().map(|s| s.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), all.len());
    for s in &all {
        let a = s.automation().unwrap();
        let problems = automation::validate(&a);
        assert!(
            !automation::validate::has_errors(&problems),
            "{}: {problems:?}",
            s.name
        );
    }
}

/// No decision writes a run waiting on something outside: that state is
/// reserved.
#[test]
fn no_scenario_writes_a_run_waiting_on_something_outside() {
    for s in scenarios() {
        for step in &s.steps {
            for line in step.expect.iter().flatten() {
                assert!(!line.contains("waiting-external"), "{}: {line}", s.name);
            }
        }
    }
}

/// Every scenario again, with the engine stopping as a crash would at each
/// point in turn (after each committed effect list, after each post-commit
/// action) and starting again: the invariants hold after every restart.
#[test]
fn every_scenario_holds_its_invariants_across_restarts_on_the_in_memory_engine() {
    let mut failed = Vec::new();
    let mut cases = 0;
    for s in scenarios() {
        let mut make = || Box::new(InMemory::new()) as Box<dyn Engine>;
        match replay_with_restarts(&s, &mut make) {
            Ok(c) => cases += c.len(),
            Err(e) => failed.push(e),
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n\n"));
    assert!(cases >= 100, "{cases} restarts");
}

/// Each restart case started from a copy of the engine taken before its
/// step is the case replayed from the start: the same cases, each with the
/// same decisions, lines, times and questions, ending with the same run and
/// world.
#[test]
fn restart_cases_from_a_copy_are_the_cases_from_the_start_on_the_in_memory_engine() {
    let mut failed = Vec::new();
    let mut cases = 0;
    for s in scenarios() {
        for which in [Cases::Every, Cases::Limits] {
            let mut make = || Box::new(InMemory::new()) as Box<dyn Engine>;
            let from_start = restart_cases(&s, &mut make, which, Origin::Start);
            let from_copy = restart_cases(&s, &mut make, which, Origin::Snapshot);
            match (from_start, from_copy) {
                (Ok(a), Ok(b)) => {
                    cases += a.len();
                    if a.len() != b.len() {
                        failed.push(format!("{}: {} cases against {}", s.name, b.len(), a.len()));
                    } else if let Some((x, _)) = a.iter().zip(&b).find(|(x, y)| x != y) {
                        failed.push(format!(
                            "{} step {} crash at {}: differs from a copy",
                            s.name, x.0.step, x.0.point
                        ));
                    }
                }
                (a, b) => failed.push(format!(
                    "{}: from the start {:?}, from a copy {:?}",
                    s.name,
                    a.err(),
                    b.err()
                )),
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    assert!(cases >= 100, "{cases} restarts");
}

/// A copy shares nothing with the engine it was taken from: feeding the
/// original leaves the copy as it was, and feeding the copy leaves the
/// original as it was.
#[test]
fn an_in_memory_engine_copy_shares_nothing_with_the_original() {
    let s = scenarios()
        .into_iter()
        .find(|s| s.name == "visit-limit-parks")
        .unwrap();
    let mut answers = s.answers.clone();
    let mut original = InMemory::new();
    original.start(&s).unwrap();
    // One turn of the loop: a visit started, its script passed, routed on.
    for step in &s.steps[..3] {
        if let Some(f) = step.set {
            f(&mut answers);
        }
        original.feed(&step.feed, &answers).unwrap();
    }
    let mut copy = original.snapshot().unwrap().expect("a copy");
    let then = original.seen().unwrap();
    assert_eq!(copy.seen().unwrap(), then);
    for step in &s.steps[3..9] {
        original.feed(&step.feed, &answers).unwrap();
    }
    let moved = original.seen().unwrap();
    assert_ne!(moved, then, "the original went on");
    assert_eq!(copy.seen().unwrap(), then, "the copy stayed");
    for step in &s.steps[3..6] {
        copy.feed(&step.feed, &answers).unwrap();
    }
    assert_ne!(copy.seen().unwrap(), then, "the copy went on");
    assert_eq!(original.seen().unwrap(), moved, "the original stayed");
}
