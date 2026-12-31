//! What a review step decides before it starts: the refs it compares, a
//! different agent tool from the step it reviews, and the open findings it
//! is given. The prompt text made from these is the caller's.

use std::collections::{BTreeMap, BTreeSet};

use crate::facts::{FactValue, Facts};
use crate::model::{Automation, Step, StepKind};
use crate::report::{Finding, StepReport};

use super::{VisitState, VisitView};

/// What a step reports when it reviews.
pub const FINDINGS: &str = "findings";

/// Whether `produces` makes a step a review step.
pub fn reviews(produces: Option<&str>) -> bool {
    produces == Some(FINDINGS)
}

/// Whether a refused report fails the visit of a step that `produces`
/// this, instead of leaving it waiting for another report.
pub fn refusal_fails_visit(produces: Option<&str>) -> bool {
    reviews(produces)
}

/// Whether `name` is a ref a review may compare: a valid branch name made
/// only of letters, digits and `. _ / + -`. A full commit id passes.
pub fn ref_ok(name: &str) -> bool {
    stack_core::workspace::is_valid_branch(name)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/+-".contains(&b))
}

/// The two refs a review step compares, read from the facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refs {
    pub head: String,
    pub base: String,
    /// The facts they were read from.
    pub head_fact: String,
    pub base_fact: String,
}

/// The refs `step` compares, `None` when it compares none. A fact that is
/// not set, or whose value is not a plain ref name, is an error; the value
/// itself is never repeated in it.
pub fn compare_refs(step: &Step, facts: &Facts) -> Result<Option<Refs>, String> {
    let Some(c) = &step.compare else {
        return Ok(None);
    };
    let read = |name: &str| -> Result<String, String> {
        match facts.get(name) {
            Some(FactValue::Text(t)) if ref_ok(t) => Ok(t.clone()),
            Some(FactValue::Text(t)) if !t.is_empty() => Err(format!(
                "the step compares `{name}`, whose value is not a plain ref name (letters, digits and . _ / + - only)"
            )),
            _ => Err(format!(
                "the step compares `{name}`, and this run has no value for it"
            )),
        }
    };
    Ok(Some(Refs {
        head: read(&c.head)?,
        base: read(&c.base)?,
        head_fact: c.head.clone(),
        base_fact: c.base.clone(),
    }))
}

/// Whether launching `tool` for `step` keeps its `differs_from`: the tool
/// must be none of those the named step used in this run, or, when it has
/// not run yet, not the one its role maps to.
pub fn check_tool(
    a: &Automation,
    step: &Step,
    visits: &[VisitView],
    roles: &BTreeMap<String, u32>,
    tool: u32,
) -> Result<(), String> {
    let Some(other) = &step.differs_from else {
        return Ok(());
    };
    let mut used: BTreeSet<u32> = visits
        .iter()
        .filter(|v| v.step == *other)
        .filter_map(|v| v.agent_tool)
        .collect();
    if used.is_empty() {
        used.extend(
            a.steps
                .get(other)
                .and_then(|o| o.role.as_deref())
                .and_then(|r| roles.get(r).copied()),
        );
    }
    if used.contains(&tool) {
        return Err(format!(
            "the step must use a different agent tool than `{other}`, and this visit would launch the same one; nothing ran"
        ));
    }
    Ok(())
}

/// The open findings `step` is given: those of the last review in the run,
/// for a step that acts on them or a review that is not fresh.
pub fn carried(step: &Step, visits: &[VisitView]) -> Vec<Finding> {
    if step.kind != StepKind::Agent || (reviews(step.produces.as_deref()) && step.fresh) {
        return Vec::new();
    }
    visits
        .iter()
        .rev()
        .filter(|v| v.state == VisitState::Routed)
        .find_map(|v| {
            v.report
                .as_ref()
                .and_then(|r| StepReport::from_json(r).ok())
                .filter(|r| r.findings.is_some())
        })
        .map(|r| r.open_findings().into_iter().cloned().collect())
        .unwrap_or_default()
}

/// What a review section of an agent step's prompt is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPart {
    pub refs: Option<Refs>,
    pub carried: Vec<Finding>,
}

/// Everything a review asks of a visit about to start: the agent tool, the
/// refs, the findings carried. `Ok(None)`: its prompt has no review
/// section. An error fails the visit, and trying again cannot help.
pub fn prepare(
    a: &Automation,
    step: &Step,
    facts: &Facts,
    visits: &[VisitView],
    roles: &BTreeMap<String, u32>,
    tool: Option<u32>,
) -> Result<Option<ReviewPart>, String> {
    if step.kind != StepKind::Agent {
        return Ok(None);
    }
    if let Some(t) = tool {
        check_tool(a, step, visits, roles, t)?;
    }
    let refs = compare_refs(step, facts)?;
    let carried = carried(step, visits);
    if refs.is_none() && carried.is_empty() && !reviews(step.produces.as_deref()) {
        return Ok(None);
    }
    Ok(Some(ReviewPart { refs, carried }))
}
