//! The dry run: the path an example item would take, with nothing run.
//!
//! An example gives the item's facts and, per step, what each of its visits
//! reports (findings, a result, a branch). The dry run starts where the
//! item would enter, resolves each step's values and route with the same
//! evaluator the engine uses, counts visits, and stops at `done`, `park` or
//! `needs-you`. Gates are noted on the visit and assumed passed, so the
//! whole path shows.

use std::collections::BTreeMap;
use std::fmt;

use stack_core::yaml::Value;

use crate::eval::{entry_for, route_for, values_for};
use crate::facts::{self, FactError, FactScope, FactValue, Facts};
use crate::model::{Automation, Gate, Trigger, DONE, NEEDS_YOU, PARK};
use crate::validate::{has_errors, validate_with, Problem};

/// Visits a dry run shows at most, whatever the definition's limits: the
/// engine's own limit ([`crate::machine::VISIT_LIMIT`]), which parks a run
/// as its last visit is about to start, so that visit never runs and the
/// dry run stops where the engine would.
pub const VISIT_CAP: usize = crate::machine::VISIT_LIMIT - 1;

/// An example item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Example {
    pub on: Trigger,
    /// The item's facts.
    pub facts: Facts,
    /// Per step, what its first, second, ... visit reports. A step visited
    /// more often than listed reports its last listed outcome again; a step
    /// not listed reports nothing.
    pub outcomes: BTreeMap<String, Vec<Facts>>,
}

impl Example {
    pub fn new(on: Trigger, facts: Facts) -> Example {
        Example {
            on,
            facts,
            outcomes: BTreeMap::new(),
        }
    }

    /// Add what `step`'s next visit reports.
    pub fn then(mut self, step: &str, outcome: Facts) -> Example {
        self.outcomes
            .entry(step.to_owned())
            .or_default()
            .push(outcome);
        self
    }

    /// Read an example from `{on, facts, outcomes: {step: [facts, ...]}}`.
    pub fn from_value(v: &Value) -> Result<Example, FactError> {
        let Some(m) = v.as_mapping() else {
            return Err(FactError("an example is a map".into()));
        };
        for (k, _) in m.iter() {
            if !matches!(k.as_str(), Some("on" | "facts" | "outcomes")) {
                return Err(FactError(format!(
                    "unknown key in an example (expected: on, facts, outcomes): {k:?}"
                )));
            }
        }
        let on = m
            .get("on")
            .and_then(Value::as_str)
            .and_then(Trigger::parse)
            .ok_or_else(|| FactError("an example needs a known trigger as `on`".into()))?;
        let facts = match m.get("facts") {
            Some(f) => Facts::from_value(f)?,
            None => Facts::new(),
        };
        let mut ex = Example::new(on, facts);
        if let Some(o) = m.get("outcomes") {
            let Some(o) = o.as_mapping() else {
                return Err(FactError("`outcomes` is a map of step to a list".into()));
            };
            for (step, list) in o.iter() {
                let Some(step) = step.as_str() else {
                    return Err(FactError("a step name must be text".into()));
                };
                let Some(list) = list.as_sequence() else {
                    return Err(FactError(format!(
                        "the outcomes of `{step}` are a list, one per visit"
                    )));
                };
                for f in list {
                    ex = ex.then(step, Facts::from_value(f)?);
                }
            }
        }
        Ok(ex)
    }
}

/// One visit of the dry run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Visit {
    pub step: String,
    /// 1 for the step's first visit in this run.
    pub visit: usize,
    pub values: BTreeMap<String, String>,
    /// The gate the visit would wait on.
    pub gate: Gate,
    /// The routing row that matched (0-based).
    pub row: usize,
    pub goto: String,
}

/// How the dry run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Done,
    Park,
    /// A person is asked, with the row's question.
    NeedsYou(Option<String>),
    /// No entry takes the item: the automation would not start.
    NoEntry,
    /// [`VISIT_CAP`] visits without an end: the engine would park the run
    /// at its visit limit.
    VisitCap,
}

/// The path an example item takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRun {
    /// The entry that took the item (0-based).
    pub entry: Option<usize>,
    pub visits: Vec<Visit>,
    pub end: End,
}

impl DryRun {
    /// The steps visited, in order.
    pub fn path(&self) -> Vec<&str> {
        self.visits.iter().map(|v| v.step.as_str()).collect()
    }
}

/// Why a dry run could not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DryRunError {
    /// The definition has errors; nothing runs on it.
    Invalid(Vec<Problem>),
    /// The example sets a fact it cannot.
    Example(String),
}

impl fmt::Display for DryRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DryRunError::Invalid(p) => {
                write!(f, "the automation has {} problem(s)", p.len())
            }
            DryRunError::Example(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for DryRunError {}

/// Walk `example` through `a`.
pub fn dry_run(a: &Automation, example: &Example) -> Result<DryRun, DryRunError> {
    dry_run_with(a, example, None)
}

/// [`dry_run`], told the fields `a`'s source declares
/// ([`crate::validate::validate_with`]).
pub fn dry_run_with(
    a: &Automation,
    example: &Example,
    fields: Option<&crate::source_fields::Declared>,
) -> Result<DryRun, DryRunError> {
    let problems = validate_with(a, fields);
    if has_errors(&problems) {
        return Err(DryRunError::Invalid(problems));
    }
    for (name, _) in example.facts.iter() {
        if facts::fact(name).is_some_and(|d| d.scope != FactScope::Item) {
            return Err(DryRunError::Example(format!(
                "`{name}` is not an item fact; give it as a step's outcome"
            )));
        }
    }
    for (step, list) in &example.outcomes {
        if !a.steps.contains_key(step) {
            return Err(DryRunError::Example(format!(
                "outcomes are given for `{step}`, which is not a step"
            )));
        }
        if list.iter().any(|f| f.get("visits").is_some()) {
            return Err(DryRunError::Example(
                "`visits` is counted by the run, not given".into(),
            ));
        }
    }

    let Some((entry, e)) = entry_for(a, example.on, &example.facts) else {
        return Ok(DryRun {
            entry: None,
            visits: Vec::new(),
            end: End::NoEntry,
        });
    };

    // Facts that last: the item's, then whatever outcomes set outside the
    // visit's own report.
    let mut lasting = example.facts.clone();
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut visits = Vec::new();
    let mut step = e.at.clone();
    let end = loop {
        if crate::machine::visit_limit_reached(visits.len() + 1) {
            break End::VisitCap;
        }
        let n = {
            let c = counts.entry(step.clone()).or_insert(0);
            *c += 1;
            *c
        };
        let mut before = lasting.clone();
        let count = i64::try_from(n).unwrap_or(i64::MAX);
        before
            .set("visits", FactValue::Number(count))
            .map_err(|e| DryRunError::Example(e.to_string()))?;
        let outcome = example
            .outcomes
            .get(&step)
            .and_then(|list| list.get(n - 1).or(list.last()));
        let mut after = before.clone();
        if let Some(o) = outcome {
            for (name, value) in o.iter() {
                after
                    .set(name, value.clone())
                    .map_err(|e| DryRunError::Example(e.to_string()))?;
                if facts::fact(name).is_some_and(|d| d.scope != FactScope::Outcome) {
                    lasting
                        .set(name, value.clone())
                        .map_err(|e| DryRunError::Example(e.to_string()))?;
                }
            }
        }
        // Values are decided before the visit runs, the route after.
        let values =
            values_for(a, &step, &before).map_err(|e| DryRunError::Example(e.to_string()))?;
        let route = route_for(a, &step, &after).map_err(|e| DryRunError::Example(e.to_string()))?;
        let gate = a.steps[&step].gate;
        visits.push(Visit {
            step: step.clone(),
            visit: n,
            values,
            gate,
            row: route.row,
            goto: route.goto.clone(),
        });
        if route.goto == DONE {
            break End::Done;
        }
        if route.goto == PARK {
            break End::Park;
        }
        if route.goto == NEEDS_YOU {
            break End::NeedsYou(route.ask);
        }
        step = route.goto;
    };
    Ok(DryRun {
        entry: Some(entry),
        visits,
        end,
    })
}
