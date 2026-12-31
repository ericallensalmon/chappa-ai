//! A journal kept in memory: [`apply`] writes a transition's effects onto
//! it the way a store does (new rows take the next id above the highest one
//! there, a saved run's revision goes up by one). It is what the
//! conformance suite's in-memory engine runs on, and the meaning every
//! store's executor must match.

use std::collections::BTreeMap;

use super::{Effect, GateView, Journal, VisitState, VisitView};

/// Write `effects` onto `j`, in order.
pub fn apply(j: &mut Journal, effects: &[Effect]) {
    for e in effects {
        match e {
            Effect::SaveVisit(v) => {
                if let Some(row) = j.visits.iter_mut().find(|r| r.id == v.id) {
                    let binding = row.binding.clone();
                    *row = v.clone();
                    if row.binding.is_none() {
                        row.binding = binding;
                    }
                }
            }
            Effect::InsertVisit {
                step,
                visit,
                attempt,
                kind,
                not_before,
                ..
            } => {
                let id = j.visits.iter().map(|v| v.id).max().unwrap_or(0) + 1;
                j.visits.push(VisitView {
                    id,
                    step: step.clone(),
                    visit: *visit,
                    attempt: *attempt,
                    kind: kind.clone(),
                    state: VisitState::Pending,
                    values: BTreeMap::new(),
                    facts: None,
                    report: None,
                    result: None,
                    routed_row: None,
                    routed_goto: None,
                    routed_why: None,
                    agent_tool: None,
                    agent_tool_name: None,
                    launched_as: None,
                    binding: None,
                    record_id: None,
                    model: None,
                    usage: None,
                    cost_micros: None,
                    error: None,
                    not_before: *not_before,
                    started_at: None,
                    reported_at: None,
                    ended_at: None,
                });
            }
            Effect::DropPendingVisit { id } => {
                j.visits
                    .retain(|v| !(v.id == *id && v.state == VisitState::Pending));
            }
            Effect::SaveRun { run, .. } => {
                let revision = j.run.revision + 1;
                j.run = run.clone();
                j.run.revision = revision;
            }
            Effect::OpenGate {
                visit_id,
                kind,
                needs_key,
                ..
            } => {
                let Some(step) = j
                    .visits
                    .iter()
                    .find(|v| v.id == *visit_id)
                    .map(|v| v.step.clone())
                else {
                    continue;
                };
                let id = j.gates.iter().map(|g| g.id).max().unwrap_or(0) + 1;
                j.gates.push(GateView {
                    id,
                    visit_id: *visit_id,
                    step,
                    kind: kind.clone(),
                    needs_key: *needs_key,
                    open: true,
                    resolution: None,
                });
            }
            Effect::ResolveGate { id, how, .. } => {
                for g in j.gates.iter_mut().filter(|g| g.id == *id && g.open) {
                    g.open = false;
                    g.resolution = Some(how.clone());
                }
            }
            Effect::ResolveOpenGates { how, .. } => {
                for g in j.gates.iter_mut().filter(|g| g.open) {
                    g.open = false;
                    g.resolution = Some(how.clone());
                }
            }
            Effect::Audit { .. } => {}
        }
    }
}
