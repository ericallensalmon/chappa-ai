//! Automation intake over a real journal: one run per item version, stale
//! drafts, run windows, the heartbeat's gaps and what they held up, and
//! "Run now".

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use app_lib::automation_engine::intake::{
    incoming, item_version, IntakeConfig, IntakeOutcome, Prefs, Rule, RunNow, Window, GAP_MS,
    LATE_DELAYED, LATE_MISSED,
};
use app_lib::automation_engine::{
    builtin_outcome, Admission, Admit, AdmitRequest, AgentBinding, AgentLaunch, AgentLauncher,
    Approvals, Approved, Engine, Parts, RunDto, ScriptDone, ScriptJob, ScriptRunner,
};
use app_lib::coordination::Coordination;
use automation::model::Trigger;
use serde_json::{json, Value};

const TRIAGE: &str = r#"
label: Triage
entry:
  - on: work-item
    at: intake
  - on: manual
    at: intake
steps:
  intake:
    kind: script
    run: builtin:classify
    next: [{ otherwise: done }]
"#;

const ID: &str = "triage";
const SOURCE: &str = "tracker-1";
const MANIFEST: &str = "tracker";
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

struct NoAgents;

impl AgentLauncher for NoAgents {
    fn launch(&self, _: &AgentLaunch) -> Result<AgentBinding, String> {
        Err("no agents here".into())
    }
    fn row_uuid(&self, _: u32) -> Option<String> {
        None
    }
    fn running(&self, _: u32) -> bool {
        false
    }
    fn stop(&self, _: u32) {}
}

/// The built-in actions, counted.
#[derive(Default)]
struct Counted(AtomicUsize);

impl ScriptRunner for Counted {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        self.0.fetch_add(1, Ordering::SeqCst);
        done.finish(builtin_outcome(&job.run));
    }
}

struct Approve;

impl Approvals for Approve {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        if id != ID {
            return Err("not approved".into());
        }
        let a = automation::parse_automation(TRIAGE).unwrap();
        Ok(Approved {
            id: id.into(),
            hash: automation::content_hash(&a),
            bytes: TRIAGE.as_bytes().to_vec(),
            automation: a,
            roles: BTreeMap::new(),
            tools: BTreeMap::new(),
        })
    }
}

/// Limits that hold every visit while their switch is on.
#[derive(Default)]
struct Limits(AtomicBool);

impl Admission for Limits {
    fn admit(&self, _: &AdmitRequest<'_>) -> Admit {
        if self.0.load(Ordering::SeqCst) {
            Admit::Wait("the limits hold it".into())
        } else {
            Admit::Go
        }
    }
}

struct World {
    store: Coordination,
    scripts: Arc<Counted>,
    limits: Arc<Limits>,
}

impl World {
    fn new() -> World {
        World {
            store: Coordination::in_memory().unwrap(),
            scripts: Arc::new(Counted::default()),
            limits: Arc::new(Limits::default()),
        }
    }

    /// An engine over this journal, its clock pinned to UTC, with one rule:
    /// every work item starts the triage automation.
    fn engine(&self, prefs: Prefs) -> Engine {
        let engine = Engine::default();
        engine.pin_clock(0, 0);
        engine
            .install(Parts {
                store: self.store.clone(),
                launcher: Arc::new(NoAgents),
                scripts: self.scripts.clone(),
                approvals: Arc::new(Approve),
                admission: self.limits.clone(),
                notify: Arc::new(|| {}),
                retry_backoff_ms: 0,
            })
            .unwrap();
        engine.set_intake(IntakeConfig {
            rules: vec![Rule {
                automation: ID.into(),
                on: Trigger::WorkItem,
                source: None,
                when: Vec::new(),
            }],
            prefs: BTreeMap::from([(ID.to_owned(), prefs)]),
        });
        engine
    }

    fn ran(&self) -> usize {
        self.scripts.0.load(Ordering::SeqCst)
    }
}

fn payload(title: &str) -> Value {
    json!({"items": [{"key": "W-1", "title": title, "status": {"label": "Todo"}}]})
}

fn take(engine: &Engine, title: &str) -> Vec<IntakeOutcome> {
    engine
        .intake_payload(SOURCE, MANIFEST, "work", &payload(title))
        .unwrap()
}

/// The one outcome of an intake pass that starts a run.
fn started(engine: &Engine, title: &str) -> String {
    match take(engine, title).as_slice() {
        [IntakeOutcome::Started(id)] => id.clone(),
        other => panic!("not started: {other:?}"),
    }
}

/// The one outcome of an intake pass that writes a held run.
fn held(engine: &Engine, title: &str) -> String {
    match take(engine, title).as_slice() {
        [IntakeOutcome::Held(id)] => id.clone(),
        other => panic!("not held: {other:?}"),
    }
}

fn run_of(engine: &Engine, id: &str) -> RunDto {
    engine.run(id).unwrap()
}

/// A window that opens `from` after `at` and lasts `long`, in UTC.
fn window_after(at: i64, from: i64, long: i64) -> Window {
    let minute = |t: i64| u32::try_from((t.rem_euclid(86_400_000)) / MIN).unwrap();
    Window {
        from: minute(at + from),
        to: minute(at + from + long),
    }
}

fn iso(ms: i64) -> String {
    app_lib::sources::iso_utc(u64::try_from(ms).unwrap())
}

#[test]
fn the_same_item_version_never_starts_two_automation_runs_and_a_changed_version_does() {
    let w = World::new();
    let engine = w.engine(Prefs::default());
    let id = &started(&engine, "Fix the login");
    // The same version again, before and after its run finished.
    assert_eq!(
        take(&engine, "Fix the login"),
        [IntakeOutcome::Same(id.clone())]
    );
    engine.tick().unwrap();
    assert_eq!(run_of(&engine, id).state, "done");
    assert_eq!(
        take(&engine, "Fix the login"),
        [IntakeOutcome::Same(id.clone())]
    );
    assert_eq!(engine.runs().unwrap().runs.len(), 1);
    assert_eq!(w.ran(), 1);
    // A changed item is a new version: its own run.
    let second = &started(&engine, "Fix the login page");
    assert_ne!(second, id);
    engine.tick().unwrap();
    assert_eq!(run_of(&engine, second).state, "done");
    assert_eq!(engine.runs().unwrap().runs.len(), 2);
    assert_eq!(w.ran(), 2);
}

#[test]
fn a_changed_item_under_a_live_run_waits_for_the_person_unless_the_automation_reruns() {
    let w = World::new();
    w.limits.0.store(true, Ordering::SeqCst);
    let engine = w.engine(Prefs::default());
    let old = started(&engine, "a");
    let new = held(&engine, "b");
    assert!(run_of(&engine, &new).delay.unwrap().offer);
    // A third version replaces the held one, which never ran.
    let newer = held(&engine, "c");
    assert_eq!(run_of(&engine, &new).state, "superseded");
    // Run now starts it, and the run under way gives way.
    assert_eq!(engine.run_now(RunNow::Run(&newer)).unwrap(), 1);
    assert_eq!(run_of(&engine, &old).state, "superseded");
    w.limits.0.store(false, Ordering::SeqCst);
    engine.tick().unwrap();
    assert_eq!(run_of(&engine, &newer).state, "done");

    // With rerun, a changed item replaces the live run at once.
    let w = World::new();
    w.limits.0.store(true, Ordering::SeqCst);
    let engine = w.engine(Prefs {
        rerun: true,
        ..Prefs::default()
    });
    let old = started(&engine, "a");
    started(&engine, "b");
    assert_eq!(run_of(&engine, &old).state, "superseded");
}

#[test]
fn a_stale_draft_cannot_be_posted_without_confirmation() {
    let w = World::new();
    let engine = w.engine(Prefs::default());
    let id = started(&engine, "a");
    engine.tick().unwrap();
    let draft = engine.add_draft(&id, "reply", None, "Done.").unwrap();
    let kept = engine.add_draft(&id, "reply", None, "Also done.").unwrap();
    // Before the item changes, the draft posts as it is.
    assert!(engine.draft_for_posting(kept, false).is_ok());
    // The item changes: the draft was made against the old version. The
    // new run waits for the person, since a draft of the old one waits.
    let _ = held(&engine, "b");
    let refused = engine.draft_for_posting(draft, false).unwrap_err();
    assert!(refused.to_string().contains("confirm"), "{refused}");
    let confirmed = engine.draft_for_posting(draft, true).unwrap();
    assert_eq!(confirmed.status, "stale");
    // It names the version it was made against.
    assert_eq!(
        confirmed.item_version,
        Some(item_version("work", &payload("a")["items"][0]))
    );
    assert_eq!(run_of(&engine, &id).item.key, "W-1");
}

#[test]
fn a_window_holds_a_run_until_it_opens_and_then_releases_it() {
    let w = World::new();
    let probe = Engine::default();
    probe.pin_clock(0, 0);
    let now = probe.now();
    let window = window_after(now, 2 * HOUR, HOUR);
    let engine = w.engine(Prefs {
        window: Some(window),
        rerun: false,
    });
    let id = held(&engine, "a");
    engine.tick().unwrap();
    assert_eq!(w.ran(), 0);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "queued");
    assert_eq!(
        run.delay.as_ref().unwrap().window.as_deref(),
        Some(window.text().as_str())
    );
    // Inside the window it goes.
    engine.pin_clock(2 * HOUR + 2 * MIN, 0);
    engine.tick().unwrap();
    assert_eq!(w.ran(), 1);
    assert_eq!(run_of(&engine, &id).state, "done");
}

#[test]
fn a_run_whose_window_passed_while_it_was_held_waits_for_the_next_opening() {
    let w = World::new();
    let probe = Engine::default();
    probe.pin_clock(0, 0);
    let now = probe.now();
    let window = window_after(now, 2 * HOUR, HOUR);
    let engine = w.engine(Prefs {
        window: Some(window),
        rerun: false,
    });
    let id = held(&engine, "a");
    // The machine slept through the whole window: nothing starts outside it.
    engine.pin_clock(5 * HOUR, 0);
    engine.tick().unwrap();
    assert_eq!(w.ran(), 0);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "queued");
    let until = run.delay.unwrap().until_utc.unwrap();
    let next = window.next_open(engine.now(), 0);
    assert_eq!(until, iso(next));
    assert!(
        next > engine.now() + 18 * HOUR,
        "the next opening is tomorrow's"
    );
}

/// A run held for a window that opens and closes inside `[t0, t1]`.
fn held_run(w: &World) -> (Engine, String, Window, i64) {
    let probe = Engine::default();
    probe.pin_clock(0, 0);
    let t0 = probe.now() + MIN;
    let window = window_after(t0, 2 * HOUR, 2 * HOUR);
    let engine = w.engine(Prefs {
        window: Some(window),
        rerun: false,
    });
    let id = held(&engine, "a");
    (engine, id, window, t0)
}

#[test]
fn a_heartbeat_gap_across_a_window_gives_a_missed_notice_with_its_times() {
    let w = World::new();
    let (engine, id, window, t0) = held_run(&w);
    assert_eq!(engine.beat_at(t0).unwrap(), None);
    let t1 = t0 + 10 * HOUR;
    let gap = engine.beat_at(t1).unwrap().expect("a gap");
    let notices = engine.missed_notices().unwrap();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let n = &notices[0];
    assert_eq!((n.gap, n.cause.as_str()), (gap, "slept"));
    assert_eq!(
        (n.from_utc.as_str(), n.to_utc.as_str()),
        (iso(t0).as_str(), iso(t1).as_str())
    );
    assert_eq!(n.missed, [id.as_str()]);
    assert!(n.delayed.is_empty());
    assert_eq!(n.missed_windows, 1);
    let (opens, closes) = window.occurrences(t0, t1, 0)[0];
    let late = run_of(&engine, &id).delay.unwrap().late.unwrap();
    assert_eq!(late.kind, LATE_MISSED);
    assert_eq!(late.window_opened_utc, Some(iso(opens)));
    assert_eq!(late.window_closed_utc, Some(iso(closes)));
    assert_eq!(engine.runs().unwrap().missed, notices);
}

#[test]
fn a_gap_outside_every_window_with_nothing_queued_gives_no_notice() {
    // Nothing queued at all.
    let w = World::new();
    let engine = w.engine(Prefs::default());
    let t0 = engine.now() + MIN;
    engine.beat_at(t0).unwrap();
    assert!(engine.beat_at(t0 + 3 * HOUR).unwrap().is_some());
    assert!(engine.missed_notices().unwrap().is_empty());

    // A run waiting for a window the gap does not reach was not held up.
    let w = World::new();
    let (engine, _, _, t0) = held_run(&w);
    engine.beat_at(t0).unwrap();
    assert!(engine.beat_at(t0 + HOUR).unwrap().is_some());
    assert!(engine.missed_notices().unwrap().is_empty());
}

#[test]
fn a_short_pause_is_not_a_gap() {
    let w = World::new();
    let engine = w.engine(Prefs::default());
    let t0 = engine.now() + MIN;
    engine.beat_at(t0).unwrap();
    assert_eq!(engine.beat_at(t0 + GAP_MS - 1).unwrap(), None);
}

#[test]
fn run_now_starts_a_missed_run_under_the_limits() {
    let w = World::new();
    let (engine, id, _, t0) = held_run(&w);
    engine.beat_at(t0).unwrap();
    let gap = engine.beat_at(t0 + 10 * HOUR).unwrap().unwrap();
    w.limits.0.store(true, Ordering::SeqCst);
    assert_eq!(engine.run_now(RunNow::Gap(gap)).unwrap(), 1);
    // The notice is answered; the limits still decide when it starts.
    assert!(engine.missed_notices().unwrap().is_empty());
    engine.tick().unwrap();
    assert_eq!(w.ran(), 0);
    let run = run_of(&engine, &id);
    assert_eq!(run.state, "queued");
    assert_eq!(run.reason.as_deref(), Some("the limits hold it"));
    w.limits.0.store(false, Ordering::SeqCst);
    engine.tick().unwrap();
    assert_eq!(w.ran(), 1);
    assert_eq!(run_of(&engine, &id).state, "done");
}

#[test]
fn a_clean_exit_reads_as_closed_and_an_ending_without_one_as_stopped() {
    for clean in [true, false] {
        let w = World::new();
        w.limits.0.store(true, Ordering::SeqCst);
        let engine = w.engine(Prefs::default());
        // The run starts three hours ago; the last sign of life is two.
        engine.pin_clock(-3 * HOUR, 0);
        let id = started(&engine, "a");
        let then = engine.now() + HOUR;
        engine.beat_at(then).unwrap();
        if clean {
            engine.mark_clean_exit_at(then + MIN);
        }
        // The app starts again.
        let engine = w.engine(Prefs::default());
        let notices = engine.missed_notices().unwrap();
        assert_eq!(notices.len(), 1, "{notices:?}");
        let n = &notices[0];
        assert_eq!(n.cause, if clean { "closed" } else { "stopped" });
        assert_eq!(n.from_utc, iso(if clean { then + MIN } else { then }));
        assert_eq!(n.delayed, [id.as_str()]);
        assert_eq!(
            run_of(&engine, &id).delay.unwrap().late.unwrap().kind,
            LATE_DELAYED
        );
    }
}

#[test]
fn a_person_starts_an_automation_on_an_item_now_whatever_its_window() {
    let w = World::new();
    let probe = Engine::default();
    probe.pin_clock(0, 0);
    let window = window_after(probe.now(), 2 * HOUR, HOUR);
    let engine = w.engine(Prefs {
        window: Some(window),
        rerun: false,
    });
    let row = json!({"key": "W-9", "title": "By hand"});
    let inc = incoming(SOURCE, MANIFEST, "work", &row, engine.now()).unwrap();
    let options = engine.start_options(&inc).unwrap();
    assert_eq!(options.len(), 1);
    assert_eq!(
        (options[0].id.as_str(), options[0].label.as_str()),
        (ID, "Triage")
    );
    let id = engine.start_item(&inc, ID).unwrap();
    // A second start while it is under way is refused.
    assert!(engine.start_item(&inc, ID).is_err());
    engine.tick().unwrap();
    assert_eq!(run_of(&engine, &id).state, "done");
    assert!(engine.start_item(&inc, "other").is_err());
}
