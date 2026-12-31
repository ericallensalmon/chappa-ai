//! Feature levels: what an engine says it runs, and what a definition needs.
//!
//! Every engine that runs definitions declares the level it implements;
//! the validator refuses a definition that needs a higher one
//! ([`crate::validate::for_engine`]), so an engine never half-runs a
//! definition whose rules it does not know. The conformance suite is
//! levelled the same way: a scenario needing more than the engine declares
//! is refused, not run. Levels only grow, each including all below it.
//!
//! There is one level: [`BASE`], everything this crate describes.

use std::fmt;

use crate::model::Automation;

/// A feature level. Higher includes lower.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Level(pub u32);

/// Every rule this crate describes: steps, gates, routing, values,
/// environments, reviews, publishing.
pub const BASE: Level = Level(1);

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == BASE {
            f.write_str("the base level")
        } else {
            write!(f, "level {}", self.0)
        }
    }
}

/// The level a definition needs to run as written.
pub fn needed(_a: &Automation) -> Level {
    BASE
}

/// Why an engine at level `engine` refuses something that needs `needed`,
/// if it does.
pub fn refusal(needed: Level, engine: Level) -> Option<String> {
    (needed > engine)
        .then(|| format!("it needs an engine running {needed}, and this engine runs {engine}"))
}
