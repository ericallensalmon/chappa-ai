//! The automation run journal: automation runs, their visits, the person
//! gates they wait on, and the audit trail, in `coordination.db`.
//!
//! Words: an **automation** is a definition made of **steps**; an
//! **automation run** is one item moving through one automation; a
//! **visit** is one execution of a step inside a run (a step in a loop has
//! several, and a visit that failed once is tried again as a second
//! attempt of the same visit).
//!
//! Everything here is rows and transactions; what the rows mean in time is
//! [`crate::automation_engine`]'s. Each function takes the open
//! transaction, so one engine transition is one transaction however many
//! rows it touches.
//!
//! What the columns hold:
//! - `automation_runs`: the automation's id, label and the canonical
//!   definition the run follows with its hash; the role-to-tool mapping
//!   resolved when it started; the item (kind, source, key, title, link,
//!   version) and the facts it arrived with; the facts the run gathered
//!   since (`run_facts`); where it works (`project_id`, `work_dir`, empty
//!   until a step prepares them); its state, the reason the engine gives
//!   for it, the step it is at, a linked automation run, where its steps
//!   run (`executor`), a revision bumped on every change (an action names
//!   the revision it was asked from), `not_before` (it may not advance
//!   earlier: a run window) and `delayed` (what kept it from running).
//! - `automation_visits`: run, step, visit number, attempt, the step's
//!   kind, its state, the values it resolved to, the facts routing read,
//!   the typed report and result, the routing row that matched with its
//!   target and the engine's account of why, the agent tool and the agent
//!   row it launched (process id, row uuid, durable record), model, usage
//!   and cost where the tool reports them, the error a failed visit ended
//!   with, and `not_before` (a retry waits for its backoff).
//! - `automation_gates`: a person gate a run waits on: before a step's
//!   effect (`step`), or where routing sent the run to a person (`route`);
//!   whether answering needs the security key; how it was resolved.
//! - `automation_drafts`: drafts a run leaves for a person (pull request
//!   text, review comments, thread replies, a plan, a proposed change),
//!   each with the item version it was made against, a status (`pending`,
//!   `edited`, `posted`, `discarded`, `stale`), what it would post to,
//!   what posting it made, and how long it is kept.
//! - `automation_audit`: one row per automatic action: run, visit, step,
//!   action, actor, matched routing row, agent tool, model, usage, cost and
//!   a pointer to its output.
//! - `automation_engine`: the engine's one row: the stop switch, and the
//!   times it started, last beat and last exited cleanly.
//! - `automation_gaps`: periods the engine could not run (the app closed,
//!   the machine asleep), with their cause.

use std::collections::BTreeMap;

use rusqlite::{params, OptionalExtension, Row, Transaction};
use serde_json::Value;

use crate::coordination::{CoordError, Result};

/// Where a run and a visit are: the states the decisions write
/// ([`automation::machine`]), stored by name.
pub use automation::machine::{RunState, VisitState};

/// The item an automation run is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRef {
    /// `work-item` or `pr`.
    pub kind: String,
    pub source_id: String,
    pub key: String,
    pub title: String,
    pub url: Option<String>,
    /// The item's version when the run started (a head commit, an updated
    /// stamp), when the source gives one.
    pub version: Option<String>,
}

/// One automation run row.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRow {
    pub id: String,
    pub automation_id: String,
    pub automation_label: Option<String>,
    pub automation_hash: String,
    /// The canonical definition the run follows.
    pub definition: String,
    /// Role to agent tool, resolved when the run started.
    pub roles: BTreeMap<String, u32>,
    pub trigger: String,
    pub item: ItemRef,
    pub item_facts: Value,
    pub run_facts: Value,
    pub project_id: Option<u32>,
    pub work_dir: Option<String>,
    pub state: RunState,
    pub reason: Option<String>,
    pub current_step: Option<String>,
    pub linked_run: Option<String>,
    pub executor: String,
    pub revision: i64,
    pub not_before: Option<i64>,
    pub delayed: Option<Value>,
    pub created_at: i64,
    pub updated_at: i64,
    pub ended_at: Option<i64>,
}

/// One visit row.
#[derive(Debug, Clone, PartialEq)]
pub struct VisitRow {
    pub id: i64,
    pub run_id: String,
    pub step: String,
    pub visit: i64,
    pub attempt: i64,
    pub kind: String,
    pub state: VisitState,
    pub values: BTreeMap<String, String>,
    pub facts: Option<Value>,
    pub report: Option<Value>,
    pub result: Option<String>,
    pub routed_row: Option<i64>,
    pub routed_goto: Option<String>,
    pub routed_why: Option<String>,
    pub agent_tool: Option<u32>,
    pub agent_tool_name: Option<String>,
    pub agent_process_id: Option<u32>,
    pub agent_uuid: Option<String>,
    pub record_id: Option<String>,
    /// The model the step asked for, or the one the agent's CLI named.
    pub model: Option<String>,
    /// Tokens the agent's CLI reported (input, output, cache, reasoning).
    pub usage: Option<Value>,
    /// What the agent's CLI reported it cost, in millionths of a US dollar.
    pub cost_micros: Option<i64>,
    pub error: Option<String>,
    pub not_before: Option<i64>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub reported_at: Option<i64>,
    pub ended_at: Option<i64>,
}

/// One person gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRow {
    pub id: i64,
    pub run_id: String,
    pub visit_id: i64,
    pub step: String,
    pub visit: i64,
    /// `step` (before a step's effect) or `route` (routing asked a person).
    pub kind: String,
    pub needs_key: bool,
    pub ask: String,
    pub opened_at: i64,
    pub resolved_at: Option<i64>,
    pub resolution: Option<String>,
}

/// Gate kinds.
pub use automation::machine::{GATE_ROUTE, GATE_STEP};

fn json_col(text: Option<String>) -> Option<Value> {
    text.and_then(|t| serde_json::from_str(&t).ok())
}

fn to_text(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

fn bad_row(what: &str, value: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        format!("unknown {what} `{value}`").into(),
    )
}

const RUN_COLS: &str = "id, automation_id, automation_label, automation_hash, definition, roles, \
    trigger_kind, item_kind, item_source, item_key, item_title, item_url, item_version, item_facts, \
    run_facts, project_id, work_dir, state, reason, current_step, linked_run, executor, revision, \
    not_before, delayed, created_at, updated_at, ended_at";

fn run_from(r: &Row<'_>) -> rusqlite::Result<RunRow> {
    let state: String = r.get(17)?;
    let roles: String = r.get(5)?;
    Ok(RunRow {
        id: r.get(0)?,
        automation_id: r.get(1)?,
        automation_label: r.get(2)?,
        automation_hash: r.get(3)?,
        definition: r.get(4)?,
        roles: serde_json::from_str(&roles).unwrap_or_default(),
        trigger: r.get(6)?,
        item: ItemRef {
            kind: r.get(7)?,
            source_id: r.get(8)?,
            key: r.get(9)?,
            title: r.get(10)?,
            url: r.get(11)?,
            version: r.get(12)?,
        },
        item_facts: json_col(r.get(13)?).unwrap_or_else(|| Value::Object(Default::default())),
        run_facts: json_col(r.get(14)?).unwrap_or_else(|| Value::Object(Default::default())),
        project_id: r.get(15)?,
        work_dir: r.get(16)?,
        state: RunState::parse(&state).ok_or_else(|| bad_row("run state", &state))?,
        reason: r.get(18)?,
        current_step: r.get(19)?,
        linked_run: r.get(20)?,
        executor: r.get(21)?,
        revision: r.get(22)?,
        not_before: r.get(23)?,
        delayed: json_col(r.get(24)?),
        created_at: r.get(25)?,
        updated_at: r.get(26)?,
        ended_at: r.get(27)?,
    })
}

/// Write a new run.
pub fn insert_run(tx: &Transaction<'_>, run: &RunRow) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT INTO automation_runs ({RUN_COLS}) VALUES \
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, \
              ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28)"
        ),
        params![
            run.id,
            run.automation_id,
            run.automation_label,
            run.automation_hash,
            run.definition,
            serde_json::to_string(&run.roles).unwrap_or_else(|_| "{}".into()),
            run.trigger,
            run.item.kind,
            run.item.source_id,
            run.item.key,
            run.item.title,
            run.item.url,
            run.item.version,
            to_text(&run.item_facts),
            to_text(&run.run_facts),
            run.project_id,
            run.work_dir,
            run.state.as_str(),
            run.reason,
            run.current_step,
            run.linked_run,
            run.executor,
            run.revision,
            run.not_before,
            run.delayed.as_ref().map(to_text),
            run.created_at,
            run.updated_at,
            run.ended_at,
        ],
    )?;
    Ok(())
}

/// Write `run`'s changes, with its revision bumped and `now` as its update
/// time (both set on `run` too). The run's definition, item and start are
/// never rewritten.
pub fn save_run(tx: &Transaction<'_>, run: &mut RunRow, now: i64) -> Result<()> {
    run.revision += 1;
    run.updated_at = now;
    let n = tx.execute(
        "UPDATE automation_runs SET run_facts = ?2, project_id = ?3, work_dir = ?4, state = ?5, \
         reason = ?6, current_step = ?7, linked_run = ?8, executor = ?9, revision = ?10, \
         not_before = ?11, delayed = ?12, updated_at = ?13, ended_at = ?14 WHERE id = ?1",
        params![
            run.id,
            to_text(&run.run_facts),
            run.project_id,
            run.work_dir,
            run.state.as_str(),
            run.reason,
            run.current_step,
            run.linked_run,
            run.executor,
            run.revision,
            run.not_before,
            run.delayed.as_ref().map(to_text),
            run.updated_at,
            run.ended_at,
        ],
    )?;
    if n == 0 {
        return Err(CoordError::NotFound(format!(
            "no automation run `{}`",
            run.id
        )));
    }
    Ok(())
}

pub fn load_run(tx: &Transaction<'_>, id: &str) -> Result<Option<RunRow>> {
    Ok(tx
        .query_row(
            &format!("SELECT {RUN_COLS} FROM automation_runs WHERE id = ?1"),
            params![id],
            run_from,
        )
        .optional()?)
}

/// The runs in any of `states`, the one changed longest ago first.
pub fn runs_in(tx: &Transaction<'_>, states: &[RunState]) -> Result<Vec<RunRow>> {
    let list = states
        .iter()
        .map(|s| format!("'{}'", s.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = tx.prepare(&format!(
        "SELECT {RUN_COLS} FROM automation_runs WHERE state IN ({list}) \
         ORDER BY updated_at, created_at, id"
    ))?;
    let rows = stmt
        .query_map([], run_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The most recent runs, newest first, at most `limit`.
pub fn recent_runs(tx: &Transaction<'_>, limit: usize) -> Result<Vec<RunRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {RUN_COLS} FROM automation_runs ORDER BY created_at DESC, id DESC LIMIT ?1"
    ))?;
    let rows = stmt
        .query_map(params![limit as i64], run_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

const VISIT_COLS: &str =
    "id, run_id, step, visit, attempt, kind, state, step_values, facts, report, \
    result, routed_row, routed_goto, routed_why, agent_tool, agent_tool_name, agent_process_id, \
    agent_uuid, record_id, error, not_before, created_at, started_at, reported_at, ended_at, \
    model, usage, cost_micros";

fn visit_from(r: &Row<'_>) -> rusqlite::Result<VisitRow> {
    let state: String = r.get(6)?;
    let values: String = r.get(7)?;
    Ok(VisitRow {
        id: r.get(0)?,
        run_id: r.get(1)?,
        step: r.get(2)?,
        visit: r.get(3)?,
        attempt: r.get(4)?,
        kind: r.get(5)?,
        state: VisitState::parse(&state).ok_or_else(|| bad_row("visit state", &state))?,
        values: serde_json::from_str(&values).unwrap_or_default(),
        facts: json_col(r.get(8)?),
        report: json_col(r.get(9)?),
        result: r.get(10)?,
        routed_row: r.get(11)?,
        routed_goto: r.get(12)?,
        routed_why: r.get(13)?,
        agent_tool: r.get(14)?,
        agent_tool_name: r.get(15)?,
        agent_process_id: r.get(16)?,
        agent_uuid: r.get(17)?,
        record_id: r.get(18)?,
        error: r.get(19)?,
        not_before: r.get(20)?,
        created_at: r.get(21)?,
        started_at: r.get(22)?,
        reported_at: r.get(23)?,
        ended_at: r.get(24)?,
        model: r.get(25)?,
        usage: json_col(r.get(26)?),
        cost_micros: r.get(27)?,
    })
}

/// A visit about to be written.
#[derive(Debug, Clone)]
pub struct NewVisit<'a> {
    pub run_id: &'a str,
    pub step: &'a str,
    pub visit: i64,
    pub attempt: i64,
    pub kind: &'a str,
    pub not_before: Option<i64>,
}

/// Write a pending visit; answers its id.
pub fn insert_visit(tx: &Transaction<'_>, v: &NewVisit<'_>, now: i64) -> Result<i64> {
    tx.execute(
        "INSERT INTO automation_visits (run_id, step, visit, attempt, kind, state, not_before, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            v.run_id,
            v.step,
            v.visit,
            v.attempt,
            v.kind,
            VisitState::Pending.as_str(),
            v.not_before,
            now
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

/// Write a visit's changes.
pub fn save_visit(tx: &Transaction<'_>, v: &VisitRow) -> Result<()> {
    tx.execute(
        "UPDATE automation_visits SET state = ?2, step_values = ?3, facts = ?4, report = ?5, \
         result = ?6, routed_row = ?7, routed_goto = ?8, routed_why = ?9, agent_tool = ?10, \
         agent_tool_name = ?11, agent_process_id = ?12, agent_uuid = ?13, record_id = ?14, \
         error = ?15, not_before = ?16, started_at = ?17, reported_at = ?18, ended_at = ?19, \
         model = ?20, usage = ?21, cost_micros = ?22 WHERE id = ?1",
        params![
            v.id,
            v.state.as_str(),
            serde_json::to_string(&v.values).unwrap_or_else(|_| "{}".into()),
            v.facts.as_ref().map(to_text),
            v.report.as_ref().map(to_text),
            v.result,
            v.routed_row,
            v.routed_goto,
            v.routed_why,
            v.agent_tool,
            v.agent_tool_name,
            v.agent_process_id,
            v.agent_uuid,
            v.record_id,
            v.error,
            v.not_before,
            v.started_at,
            v.reported_at,
            v.ended_at,
            v.model,
            v.usage.as_ref().map(to_text),
            v.cost_micros,
        ],
    )?;
    Ok(())
}

/// Remove a visit that never started (a person sent the run elsewhere
/// before it ran). Refuses any other visit.
pub fn drop_pending_visit(tx: &Transaction<'_>, id: i64) -> Result<()> {
    tx.execute(
        "DELETE FROM automation_visits WHERE id = ?1 AND state = ?2",
        params![id, VisitState::Pending.as_str()],
    )?;
    Ok(())
}

/// Every visit of a run, oldest first.
pub fn visits_of(tx: &Transaction<'_>, run_id: &str) -> Result<Vec<VisitRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {VISIT_COLS} FROM automation_visits WHERE run_id = ?1 ORDER BY id"
    ))?;
    let rows = stmt
        .query_map(params![run_id], visit_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn load_visit(tx: &Transaction<'_>, id: i64) -> Result<Option<VisitRow>> {
    Ok(tx
        .query_row(
            &format!("SELECT {VISIT_COLS} FROM automation_visits WHERE id = ?1"),
            params![id],
            visit_from,
        )
        .optional()?)
}

/// The started agent visit bound to agent row `process_id`, if any.
pub fn started_visit_of_agent(tx: &Transaction<'_>, process_id: u32) -> Result<Option<VisitRow>> {
    Ok(tx
        .query_row(
            &format!(
                "SELECT {VISIT_COLS} FROM automation_visits \
                 WHERE agent_process_id = ?1 AND state = ?2 AND kind = 'agent' \
                 ORDER BY id DESC LIMIT 1"
            ),
            params![process_id, VisitState::Started.as_str()],
            visit_from,
        )
        .optional()?)
}

const GATE_COLS: &str =
    "id, run_id, visit_id, step, visit, kind, needs_key, ask, opened_at, resolved_at, resolution";

fn gate_from(r: &Row<'_>) -> rusqlite::Result<GateRow> {
    Ok(GateRow {
        id: r.get(0)?,
        run_id: r.get(1)?,
        visit_id: r.get(2)?,
        step: r.get(3)?,
        visit: r.get(4)?,
        kind: r.get(5)?,
        needs_key: r.get::<_, i64>(6)? != 0,
        ask: r.get(7)?,
        opened_at: r.get(8)?,
        resolved_at: r.get(9)?,
        resolution: r.get(10)?,
    })
}

/// Open a gate on `visit`; answers its id.
pub fn open_gate(
    tx: &Transaction<'_>,
    visit: &VisitRow,
    kind: &str,
    needs_key: bool,
    ask: &str,
    now: i64,
) -> Result<i64> {
    tx.execute(
        "INSERT INTO automation_gates (run_id, visit_id, step, visit, kind, needs_key, ask, opened_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            visit.run_id,
            visit.id,
            visit.step,
            visit.visit,
            kind,
            needs_key as i64,
            ask,
            now
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

/// Every gate of a run, oldest first.
pub fn gates_of(tx: &Transaction<'_>, run_id: &str) -> Result<Vec<GateRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {GATE_COLS} FROM automation_gates WHERE run_id = ?1 ORDER BY id"
    ))?;
    let rows = stmt
        .query_map(params![run_id], gate_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Resolve gate `id` (`continued`, `stopped`, `skipped`, `rerun`, ...).
pub fn resolve_gate(
    tx: &Transaction<'_>,
    id: i64,
    resolution: &str,
    by: &str,
    now: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE automation_gates SET resolved_at = ?2, resolution = ?3, resolved_by = ?4 \
         WHERE id = ?1 AND resolved_at IS NULL",
        params![id, now, resolution, by],
    )?;
    Ok(())
}

/// Resolve every open gate of a run.
pub fn resolve_open_gates(
    tx: &Transaction<'_>,
    run_id: &str,
    resolution: &str,
    by: &str,
    now: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE automation_gates SET resolved_at = ?2, resolution = ?3, resolved_by = ?4 \
         WHERE run_id = ?1 AND resolved_at IS NULL",
        params![run_id, now, resolution, by],
    )?;
    Ok(())
}

/// One audit record.
#[derive(Debug, Clone, Default)]
pub struct Audit<'a> {
    pub run_id: Option<&'a str>,
    pub visit_id: Option<i64>,
    pub step: Option<&'a str>,
    pub action: &'a str,
    pub actor: &'a str,
    pub matched_row: Option<i64>,
    pub agent_tool: Option<&'a str>,
    pub model: Option<&'a str>,
    pub usage: Option<Value>,
    pub cost_micros: Option<i64>,
    pub output_ref: Option<&'a str>,
    pub detail: Option<Value>,
}

pub fn audit(tx: &Transaction<'_>, a: &Audit<'_>, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO automation_audit (at, run_id, visit_id, step, action, actor, matched_row, \
         agent_tool, output_ref, detail, model, usage, cost_micros) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            now,
            a.run_id,
            a.visit_id,
            a.step,
            a.action,
            a.actor,
            a.matched_row,
            a.agent_tool,
            a.output_ref,
            a.detail
                .as_ref()
                .map(to_text)
                .unwrap_or_else(|| "{}".into()),
            a.model,
            a.usage.as_ref().map(to_text),
            a.cost_micros,
        ],
    )?;
    Ok(())
}

/// The audit records of a run, oldest first: `(action, actor, step)`.
pub fn audit_of(
    tx: &Transaction<'_>,
    run_id: &str,
) -> Result<Vec<(String, String, Option<String>)>> {
    let mut stmt = tx.prepare(
        "SELECT action, actor, step FROM automation_audit WHERE run_id = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// One audit record as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditRow {
    pub at: i64,
    pub run_id: Option<String>,
    pub visit_id: Option<i64>,
    pub step: Option<String>,
    pub action: String,
    pub actor: String,
    pub matched_row: Option<i64>,
    pub agent_tool: Option<String>,
    pub model: Option<String>,
    pub usage: Option<Value>,
    pub cost_micros: Option<i64>,
    pub output_ref: Option<String>,
    pub detail: Value,
}

/// Every audit record of a run, oldest first.
pub fn audit_rows_of(tx: &Transaction<'_>, run_id: &str) -> Result<Vec<AuditRow>> {
    let mut stmt = tx.prepare(
        "SELECT at, run_id, visit_id, step, action, actor, matched_row, agent_tool, model, usage, \
         cost_micros, output_ref, detail FROM automation_audit WHERE run_id = ?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            Ok(AuditRow {
                at: r.get(0)?,
                run_id: r.get(1)?,
                visit_id: r.get(2)?,
                step: r.get(3)?,
                action: r.get(4)?,
                actor: r.get(5)?,
                matched_row: r.get(6)?,
                agent_tool: r.get(7)?,
                model: r.get(8)?,
                usage: json_col(r.get(9)?),
                cost_micros: r.get(10)?,
                output_ref: r.get(11)?,
                detail: json_col(r.get(12)?).unwrap_or(Value::Null),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// How many agent visits are running now, across every automation run.
pub fn running_agent_visits(tx: &Transaction<'_>) -> Result<usize> {
    let n: i64 = tx.query_row(
        "SELECT COUNT(*) FROM automation_visits WHERE state = ?1 AND kind = 'agent'",
        params![VisitState::Started.as_str()],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// What was spent at or after `since`, in millionths of a US dollar: what
/// the visits started then cost, and the spend sources reported for the
/// items of runs started then ([`record_source_spend`]).
pub fn spent_since(tx: &Transaction<'_>, since: i64) -> Result<i64> {
    let n: i64 = tx.query_row(
        "SELECT COALESCE(SUM(cost_micros), 0) FROM automation_visits WHERE started_at >= ?1",
        params![since],
        |r| r.get(0),
    )?;
    let reported: i64 = tx.query_row(
        "SELECT COALESCE(SUM(cost_micros), 0) FROM automation_audit \
         WHERE action = ?1 AND at >= ?2",
        params![SOURCE_SPEND, since],
        |r| r.get(0),
    )?;
    Ok(n.saturating_add(reported))
}

/// The audit action a source's reported spend is recorded under.
pub const SOURCE_SPEND: &str = "source-spend";

/// Record on `run` the spend its item's source reports, `total_micros`: what
/// the item's work elsewhere has cost so far. What counts against the day
/// is only what no earlier run of the same item recorded: two automations
/// started by one item, or a new version reporting the same total, add
/// nothing.
pub fn record_source_spend(
    tx: &Transaction<'_>,
    run: &RunRow,
    total_micros: i64,
    now: i64,
) -> Result<()> {
    let mut stmt = tx.prepare(
        "SELECT a.detail FROM automation_audit a JOIN automation_runs r ON r.id = a.run_id \
         WHERE a.action = ?1 AND r.item_source = ?2 AND r.item_key = ?3 AND r.id != ?4",
    )?;
    let earlier = stmt
        .query_map(
            params![SOURCE_SPEND, run.item.source_id, run.item.key, run.id],
            |r| r.get::<_, Option<String>>(0),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|d| json_col(d)?.get("total_micros")?.as_i64())
        .max()
        .unwrap_or(0);
    let counted = total_micros.saturating_sub(earlier).max(0);
    audit(
        tx,
        &Audit {
            run_id: Some(&run.id),
            action: SOURCE_SPEND,
            actor: automation::machine::ENGINE_ACTOR,
            cost_micros: Some(counted),
            detail: Some(serde_json::json!({
                "total_micros": total_micros,
                "counted_micros": counted,
            })),
            ..Audit::default()
        },
        now,
    )
}

fn ensure_engine_row(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO automation_engine (id, stopped) VALUES (1, 0)",
        [],
    )?;
    Ok(())
}

/// Whether the stop switch is on.
pub fn stopped(tx: &Transaction<'_>) -> Result<bool> {
    ensure_engine_row(tx)?;
    let on: i64 = tx.query_row(
        "SELECT stopped FROM automation_engine WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    Ok(on != 0)
}

pub fn set_stopped(tx: &Transaction<'_>, on: bool, now: i64) -> Result<()> {
    ensure_engine_row(tx)?;
    tx.execute(
        "UPDATE automation_engine SET stopped = ?1, stopped_at = ?2 WHERE id = 1",
        params![on as i64, on.then_some(now)],
    )?;
    Ok(())
}

/// When the engine last started, if it ever did.
pub fn engine_started_at(tx: &Transaction<'_>) -> Result<Option<i64>> {
    ensure_engine_row(tx)?;
    Ok(tx.query_row(
        "SELECT started_at FROM automation_engine WHERE id = 1",
        [],
        |r| r.get(0),
    )?)
}

/// Every run written at or after `since`, oldest change first.
pub fn runs_updated_since(tx: &Transaction<'_>, since: i64) -> Result<Vec<RunRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {RUN_COLS} FROM automation_runs WHERE updated_at >= ?1 \
         ORDER BY updated_at, created_at, id"
    ))?;
    let rows = stmt
        .query_map(params![since], run_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Note that the engine started now.
pub fn mark_started(tx: &Transaction<'_>, now: i64) -> Result<()> {
    ensure_engine_row(tx)?;
    tx.execute(
        "UPDATE automation_engine SET started_at = ?1 WHERE id = 1",
        params![now],
    )?;
    Ok(())
}

// ---- intake, heartbeat, gaps, drafts -----------------------------------------------

/// Every run of `automation_id` for the item `item`, oldest first. A pull
/// request is the same item whichever source listed it, so it is matched
/// by its key alone; a work item by its source and key.
pub fn runs_of_item(
    tx: &Transaction<'_>,
    automation_id: &str,
    item: &ItemRef,
) -> Result<Vec<RunRow>> {
    let rows = if item.kind == "pr" {
        let mut stmt = tx.prepare(&format!(
            "SELECT {RUN_COLS} FROM automation_runs WHERE automation_id = ?1 \
             AND item_kind = 'pr' AND item_key = ?2 ORDER BY created_at, id"
        ))?;
        let found = stmt
            .query_map(params![automation_id, item.key], run_from)?
            .collect::<rusqlite::Result<Vec<_>>>();
        found?
    } else {
        let mut stmt = tx.prepare(&format!(
            "SELECT {RUN_COLS} FROM automation_runs WHERE automation_id = ?1 \
             AND item_kind = ?2 AND item_key = ?3 AND item_source = ?4 ORDER BY created_at, id"
        ))?;
        let found = stmt
            .query_map(
                params![automation_id, item.kind, item.key, item.source_id],
                run_from,
            )?
            .collect::<rusqlite::Result<Vec<_>>>();
        found?
    };
    Ok(rows)
}

/// The most recent runs whose steps were handed to a delegate, newest
/// first, at most `limit`.
pub fn delegated_runs(tx: &Transaction<'_>, limit: usize) -> Result<Vec<RunRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {RUN_COLS} FROM automation_runs WHERE executor LIKE 'delegate:%' \
         ORDER BY created_at DESC, id DESC LIMIT ?1"
    ))?;
    let rows = stmt
        .query_map(params![limit as i64], run_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The engine's last heartbeat and its last clean exit.
pub fn heartbeat(tx: &Transaction<'_>) -> Result<(Option<i64>, Option<i64>)> {
    ensure_engine_row(tx)?;
    Ok(tx.query_row(
        "SELECT heartbeat_at, clean_exit_at FROM automation_engine WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

pub fn set_heartbeat(tx: &Transaction<'_>, now: i64) -> Result<()> {
    ensure_engine_row(tx)?;
    tx.execute(
        "UPDATE automation_engine SET heartbeat_at = ?1 WHERE id = 1",
        params![now],
    )?;
    Ok(())
}

/// Note a clean exit now (and beat with it).
pub fn set_clean_exit(tx: &Transaction<'_>, now: i64) -> Result<()> {
    ensure_engine_row(tx)?;
    tx.execute(
        "UPDATE automation_engine SET clean_exit_at = ?1, heartbeat_at = ?1 WHERE id = 1",
        params![now],
    )?;
    Ok(())
}

/// A period the engine could not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GapRow {
    pub id: i64,
    pub start_at: i64,
    pub end_at: i64,
    /// `closed` (the app exited cleanly), `stopped` (it ended without
    /// exiting: a crash, a power loss), `slept` (the app was open and the
    /// machine slept).
    pub cause: String,
    pub recorded_at: i64,
    /// When the person dismissed its notice (or ran what it held).
    pub noticed_at: Option<i64>,
}

pub fn insert_gap(
    tx: &Transaction<'_>,
    start: i64,
    end: i64,
    cause: &str,
    now: i64,
) -> Result<i64> {
    tx.execute(
        "INSERT INTO automation_gaps (start_at, end_at, cause, recorded_at) VALUES (?1, ?2, ?3, ?4)",
        params![start, end, cause, now],
    )?;
    Ok(tx.last_insert_rowid())
}

/// The gaps whose notice is not dismissed, newest first, at most `limit`.
pub fn open_gaps(tx: &Transaction<'_>, limit: usize) -> Result<Vec<GapRow>> {
    let mut stmt = tx.prepare(
        "SELECT id, start_at, end_at, cause, recorded_at, noticed_at FROM automation_gaps \
         WHERE noticed_at IS NULL ORDER BY start_at DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![limit as i64], |r| {
            Ok(GapRow {
                id: r.get(0)?,
                start_at: r.get(1)?,
                end_at: r.get(2)?,
                cause: r.get(3)?,
                recorded_at: r.get(4)?,
                noticed_at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Dismiss gap `id`'s notice.
pub fn notice_gap(tx: &Transaction<'_>, id: i64, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE automation_gaps SET noticed_at = ?2 WHERE id = ?1 AND noticed_at IS NULL",
        params![id, now],
    )?;
    Ok(())
}

/// Draft statuses.
pub const DRAFT_PENDING: &str = "pending";
pub const DRAFT_EDITED: &str = "edited";
pub const DRAFT_POSTED: &str = "posted";
pub const DRAFT_DISCARDED: &str = "discarded";
pub const DRAFT_STALE: &str = "stale";

/// One draft a run left for a person.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftRow {
    pub id: i64,
    pub run_id: String,
    pub visit_id: Option<i64>,
    pub kind: String,
    /// The item version the draft was made against.
    pub item_version: Option<String>,
    pub status: String,
    pub target: Option<String>,
    pub title: Option<String>,
    pub body: String,
    pub payload: Value,
    /// What posting it made (a pull request `owner/repo#n`, a commit).
    pub posted_ref: Option<String>,
    /// Who posted it: `human:<name>` or `automation:<run>`.
    pub posted_by: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub posted_at: Option<i64>,
    pub closed_at: Option<i64>,
    /// When a posted or discarded draft is deleted; `None` while it waits.
    pub keep_until: Option<i64>,
}

impl DraftRow {
    /// Still waiting for a post: pending, edited or stale.
    pub fn is_open(&self) -> bool {
        matches!(
            self.status.as_str(),
            DRAFT_PENDING | DRAFT_EDITED | DRAFT_STALE
        )
    }
}

/// A draft about to be written.
#[derive(Debug, Clone, Default)]
pub struct NewDraft<'a> {
    pub run_id: &'a str,
    pub visit_id: Option<i64>,
    pub kind: &'a str,
    pub item_version: Option<&'a str>,
    pub target: Option<&'a str>,
    pub title: Option<&'a str>,
    pub body: &'a str,
    /// What the draft posts, beyond its title and body.
    pub payload: Option<&'a Value>,
}

pub fn insert_draft(tx: &Transaction<'_>, d: &NewDraft<'_>, now: i64) -> Result<i64> {
    let payload = d
        .payload
        .map(Value::to_string)
        .unwrap_or_else(|| "{}".to_owned());
    tx.execute(
        "INSERT INTO automation_drafts (run_id, visit_id, kind, item_version, status, target, title, \
         body, payload, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
        params![
            d.run_id,
            d.visit_id,
            d.kind,
            d.item_version,
            DRAFT_PENDING,
            d.target,
            d.title,
            d.body,
            payload,
            now
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

const DRAFT_COLS: &str = "id, run_id, visit_id, kind, item_version, status, target, title, body, \
    payload, created_at, updated_at, posted_ref, posted_by, posted_at, closed_at, keep_until";

fn draft_from(r: &Row<'_>) -> rusqlite::Result<DraftRow> {
    Ok(DraftRow {
        id: r.get(0)?,
        run_id: r.get(1)?,
        visit_id: r.get(2)?,
        kind: r.get(3)?,
        item_version: r.get(4)?,
        status: r.get(5)?,
        target: r.get(6)?,
        title: r.get(7)?,
        body: r.get(8)?,
        payload: json_col(r.get(9)?).unwrap_or_else(|| Value::Object(Default::default())),
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        posted_ref: r.get(12)?,
        posted_by: r.get(13)?,
        posted_at: r.get(14)?,
        closed_at: r.get(15)?,
        keep_until: r.get(16)?,
    })
}

pub fn load_draft(tx: &Transaction<'_>, id: i64) -> Result<Option<DraftRow>> {
    Ok(tx
        .query_row(
            &format!("SELECT {DRAFT_COLS} FROM automation_drafts WHERE id = ?1"),
            params![id],
            draft_from,
        )
        .optional()?)
}

/// Mark every draft of `run_id` still waiting to be posted (`pending` or
/// `edited`) stale; answers how many.
pub fn stale_drafts_of(tx: &Transaction<'_>, run_id: &str, now: i64) -> Result<usize> {
    Ok(tx.execute(
        "UPDATE automation_drafts SET status = ?2, updated_at = ?3 \
         WHERE run_id = ?1 AND status IN (?4, ?5)",
        params![run_id, DRAFT_STALE, now, DRAFT_PENDING, DRAFT_EDITED],
    )?)
}

/// How many drafts of `run_id` still wait for a person (pending, edited or
/// stale).
pub fn open_drafts_of(tx: &Transaction<'_>, run_id: &str) -> Result<usize> {
    let n: i64 = tx.query_row(
        "SELECT COUNT(*) FROM automation_drafts WHERE run_id = ?1 AND status IN (?2, ?3, ?4)",
        params![run_id, DRAFT_PENDING, DRAFT_EDITED, DRAFT_STALE],
        |r| r.get(0),
    )?;
    Ok(usize::try_from(n).unwrap_or(0))
}

/// The live automation runs other than `except` that hold environment
/// `name` of project `project_id`: a visit of theirs past pending worked in
/// it. A run stops holding it when it ends, is parked or is stopped.
pub fn environment_holders(
    tx: &Transaction<'_>,
    project_id: u32,
    name: &str,
    except: &str,
) -> Result<Vec<String>> {
    let live = [
        RunState::Queued,
        RunState::Running,
        RunState::WaitingPerson,
        RunState::WaitingExternal,
    ];
    let mut out = Vec::new();
    for run in runs_in(tx, &live)? {
        if run.id == except || run.project_id != Some(project_id) {
            continue;
        }
        let holds = visits_of(tx, &run.id)?.iter().any(|v| {
            v.state != VisitState::Pending && v.values.get("env").map(|e| e.trim()) == Some(name)
        });
        if holds {
            out.push(run.id);
        }
    }
    Ok(out)
}

/// How long a posted or discarded draft is kept: 30 days.
pub const DRAFT_KEEP_MS: i64 = 30 * 24 * 60 * 60 * 1000;

fn drafts_where(
    tx: &Transaction<'_>,
    cond: &str,
    arg: &dyn rusqlite::ToSql,
) -> Result<Vec<DraftRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {DRAFT_COLS} FROM automation_drafts WHERE {cond} ORDER BY id"
    ))?;
    let rows = stmt
        .query_map(params![arg], draft_from)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Every draft of `run_id`, oldest first.
pub fn drafts_of(tx: &Transaction<'_>, run_id: &str) -> Result<Vec<DraftRow>> {
    drafts_where(tx, "run_id = ?1", &run_id)
}

/// The drafts visit `visit_id` made, oldest first.
pub fn drafts_of_visit(tx: &Transaction<'_>, visit_id: i64) -> Result<Vec<DraftRow>> {
    drafts_where(tx, "visit_id = ?1", &visit_id)
}

/// A person's edit of an open draft's text. A stale draft stays stale (it
/// still asks before it is posted); any other becomes `edited`.
pub fn edit_draft(
    tx: &Transaction<'_>,
    id: i64,
    title: Option<&str>,
    body: &str,
    now: i64,
) -> Result<usize> {
    Ok(tx.execute(
        "UPDATE automation_drafts SET title = ?2, body = ?3, updated_at = ?4, \
         status = CASE WHEN status = ?5 THEN ?5 ELSE ?6 END \
         WHERE id = ?1 AND status IN (?7, ?6, ?5)",
        params![
            id,
            title,
            body,
            now,
            DRAFT_STALE,
            DRAFT_EDITED,
            DRAFT_PENDING
        ],
    )?)
}

/// Replace what an open draft posts beyond its text.
pub fn set_draft_payload(tx: &Transaction<'_>, id: i64, payload: &Value, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE automation_drafts SET payload = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, payload.to_string(), now],
    )?;
    Ok(())
}

/// Close an open draft as `posted` (with what posting made, and who) or
/// `discarded`; it is kept [`DRAFT_KEEP_MS`] from now. Answers whether it
/// was open.
pub fn close_draft(
    tx: &Transaction<'_>,
    id: i64,
    status: &str,
    posted_ref: Option<&str>,
    posted_by: Option<&str>,
    now: i64,
) -> Result<bool> {
    let posted_at = (status == DRAFT_POSTED).then_some(now);
    let n = tx.execute(
        "UPDATE automation_drafts SET status = ?2, posted_ref = ?3, posted_by = ?4, posted_at = ?5, \
         closed_at = ?6, keep_until = ?7, updated_at = ?6 WHERE id = ?1 AND status IN (?8, ?9, ?10)",
        params![
            id,
            status,
            posted_ref,
            posted_by,
            posted_at,
            now,
            now.saturating_add(DRAFT_KEEP_MS),
            DRAFT_PENDING,
            DRAFT_EDITED,
            DRAFT_STALE
        ],
    )?;
    Ok(n > 0)
}

/// Delete the posted and discarded drafts whose time is up; answers how
/// many. A draft still waiting is never deleted.
pub fn purge_drafts(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM automation_drafts WHERE keep_until IS NOT NULL AND keep_until < ?1 \
         AND status IN (?2, ?3)",
        params![now, DRAFT_POSTED, DRAFT_DISCARDED],
    )?)
}

/// The newest version of `run`'s item any run of the same automation has
/// seen.
pub fn latest_item_version(tx: &Transaction<'_>, run: &RunRow) -> Result<Option<String>> {
    // A review feedback run's version names its batch of comments: a later
    // batch answers other threads and leaves this one's drafts as they are.
    const FEEDBACK: &str = "pr-feedback";
    if run.trigger == FEEDBACK {
        return Ok(run.item.version.clone());
    }
    Ok(runs_of_item(tx, &run.automation_id, &run.item)?
        .into_iter()
        .filter(|r| r.trigger != FEEDBACK)
        .filter_map(|r| r.item.version.map(|v| (r.created_at, v)))
        .max_by_key(|(at, _)| *at)
        .map(|(_, v)| v))
}

/// What the run's posted pull request draft made (`owner/repo#n`), newest
/// first, with the source it went through.
pub fn posted_pr_of(
    tx: &Transaction<'_>,
    run_id: &str,
) -> Result<Option<(String, Option<String>)>> {
    Ok(drafts_of(tx, run_id)?
        .into_iter()
        .rev()
        .find(|d| d.kind == DRAFT_KIND_PR && d.status == DRAFT_POSTED)
        .and_then(|d| d.posted_ref.map(|r| (r, d.target))))
}

/// Draft kinds the publishing steps leave.
pub const DRAFT_KIND_PR: &str = "pr";
pub const DRAFT_KIND_PUSH: &str = "push";
pub const DRAFT_KIND_REVIEW: &str = "review";
pub const DRAFT_KIND_REPLY: &str = "reply";
