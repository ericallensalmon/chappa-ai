//! The conformance suite on the in-memory engine: the decisions and a
//! journal kept in memory.

use automation::conformance::{replay, scenarios, InMemory, Replay};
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
