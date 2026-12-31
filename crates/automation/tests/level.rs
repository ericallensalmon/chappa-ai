//! Feature levels: an engine refuses what needs more than it runs.

use automation::conformance::{replay, scenarios, InMemory, Replay};
use automation::level::{self, Level, BASE};
use automation::validate::{self, Code};

/// A definition needing a higher level than the engine runs is refused by
/// the validator, and a scenario needing one is refused by the suite. The
/// only level is the base one, so the higher level here is made up for
/// the test: an engine declaring less than the base level.
#[test]
fn a_definition_needing_a_higher_level_is_refused() {
    let below = Level(BASE.0 - 1);
    let s = &scenarios()[0];
    let a = s.automation().unwrap();
    assert_eq!(level::needed(&a), BASE);

    let at_base = validate::for_engine(&a, BASE);
    assert!(!validate::has_errors(&at_base), "{at_base:?}");
    let refused = validate::for_engine(&a, below);
    assert!(
        refused.iter().any(|p| p.code == Code::EngineLevel),
        "{refused:?}"
    );
    assert!(validate::has_errors(&refused));

    let mut low = InMemory::new();
    low.level = Some(below);
    match replay(s, &mut low).unwrap() {
        Replay::Refused(why) => assert!(why.contains("base level"), "{why}"),
        Replay::Passed => panic!("an engine below the base level ran a base scenario"),
    }
    // Nothing was started on the refusing engine.
    assert!(low.journal().is_none());

    let mut higher = s.clone();
    higher.needs = Level(BASE.0 + 1);
    match replay(&higher, &mut InMemory::new()).unwrap() {
        Replay::Refused(why) => assert!(why.contains("level 2"), "{why}"),
        Replay::Passed => panic!("a base engine ran a scenario needing more"),
    }
}

#[test]
fn levels_read_as_words() {
    assert_eq!(BASE.to_string(), "the base level");
    assert_eq!(level::refusal(BASE, BASE), None);
}
