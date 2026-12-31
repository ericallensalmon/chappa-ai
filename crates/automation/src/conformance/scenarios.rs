//! The base-level scenarios.

use serde_json::json;

use crate::facts::FactValue;
use crate::level::BASE;
use crate::machine::{
    Admit, Budgets, Checks, EnvAnswer, FailingCheck, PersonAction, PostedPr, RunPlace,
    ScriptOutcome, Usage,
};
use crate::model::Trigger;
use crate::report::Outcome;

use super::{Answers, Feed, Scenario, Step};

fn lines(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn tick(decisions: &[&[&str]]) -> Step {
    Step::new(Feed::Tick, decisions.iter().map(|d| lines(d)).collect())
}

fn feed(f: Feed, decisions: &[&[&str]]) -> Step {
    Step::new(f, decisions.iter().map(|d| lines(d)).collect())
}

fn pass() -> Feed {
    Feed::Script(ScriptOutcome::Done(Outcome::Pass))
}

fn scenario(
    name: &'static str,
    definition: &'static str,
    answers: Answers,
    steps: Vec<Step>,
) -> Scenario {
    Scenario {
        name,
        needs: BASE,
        definition,
        trigger: Trigger::WorkItem,
        facts: vec![("item.repo", FactValue::text("acme/app"))],
        answers,
        backoff_ms: 0,
        steps,
    }
}

/// A script step, then an agent step, then done.
const LINEAR: &str = r#"
label: Linear
entry: [{ on: work-item, at: prepare }]
steps:
  prepare:
    kind: script
    run: builtin:classify
    next: [{ otherwise: work }]
  work:
    kind: agent
    role: worker
    next: [{ otherwise: done }]
"#;

/// The first two steps of a linear run: the script passes and the agent
/// is launched.
fn to_the_agent() -> Vec<Step> {
    vec![
        tick(&[&[
            "visit 1 started",
            "run running",
            "audit visit-started by automation",
            "then run script builtin:classify for visit 1",
        ]])
        .observed(&["approval", "budgets", "admit"]),
        feed(
            pass(),
            &[&[
                "visit 1 reported pass",
                "run running",
                "audit script-finished by automation",
            ]],
        ),
        tick(&[&[
            "visit 1 routed pass row 1 to work",
            "insert work visit 1 attempt 1",
            "run running",
            "audit routed by automation row 1",
        ]])
        .observed(&[]),
        tick(&[
            &[
                "visit 2 started tool 8",
                "run running",
                "audit visit-started by automation",
                "then launch tool 8 for visit 2",
            ],
            &[
                "visit 2 started tool 8 agent 101",
                "audit agent-launched by automation",
            ],
        ])
        .observed(&["approval", "budgets", "admit"]),
    ]
}

fn linear() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        feed(
            Feed::Report(json!({ "result": "pass", "summary": "done" })),
            &[&[
                "visit 2 reported pass tool 8 agent 101",
                "run running",
                "audit report-accepted by agent:101",
            ]],
        )
        .observed(&["usage"]),
        tick(&[&[
            "visit 2 routed pass row 1 to done tool 8 agent 101",
            "run done",
            "audit routed by automation row 1",
            "then stop agent 101 if live",
        ]])
        .observed(&["usage"]),
        // A finished run is not looked at again.
        tick(&[]),
    ]);
    scenario("linear-run-to-done", LINEAR, Answers::default(), steps)
}

const ROUTING: &str = r#"
label: Routing
entry: [{ on: work-item, at: sort }]
steps:
  sort:
    kind: script
    run: builtin:classify
    next:
      - when: { item.repo: { glob: "*/web" } }
        goto: web
      - when: { result: fail }
        goto: park
      - otherwise: other
  web:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
  other:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
"#;

fn routing_with_fallback() -> Scenario {
    scenario(
        "routing-with-fallback",
        ROUTING,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                pass(),
                &[&[
                    "visit 1 reported pass",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            // Neither the repository row nor the failure row holds: the
            // fallback takes it.
            tick(&[&[
                "visit 1 routed pass row 3 to other",
                "insert other visit 1 attempt 1",
                "run running",
                "audit routed by automation row 3",
            ]]),
            tick(&[&[
                "visit 2 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 2",
            ]]),
            feed(
                pass(),
                &[&[
                    "visit 2 reported pass",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            tick(&[&[
                "visit 2 routed pass row 1 to done",
                "run done",
                "audit routed by automation row 1",
            ]]),
        ],
    )
}

fn routing_to_park() -> Scenario {
    scenario(
        "routing-to-park",
        ROUTING,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Script(ScriptOutcome::Done(Outcome::Fail)),
                &[&[
                    "visit 1 reported fail",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            tick(&[&[
                "visit 1 routed fail row 2 to park",
                "run parked: routing row 2 of sort sets the run aside",
                "audit routed by automation row 2",
            ]]),
        ],
    )
}

const GATED: &str = r#"
label: Gated
entry: [{ on: work-item, at: post }]
steps:
  post:
    kind: script
    run: builtin:classify
    gate: person
    next: [{ otherwise: done }]
"#;

const KEY_GATED: &str = r#"
label: Key gated
entry: [{ on: work-item, at: post }]
steps:
  post:
    kind: script
    run: builtin:classify
    gate: person-key
    next: [{ otherwise: done }]
"#;

fn gate_opened() -> Step {
    tick(&[&[
        "gate step on visit 1: post waits for your go-ahead",
        "run waiting-person: post waits for your go-ahead",
        "audit gate-opened by automation",
    ]])
    .observed(&["approval", "budgets"])
}

fn person_gate_continued() -> Scenario {
    scenario(
        "person-gate-continued",
        GATED,
        Answers::default(),
        vec![
            gate_opened(),
            // A run waiting on a person is not looked at.
            tick(&[]),
            feed(
                Feed::ContinueOpenGate,
                &[&[
                    "resolve gate 1 continued by person",
                    "run running",
                    "audit continued by person",
                ]],
            ),
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]])
            .observed(&["approval", "budgets", "admit"]),
            feed(
                pass(),
                &[&[
                    "visit 1 reported pass",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            tick(&[&[
                "visit 1 routed pass row 1 to done",
                "run done",
                "audit routed by automation row 1",
            ]]),
        ],
    )
}

/// The person answers the gate by stopping the run: its pending visit is
/// not touched (a stop looks only at the latest visit, and only a started
/// one fails), and the question closes.
fn person_gate_stopped() -> Scenario {
    scenario(
        "person-gate-stopped",
        GATED,
        Answers::default(),
        vec![
            gate_opened(),
            feed(
                Feed::Person(PersonAction::Stop),
                &[&[
                    "resolve open gates stopped by person",
                    "run stopped: stopped by a person",
                    "audit run-stopped by person",
                ]],
            ),
            feed(Feed::ContinueOpenGate, &[&[]]).refused("that question is no longer open"),
            feed(Feed::Person(PersonAction::Stop), &[&[]])
                .refused("this automation run is not under way"),
        ],
    )
}

fn key_gate_refused() -> Scenario {
    scenario(
        "key-gate-refused-without-the-key",
        KEY_GATED,
        Answers::default(),
        vec![
            tick(&[&[
                "gate step on visit 1 (key): post waits for your go-ahead",
                "run waiting-person: post waits for your go-ahead",
                "audit gate-opened by automation",
            ]]),
            feed(Feed::ContinueOpenGate, &[&[]]).refused("needs the security key"),
        ],
    )
}

const ASKS: &str = r#"
label: Asks
entry: [{ on: work-item, at: check }]
steps:
  check:
    kind: script
    run: builtin:classify
    next:
      - when: { result: fail }
        goto: needs-you
        ask: The check failed
      - otherwise: done
"#;

/// Continuing past a routing gate ends the run as done: routing sent it to
/// a person and the person let it go.
fn route_gate_continued_ends_the_run() -> Scenario {
    scenario(
        "route-gate-continued-ends-the-run",
        ASKS,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Script(ScriptOutcome::Done(Outcome::Fail)),
                &[&[
                    "visit 1 reported fail",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            tick(&[&[
                "visit 1 routed fail row 1 to needs-you",
                "gate route on visit 1: The check failed",
                "run waiting-person: The check failed",
                "audit routed by automation row 1",
            ]]),
            feed(
                Feed::ContinueOpenGate,
                &[&[
                    "resolve gate 1 continued by person",
                    "run done: a person continued past check",
                    "audit continued by person",
                ]],
            ),
        ],
    )
}

const ONE_SCRIPT: &str = r#"
label: One script
entry: [{ on: work-item, at: prepare }]
steps:
  prepare:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
"#;

fn retry_then_park() -> Scenario {
    scenario(
        "script-failure-retried-then-parked",
        ONE_SCRIPT,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Script(ScriptOutcome::Failed("it broke".into())),
                &[&[
                    "visit 1 failed: it broke",
                    "insert prepare visit 1 attempt 2 waits",
                    "run running: prepare is tried again after: it broke",
                    "audit visit-failed by automation",
                ]],
            ),
            tick(&[&[
                "visit 2 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 2",
            ]]),
            feed(
                Feed::Script(ScriptOutcome::Failed("it broke again".into())),
                &[&[
                    "visit 2 failed: it broke again",
                    "resolve open gates parked by automation",
                    "run parked: prepare failed twice; the last time: it broke again",
                    "audit run-parked by automation",
                ]],
            ),
        ],
    )
}

fn script_unavailable() -> Scenario {
    scenario(
        "script-unavailable-parks-at-once",
        ONE_SCRIPT,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Script(ScriptOutcome::Unavailable("not in this build".into())),
                &[&[
                    "visit 1 failed: not in this build",
                    "resolve open gates parked by automation",
                    "run parked: not in this build",
                    "audit run-parked by automation",
                ]],
            ),
        ],
    )
}

/// A script outcome that arrives after its visit was stopped changes
/// nothing.
fn late_script_outcome() -> Scenario {
    scenario(
        "late-script-outcome-changes-nothing",
        LINEAR,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Person(PersonAction::Stop),
                &[&[
                    "visit 1 failed: stopped: stopped by a person",
                    "resolve open gates stopped by person",
                    "run stopped: stopped by a person",
                    "audit run-stopped by person",
                ]],
            ),
            feed(pass(), &[&[]]),
            tick(&[]),
        ],
    )
}

fn refused_reports() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        // The handle names another row now: not this visit's agent.
        feed(Feed::ReportFromReusedHandle(json!({})), &[&[]])
            .refused("no step of an automation run is waiting on a report")
            .observed(&[]),
        // Not the shape a report has.
        feed(Feed::Report(json!({ "verdict": "fine" })), &[&[]]).refused("report"),
        feed(
            Feed::Report(json!({ "summary": "done" })),
            &[&[
                "visit 2 reported tool 8 agent 101",
                "run running",
                "audit report-accepted by agent:101",
            ]],
        ),
        // Its visit was reported: nothing waits on the agent any more.
        feed(Feed::Report(json!({ "summary": "again" })), &[])
            .refused("no step of an automation run is waiting on a report"),
    ]);
    scenario("refused-reports", LINEAR, Answers::default(), steps)
}

const REVIEW: &str = r#"
label: Review
entry: [{ on: work-item, at: prepare }]
steps:
  prepare:
    kind: script
    run: builtin:classify
    next: [{ otherwise: review }]
  review:
    kind: agent
    role: reviewer
    produces: findings
    next: [{ otherwise: done }]
"#;

/// A review step's refused report fails its visit (tried once more with a
/// new agent), and the agent is stopped.
fn refused_review_report() -> Scenario {
    let mut steps = vec![
        tick(&[&[
            "visit 1 started",
            "run running",
            "audit visit-started by automation",
            "then run script builtin:classify for visit 1",
        ]]),
        feed(
            pass(),
            &[&[
                "visit 1 reported pass",
                "run running",
                "audit script-finished by automation",
            ]],
        ),
        tick(&[&[
            "visit 1 routed pass row 1 to review",
            "insert review visit 1 attempt 1",
            "run running",
            "audit routed by automation row 1",
        ]]),
    ];
    steps.extend([
        tick(&[
            &[
                "visit 2 started tool 7",
                "run running",
                "audit visit-started by automation",
                "then launch tool 7 for visit 2 with review",
            ],
            &[
                "visit 2 started tool 7 agent 101",
                "audit agent-launched by automation",
            ],
        ]),
        feed(
            Feed::Report(json!({ "summary": "looks fine" })),
            &[&[
                "visit 2 failed tool 7 agent 101: its report was refused: this step reports `findings`, and the report has none",
                "insert review visit 1 attempt 2 waits",
                "run running: review is tried again after: its report was refused: this step reports `findings`, and the report has none",
                "audit visit-failed by automation",
                "then stop agent 101",
                "then notify",
            ]],
        )
        .refused("this step reports `findings`, and the report has none"),
        tick(&[
            &[
                "visit 3 started tool 7",
                "run running",
                "audit visit-started by automation",
                "then launch tool 7 for visit 3 with review",
            ],
            &[
                "visit 3 started tool 7 agent 102",
                "audit agent-launched by automation",
            ],
        ]),
        feed(
            Feed::Report(json!({ "findings": [] })),
            &[&[
                "visit 3 reported tool 7 agent 102",
                "run running",
                "audit report-accepted by agent:102",
            ]],
        ),
    ]);
    scenario("refused-review-report", REVIEW, Answers::default(), steps)
}

fn stop_one_run() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        feed(
            Feed::Person(PersonAction::Stop),
            &[&[
                "visit 2 failed tool 8 agent 101: stopped: stopped by a person",
                "resolve open gates stopped by person",
                "run stopped: stopped by a person",
                "audit run-stopped by person",
                "then stop agent 101 if live",
            ]],
        ),
        feed(
            Feed::Person(PersonAction::Rerun {
                step: "work".into(),
            }),
            &[&[
                "resolve open gates rerun by person",
                "insert work visit 2 attempt 1",
                "run running",
                "audit rerun by person",
            ]],
        ),
    ]);
    scenario("stop-one-run", LINEAR, Answers::default(), steps)
}

fn launch_failure_retried() -> Scenario {
    let mut steps: Vec<Step> = to_the_agent().into_iter().take(3).collect();
    steps.extend([
        tick(&[
            &[
                "visit 2 started tool 8",
                "run running",
                "audit visit-started by automation",
                "then launch tool 8 for visit 2",
            ],
            &[
                "visit 2 failed tool 8: the agent did not start: no terminal",
                "insert work visit 1 attempt 2 waits",
                "run running: work is tried again after: the agent did not start: no terminal",
                "audit visit-failed by automation",
            ],
        ])
        .set(|a| a.launch = Err("no terminal".into())),
        tick(&[
            &[
                "visit 3 started tool 8",
                "run running",
                "audit visit-started by automation",
                "then launch tool 8 for visit 3",
            ],
            &[
                "visit 3 failed tool 8: the agent did not start: no terminal",
                "resolve open gates parked by automation",
                "run parked: work failed twice; the last time: the agent did not start: no terminal",
                "audit run-parked by automation",
            ],
        ]),
    ]);
    scenario("launch-failure-retried", LINEAR, Answers::default(), steps)
}

const MODEL: &str = r#"
label: Model
entry: [{ on: work-item, at: work }]
steps:
  work:
    kind: agent
    role: worker
    values:
      - otherwise: { model: big-model }
    next: [{ otherwise: done }]
"#;

fn refused_model_not_retried() -> Scenario {
    scenario(
        "refused-model-not-retried",
        MODEL,
        Answers {
            model_refusal: Some("this tool cannot choose a model".into()),
            ..Answers::default()
        },
        vec![tick(&[&[
            "visit 1 failed: not started: this tool cannot choose a model",
            "resolve open gates parked by automation",
            "run parked: not started: this tool cannot choose a model",
            "audit run-parked by automation",
        ]])
        .observed(&["approval", "budgets", "admit", "model-refusal"])],
    )
}

const LOOP: &str = r#"
label: Loop
entry: [{ on: work-item, at: again }]
steps:
  again:
    kind: script
    run: builtin:classify
    next:
      - when: { visits: { lt: 1000 } }
        goto: again
      - otherwise: done
"#;

/// A run that never finishes is parked at the visit limit, before its
/// two hundredth visit starts.
fn visit_limit() -> Scenario {
    let mut steps = Vec::new();
    for n in 1..crate::machine::VISIT_LIMIT as i64 {
        steps.push(Step::new(
            Feed::Tick,
            vec![vec![
                format!("visit {n} started"),
                "run running".into(),
                "audit visit-started by automation".into(),
                format!("then run script builtin:classify for visit {n}"),
            ]],
        ));
        steps.push(Step::new(
            pass(),
            vec![vec![
                format!("visit {n} reported pass"),
                "run running".into(),
                "audit script-finished by automation".into(),
            ]],
        ));
        steps.push(Step::new(
            Feed::Tick,
            vec![vec![
                format!("visit {n} routed pass row 1 to again"),
                format!("insert again visit {} attempt 1", n + 1),
                "run running".into(),
                "audit routed by automation row 1".into(),
            ]],
        ));
    }
    steps.push(tick(&[&[
        "resolve open gates parked by automation",
        "run parked: the run made 200 visits without finishing",
        "audit run-parked by automation",
    ]]));
    scenario("visit-limit-parks", LOOP, Answers::default(), steps)
}

const CI: &str = r#"
label: Checks
entry: [{ on: work-item, at: checks }]
steps:
  checks:
    kind: script
    run: builtin:classify
    gate: ci
    next:
      - when: { result: fail, visits: { lt: 50 } }
        goto: fix
      - otherwise: done
  fix:
    kind: script
    run: builtin:classify
    next: [{ otherwise: checks }]
  publish:
    kind: script
    run: builtin:publish-pr
    values:
      - otherwise: { mode: draft }
    next: [{ otherwise: done }]
"#;

fn ci_answers() -> Answers {
    Answers {
        posted_pr: Some(PostedPr {
            pr: "acme/app#7".into(),
            source: None,
        }),
        checks: Some(Checks {
            state: "failing".into(),
            failing: vec![FailingCheck {
                name: "lint".into(),
                url: None,
            }],
        }),
        ..Answers::default()
    }
}

/// Failing checks send the run to its fix step, ten times at most.
fn ci_round_limit() -> Scenario {
    let mut steps = Vec::new();
    let rounds = crate::machine::MAX_CI_ROUNDS as i64;
    for r in 1..=rounds {
        let checks = 2 * r - 1;
        let fix = 2 * r;
        let state = if r == 1 { "run queued" } else { "run running" };
        steps.push(
            Step::new(
                Feed::Tick,
                vec![vec![
                    format!("visit {checks} reported fail"),
                    format!("{state}: the checks of acme/app#7 failed (lint)"),
                    "audit checks-failed by automation".into(),
                ]],
            )
            .observed(&["approval", "budgets", "posted-pr", "checks"]),
        );
        steps.push(Step::new(
            Feed::Tick,
            vec![vec![
                format!("visit {checks} routed fail row 1 to fix"),
                format!("insert fix visit {r} attempt 1"),
                "run running".into(),
                "audit routed by automation row 1".into(),
            ]],
        ));
        steps.push(Step::new(
            Feed::Tick,
            vec![vec![
                format!("visit {fix} started"),
                "run running".into(),
                "audit visit-started by automation".into(),
                format!("then run script builtin:classify for visit {fix}"),
            ]],
        ));
        steps.push(Step::new(
            pass(),
            vec![vec![
                format!("visit {fix} reported pass"),
                "run running".into(),
                "audit script-finished by automation".into(),
            ]],
        ));
        steps.push(Step::new(
            Feed::Tick,
            vec![vec![
                format!("visit {fix} routed pass row 1 to checks"),
                format!("insert checks visit {} attempt 1", r + 1),
                "run running".into(),
                "audit routed by automation row 1".into(),
            ]],
        ));
    }
    let last = 2 * rounds + 1;
    let why = "the checks of acme/app#7 still fail (lint) after 10 rounds of fixing; nothing ran";
    steps.push(
        Step::new(
            Feed::Tick,
            vec![vec![
                format!("visit {last} failed: {why}"),
                "resolve open gates parked by automation".into(),
                format!("run parked: {why}"),
                "audit run-parked by automation".into(),
            ]],
        )
        .observed(&["approval", "budgets", "posted-pr", "checks"]),
    );
    scenario("ci-round-limit", CI, ci_answers(), steps)
}

/// Nothing is asked of the checks of a step whose approval no longer
/// stands.
fn no_checks_without_approval() -> Scenario {
    scenario(
        "no-checks-without-approval",
        CI,
        ci_answers(),
        vec![tick(&[&[
            "resolve open gates parked by automation",
            "run parked: not continued: not approved",
            "audit run-parked by automation",
        ]])
        .set(|a| a.approval = Err("not approved".into()))
        .observed(&["approval"])],
    )
}

const ENV: &str = r#"
label: Environment
entry: [{ on: work-item, at: setup }]
steps:
  setup:
    kind: script
    run: builtin:classify
    next: [{ otherwise: deploy }]
  deploy:
    kind: script
    run: builtin:classify
    values:
      - otherwise: { env: staging }
    next: [{ otherwise: done }]
"#;

/// The limits are asked only once the environment is settled; a wait
/// moves the run only the first time its reason is written; a use that
/// needs the person asks once.
fn environment_before_admission() -> Scenario {
    scenario(
        "environment-before-admission",
        ENV,
        Answers {
            environment: EnvAnswer::Wait("waits while staging is verified".into()),
            ..Answers::default()
        },
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Script(ScriptOutcome::WorksIn(RunPlace {
                    project_id: 3,
                    work_dir: "work".into(),
                    branch: Some("work/w-1".into()),
                })),
                &[&[
                    "visit 1 reported pass",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            tick(&[&[
                "visit 1 routed pass row 1 to deploy",
                "insert deploy visit 1 attempt 1",
                "run running",
                "audit routed by automation row 1",
            ]])
            .observed(&["env-summary"]),
            tick(&[&["run running: waits while staging is verified"]]).observed(&[
                "approval",
                "budgets",
                "env-summary",
                "environment",
            ]),
            tick(&[&[]]).observed(&["approval", "budgets", "env-summary", "environment"]),
            tick(&[&[
                "gate environment on visit 2: deploy wants to use the environment `staging`",
                "run waiting-person: deploy wants to use the environment `staging`",
                "audit gate-opened by automation",
            ]])
            .set(|a| a.environment = EnvAnswer::Go { ask_person: true })
            .observed(&["approval", "budgets", "env-summary", "environment"]),
            feed(
                Feed::ContinueOpenGate,
                &[&[
                    "resolve gate 1 continued by person",
                    "run running",
                    "audit continued by person",
                ]],
            ),
            tick(&[&[
                "visit 2 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 2",
            ]])
            .observed(&[
                "approval",
                "budgets",
                "env-summary",
                "environment",
                "admit",
                "env-summary",
            ]),
        ],
    )
}

fn environment_refused() -> Scenario {
    scenario(
        "environment-refused-fails-the-visit",
        ENV,
        Answers {
            environment: EnvAnswer::Refuse("the project describes no `staging`".into()),
            ..Answers::default()
        },
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Script(ScriptOutcome::WorksIn(RunPlace {
                    project_id: 3,
                    work_dir: "work".into(),
                    branch: None,
                })),
                &[&[
                    "visit 1 reported pass",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            tick(&[&[
                "visit 1 routed pass row 1 to deploy",
                "insert deploy visit 1 attempt 1",
                "run running",
                "audit routed by automation row 1",
            ]]),
            tick(&[&[
                "visit 2 failed: the project describes no `staging`",
                "resolve open gates parked by automation",
                "run parked: the project describes no `staging`",
                "audit run-parked by automation",
            ]])
            .observed(&["approval", "budgets", "env-summary", "environment"]),
        ],
    )
}

/// The limits hold a visit: the wait is written once, and the visit starts
/// when they let it.
fn admission_waits() -> Scenario {
    scenario(
        "admission-waits",
        ONE_SCRIPT,
        Answers {
            admit: Admit::Wait("waits for an agent slot".into()),
            ..Answers::default()
        },
        vec![
            tick(&[&["run queued: waits for an agent slot"]])
                .observed(&["approval", "budgets", "admit"]),
            tick(&[&[]]).observed(&["approval", "budgets", "admit"]),
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]])
            .set(|a| a.admit = Admit::Go),
        ],
    )
}

const SKIP: &str = r#"
label: Skip
entry: [{ on: work-item, at: check }]
steps:
  check:
    kind: script
    run: builtin:classify
    next:
      - when: { result: pass }
        goto: passed
      - otherwise: other
  passed:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
  other:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
"#;

/// Skipping routes on the facts before the step: with no outcome, a row
/// reading the result does not hold.
fn skip_routes_without_an_outcome() -> Scenario {
    scenario(
        "skip-routes-without-an-outcome",
        SKIP,
        Answers::default(),
        vec![feed(
            Feed::Person(PersonAction::Skip {
                step: "check".into(),
            }),
            &[&[
                "audit skipped by person",
                "visit 1 routed row 2 to other",
                "insert other visit 1 attempt 1",
                "run running",
                "audit routed by automation row 2",
            ]],
        )],
    )
}

/// The approval is asked when a visit starts, not when a report is taken
/// or routed: a withdrawn approval parks the run at its next start.
fn approval_asked_at_visit_start() -> Scenario {
    scenario(
        "approval-asked-at-visit-start",
        LINEAR,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                pass(),
                &[&[
                    "visit 1 reported pass",
                    "run running",
                    "audit script-finished by automation",
                ]],
            )
            .set(|a| a.approval = Err("the approval was withdrawn".into())),
            tick(&[&[
                "visit 1 routed pass row 1 to work",
                "insert work visit 1 attempt 1",
                "run running",
                "audit routed by automation row 1",
            ]])
            .observed(&[]),
            tick(&[&[
                "resolve open gates parked by automation",
                "run parked: not continued: the approval was withdrawn",
                "audit run-parked by automation",
            ]])
            .observed(&["approval"]),
        ],
    )
}

/// A failed visit waits its backoff on the engine's own clock, however far
/// that clock was moved: the time the retry may start and the time it is
/// compared with are one reading.
fn retry_waits_its_backoff() -> Scenario {
    let mut s = scenario(
        "retry-waits-its-backoff",
        ONE_SCRIPT,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(Feed::Clock(3_600_000), &[]),
            feed(
                Feed::Script(ScriptOutcome::Failed("it broke".into())),
                &[&[
                    "visit 1 failed: it broke",
                    "insert prepare visit 1 attempt 2 waits",
                    "run running: prepare is tried again after: it broke",
                    "audit visit-failed by automation",
                ]],
            ),
            tick(&[&[]]),
            feed(Feed::Clock(29_999), &[]),
            tick(&[&[]]),
            feed(Feed::Clock(1), &[]),
            tick(&[&[
                "visit 2 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 2",
            ]]),
        ],
    );
    s.backoff_ms = 30_000;
    s
}

/// An agent that stops running before it reports fails its visit, which is
/// tried again with a new agent.
fn agent_ending_without_a_report() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        tick(&[&[]]).observed(&["budgets", "usage", "alive"]),
        feed(Feed::AgentExits, &[]),
        tick(&[&[
            "visit 2 failed tool 8 agent 101: the agent ended without reporting its result",
            "insert work visit 1 attempt 2 waits",
            "run running: work is tried again after: the agent ended without reporting its result",
            "audit visit-failed by automation",
        ]])
        .observed(&["budgets", "usage", "alive"]),
        tick(&[
            &[
                "visit 3 started tool 8",
                "run running",
                "audit visit-started by automation",
                "then launch tool 8 for visit 3",
            ],
            &[
                "visit 3 started tool 8 agent 102",
                "audit agent-launched by automation",
            ],
        ]),
    ]);
    scenario(
        "agent-ending-without-a-report-is-tried-again",
        LINEAR,
        Answers::default(),
        steps,
    )
}

/// A visit that runs past its time budget fails, and its agent is stopped.
fn visit_over_its_time_budget() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        feed(Feed::Clock(59_999), &[]),
        tick(&[&[]]),
        feed(Feed::Clock(1), &[]),
        tick(&[&[
            "visit 2 failed tool 8 agent 101: work ran longer than its time budget of 1 minute",
            "resolve open gates parked by automation",
            "run parked: work ran longer than its time budget of 1 minute",
            "audit run-parked by automation",
            "then stop agent 101",
        ]])
        .observed(&["budgets", "usage", "alive"]),
    ]);
    scenario(
        "visit-over-its-time-budget-is-stopped",
        LINEAR,
        Answers {
            budgets: Budgets {
                visit_ms: Some(60_000),
                ..Budgets::default()
            },
            ..Answers::default()
        },
        steps,
    )
}

fn costing(micros: i64) -> Option<Usage> {
    Some(Usage {
        cost_micros: Some(micros),
        ..Usage::default()
    })
}

/// What an agent used is written while it runs, once per change; past the
/// run's spend budget its visit fails and the agent is stopped.
fn spend_written_then_over_budget() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        tick(&[&["visit 2 started tool 8 agent 101 cost 5000"]])
            .set(|a| a.usage = costing(5_000))
            .observed(&["budgets", "usage", "alive"]),
        tick(&[&[]]),
        tick(&[&[
            "visit 2 failed tool 8 agent 101 cost 20000: the run went over its spend budget: its agents cost $0.02 of $0.01",
            "resolve open gates parked by automation",
            "run parked: the run went over its spend budget: its agents cost $0.02 of $0.01",
            "audit run-parked by automation",
            "then stop agent 101",
        ]])
        .set(|a| a.usage = costing(20_000)),
    ]);
    scenario(
        "spend-written-then-over-budget-stops-the-agent",
        LINEAR,
        Answers {
            budgets: Budgets {
                run_spend_micros: Some(10_000),
                ..Budgets::default()
            },
            ..Answers::default()
        },
        steps,
    )
}

/// The stop switch stops every live run as one sweep; while it is on
/// nothing moves; a stopped run is resumed one by one.
fn stop_switch() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        feed(
            Feed::StopSwitch(true),
            &[&[
                "visit 2 failed tool 8 agent 101: stopped: stopped by the stop switch",
                "resolve open gates stopped by person",
                "run stopped: stopped by the stop switch",
                "audit run-stopped by person",
                "then stop agent 101 if live",
            ]],
        ),
        tick(&[]),
        feed(Feed::StopSwitch(false), &[]),
        feed(
            Feed::Person(PersonAction::Rerun {
                step: "work".into(),
            }),
            &[&[
                "resolve open gates rerun by person",
                "insert work visit 2 attempt 1",
                "run running",
                "audit rerun by person",
            ]],
        ),
        tick(&[
            &[
                "visit 3 started tool 8",
                "run running",
                "audit visit-started by automation",
                "then launch tool 8 for visit 3",
            ],
            &[
                "visit 3 started tool 8 agent 102",
                "audit agent-launched by automation",
            ],
        ]),
    ]);
    scenario(
        "stop-switch-stops-the-run",
        LINEAR,
        Answers::default(),
        steps,
    )
}

/// A script's outcome lost when the engine went away: its visit was
/// interrupted and is tried again, under the same effect key.
fn lost_script_outcome() -> Scenario {
    scenario(
        "a-lost-script-outcome-is-tried-again",
        LINEAR,
        Answers::default(),
        vec![
            tick(&[&[
                "visit 1 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 1",
            ]]),
            feed(
                Feed::Restart,
                &[&[
                    "visit 1 failed: interrupted: the app stopped while this step ran",
                    "insert prepare visit 1 attempt 2 waits",
                    "run running: prepare is tried again after: interrupted: the app stopped while this step ran",
                    "audit visit-failed by automation",
                ]],
            )
            .observed(&[]),
            tick(&[&[
                "visit 2 started",
                "run running",
                "audit visit-started by automation",
                "then run script builtin:classify for visit 2",
            ]]),
            feed(
                pass(),
                &[&[
                    "visit 2 reported pass",
                    "run running",
                    "audit script-finished by automation",
                ]],
            ),
            tick(&[&[
                "visit 2 routed pass row 1 to work",
                "insert work visit 1 attempt 1",
                "run running",
                "audit routed by automation row 1",
            ]]),
        ],
    )
}

/// The engine went away after an agent was launched and before it was
/// bound to its visit. Found again by the identity written with the visit,
/// it is stopped before the visit is tried again with an agent of its own.
fn agent_launched_but_not_bound() -> Scenario {
    let mut steps: Vec<Step> = to_the_agent().into_iter().take(3).collect();
    steps.extend([
        tick(&[&[
            "visit 2 started tool 8",
            "run running",
            "audit visit-started by automation",
            "then launch tool 8 for visit 2",
        ]])
        .crash(2),
        feed(
            Feed::Restart,
            &[&[
                "visit 2 failed tool 8: interrupted: the app stopped while this step ran",
                "insert work visit 1 attempt 2 waits",
                "run running: work is tried again after: interrupted: the app stopped while this step ran",
                "audit visit-failed by automation",
                "then stop agent 101 if live",
            ]],
        )
        .observed(&["running-agent"]),
        tick(&[
            &[
                "visit 3 started tool 8",
                "run running",
                "audit visit-started by automation",
                "then launch tool 8 for visit 3",
            ],
            &[
                "visit 3 started tool 8 agent 102",
                "audit agent-launched by automation",
            ],
        ]),
        feed(
            Feed::Report(json!({ "result": "pass" })),
            &[&[
                "visit 3 reported pass tool 8 agent 102",
                "run running",
                "audit report-accepted by agent:102",
            ]],
        ),
    ]);
    scenario(
        "an-agent-launched-but-not-bound-is-stopped",
        LINEAR,
        Answers::default(),
        steps,
    )
}

/// The engine went away after routing ended the run and before the
/// reporting agent was stopped: starting again stops it.
fn agent_routed_past() -> Scenario {
    let mut steps = to_the_agent();
    steps.extend([
        feed(
            Feed::Report(json!({ "result": "pass" })),
            &[&[
                "visit 2 reported pass tool 8 agent 101",
                "run running",
                "audit report-accepted by agent:101",
            ]],
        ),
        tick(&[&[
            "visit 2 routed pass row 1 to done tool 8 agent 101",
            "run done",
            "audit routed by automation row 1",
            "then stop agent 101 if live",
        ]])
        .crash(1),
        feed(Feed::Restart, &[&["then stop agent 101 if live"]]).observed(&["alive"]),
        tick(&[]),
    ]);
    scenario(
        "an-agent-routed-past-is-stopped-after-a-restart",
        LINEAR,
        Answers::default(),
        steps,
    )
}

/// Every base-level scenario.
pub fn scenarios() -> Vec<Scenario> {
    vec![
        linear(),
        routing_with_fallback(),
        routing_to_park(),
        person_gate_continued(),
        person_gate_stopped(),
        key_gate_refused(),
        route_gate_continued_ends_the_run(),
        retry_then_park(),
        script_unavailable(),
        late_script_outcome(),
        refused_reports(),
        refused_review_report(),
        stop_one_run(),
        launch_failure_retried(),
        refused_model_not_retried(),
        visit_limit(),
        ci_round_limit(),
        no_checks_without_approval(),
        environment_before_admission(),
        environment_refused(),
        admission_waits(),
        skip_routes_without_an_outcome(),
        approval_asked_at_visit_start(),
        retry_waits_its_backoff(),
        agent_ending_without_a_report(),
        visit_over_its_time_budget(),
        spend_written_then_over_budget(),
        stop_switch(),
        lost_script_outcome(),
        agent_launched_but_not_bound(),
        agent_routed_past(),
    ]
}
