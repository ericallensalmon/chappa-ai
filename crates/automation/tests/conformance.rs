//! The conformance suite on the in-memory engine: the decisions and a
//! journal kept in memory.

use automation::conformance::{replay, replay_with_restarts, scenarios, Engine, InMemory, Replay};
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
