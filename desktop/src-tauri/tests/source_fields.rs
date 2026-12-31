//! Item fields a source declares, as intake reads them into automation
//! runs over a real journal: a declared field routes, a dropped value is
//! noted in the run's audit, an automation bound to the source takes only
//! its items, a declared spend field counts against the daily cap, and no
//! run starts while what its source declares cannot be told.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use app_lib::automation_engine::intake::{IntakeConfig, IntakeOutcome, Rule};
use app_lib::automation_engine::{
    builtin_outcome, AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, Engine, Parts,
    RunDto, ScriptDone, ScriptJob, ScriptRunner, SOURCE_FIELD_DROPPED,
};
use app_lib::automation_limits::AppLimits;
use app_lib::automation_runs::SOURCE_SPEND;
use app_lib::coordination::Coordination;
use automation::model::Trigger;
use automation::source_fields::Declared;
use project_model::automation_limits::AutomationLimits;
use serde_json::{json, Value};

/// A script step for items of `tracker` at the review stage.
const STAGED: &str = r#"
label: Staged
source: tracker
entry:
  - on: work-item
    when: { source.stage: review }
    at: look
steps:
  look:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
"#;

/// One agent step for any work item.
const AGENT: &str = r#"
label: Agent
entry: [{ on: work-item, at: work }]
steps:
  work:
    kind: agent
    role: worker
    next: [{ otherwise: done }]
"#;

const DEFINITIONS: [(&str, &str); 3] = [("staged", STAGED), ("first", AGENT), ("second", AGENT)];
const SOURCE: &str = "tracker-1";
const MANIFEST: &str = "tracker";
const WORKER_TOOL: u32 = 8;

fn declared() -> Declared {
    Declared::from_json(Some(&json!({
        "stage": {"type": "text"},
        "retries": {"type": "number"},
        "spent": {"type": "spend"},
    })))
    .unwrap()
}

thread_local! {
    /// Two trusted sources share the manifest id and declare differently,
    /// so what `tracker` declares cannot be told (per test thread).
    static CONFLICT: Cell<bool> = const { Cell::new(false) };
}

/// The app answers what trusted sources declare; here, `tracker` alone,
/// unless this thread's test made its declarations conflict.
fn install_declarations() {
    app_lib::automation_approval::set_source_fields(Arc::new(|id: &str| {
        (id == MANIFEST && !CONFLICT.with(Cell::get)).then(declared)
    }));
}

#[derive(Default)]
struct Agents(Mutex<u32>);

impl Agents {
    fn launched(&self) -> u32 {
        *self.0.lock().unwrap()
    }
}

impl AgentLauncher for Agents {
    fn launch(&self, _: &AgentLaunch) -> Result<AgentBinding, String> {
        let mut n = self.0.lock().unwrap();
        *n += 1;
        Ok(AgentBinding {
            process_id: *n,
            uuid: format!("row-{n}"),
            record_id: None,
            tool_name: "fake".into(),
        })
    }
    fn row_uuid(&self, pid: u32) -> Option<String> {
        Some(format!("row-{pid}"))
    }
    fn running(&self, _: u32) -> bool {
        true
    }
    fn stop(&self, _: u32) {}
}

struct Scripts;

impl ScriptRunner for Scripts {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        done.finish(builtin_outcome(&job.run));
    }
}

struct Approve;

impl Approvals for Approve {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        let text = DEFINITIONS
            .iter()
            .find(|(i, _)| *i == id)
            .ok_or("not approved")?
            .1;
        let a = automation::parse_automation(text).unwrap();
        Ok(Approved {
            id: id.into(),
            hash: automation::content_hash(&a),
            bytes: text.as_bytes().to_vec(),
            automation: a,
            roles: BTreeMap::from([("worker".to_owned(), WORKER_TOOL)]),
            tools: BTreeMap::new(),
        })
    }
}

/// An engine over a fresh journal whose intake starts `automations` on
/// every work item, under a daily spend of `day_cents`.
fn engine(automations: &[&str], day_cents: u32, agents: Arc<Agents>) -> Engine {
    install_declarations();
    let limits = AutomationLimits {
        max_agents: 8,
        min_free_memory_mb: 0,
        day_spend_cents: day_cents,
        ..AutomationLimits::default()
    };
    let engine = Engine::default();
    engine.pin_clock(0, 0);
    engine
        .install(Parts {
            store: Coordination::in_memory().unwrap(),
            launcher: agents,
            scripts: Arc::new(Scripts),
            approvals: Arc::new(Approve),
            admission: Arc::new(AppLimits {
                limits: Arc::new(move || limits.clone()),
                free_memory_mb: Arc::new(|| Some(64 * 1024)),
            }),
            notify: Arc::new(|| {}),
            retry_backoff_ms: 0,
        })
        .unwrap();
    engine.set_intake(IntakeConfig {
        rules: automations
            .iter()
            .map(|a| Rule {
                automation: (*a).into(),
                on: Trigger::WorkItem,
                source: None,
                when: Vec::new(),
            })
            .collect(),
        prefs: BTreeMap::new(),
    });
    engine
}

fn row(key: &str, title: &str, fields: Value) -> Value {
    json!({"key": key, "title": title, "status": {"label": "Todo"}, "fields": fields})
}

fn take(engine: &Engine, manifest: &str, rows: Vec<Value>) -> Vec<String> {
    engine
        .intake_payload_with(
            SOURCE,
            manifest,
            "work",
            &json!({ "items": rows }),
            &declared(),
        )
        .unwrap()
        .into_iter()
        .map(|o| match o {
            IntakeOutcome::Started(id) | IntakeOutcome::Held(id) | IntakeOutcome::Same(id) => id,
        })
        .collect()
}

fn settle(engine: &Engine) {
    for _ in 0..50 {
        if engine.tick().unwrap() == 0 {
            return;
        }
    }
}

fn run_of(engine: &Engine, id: &str) -> RunDto {
    engine.run(id).unwrap()
}

fn actions(engine: &Engine, id: &str) -> Vec<(String, Option<i64>, Value)> {
    engine
        .audit_records(id)
        .unwrap()
        .into_iter()
        .map(|a| (a.action, a.cost_micros, a.detail))
        .collect()
}

#[test]
fn a_declared_source_field_routes_and_a_dropped_value_is_noted_in_the_runs_audit() {
    let agents = Arc::new(Agents::default());
    let engine = engine(&["staged"], 2000, agents);
    let started = take(
        &engine,
        MANIFEST,
        vec![
            row(
                "W-1",
                "Review me",
                json!({"stage": {"value": "review"}, "retries": {"value": "twice"}}),
            ),
            row("W-2", "Build me", json!({"stage": {"value": "build"}})),
            row(
                "W-3",
                "Review me too",
                json!({"stage": {"value": "review"}, "holder": {"value": "ana"}}),
            ),
            row("W-4", "Typed wrong", json!({"stage": {"value": 7}})),
        ],
    );
    // W-2 is at another stage; W-4's stage was dropped, so nothing matches.
    assert_eq!(started.len(), 2, "{started:?}");
    settle(&engine);
    let (first, third) = (&started[0], &started[1]);
    assert_eq!(run_of(&engine, first).item.key, "W-1");
    assert_eq!(run_of(&engine, third).item.key, "W-3");
    assert_eq!(run_of(&engine, first).state, "done");
    let notes: Vec<Value> = actions(&engine, first)
        .into_iter()
        .filter(|(a, _, _)| a == SOURCE_FIELD_DROPPED)
        .map(|(_, _, d)| d)
        .collect();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = notes[0]["note"].as_str().unwrap();
    assert!(note.contains("`source.retries` was dropped"), "{note}");
    assert!(!note.contains("twice"), "the note never echoes the value");
    // An undeclared field is ignored: nothing to note.
    assert!(actions(&engine, third)
        .iter()
        .all(|(a, _, _)| a != SOURCE_FIELD_DROPPED));
}

#[test]
fn an_automation_bound_to_a_source_is_not_started_by_another_sources_items() {
    let agents = Arc::new(Agents::default());
    let engine = engine(&["staged"], 2000, agents);
    let review = || {
        vec![row(
            "W-1",
            "Review me",
            json!({"stage": {"value": "review"}}),
        )]
    };
    assert!(take(&engine, "other", review()).is_empty());
    assert_eq!(take(&engine, MANIFEST, review()).len(), 1);
}

#[test]
fn a_declared_spend_field_counts_against_the_daily_cap() {
    let agents = Arc::new(Agents::default());
    let engine = engine(&["first", "second"], 100, agents.clone());
    // $0.60 reported for W-1, which starts two automations: counted once.
    let w1 = take(
        &engine,
        MANIFEST,
        vec![row("W-1", "One", json!({"spent": {"value": 0.6}}))],
    );
    assert_eq!(w1.len(), 2);
    settle(&engine);
    assert_eq!(agents.launched(), 2, "under the $1.00 day");
    let spend = |id: &str| -> Vec<(Option<i64>, Value)> {
        actions(&engine, id)
            .into_iter()
            .filter(|(a, _, _)| a == SOURCE_SPEND)
            .map(|(_, c, d)| (c, d))
            .collect()
    };
    let recorded: Vec<_> = w1.iter().map(|id| spend(id.as_str())).collect();
    let counted: Vec<Option<i64>> = recorded.iter().map(|r| r[0].0).collect();
    assert!(
        counted.contains(&Some(600_000)) && counted.contains(&Some(0)),
        "{recorded:?}"
    );
    for r in &recorded {
        assert_eq!(r.len(), 1, "recorded on each run");
        assert_eq!(r[0].1["total_micros"], 600_000);
    }
    // $0.50 more for W-2 takes the day to $1.10: its agents wait.
    let w2 = take(
        &engine,
        MANIFEST,
        vec![row("W-2", "Two", json!({"spent": {"value": 0.5}}))],
    );
    settle(&engine);
    assert_eq!(agents.launched(), 2, "the day's budget is spent");
    for id in &w2 {
        assert!(
            run_of(&engine, id)
                .reason
                .unwrap_or_default()
                .contains("daily budget"),
            "{:?}",
            run_of(&engine, id).reason
        );
    }
}

#[test]
fn a_spend_value_that_is_not_a_dollar_amount_counts_nothing() {
    let agents = Arc::new(Agents::default());
    let engine = engine(&["first"], 100, agents.clone());
    let started = take(
        &engine,
        MANIFEST,
        vec![row("W-1", "One", json!({"spent": {"value": "1000"}}))],
    );
    settle(&engine);
    assert_eq!(agents.launched(), 1);
    let audit = actions(&engine, &started[0]);
    assert!(audit.iter().all(|(a, _, _)| a != SOURCE_SPEND));
    assert!(audit.iter().any(|(a, _, _)| a == SOURCE_FIELD_DROPPED));
}

#[test]
fn a_run_does_not_start_while_its_sources_fields_cannot_be_checked() {
    let agents = Arc::new(Agents::default());
    let engine = engine(&["staged"], 2000, agents);
    let review = |key: &str| vec![row(key, "Review me", json!({"stage": {"value": "review"}}))];
    // The item's own source declares `stage`, but the definition cannot be
    // checked against one meaning of it: no run starts.
    CONFLICT.with(|c| c.set(true));
    assert!(take(&engine, MANIFEST, review("W-1")).is_empty());
    CONFLICT.with(|c| c.set(false));
    assert_eq!(take(&engine, MANIFEST, review("W-2")).len(), 1);
}
