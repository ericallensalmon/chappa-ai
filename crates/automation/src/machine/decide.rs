//! The decisions themselves. Every reason text and audit action name here
//! is part of the journal's meaning: a person reads them, and stored runs
//! carry them.

use serde_json::{json, Value};

use crate::eval::{guard_holds, route_for, values_for, Route};
use crate::facts::{FactValue, Facts};
use crate::model::{Automation, Gate, Guard, StepKind, Trigger, DONE, NEEDS_YOU, PARK};
use crate::report::{Finding, FindingKind, FindingStatus, Outcome, StepReport};

use super::{
    dollars, explain, is_ci_failure, kind_of, label_of, minutes, model_word_refusal, next_visit_no,
    parse_definition, review, run_active_ms, run_spent, set_fact, visit_limit_reached, Action,
    Admit, AdmitQuestion, Answer, AuditEntry, Binding, Budgets, Checks, Ctx, Effect, EnvAnswer,
    EnvFacts, EnvQuestion, Event, Journal, LaunchSpec, Observe, PersonAction, PostedPr, Refusal,
    RunState, RunView, ScriptOutcome, ScriptSpec, Sweep, Transition, VisitState, VisitView,
    CI_POLL_MS, ENGINE_ACTOR, GATE_ENV, GATE_REQUEST, GATE_ROUTE, GATE_STEP, INTERRUPTED,
    MAX_ATTEMPTS, MAX_CI_ROUNDS, NO_VISIT_WAITS, PERSON_ACTOR, STOP_SWITCH, VISIT_LIMIT,
};

/// What `event` does to the run whose journal is `j`. `Err` is a journal
/// that cannot be read (stored facts of the wrong shape): nothing is
/// written.
pub fn decide(
    j: &Journal,
    event: &Event,
    obs: &dyn Observe,
    ctx: &Ctx,
) -> Result<Transition, String> {
    let mut out = Transition::default();
    match event {
        Event::Tick { now, launch_as } => tick(&mut out, j, *now, launch_as, obs, ctx)?,
        Event::Restart { now } => restart(&mut out, j, obs, ctx, *now),
        Event::NotPrepared { visit_id, why, now } => {
            if let Some(v) = pending(j, *visit_id) {
                let mut run = j.run.clone();
                fail_into(&mut out, &mut run, v.clone(), why, false, ctx, *now);
            }
        }
        Event::Launched {
            visit_id,
            binding,
            record_id,
            tool_name,
            now,
        } => {
            if let Some(v) = started(j, *visit_id) {
                let mut v = v.clone();
                v.binding = Some(binding.clone());
                v.record_id = record_id.clone();
                v.agent_tool_name = Some(tool_name.clone());
                let audit = AuditEntry {
                    visit_id: Some(v.id),
                    step: Some(v.step.clone()),
                    action: "agent-launched".into(),
                    actor: ENGINE_ACTOR.into(),
                    agent_tool: Some(tool_name.clone()),
                    model: v.model.clone(),
                    output_ref: record_id.clone(),
                    ..AuditEntry::default()
                };
                out.journal.push(Effect::SaveVisit(v));
                out.journal.push(Effect::Audit {
                    entry: audit,
                    at: *now,
                });
            }
        }
        Event::LaunchFailed { visit_id, why, now } => {
            if let Some(v) = started(j, *visit_id) {
                let mut run = j.run.clone();
                let why = format!("the agent did not start: {why}");
                fail_into(&mut out, &mut run, v.clone(), &why, true, ctx, *now);
            }
        }
        Event::NotLaunched { visit_id, why, now } => {
            if let Some(v) = started(j, *visit_id) {
                let mut run = j.run.clone();
                fail_into(&mut out, &mut run, v.clone(), why, false, ctx, *now);
            }
        }
        Event::ScriptFinished {
            visit_id,
            outcome,
            now,
        } => script_finished(&mut out, j, *visit_id, outcome, ctx, *now),
        Event::Report {
            visit_id,
            from,
            row_uuid,
            body,
            now,
        } => report(
            &mut out,
            j,
            *visit_id,
            *from,
            row_uuid.as_deref(),
            body,
            obs,
            ctx,
            *now,
        ),
        Event::Person {
            action,
            revision,
            now,
        } => person(&mut out, j, action, *revision, obs, *now)?,
    }
    Ok(out)
}

fn pending(j: &Journal, id: i64) -> Option<&VisitView> {
    j.visits
        .iter()
        .find(|v| v.id == id && v.state == VisitState::Pending)
}

/// An outcome for a visit that is no longer waiting (stopped, or failed as
/// interrupted) changes nothing.
fn started(j: &Journal, id: i64) -> Option<&VisitView> {
    j.visits
        .iter()
        .find(|v| v.id == id && v.state == VisitState::Started)
}

fn audit(out: &mut Transition, at: i64, entry: AuditEntry) {
    out.journal.push(Effect::Audit { entry, at });
}

fn save_run(out: &mut Transition, run: &mut RunView, at: i64) {
    out.journal.push(Effect::SaveRun {
        run: run.clone(),
        at,
    });
    run.revision += 1;
}

/// Fail `v`. A retryable failure of a first attempt writes a second one,
/// waiting the backoff; any other failure parks the run with the reason.
pub fn fail(
    run: &RunView,
    v: &VisitView,
    reason: &str,
    retryable: bool,
    ctx: &Ctx,
    now: i64,
) -> Transition {
    let mut out = Transition::default();
    let mut run = run.clone();
    fail_into(&mut out, &mut run, v.clone(), reason, retryable, ctx, now);
    out
}

fn fail_into(
    out: &mut Transition,
    run: &mut RunView,
    mut v: VisitView,
    reason: &str,
    retryable: bool,
    ctx: &Ctx,
    now: i64,
) {
    v.state = VisitState::Failed;
    v.error = Some(reason.to_owned());
    v.ended_at = Some(now);
    out.journal.push(Effect::SaveVisit(v.clone()));
    set_fact(&mut run.run_facts, "run.outcome", json!("failed"));
    let retry = retryable && v.attempt < MAX_ATTEMPTS;
    if retry {
        out.journal.push(Effect::InsertVisit {
            step: v.step.clone(),
            visit: v.visit,
            attempt: v.attempt + 1,
            kind: v.kind.clone(),
            not_before: Some(now + ctx.retry_backoff_ms),
            at: now,
        });
        run.state = RunState::Running;
        run.reason = Some(format!("{} is tried again after: {reason}", v.step));
    } else {
        run.state = RunState::Parked;
        run.reason = Some(if retryable {
            format!("{} failed twice; the last time: {reason}", v.step)
        } else {
            reason.to_owned()
        });
        run.ended_at = Some(now);
        out.journal.push(Effect::ResolveOpenGates {
            how: "parked".into(),
            by: ENGINE_ACTOR.into(),
            at: now,
        });
    }
    save_run(out, run, now);
    audit(
        out,
        now,
        AuditEntry {
            visit_id: Some(v.id),
            step: Some(v.step.clone()),
            action: if retry { "visit-failed" } else { "run-parked" }.into(),
            actor: ENGINE_ACTOR.into(),
            agent_tool: v.agent_tool_name.clone(),
            model: v.model.clone(),
            usage: v.usage.clone(),
            cost_micros: v.cost_micros,
            output_ref: v.record_id.clone(),
            detail: Some(json!({"error": reason, "attempt": v.attempt, "retry": retry})),
            ..AuditEntry::default()
        },
    );
}

fn park_into(out: &mut Transition, run: &mut RunView, reason: &str, now: i64) {
    run.state = RunState::Parked;
    run.reason = Some(reason.to_owned());
    run.ended_at = Some(now);
    out.journal.push(Effect::ResolveOpenGates {
        how: "parked".into(),
        by: ENGINE_ACTOR.into(),
        at: now,
    });
    save_run(out, run, now);
    audit(
        out,
        now,
        AuditEntry {
            action: "run-parked".into(),
            actor: ENGINE_ACTOR.into(),
            detail: Some(json!({ "reason": reason })),
            ..AuditEntry::default()
        },
    );
}

/// Stop the run: only its latest visit is looked at, and when it is
/// started it fails as stopped (not a failure that counts toward parking);
/// its gates close, and it waits to be resumed. The agent of that visit,
/// if it had one, is stopped afterwards while it is still live.
pub fn stop(j: &Journal, reason: &str, by: &str, now: i64) -> Transition {
    let mut out = Transition::default();
    let mut run = j.run.clone();
    stop_into(&mut out, &mut run, &j.visits, reason, by, now);
    out
}

/// The stop switch turned on: every live run among `journals` stops as a
/// person's stop would, the reason saying it was the switch. One sweep: its
/// writes go in one transaction, then every agent is stopped.
pub fn stop_switch(journals: &[Journal], now: i64) -> Sweep {
    Sweep {
        runs: journals
            .iter()
            .filter(|j| j.run.state.is_live())
            .map(|j| (j.run.id.clone(), stop(j, STOP_SWITCH, PERSON_ACTOR, now)))
            .collect(),
    }
}

fn stop_into(
    out: &mut Transition,
    run: &mut RunView,
    visits: &[VisitView],
    reason: &str,
    by: &str,
    now: i64,
) {
    let mut agent = None;
    if let Some(v) = visits.last() {
        if v.state == VisitState::Started {
            let mut v = v.clone();
            agent = v.binding.clone();
            v.state = VisitState::Failed;
            v.error = Some(format!("stopped: {reason}"));
            v.ended_at = Some(now);
            out.journal.push(Effect::SaveVisit(v));
        }
    }
    set_fact(&mut run.run_facts, "run.outcome", json!("stopped"));
    out.journal.push(Effect::ResolveOpenGates {
        how: "stopped".into(),
        by: by.into(),
        at: now,
    });
    run.state = RunState::Stopped;
    run.reason = Some(reason.to_owned());
    run.ended_at = Some(now);
    save_run(out, run, now);
    audit(
        out,
        now,
        AuditEntry {
            action: "run-stopped".into(),
            actor: by.into(),
            detail: Some(json!({ "reason": reason })),
            ..AuditEntry::default()
        },
    );
    if let Some(binding) = agent {
        out.after.push(Action::StopAgent {
            binding,
            if_live: true,
        });
    }
}

/// Where the run goes after `v`, written with `v` routed.
// One transition's worth of state, passed as it is used.
#[allow(clippy::too_many_arguments)]
fn apply_route(
    out: &mut Transition,
    run: &mut RunView,
    a: &Automation,
    visits: &[VisitView],
    mut v: VisitView,
    route: &Route,
    why: String,
    facts: &Facts,
    now: i64,
) {
    let row = i64::try_from(route.row + 1).unwrap_or(i64::MAX);
    v.state = VisitState::Routed;
    v.routed_row = Some(row);
    v.routed_goto = Some(route.goto.clone());
    v.routed_why = Some(why.clone());
    v.facts = Some(facts.to_json());
    v.ended_at = Some(now);
    out.journal.push(Effect::SaveVisit(v.clone()));
    match route.goto.as_str() {
        DONE => {
            run.state = RunState::Done;
            run.reason = None;
            run.current_step = None;
            run.ended_at = Some(now);
        }
        PARK => {
            run.state = RunState::Parked;
            run.reason = Some(format!(
                "routing row {row} of {} sets the run aside",
                v.step
            ));
            run.ended_at = Some(now);
        }
        NEEDS_YOU => {
            let ask = route
                .ask
                .clone()
                .unwrap_or_else(|| format!("{} asks for a person", label_of(a, &v.step)));
            out.journal.push(Effect::OpenGate {
                visit_id: v.id,
                kind: GATE_ROUTE.into(),
                needs_key: false,
                ask: ask.clone(),
                at: now,
            });
            run.state = RunState::WaitingPerson;
            run.reason = Some(ask);
            run.current_step = Some(v.step.clone());
        }
        next => {
            out.journal.push(Effect::InsertVisit {
                step: next.to_owned(),
                visit: next_visit_no(visits, next),
                attempt: 1,
                kind: kind_of(a, next).into(),
                not_before: None,
                at: now,
            });
            run.state = RunState::Running;
            run.reason = None;
            run.current_step = Some(next.to_owned());
        }
    }
    save_run(out, run, now);
    audit(
        out,
        now,
        AuditEntry {
            visit_id: Some(v.id),
            step: Some(v.step.clone()),
            action: "routed".into(),
            actor: ENGINE_ACTOR.into(),
            matched_row: Some(row),
            detail: Some(json!({ "goto": route.goto, "why": why })),
            ..AuditEntry::default()
        },
    );
}

/// The facts before `v` runs: the item's, the run's, its count, where its
/// steps run, and what the app knows of the project's environments (never
/// what an item or a report says about them).
pub fn facts_before(run: &RunView, v: &VisitView, env: Option<EnvFacts>) -> Result<Facts, String> {
    let bad = |e: crate::facts::FactError| format!("stored facts: {e}");
    let mut f = Facts::from_json(&run.item_facts).map_err(bad)?;
    f.merge(&Facts::from_json(&run.run_facts).map_err(bad)?);
    f.set("visits", FactValue::Number(v.visit.max(1)))
        .map_err(bad)?;
    f.set("run.executor", FactValue::Text(run.executor.clone()))
        .map_err(bad)?;
    if let Some(summary) = env {
        f.set("env.stale", FactValue::Flag(summary.stale))
            .map_err(bad)?;
        f.set("env.kinds", FactValue::List(summary.kinds))
            .map_err(bad)?;
    }
    Ok(f)
}

fn observed_facts(run: &RunView, v: &VisitView, obs: &dyn Observe) -> Result<Facts, String> {
    let env = run.project_id.and_then(|p| obs.env_summary(p));
    facts_before(run, v, env)
}

// ---- the loop ---------------------------------------------------------------------

fn tick(
    out: &mut Transition,
    j: &Journal,
    now: i64,
    launch_as: &str,
    obs: &dyn Observe,
    ctx: &Ctx,
) -> Result<(), String> {
    let mut run = j.run.clone();
    let a = match parse_definition(&run) {
        Ok(a) => a,
        Err(why) => {
            park_into(out, &mut run, &format!("not continued: {why}"), now);
            return Ok(());
        }
    };
    let Some(latest) = j.visits.last().cloned() else {
        park_into(out, &mut run, "the run has no step to run", now);
        return Ok(());
    };
    match latest.state {
        VisitState::Pending => begin(out, run, &a, j, latest, now, launch_as, obs, ctx),
        VisitState::Started => {
            watch(out, run, j, latest, now, obs, ctx);
            Ok(())
        }
        VisitState::Reported => route(out, run, &a, &j.visits, latest, now, obs, ctx),
        VisitState::Routed | VisitState::Failed => {
            park_into(out, &mut run, "the run has no next step written", now);
            Ok(())
        }
    }
}

/// The agent behind visit `v`, when one still runs: the one bound to it,
/// or, when the launch was never bound, one launched under the identity
/// written with the visit.
fn live_agent(v: &VisitView, obs: &dyn Observe) -> Option<Binding> {
    match (&v.binding, &v.launched_as) {
        (Some(b), _) => obs.bound_alive(b).then(|| b.clone()),
        (None, Some(uuid)) => obs.running_agent(uuid).map(|process_id| Binding {
            process_id,
            uuid: uuid.clone(),
        }),
        (None, None) => None,
    }
}

/// The watch on a started visit. A script's outcome arrives on its own;
/// one that never comes is given up at the visit's time budget. An agent's
/// visit fails, to be tried again, when its agent was never bound to it
/// (an agent launched under its identity is stopped) or ended without
/// reporting; what its agent used is written as it arrives; and once the
/// visit, the run's spend or the run's time goes over its budget the visit
/// fails and the agent is stopped.
fn watch(
    out: &mut Transition,
    mut run: RunView,
    j: &Journal,
    mut v: VisitView,
    now: i64,
    obs: &dyn Observe,
    ctx: &Ctx,
) {
    let budgets = obs.budgets();
    let over_time = budgets
        .visit_ms
        .filter(|cap| v.started_at.is_some_and(|s| now - s >= *cap))
        .map(|cap| {
            format!(
                "{} ran longer than its time budget of {}",
                v.step,
                minutes(cap)
            )
        });
    if v.kind != StepKind::Agent.as_str() {
        if let Some(why) = over_time {
            fail_into(out, &mut run, v, &why, false, ctx, now);
        }
        return;
    }
    let Some(binding) = v.binding.clone() else {
        let orphan = live_agent(&v, obs);
        fail_into(
            out,
            &mut run,
            v,
            "the step stopped before its agent started",
            true,
            ctx,
            now,
        );
        if let Some(binding) = orphan {
            out.after.push(Action::StopAgent {
                binding,
                if_live: true,
            });
        }
        return;
    };
    let recorded = take_usage(&mut v, obs);
    if !obs.bound_alive(&binding) {
        fail_into(
            out,
            &mut run,
            v,
            "the agent ended without reporting its result",
            true,
            ctx,
            now,
        );
        return;
    }
    let spent = j
        .visits
        .iter()
        .filter(|o| o.id != v.id)
        .filter_map(|o| o.cost_micros)
        .sum::<i64>()
        + v.cost_micros.unwrap_or(0);
    let over_spend = budgets
        .run_spend_micros
        .filter(|cap| spent >= *cap)
        .map(|cap| {
            format!(
                "the run went over its spend budget: its agents cost {} of {}",
                dollars(spent),
                dollars(cap)
            )
        });
    let used = run_active_ms(&j.visits, now);
    let over_run = budgets.run_ms.filter(|cap| used >= *cap).map(|cap| {
        format!(
            "the run went over its time budget: its steps ran {} of {}",
            minutes(used),
            minutes(cap)
        )
    });
    if let Some(why) = over_time.or(over_spend).or(over_run) {
        fail_into(out, &mut run, v, &why, false, ctx, now);
        // Stopped right after the failure is written: the visit no longer
        // waits, so nothing the agent reports afterwards is taken.
        out.after.push(Action::StopAgent {
            binding,
            if_live: false,
        });
        return;
    }
    if recorded {
        out.journal.push(Effect::SaveVisit(v));
    }
}

/// The engine started again. A started visit of a live run was
/// interrupted: it fails, to be tried once more. Every agent the run
/// launched that still runs is stopped, whether bound to its visit or
/// only launched under the identity written with it: nothing waits on it
/// any more, and the visit's next attempt launches its own. This holds
/// for a run that ended too (an agent its routing was to stop).
fn restart(out: &mut Transition, j: &Journal, obs: &dyn Observe, ctx: &Ctx, now: i64) {
    let running: Vec<Binding> = j
        .visits
        .iter()
        .filter(|v| v.kind == StepKind::Agent.as_str())
        .filter_map(|v| live_agent(v, obs))
        .collect();
    if let Some(v) = j
        .visits
        .last()
        .filter(|v| v.state == VisitState::Started && j.run.state.is_live())
    {
        let mut run = j.run.clone();
        fail_into(out, &mut run, v.clone(), INTERRUPTED, true, ctx, now);
    }
    for binding in running {
        out.after.push(Action::StopAgent {
            binding,
            if_live: true,
        });
    }
}

/// Why a run may not start another visit under `b`, if it may not.
fn over_run_budget(b: &Budgets, visits: &[VisitView], now: i64) -> Option<String> {
    if let Some(cap) = b.run_ms {
        let used = run_active_ms(visits, now);
        if used >= cap {
            return Some(format!(
                "the run used its time budget: its steps ran {} of {}",
                minutes(used),
                minutes(cap)
            ));
        }
    }
    if let Some(cap) = b.run_spend_micros {
        let spent = run_spent(visits);
        if spent >= cap {
            return Some(format!(
                "the run used its spend budget: its agents cost {} of {}",
                dollars(spent),
                dollars(cap)
            ));
        }
    }
    None
}

/// What the environment check decided for a visit.
enum EnvGate {
    Go,
    Wait(String),
    Fail(String),
    /// Open a gate asking the person this.
    Ask(String),
    /// A gate asking the person is open already.
    Asked,
}

/// Whether visit `v` may work in environment `name` now: it must be ready
/// and free (the world's answer), and, when its use needs the person, they
/// said yes before this run first used it.
fn env_gate(
    a: &Automation,
    j: &Journal,
    run: &RunView,
    v: &VisitView,
    name: &str,
    obs: &dyn Observe,
) -> EnvGate {
    let Some(project_id) = run.project_id else {
        return EnvGate::Fail(format!(
            "the step works in the environment `{name}`, but the run works in no project yet"
        ));
    };
    let held = j.visits.iter().any(|o| {
        o.id != v.id
            && o.state != VisitState::Pending
            && o.values.get("env").map(|e| e.trim()) == Some(name)
    });
    let ask_person = match obs.environment(&EnvQuestion {
        project_id,
        name: name.to_owned(),
        held,
    }) {
        EnvAnswer::Go { ask_person } => ask_person,
        EnvAnswer::Wait(why) => return EnvGate::Wait(why),
        EnvAnswer::Refuse(why) => return EnvGate::Fail(why),
    };
    if ask_person && !held {
        let mine: Vec<_> = j
            .gates
            .iter()
            .filter(|g| g.visit_id == v.id && g.kind == GATE_ENV)
            .collect();
        if !mine
            .iter()
            .any(|g| g.resolution.as_deref() == Some("continued"))
        {
            if mine.iter().any(|g| g.open) {
                return EnvGate::Asked;
            }
            return EnvGate::Ask(format!(
                "{} wants to use the environment `{name}`",
                label_of(a, &v.step)
            ));
        }
    }
    EnvGate::Go
}

/// Open gate `kind` on `v` and wait for the person.
#[allow(clippy::too_many_arguments)]
fn ask_person(
    out: &mut Transition,
    run: &mut RunView,
    v: &VisitView,
    kind: &str,
    needs_key: bool,
    ask: String,
    detail: Option<Value>,
    now: i64,
) {
    out.journal.push(Effect::OpenGate {
        visit_id: v.id,
        kind: kind.into(),
        needs_key,
        ask: ask.clone(),
        at: now,
    });
    run.state = RunState::WaitingPerson;
    run.reason = Some(ask);
    run.current_step = Some(v.step.clone());
    save_run(out, run, now);
    audit(
        out,
        now,
        AuditEntry {
            visit_id: Some(v.id),
            step: Some(v.step.clone()),
            action: "gate-opened".into(),
            actor: ENGINE_ACTOR.into(),
            detail,
            ..AuditEntry::default()
        },
    );
}

/// A wait that moves the run only the first time its reason is written.
fn wait_with(out: &mut Transition, run: &mut RunView, why: String, now: i64) {
    if run.reason.as_deref() != Some(why.as_str()) {
        run.reason = Some(why);
        save_run(out, run, now);
    }
}

/// Start a pending visit. The checks run in this order, and the first that
/// settles the visit ends it: the time it may start, the step, the
/// approval, the visit limit, the run's budgets, the step's gate, its
/// environment, the limits, its agent tool and model, what it runs, a
/// review's own checks. Then it is written `started`, and only then is
/// anything run.
#[allow(clippy::too_many_arguments)]
fn begin(
    out: &mut Transition,
    mut run: RunView,
    a: &Automation,
    j: &Journal,
    mut v: VisitView,
    now: i64,
    launch_as: &str,
    obs: &dyn Observe,
    ctx: &Ctx,
) -> Result<(), String> {
    let visits = &j.visits;
    if v.not_before.is_some_and(|t| t > now) {
        return Ok(());
    }
    let Some(step) = a.steps.get(&v.step) else {
        fail_into(
            out,
            &mut run,
            v,
            "the automation has no such step",
            false,
            ctx,
            now,
        );
        return Ok(());
    };
    // Asked again before every visit: the automation must still be
    // approved, as the very definition the run started with.
    let approved = match obs.approval() {
        Ok(ap) if ap.hash == run.automation_hash => ap,
        Ok(_) => {
            park_into(
                out,
                &mut run,
                "not continued: the automation was changed or approved again after this run started",
                now,
            );
            return Ok(());
        }
        Err(why) => {
            park_into(out, &mut run, &format!("not continued: {why}"), now);
            return Ok(());
        }
    };
    if visit_limit_reached(visits.len()) {
        park_into(
            out,
            &mut run,
            &format!("the run made {VISIT_LIMIT} visits without finishing"),
            now,
        );
        return Ok(());
    }
    if let Some(why) = over_run_budget(&obs.budgets(), visits, now) {
        park_into(out, &mut run, &why, now);
        return Ok(());
    }
    match step.gate {
        Gate::Person | Gate::PersonKey => {
            let mine: Vec<_> = j
                .gates
                .iter()
                .filter(|g| g.visit_id == v.id && g.kind == GATE_STEP)
                .collect();
            let continued = mine
                .iter()
                .any(|g| g.resolution.as_deref() == Some("continued"));
            if !continued {
                if mine.iter().any(|g| g.open) {
                    return Ok(());
                }
                let ask = format!("{} waits for your go-ahead", label_of(a, &v.step));
                let needs_key = step.gate == Gate::PersonKey;
                ask_person(out, &mut run, &v, GATE_STEP, needs_key, ask, None, now);
                return Ok(());
            }
        }
        Gate::Ci => {
            let Some(pr) = obs.posted_pr() else {
                fail_into(
                    out,
                    &mut run,
                    v,
                    "the `ci` gate waits on the pull request this run opened, and it opened none",
                    false,
                    ctx,
                    now,
                );
                return Ok(());
            };
            let checks = obs.checks(&pr);
            match checks.as_ref().map(|c| c.state.as_str()) {
                Some("passing") | Some("none") => {
                    set_fact(&mut run.run_facts, "checks.failed", json!(0));
                    set_fact(&mut run.run_facts, "checks.failing", json!([]));
                }
                Some("failing") => {
                    let checks = checks.unwrap_or_default();
                    return checks_failed(out, run, a, j, v, &pr, &checks, now, obs, ctx);
                }
                other => {
                    // Pending, or not listed yet: look again later.
                    let why = match other {
                        Some("pending") => format!("waits for the checks of {} to pass", pr.pr),
                        _ => format!("waits for the checks of {} to be listed", pr.pr),
                    };
                    v.not_before = Some(now + CI_POLL_MS);
                    out.journal.push(Effect::SaveVisit(v.clone()));
                    run.reason = Some(why);
                    run.current_step = Some(v.step.clone());
                    save_run(out, &mut run, now);
                    return Ok(());
                }
            }
        }
        Gate::Check => {
            let why = format!(
                "the `{}` gate is not available yet; nothing ran",
                step.gate.as_str()
            );
            fail_into(out, &mut run, v, &why, false, ctx, now);
            return Ok(());
        }
        Gate::None => {}
    }
    let env_name = {
        let facts = observed_facts(&run, &v, obs)?;
        values_for(a, &v.step, &facts)
            .unwrap_or_default()
            .get("env")
            .map(|e| e.trim().to_owned())
            .filter(|e| !e.is_empty())
    };
    if let Some(name) = env_name {
        match env_gate(a, j, &run, &v, &name, obs) {
            EnvGate::Go => {}
            EnvGate::Asked => return Ok(()),
            EnvGate::Fail(why) => {
                fail_into(out, &mut run, v, &why, false, ctx, now);
                return Ok(());
            }
            EnvGate::Wait(why) => {
                wait_with(out, &mut run, why, now);
                return Ok(());
            }
            EnvGate::Ask(ask) => {
                let detail = Some(json!({ "environment": name }));
                ask_person(out, &mut run, &v, GATE_ENV, false, ask, detail, now);
                return Ok(());
            }
        }
    }
    if let Admit::Wait(why) = obs.admit(&AdmitQuestion {
        step: v.step.clone(),
        kind: step.kind,
    }) {
        wait_with(out, &mut run, why, now);
        return Ok(());
    }
    let facts = observed_facts(&run, &v, obs)?;
    let values = values_for(a, &v.step, &facts).unwrap_or_default();
    let tool = match step.kind {
        StepKind::Agent => {
            let named = values.get("tool");
            let tool = match named {
                Some(name) => approved.tools.get(name).copied(),
                None => step
                    .role
                    .as_deref()
                    .and_then(|r| approved.roles.get(r).copied()),
            };
            match (tool, named) {
                (Some(t), _) => Some(t),
                (None, Some(name)) => {
                    let why = format!("the approval maps no agent tool to `{name}`");
                    fail_into(out, &mut run, v, &why, false, ctx, now);
                    return Ok(());
                }
                (None, None) => {
                    let why = format!(
                        "the approval maps no agent tool to the role `{}`",
                        step.role.as_deref().unwrap_or("")
                    );
                    fail_into(out, &mut run, v, &why, false, ctx, now);
                    return Ok(());
                }
            }
        }
        _ => None,
    };
    // The model a values table picked is passed to the agent tool only as
    // one plain word, and only to a tool that can choose one.
    let model = match step.kind {
        StepKind::Agent => values
            .get("model")
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty()),
        _ => None,
    };
    if let Some(m) = &model {
        let refusal =
            model_word_refusal(m).or_else(|| obs.model_refusal(tool.unwrap_or_default(), m));
        if let Some(why) = refusal {
            fail_into(
                out,
                &mut run,
                v,
                &format!("not started: {why}"),
                false,
                ctx,
                now,
            );
            return Ok(());
        }
    }
    let script = match step.kind {
        StepKind::Script => match step.run.clone() {
            Some(cmd) => Some(cmd),
            None => {
                fail_into(
                    out,
                    &mut run,
                    v,
                    "the step names nothing to run",
                    false,
                    ctx,
                    now,
                );
                return Ok(());
            }
        },
        _ => None,
    };
    let review = match review::prepare(a, step, &facts, visits, &approved.roles, tool) {
        Ok(r) => r,
        Err(why) => {
            fail_into(out, &mut run, v, &why, false, ctx, now);
            return Ok(());
        }
    };
    // Written before anything is launched.
    v.state = VisitState::Started;
    v.values = values.clone();
    v.started_at = Some(now);
    v.agent_tool = tool;
    v.model = model.clone();
    if step.kind == StepKind::Agent {
        v.launched_as = Some(launch_as.to_owned());
    }
    run.state = RunState::Running;
    run.reason = None;
    run.current_step = Some(v.step.clone());
    out.journal.push(Effect::SaveVisit(v.clone()));
    save_run(out, &mut run, now);
    audit(
        out,
        now,
        AuditEntry {
            visit_id: Some(v.id),
            step: Some(v.step.clone()),
            action: "visit-started".into(),
            actor: ENGINE_ACTOR.into(),
            model: v.model.clone(),
            detail: Some(json!({ "values": values, "attempt": v.attempt })),
            ..AuditEntry::default()
        },
    );
    match step.kind {
        StepKind::Script => out.after.push(Action::RunScript(ScriptSpec {
            visit_id: v.id,
            step: v.step.clone(),
            run: script.unwrap_or_default(),
            values,
            effect_key: format!("{}:{}:{}", run.id, v.step, v.visit),
            work_dir: run.work_dir.clone(),
        })),
        StepKind::Agent => out.after.push(Action::Launch(LaunchSpec {
            visit_id: v.id,
            step: v.step.clone(),
            tool: tool.unwrap_or_default(),
            model,
            uuid: launch_as.to_owned(),
            review,
        })),
        StepKind::Wait => {
            let why = format!(
                "waiting on `{}` is not available yet; nothing ran",
                step.run.as_deref().unwrap_or("something outside")
            );
            fail_into(out, &mut run, v, &why, false, ctx, now);
        }
    }
    Ok(())
}

/// The checks failed at `v`'s `ci` gate: the step does not run. When a
/// routing row of the step other than `otherwise` takes the failure
/// (`result: fail`, `checks.failed`, `checks.failing`), the visit is
/// reported as failed with one finding per failing check (its name and
/// link) and routed there, so a fix step can follow. Without such a row,
/// or after [`MAX_CI_ROUNDS`] such rounds of this step, the visit fails as
/// any refused gate does.
#[allow(clippy::too_many_arguments)]
fn checks_failed(
    out: &mut Transition,
    mut run: RunView,
    a: &Automation,
    j: &Journal,
    mut v: VisitView,
    pr: &PostedPr,
    checks: &Checks,
    now: i64,
    obs: &dyn Observe,
    ctx: &Ctx,
) -> Result<(), String> {
    let pr = pr.pr.as_str();
    let names: Vec<String> = checks.failing.iter().map(|c| c.name.clone()).collect();
    let shown = if names.is_empty() {
        String::new()
    } else {
        format!(" ({})", names.join(", "))
    };
    let rounds = j
        .visits
        .iter()
        .filter(|x| x.id != v.id && x.step == v.step && is_ci_failure(x))
        .count();
    if rounds >= MAX_CI_ROUNDS {
        let why = format!(
            "the checks of {pr} still fail{shown} after {MAX_CI_ROUNDS} rounds of fixing; nothing ran"
        );
        fail_into(out, &mut run, v, &why, false, ctx, now);
        return Ok(());
    }
    set_fact(
        &mut run.run_facts,
        "checks.failed",
        json!(names.len().max(1)),
    );
    set_fact(&mut run.run_facts, "checks.failing", json!(names));
    let report = StepReport {
        result: Some(Outcome::Fail),
        findings: Some(
            checks
                .failing
                .iter()
                .map(|c| Finding {
                    kind: FindingKind::Issue,
                    blocking: true,
                    file: None,
                    line: None,
                    claim: format!("The check `{}` fails on {pr}", c.name),
                    suggestion: c.url.clone(),
                    status: FindingStatus::Open,
                })
                .collect(),
        ),
        summary: Some(format!("The checks of {pr} failed{shown}.")),
        ..StepReport::default()
    };
    let mut facts = observed_facts(&run, &v, obs)?;
    facts.merge(&report.outcome());
    let routed = a.steps.get(&v.step).is_some_and(|s| {
        s.next
            .iter()
            .any(|r| matches!(r.guard, Guard::When(_)) && guard_holds(&r.guard, &facts))
    });
    if !routed {
        let why = format!("the checks of {pr} failed{shown}; nothing ran");
        fail_into(out, &mut run, v, &why, false, ctx, now);
        return Ok(());
    }
    v.state = VisitState::Reported;
    v.report = Some(report.to_json());
    v.result = Some(Outcome::Fail.as_str().to_owned());
    v.reported_at = Some(now);
    out.journal.push(Effect::SaveVisit(v.clone()));
    run.reason = Some(format!("the checks of {pr} failed{shown}"));
    run.current_step = Some(v.step.clone());
    save_run(out, &mut run, now);
    audit(
        out,
        now,
        AuditEntry {
            visit_id: Some(v.id),
            step: Some(v.step.clone()),
            action: "checks-failed".into(),
            actor: ENGINE_ACTOR.into(),
            output_ref: Some(pr.to_owned()),
            detail: Some(json!({ "failing": names })),
            ..AuditEntry::default()
        },
    );
    Ok(())
}

/// Take what the agent bound to `v` reported it used, when it changed.
/// Answers whether anything changed.
fn take_usage(v: &mut VisitView, obs: &dyn Observe) -> bool {
    let Some(b) = v.binding.clone() else {
        return false;
    };
    let Some(u) = obs.usage(&b) else {
        return false;
    };
    let usage = Some(u.tokens_json());
    let model = v.model.clone().or(u.model.clone());
    if v.usage == usage && v.cost_micros == u.cost_micros && v.model == model {
        return false;
    }
    v.usage = usage;
    v.cost_micros = u.cost_micros;
    v.model = model;
    true
}

/// Route a reported visit: routing reads the run's facts and the report's
/// typed fields (never its text). Approval is not asked again here: it is
/// asked when a visit starts.
#[allow(clippy::too_many_arguments)]
fn route(
    out: &mut Transition,
    mut run: RunView,
    a: &Automation,
    visits: &[VisitView],
    mut v: VisitView,
    now: i64,
    obs: &dyn Observe,
    ctx: &Ctx,
) -> Result<(), String> {
    if take_usage(&mut v, obs) {
        out.journal.push(Effect::SaveVisit(v.clone()));
    }
    let report = match v.report.as_ref().map(StepReport::from_json).transpose() {
        Ok(r) => r.unwrap_or_default(),
        Err(e) => {
            let why = format!("its stored report cannot be read: {e}");
            fail_into(out, &mut run, v, &why, false, ctx, now);
            return Ok(());
        }
    };
    let mut facts = observed_facts(&run, &v, obs)?;
    facts.merge(&report.outcome());
    let route = match route_for(a, &v.step, &facts) {
        Ok(r) => r,
        Err(e) => {
            park_into(out, &mut run, &e.to_string(), now);
            return Ok(());
        }
    };
    let why = explain(route.row + 1, &a.steps[&v.step].next[route.row], &facts);
    if let Value::Object(lasting) = report.lasting().to_json() {
        for (name, value) in lasting {
            set_fact(&mut run.run_facts, &name, value);
        }
    }
    set_fact(&mut run.run_facts, "run.outcome", json!("ok"));
    let agent = v.binding.clone();
    apply_route(out, &mut run, a, visits, v, &route, why, &facts, now);
    // A reporting agent has nothing left to do for this visit.
    if let Some(binding) = agent {
        out.after.push(Action::StopAgent {
            binding,
            if_live: true,
        });
    }
    Ok(())
}

// ---- outcomes and reports -------------------------------------------------------

fn script_finished(
    out: &mut Transition,
    j: &Journal,
    visit_id: i64,
    outcome: &ScriptOutcome,
    ctx: &Ctx,
    now: i64,
) {
    let Some(v) = started(j, visit_id) else {
        return;
    };
    let mut v = v.clone();
    let mut run = j.run.clone();
    let (result, place) = match outcome {
        ScriptOutcome::Done(result) => (*result, None),
        ScriptOutcome::WorksIn(place) => (Outcome::Pass, Some(place)),
        ScriptOutcome::Unavailable(why) => {
            fail_into(out, &mut run, v, why, false, ctx, now);
            return;
        }
        ScriptOutcome::Failed(why) => {
            fail_into(out, &mut run, v, why, true, ctx, now);
            return;
        }
        ScriptOutcome::NeedsPerson(ask) => {
            // Not a result: the visit goes back to waiting, and runs again
            // once the person continues.
            v.state = VisitState::Pending;
            v.started_at = None;
            out.journal.push(Effect::SaveVisit(v.clone()));
            out.journal.push(Effect::OpenGate {
                visit_id: v.id,
                kind: GATE_REQUEST.into(),
                needs_key: false,
                ask: ask.clone(),
                at: now,
            });
            run.state = RunState::WaitingPerson;
            run.reason = Some(ask.clone());
            save_run(out, &mut run, now);
            audit(
                out,
                now,
                AuditEntry {
                    visit_id: Some(v.id),
                    step: Some(v.step.clone()),
                    action: "gate-opened".into(),
                    actor: ENGINE_ACTOR.into(),
                    detail: Some(json!({ "ask": ask })),
                    ..AuditEntry::default()
                },
            );
            return;
        }
    };
    let mut detail = json!({ "result": result.as_str() });
    if let Some(place) = place {
        run.project_id = Some(place.project_id);
        run.work_dir = Some(place.work_dir.clone());
        if let Some(branch) = &place.branch {
            set_fact(&mut run.run_facts, "run.branch", json!(branch));
        }
        detail["project"] = json!(place.project_id);
        detail["workDir"] = json!(place.work_dir);
        detail["branch"] = json!(place.branch);
    }
    v.state = VisitState::Reported;
    v.result = Some(result.as_str().into());
    v.report = Some(json!({ "result": result.as_str() }));
    v.reported_at = Some(now);
    out.journal.push(Effect::SaveVisit(v.clone()));
    save_run(out, &mut run, now);
    audit(
        out,
        now,
        AuditEntry {
            visit_id: Some(v.id),
            step: Some(v.step.clone()),
            action: "script-finished".into(),
            actor: ENGINE_ACTOR.into(),
            detail: Some(detail),
            ..AuditEntry::default()
        },
    );
}

fn refuse(out: &mut Transition, r: Refusal) {
    out.answer = Answer::Refused(r);
}

/// An agent's report: accepted only from the agent bound to the visit (its
/// handle, and the uuid its row has now), only while the visit is started
/// and its run running, and only in the typed shape its step produces.
#[allow(clippy::too_many_arguments)]
fn report(
    out: &mut Transition,
    j: &Journal,
    visit_id: i64,
    from: u32,
    row_uuid: Option<&str>,
    body: &Value,
    obs: &dyn Observe,
    ctx: &Ctx,
    now: i64,
) {
    let forbidden = || Refusal::Forbidden(NO_VISIT_WAITS.into());
    let Some(v) = started(j, visit_id).filter(|v| v.kind == StepKind::Agent.as_str()) else {
        refuse(out, forbidden());
        return;
    };
    // The handle names the visit's own row only while the row's uuid is the
    // one written on the visit: handles are reused.
    let Some(binding) = v
        .binding
        .clone()
        .filter(|b| b.process_id == from && Some(b.uuid.as_str()) == row_uuid)
    else {
        refuse(out, forbidden());
        return;
    };
    let mut run = j.run.clone();
    if run.state != RunState::Running {
        refuse(out, forbidden());
        return;
    }
    let a = match parse_definition(&run) {
        Ok(a) => a,
        Err(why) => {
            refuse(out, Refusal::Invalid(why));
            return;
        }
    };
    let mut v = v.clone();
    let produces = a.steps.get(&v.step).and_then(|s| s.produces.clone());
    let report = match StepReport::from_json(body)
        .and_then(|r| r.check_produces(produces.as_deref()).map(|()| r))
    {
        Ok(r) => r,
        Err(e) => {
            // A review step's refused report fails its visit, so a reviewer
            // cannot try shapes until one is taken.
            if review::refusal_fails_visit(produces.as_deref()) {
                let why = format!("its report was refused: {e}");
                fail_into(out, &mut run, v, &why, true, ctx, now);
                out.after.push(Action::StopAgent {
                    binding,
                    if_live: false,
                });
                out.after.push(Action::Notify);
            }
            refuse(out, Refusal::Invalid(e.0));
            return;
        }
    };
    // A feedback run's verdicts judge the threads it took, each once.
    if let (true, Some(list)) = (
        run.trigger == Trigger::PrFeedback.as_str(),
        &report.verdicts,
    ) {
        if let Some(why) = obs.verdict_refusal(list) {
            refuse(out, Refusal::Invalid(why));
            return;
        }
    }
    v.state = VisitState::Reported;
    v.report = Some(report.to_json());
    v.result = report.result.map(|r| r.as_str().to_owned());
    v.reported_at = Some(now);
    // What the agent used, as of its report.
    if let Some(u) = obs.usage(&binding) {
        v.usage = Some(u.tokens_json());
        v.cost_micros = u.cost_micros;
        if v.model.is_none() {
            v.model = u.model.clone();
        }
    }
    out.journal.push(Effect::SaveVisit(v.clone()));
    save_run(out, &mut run, now);
    audit(
        out,
        now,
        AuditEntry {
            visit_id: Some(v.id),
            step: Some(v.step.clone()),
            action: "report-accepted".into(),
            actor: format!("agent:{from}"),
            agent_tool: v.agent_tool_name.clone(),
            model: v.model.clone(),
            usage: v.usage.clone(),
            cost_micros: v.cost_micros,
            output_ref: v.record_id.clone(),
            ..AuditEntry::default()
        },
    );
    out.answer = Answer::Accepted {
        step: v.step.clone(),
        visit: v.visit,
    };
}

// ---- a person's actions ------------------------------------------------------------

fn invalid(out: &mut Transition, why: impl Into<String>) {
    refuse(out, Refusal::Invalid(why.into()));
}

fn person(
    out: &mut Transition,
    j: &Journal,
    action: &PersonAction,
    revision: i64,
    obs: &dyn Observe,
    now: i64,
) -> Result<(), String> {
    let mut run = j.run.clone();
    if run.revision != revision {
        refuse(
            out,
            Refusal::Conflict {
                revision: run.revision,
            },
        );
        return Ok(());
    }
    let a = match parse_definition(&run) {
        Ok(a) => a,
        Err(why) => {
            invalid(out, why);
            return Ok(());
        }
    };
    let visits = &j.visits;
    let latest = visits.last().cloned();
    match action {
        PersonAction::Stop => {
            if !run.state.is_live() {
                invalid(out, "this automation run is not under way");
                return Ok(());
            }
            stop_into(
                out,
                &mut run,
                visits,
                "stopped by a person",
                PERSON_ACTOR,
                now,
            );
        }
        PersonAction::Rerun { step } | PersonAction::SendBack { step } => {
            let back = matches!(action, PersonAction::SendBack { .. });
            if !a.steps.contains_key(step) {
                invalid(out, format!("the automation has no step `{step}`"));
                return Ok(());
            }
            if back && !visits.iter().any(|v| v.step == *step) {
                invalid(out, format!("the run has not been at `{step}`"));
                return Ok(());
            }
            if matches!(run.state, RunState::Done | RunState::Superseded) {
                invalid(out, "a finished automation run cannot be resumed");
                return Ok(());
            }
            match latest.as_ref().map(|v| v.state) {
                Some(VisitState::Started) => {
                    invalid(
                        out,
                        format!(
                            "`{}` is running; stop the run first",
                            latest.as_ref().map(|v| v.step.as_str()).unwrap_or("")
                        ),
                    );
                    return Ok(());
                }
                Some(VisitState::Reported) if run.state.is_live() => {
                    invalid(out, "the step's result is being routed; try again");
                    return Ok(());
                }
                Some(VisitState::Pending) => {
                    if let Some(v) = &latest {
                        out.journal.push(Effect::DropPendingVisit { id: v.id });
                    }
                }
                _ => {}
            }
            let how = if back { "sent-back" } else { "rerun" };
            out.journal.push(Effect::ResolveOpenGates {
                how: how.into(),
                by: PERSON_ACTOR.into(),
                at: now,
            });
            let remaining: Vec<VisitView> = visits
                .iter()
                .filter(|v| v.state != VisitState::Pending)
                .cloned()
                .collect();
            out.journal.push(Effect::InsertVisit {
                step: step.clone(),
                visit: next_visit_no(&remaining, step),
                attempt: 1,
                kind: kind_of(&a, step).into(),
                not_before: None,
                at: now,
            });
            run.state = RunState::Running;
            run.reason = None;
            run.ended_at = None;
            run.not_before = None;
            run.current_step = Some(step.clone());
            save_run(out, &mut run, now);
            audit(
                out,
                now,
                AuditEntry {
                    step: Some(step.clone()),
                    action: how.into(),
                    actor: PERSON_ACTOR.into(),
                    ..AuditEntry::default()
                },
            );
        }
        PersonAction::Skip { step } => {
            let Some(v) = latest.filter(|v| {
                v.step == *step && v.state == VisitState::Pending && run.state.is_live()
            }) else {
                invalid(out, format!("the run is not about to run `{step}`"));
                return Ok(());
            };
            // Skipping routes on the facts as they were before the step: it
            // reported nothing, so no outcome joins them.
            let facts = observed_facts(&run, &v, obs)?;
            let route = match route_for(&a, &v.step, &facts) {
                Ok(r) => r,
                Err(e) => {
                    invalid(out, e.to_string());
                    return Ok(());
                }
            };
            let why = format!(
                "skipped by a person; {}",
                explain(route.row + 1, &a.steps[&v.step].next[route.row], &facts)
            );
            for g in j.gates.iter().filter(|g| g.visit_id == v.id && g.open) {
                out.journal.push(Effect::ResolveGate {
                    id: g.id,
                    how: "skipped".into(),
                    by: PERSON_ACTOR.into(),
                    at: now,
                });
            }
            audit(
                out,
                now,
                AuditEntry {
                    visit_id: Some(v.id),
                    step: Some(v.step.clone()),
                    action: "skipped".into(),
                    actor: PERSON_ACTOR.into(),
                    ..AuditEntry::default()
                },
            );
            apply_route(out, &mut run, &a, visits, v, &route, why, &facts, now);
        }
        PersonAction::Continue { gate } => {
            let Some(g) = j.gates.iter().find(|g| g.id.to_string() == *gate && g.open) else {
                invalid(out, "that question is no longer open");
                return Ok(());
            };
            if g.needs_key {
                invalid(
                    out,
                    "answering this needs the security key, which automation runs cannot ask for yet",
                );
                return Ok(());
            }
            out.journal.push(Effect::ResolveGate {
                id: g.id,
                how: "continued".into(),
                by: PERSON_ACTOR.into(),
                at: now,
            });
            // A step's own gate, a step's request and an environment's
            // question all hold a pending visit: the run goes on with it.
            // Any other gate (routing asked a person) ends the run: the
            // person continued past it.
            if g.kind == GATE_STEP || g.kind == GATE_REQUEST || g.kind == GATE_ENV {
                run.state = RunState::Running;
                run.reason = None;
            } else {
                run.state = RunState::Done;
                run.reason = Some(format!("a person continued past {}", label_of(&a, &g.step)));
                run.current_step = None;
                run.ended_at = Some(now);
            }
            save_run(out, &mut run, now);
            audit(
                out,
                now,
                AuditEntry {
                    visit_id: Some(g.visit_id),
                    step: Some(g.step.clone()),
                    action: "continued".into(),
                    actor: PERSON_ACTOR.into(),
                    ..AuditEntry::default()
                },
            );
        }
    }
    Ok(())
}
