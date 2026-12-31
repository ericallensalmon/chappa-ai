//! Review steps over a real journal with stand-in agents: the refs a
//! review compares, the findings report it must send, the loop that ends
//! when nothing blocks, the different-tool option, and the findings a fix
//! step is given.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use app_lib::automation_engine::{
    AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, BuiltinScripts, Engine,
    NoLimits, Parts, RunDto, StartRun,
};
use app_lib::automation_runs::ItemRef;
use app_lib::caller::{AgentGrant, Caller};
use app_lib::coordination::{CoordError, Coordination};
use automation::facts::{FactValue, Facts};
use automation::model::Trigger;
use serde_json::{json, Value};

/// Build, then review against the build's tool, fix while blocking
/// (bounded), then done.
const BUILD_REVIEW: &str = r#"
label: Build and review
entry: [{ on: work-item, at: build }]
steps:
  build:
    kind: agent
    role: worker
    next: [{ otherwise: review }]
  review:
    kind: agent
    role: reviewer
    differs_from: build
    produces: findings
    next:
      - when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }
        goto: fix
      - when: { findings.blocking: { gt: 0 } }
        goto: needs-you
        ask: Still blocking after three rounds
      - otherwise: done
  fix:
    kind: agent
    role: worker
    next: [{ otherwise: review }]
"#;

/// The same loop with a fresh review, and a values row that can name the
/// review's tool.
const FRESH_REVIEW: &str = r#"
label: Fresh review
entry: [{ on: work-item, at: build }]
steps:
  build:
    kind: agent
    role: worker
    next: [{ otherwise: review }]
  review:
    kind: agent
    role: reviewer
    fresh: true
    differs_from: build
    produces: findings
    values:
      - when: { item.labels: { has: same-tool } }
        set: { tool: builder }
    next:
      - when: { findings.blocking: { gt: 0 }, visits: { lt: 3 } }
        goto: fix
      - when: { findings.blocking: { gt: 0 } }
        goto: needs-you
      - otherwise: done
  fix:
    kind: agent
    role: worker
    next: [{ otherwise: review }]
"#;

/// A published pull request, reviewed against its target.
const PR_REVIEW: &str = r#"
label: Review a pull request
entry: [{ on: pr, at: review }]
steps:
  review:
    kind: agent
    role: reviewer
    compare: { head: pr.head, base: pr.target }
    produces: findings
    next: [{ otherwise: done }]
"#;

const FIXTURES: [(&str, &str); 3] = [
    ("build-review", BUILD_REVIEW),
    ("fresh-review", FRESH_REVIEW),
    ("pr-review", PR_REVIEW),
];

const WORKER_TOOL: u32 = 8;
const REVIEWER_TOOL: u32 = 7;

// ---- stand-ins -------------------------------------------------------------------

struct Launch {
    pid: u32,
    step: String,
    tool: u32,
    prompt: String,
}

#[derive(Default)]
struct AgentsInner {
    next: u32,
    /// pid -> (row uuid, running)
    rows: HashMap<u32, (String, bool)>,
    launches: Vec<Launch>,
    reported: Vec<u32>,
    stopped: Vec<u32>,
}

#[derive(Default)]
struct Agents(Mutex<AgentsInner>);

impl Agents {
    fn lock(&self) -> std::sync::MutexGuard<'_, AgentsInner> {
        self.0.lock().unwrap()
    }

    /// The live launch that has not reported yet: (pid, step).
    fn waiting(&self) -> Option<(u32, String)> {
        let inner = self.lock();
        inner
            .launches
            .iter()
            .find(|l| {
                !inner.reported.contains(&l.pid) && inner.rows.get(&l.pid).is_some_and(|r| r.1)
            })
            .map(|l| (l.pid, l.step.clone()))
    }

    /// (tool, prompt) of each launch of `step`, in order.
    fn of(&self, step: &str) -> Vec<(u32, String)> {
        self.lock()
            .launches
            .iter()
            .filter(|l| l.step == step)
            .map(|l| (l.tool, l.prompt.clone()))
            .collect()
    }
}

impl AgentLauncher for Agents {
    fn launch(&self, launch: &AgentLaunch) -> Result<AgentBinding, String> {
        let mut inner = self.lock();
        inner.next += 1;
        let pid = inner.next;
        let uuid = format!("row-{pid}");
        inner.rows.insert(pid, (uuid.clone(), true));
        let step = launch.name.rsplit(" · ").next().unwrap_or("").to_owned();
        inner.launches.push(Launch {
            pid,
            step,
            tool: launch.tool_id,
            prompt: launch.prompt.clone(),
        });
        Ok(AgentBinding {
            process_id: pid,
            uuid,
            record_id: Some(format!("record-{pid}")),
            tool_name: format!("tool-{}", launch.tool_id),
        })
    }

    fn row_uuid(&self, pid: u32) -> Option<String> {
        self.lock().rows.get(&pid).map(|r| r.0.clone())
    }

    fn running(&self, pid: u32) -> bool {
        self.lock().rows.get(&pid).is_some_and(|r| r.1)
    }

    fn stop(&self, pid: u32) {
        let mut inner = self.lock();
        inner.stopped.push(pid);
        if let Some(row) = inner.rows.get_mut(&pid) {
            row.1 = false;
        }
    }
}

/// Approves the fixtures with the roles and named tools set here.
struct FakeApprovals {
    roles: BTreeMap<String, u32>,
    tools: BTreeMap<String, u32>,
}

impl FakeApprovals {
    fn with(reviewer: u32) -> FakeApprovals {
        FakeApprovals {
            roles: BTreeMap::from([
                ("reviewer".to_owned(), reviewer),
                ("worker".to_owned(), WORKER_TOOL),
            ]),
            tools: BTreeMap::from([("builder".to_owned(), WORKER_TOOL)]),
        }
    }
}

impl Approvals for FakeApprovals {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        let text = FIXTURES
            .iter()
            .find(|(i, _)| *i == id)
            .ok_or("no such automation")?
            .1;
        let a = automation::parse_automation(text).unwrap();
        Ok(Approved {
            id: id.to_owned(),
            hash: automation::content_hash(&a),
            bytes: text.as_bytes().to_vec(),
            automation: a,
            roles: self.roles.clone(),
            tools: self.tools.clone(),
        })
    }
}

struct World {
    agents: Arc<Agents>,
    engine: Engine,
}

impl World {
    fn new(reviewer: u32) -> World {
        let agents = Arc::new(Agents::default());
        let engine = Engine::default();
        engine
            .install(Parts {
                store: Coordination::in_memory().unwrap(),
                launcher: agents.clone(),
                scripts: Arc::new(BuiltinScripts),
                approvals: Arc::new(FakeApprovals::with(reviewer)),
                admission: Arc::new(NoLimits),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            })
            .unwrap();
        World { agents, engine }
    }

    fn start(&self, id: &str, labels: &[&str]) -> String {
        let mut facts = Facts::new();
        facts
            .set(
                "item.labels",
                FactValue::List(labels.iter().map(|l| l.to_string()).collect()),
            )
            .unwrap();
        self.engine
            .start_run(StartRun {
                automation_id: id.into(),
                trigger: Trigger::WorkItem,
                item: item("work-item"),
                facts,
                linked_run: None,
                from_source: Default::default(),
            })
            .unwrap()
    }

    fn start_pr(&self, head: &str, target: &str) -> String {
        let mut facts = Facts::new();
        facts.set("pr.head", FactValue::text(head)).unwrap();
        facts.set("pr.target", FactValue::text(target)).unwrap();
        self.engine
            .start_run(StartRun {
                automation_id: "pr-review".into(),
                trigger: Trigger::Pr,
                item: item("pr"),
                facts,
                linked_run: None,
                from_source: Default::default(),
            })
            .unwrap()
    }

    fn run(&self, id: &str) -> RunDto {
        self.engine.run(id).unwrap()
    }

    /// Make transitions until an agent waits on a report (answers it) or
    /// nothing moves.
    fn until_waiting(&self) -> Option<(u32, String)> {
        loop {
            if let Some(w) = self.agents.waiting() {
                return Some(w);
            }
            if !self.engine.step_once().unwrap() {
                return None;
            }
        }
    }

    /// Answer every agent as `answer` says (with how many times that step
    /// has reported, this one included) until nothing moves.
    fn drive(&self, answer: &dyn Fn(&str, usize) -> Value) {
        self.drive_until(answer, None);
    }

    /// The same, stopping (unanswered) at the first agent of `stop_at`.
    fn drive_until(&self, answer: &dyn Fn(&str, usize) -> Value, stop_at: Option<&str>) {
        while let Some((pid, step)) = self.until_waiting() {
            if stop_at == Some(step.as_str()) {
                return;
            }
            let nth = {
                let inner = self.agents.lock();
                inner
                    .launches
                    .iter()
                    .filter(|l| l.step == step && inner.reported.contains(&l.pid))
                    .count()
                    + 1
            };
            self.engine
                .step_report(&grant(pid), &answer(&step, nth))
                .unwrap();
            self.agents.lock().reported.push(pid);
        }
    }
}

fn item(kind: &str) -> ItemRef {
    ItemRef {
        kind: kind.into(),
        source_id: "tracker".into(),
        key: "W-1".into(),
        title: "Fix the login".into(),
        url: None,
        version: None,
    }
}

fn grant(pid: u32) -> Caller {
    Caller::Agent(AgentGrant {
        process_id: pid,
        project_id: None,
        parent_process_id: None,
        tool: Some(1),
        created_ms: 0,
        boundary: Default::default(),
    })
}

fn finding(claim: &str, blocking: bool, status: &str) -> Value {
    json!({"kind": "issue", "blocking": blocking, "file": "src/a.rs", "line": 4,
           "claim": claim, "suggestion": "check it", "status": status})
}

fn path(run: &RunDto) -> Vec<String> {
    run.visits
        .iter()
        .filter(|v| v.state == "routed")
        .map(|v| v.step.clone())
        .collect()
}

// ---- tests ---------------------------------------------------------------------

#[test]
fn a_malformed_findings_report_fails_the_visit_and_a_well_formed_one_is_accepted() {
    let malformed = [
        json!({"findings": [{"kind": "rant", "blocking": true, "claim": "x"}]}),
        json!({"findings": [{"kind": "issue", "blocking": "yes", "claim": "x"}]}),
        json!({"findings": [{"kind": "issue", "blocking": true}]}),
        json!({"findings": {"kind": "issue"}}),
        json!({"summary": "no findings at all"}),
        json!({"findings": [], "next": "done"}),
    ];
    for bad in malformed {
        let w = World::new(REVIEWER_TOOL);
        let id = w.start("build-review", &[]);
        w.drive_until(&|_, _| json!({"summary": "built"}), Some("review"));
        let (pid, step) = w.until_waiting().expect("the review agent runs");
        assert_eq!(step, "review");
        let err = w.engine.step_report(&grant(pid), &bad).unwrap_err();
        assert!(matches!(err, CoordError::Invalid(_)), "{bad}: {err:?}");
        // The visit failed, its agent was stopped, and it is tried again.
        let run = w.run(&id);
        let review = &run.visits[1];
        assert_eq!(review.state, "failed", "{bad}: {run:?}");
        assert!(
            review
                .error
                .as_deref()
                .unwrap()
                .contains("report was refused"),
            "{review:?}"
        );
        assert!(w.agents.lock().stopped.contains(&pid));
        assert_eq!(run.state, "running");
        // The refused agent cannot report again.
        let again = w.engine.step_report(&grant(pid), &json!({"findings": []}));
        assert!(matches!(again, Err(CoordError::Forbidden(_))), "{again:?}");
        // Negative control: the next attempt's well-formed report is taken.
        let (next, _) = w.until_waiting().expect("the second attempt runs");
        assert_ne!(next, pid);
        let ok = w
            .engine
            .step_report(
                &grant(next),
                &json!({"findings": [finding("x", false, "open")]}),
            )
            .unwrap();
        assert_eq!(ok["accepted"], true);
        w.engine.step_once().unwrap();
        assert_eq!(w.run(&id).state, "done");
    }

    // Two malformed reports in a row park the run.
    let w = World::new(REVIEWER_TOOL);
    let id = w.start("build-review", &[]);
    w.drive_until(&|_, _| json!({"summary": "built"}), Some("review"));
    for _ in 0..2 {
        let (pid, _) = w.until_waiting().unwrap();
        let bad = json!({"findings": [{"kind": "issue", "claim": "x"}]});
        assert!(w.engine.step_report(&grant(pid), &bad).is_err());
    }
    let run = w.run(&id);
    assert_eq!(run.state, "parked", "{run:?}");
    let reason = run.reason.unwrap();
    assert!(reason.contains("review failed twice"), "{reason}");
    assert!(reason.contains("report was refused"), "{reason}");
}

#[test]
fn the_review_loop_ends_when_no_blocking_findings_remain_and_escalates_at_the_visit_limit() {
    // Blocking once, then the review reports it fixed: the loop ends.
    let w = World::new(REVIEWER_TOOL);
    let id = w.start("build-review", &[]);
    w.drive(&|step, nth| match (step, nth) {
        ("review", 1) => json!({"findings": [finding("broken", true, "open")]}),
        ("review", _) => json!({"findings": [
            finding("broken", true, "fixed"),
            {"kind": "nit", "blocking": false, "claim": "spacing"},
        ]}),
        _ => json!({"summary": "did it"}),
    });
    let run = w.run(&id);
    assert_eq!(run.state, "done", "{run:?}");
    assert_eq!(path(&run), ["build", "review", "fix", "review"]);
    let last = run.visits.last().unwrap();
    assert!(
        last.routed.as_ref().unwrap().why.contains("otherwise"),
        "{last:?}"
    );

    // Always blocking: three rounds, then a person is asked.
    let w = World::new(REVIEWER_TOOL);
    let id = w.start("build-review", &[]);
    w.drive(&|step, _| match step {
        "review" => json!({"findings": [finding("still broken", true, "open")]}),
        _ => json!({"summary": "tried"}),
    });
    let run = w.run(&id);
    assert_eq!(run.state, "waiting-person", "{run:?}");
    assert_eq!(
        run.reason.as_deref(),
        Some("Still blocking after three rounds")
    );
    assert_eq!(
        path(&run),
        ["build", "review", "fix", "review", "fix", "review"]
    );
    assert_eq!(w.agents.of("review").len(), 3);
}

#[test]
fn the_different_tool_option_is_enforced() {
    // The reviewer role maps to the tool that built: the review never
    // launches and the run is parked with the reason.
    let w = World::new(WORKER_TOOL);
    let id = w.start("build-review", &[]);
    w.drive(&|_, _| json!({"summary": "built"}));
    let run = w.run(&id);
    assert_eq!(run.state, "parked", "{run:?}");
    let reason = run.reason.unwrap();
    assert!(
        reason.contains("different agent tool than `build`"),
        "{reason}"
    );
    assert!(w.agents.of("review").is_empty());

    // A values row naming the builder's tool for the review is refused too.
    let w = World::new(REVIEWER_TOOL);
    let id = w.start("fresh-review", &["same-tool"]);
    w.drive(&|_, _| json!({"summary": "built"}));
    let run = w.run(&id);
    assert_eq!(run.state, "parked", "{run:?}");
    assert!(w.agents.of("review").is_empty());

    // Negative control: another tool for the reviewer launches the review,
    // with that tool, in every round.
    let w = World::new(REVIEWER_TOOL);
    let id = w.start("fresh-review", &[]);
    w.drive(&|step, nth| match (step, nth) {
        ("review", 1) => json!({"findings": [finding("broken", true, "open")]}),
        ("review", _) => json!({"findings": []}),
        _ => json!({"summary": "did it"}),
    });
    let run = w.run(&id);
    assert_eq!(run.state, "done", "{run:?}");
    let reviews = w.agents.of("review");
    assert_eq!(reviews.len(), 2);
    assert!(reviews.iter().all(|(tool, _)| *tool == REVIEWER_TOOL));
    assert!(w.agents.of("build").iter().all(|(t, _)| *t == WORKER_TOOL));
}

#[test]
fn a_fix_step_is_given_the_open_findings_and_a_fresh_review_starts_without_them() {
    let first = json!({"findings": [
        finding("the token is logged", true, "open"),
        finding("an old one", true, "fixed"),
        {"kind": "question", "blocking": false, "claim": "why a retry here?"},
    ]});
    for (automation, fresh) in [("build-review", false), ("fresh-review", true)] {
        let w = World::new(REVIEWER_TOOL);
        let id = w.start(automation, &[]);
        let first = first.clone();
        w.drive(&move |step, nth| match (step, nth) {
            ("review", 1) => first.clone(),
            ("review", _) => json!({"findings": []}),
            _ => json!({"summary": "did it"}),
        });
        assert_eq!(w.run(&id).state, "done");
        let (_, fix) = &w.agents.of("fix")[0];
        assert!(fix.contains("the token is logged"), "{fix}");
        assert!(fix.contains("why a retry here?"), "{fix}");
        assert!(!fix.contains("an old one"), "only open findings: {fix}");
        assert!(fix.contains("BEGIN UNTRUSTED MESSAGE"), "{fix}");
        assert!(fix.contains("Fix the blocking ones"), "{fix}");
        let reviews = w.agents.of("review");
        // The first review has nothing to carry either way.
        assert!(!reviews[0].1.contains("the token is logged"));
        let (_, second) = &reviews[1];
        assert_eq!(
            second.contains("the token is logged"),
            !fresh,
            "{automation}: {second}"
        );
        assert!(
            second.contains("Report every finding with its kind"),
            "{second}"
        );
    }
}

#[test]
fn a_pull_request_review_compares_its_head_with_its_target_and_refuses_a_ref_that_is_not_plain() {
    let w = World::new(REVIEWER_TOOL);
    let id = w.start_pr("feature/login-fix", "main");
    w.drive(&|_, _| json!({"findings": []}));
    assert_eq!(w.run(&id).state, "done");
    let (_, prompt) = &w.agents.of("review")[0];
    assert!(
        prompt.contains("`git diff main...feature/login-fix`"),
        "{prompt}"
    );
    assert!(prompt.contains("(from `pr.head`)"), "{prompt}");

    for head in ["--upload-pack=touch x", "a$(id)", "x;y", "-x"] {
        let w = World::new(REVIEWER_TOOL);
        let id = w.start_pr(head, "main");
        w.drive(&|_, _| json!({"findings": []}));
        let run = w.run(&id);
        assert_eq!(run.state, "parked", "{head}: {run:?}");
        let reason = run.reason.unwrap();
        assert!(reason.contains("not a plain ref name"), "{reason}");
        assert!(!reason.contains(head), "{reason}");
        assert!(w.agents.of("review").is_empty(), "{head}");
    }
}
