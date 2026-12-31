//! The publishing steps inside the real engine over a real journal, with
//! automatic posting kept by the real record store and the real key gate
//! (a soft security key), and the forge write gate the app's own. The
//! forge and the worktree are a stand-in that records every post and push
//! and who it was made for.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::automation_approval::Gate;
use app_lib::automation_autopost::{self as ap, AutoPostStore, ForgeSource};
use app_lib::automation_engine::{
    AgentBinding, AgentLaunch, AgentLauncher, Approvals, Approved, BuiltinScripts, Checks, Engine,
    FailingCheck, NoLimits, Parts, RunAction, RunDto, RunPlace, ScriptDone, ScriptJob,
    ScriptOutcome, ScriptRunner, StartRun, MAX_CI_ROUNDS,
};
use app_lib::automation_publish::{
    purge_drafts, DraftDto, Drafts, Forge, Posted, Poster, PublishStep, PushReview, PushTarget,
    Pusher,
};
use app_lib::automation_runs::ItemRef;
use app_lib::coordination::Coordination;
use app_lib::sources::writes::{
    self as fw, parse_writes, Addressing, Confirmation, ForgeWrite, WritePreview,
};
use app_lib::sources::CallActor;
use app_lib::touch_gate::{Action, TouchGate, TOUCH_REQUIRED};
use automation::facts::Facts;
use automation::model::Trigger;
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::grant::ActionKind;
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::{json, Value};
use stack_core::gate_store::GateStore;

const ID: &str = "ship";
const BRANCH: &str = "auto/w-1";

/// Prepare the worktree, then push it and open a draft pull request.
const SHIP: &str = r#"
label: Ship
entry: [{ on: work-item, at: project }]
publish:
  forge: forge
  repos: "acme/*"
  branch_prefix: auto/
  writes: [push, open-pr]
steps:
  project:
    kind: script
    run: builtin:ensure-project-and-worktree
    next: [{ otherwise: publish }]
  publish:
    kind: script
    run: builtin:publish-pr
    values:
      - otherwise: { mode: draft }
    next: [{ otherwise: done }]
"#;

fn gate(dir: &Path) -> Arc<TouchGate> {
    let auth: Arc<dyn Authenticator> = Arc::new(SoftAuthenticator::new(SoftMode::SecurityKey));
    let gate = Arc::new(
        TouchGate::new(
            Some(auth),
            test_roots(),
            GateStore::new(dir.join("gate")).app(),
        )
        .with_admin_policy(Box::new(|| false)),
    );
    gate.setup("test key", Attachment::Any).unwrap();
    gate
}

fn request(err: &str) -> Value {
    serde_json::from_str(
        err.strip_prefix(TOUCH_REQUIRED)
            .unwrap_or_else(|| panic!("not a key request: {err}")),
    )
    .unwrap()
}

/// The definition the engine runs, changeable between runs.
struct Approve(Mutex<String>);

impl Approvals for Approve {
    fn approved(&self, id: &str) -> Result<Approved, String> {
        let text = self.0.lock().unwrap().clone();
        let a = automation::parse_automation(&text).map_err(|e| e.to_string())?;
        Ok(Approved {
            id: id.to_owned(),
            hash: automation::content_hash(&a),
            bytes: text.into_bytes(),
            automation: a,
            roles: BTreeMap::new(),
            tools: BTreeMap::new(),
        })
    }
}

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

/// Stands in for the step that prepares the worktree.
struct Place {
    other: Arc<dyn ScriptRunner>,
}

impl ScriptRunner for Place {
    fn run(&self, job: ScriptJob, done: ScriptDone) {
        if job.run == "builtin:ensure-project-and-worktree" {
            return done.finish(ScriptOutcome::WorksIn(RunPlace {
                project_id: 1,
                work_dir: "/w/app".into(),
                branch: Some(BRANCH.into()),
            }));
        }
        self.other.run(job, done)
    }
}

/// One thing the forge stand-in was asked to do, and for whom.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Did {
    Push {
        branch: String,
        by: String,
    },
    Post {
        op: String,
        repo: String,
        by: String,
    },
}

struct FakeForge {
    branch: Mutex<String>,
    default_branch: Mutex<Option<String>>,
    /// The service the forge's `open-pr` write goes through.
    service: Mutex<String>,
    did: Mutex<Vec<Did>>,
    approvals: Mutex<usize>,
    /// What the checks say, one answer per question; the last repeats.
    checks: Mutex<Vec<Checks>>,
}

impl FakeForge {
    fn new() -> FakeForge {
        FakeForge {
            branch: Mutex::new(BRANCH.into()),
            default_branch: Mutex::new(Some("main".into())),
            service: Mutex::new("forge".into()),
            did: Mutex::new(Vec::new()),
            approvals: Mutex::new(0),
            checks: Mutex::new(Vec::new()),
        }
    }

    fn did(&self) -> Vec<Did> {
        self.did.lock().unwrap().clone()
    }

    fn source(&self) -> ForgeSource {
        let service = self.service.lock().unwrap().clone();
        ForgeSource {
            id: "src-1".into(),
            manifest_id: "forge".into(),
            writes: parse_writes(Some(&json!([
                {"op": "open-pr", "path": "/api/writes/open-pr", "mutates": true, "service": service},
                {"op": "reply", "path": "/api/writes/reply", "mutates": true, "service": "forge"},
            ])))
            .unwrap(),
            services: vec!["forge".into(), "elsewhere".into()],
        }
    }
}

impl Forge for FakeForge {
    fn sources(&self) -> Vec<ForgeSource> {
        vec![self.source()]
    }

    fn push_target(&self, _: u32, _: &str) -> Result<PushTarget, String> {
        Ok(PushTarget {
            branch: self.branch.lock().unwrap().clone(),
            default_branch: self.default_branch.lock().unwrap().clone(),
            remote_name: "origin".into(),
            remote_url: "https://forge.example/acme/app.git".into(),
            repo: Some("acme/app".into()),
        })
    }

    fn review_push(&self, _: u32, _: &str, message: &str) -> Result<PushReview, String> {
        Ok(PushReview {
            base: "base".into(),
            files: Vec::new(),
            hash: format!("review of {message}"),
        })
    }

    fn push(
        &self,
        _: u32,
        _: &str,
        _: &str,
        reviewed: &str,
        who: Pusher<'_>,
    ) -> Result<String, String> {
        let branch = self.branch.lock().unwrap().clone();
        // The push path refuses the default branch itself, whoever asks.
        if Some(&branch) == self.default_branch.lock().unwrap().as_ref() {
            return Err("the push path refuses the default branch".into());
        }
        let by = match who {
            Pusher::Person(approve) => {
                approve(&Action {
                    kind: ActionKind::PushReview,
                    target: &branch,
                    content_hash: reviewed,
                    description: "push",
                })?;
                *self.approvals.lock().unwrap() += 1;
                CallActor::human().header_value()
            }
            Pusher::Auto(proof) => {
                assert!(proof.allows_push() && proof.allows_branch(&branch));
                CallActor::Automation(proof.run().into()).header_value()
            }
        };
        self.did.lock().unwrap().push(Did::Push { branch, by });
        Ok("c0ffee".into())
    }

    fn preview(&self, _: &str, write: ForgeWrite, _: &Addressing) -> Result<WritePreview, String> {
        Ok(WritePreview {
            title: format!("{:?}", write.op()),
            call: "POST".into(),
            text: String::new(),
            digest: "d-1".into(),
        })
    }

    fn post(
        &self,
        _: &str,
        write: ForgeWrite,
        addressing: &Addressing,
        who: Poster<'_>,
    ) -> Result<Posted, String> {
        let write = fw::compose(write, addressing)?;
        let source = self.source();
        let services = source.services.clone();
        let (caller, confirmation) = match &who {
            Poster::Person { confirmed } => (CallActor::human(), Confirmation::Call(*confirmed)),
            Poster::Auto(proof) => (
                CallActor::Automation(proof.run().into()),
                Confirmation::AutoPost(proof),
            ),
        };
        if let Poster::Auto(proof) = &who {
            if let Some(why) = proof.refusal(&write) {
                return Err(why);
            }
        }
        // The app's own write gate.
        fw::gate(
            &source.writes,
            write.op(),
            &caller,
            &services,
            confirmation,
            "d-1",
            true,
        )?;
        let repo = match &write {
            ForgeWrite::OpenPr(w) => w.repo.clone(),
            ForgeWrite::ReviewComments(w) => w.repo.clone(),
            ForgeWrite::Reply(w) => w.repo.clone(),
        };
        self.did.lock().unwrap().push(Did::Post {
            op: write.op().as_str().into(),
            repo,
            by: caller.header_value(),
        });
        Ok(Posted {
            number: Some(7),
            uncertain: false,
        })
    }

    fn checks(&self, _: &str, repo: &str, number: u64) -> Option<Checks> {
        assert_eq!(
            (repo, number),
            ("acme/app", 7),
            "the run's own pull request"
        );
        let mut answers = self.checks.lock().unwrap();
        if answers.len() > 1 {
            Some(answers.remove(0))
        } else {
            answers.first().cloned()
        }
    }
}

struct Stage {
    dir: tempfile::TempDir,
    gate: Arc<TouchGate>,
    forge: Arc<FakeForge>,
    approve: Arc<Approve>,
    /// Whether the definition is approved with the key, as the app's
    /// approval store would answer.
    key_approved: Mutex<bool>,
    store: AutoPostStore,
    journal: Coordination,
    engine: Engine,
}

fn stage() -> Stage {
    let dir = tempfile::tempdir().unwrap();
    let gate = gate(dir.path());
    let forge = Arc::new(FakeForge::new());
    let approve = Arc::new(Approve(Mutex::new(SHIP.to_owned())));
    let store = AutoPostStore::new(dir.path().join("automation"));
    let journal = Coordination::in_memory().unwrap();
    let engine = Engine::default();
    engine
        .install(Parts {
            store: journal.clone(),
            launcher: Arc::new(NoAgents),
            scripts: Arc::new(PublishStep {
                store: journal.clone(),
                forge: forge.clone(),
                auto_post: Some(store.clone()),
                gate: gate.clone(),
                other: Arc::new(Place {
                    other: Arc::new(BuiltinScripts),
                }),
            }),
            approvals: approve.clone(),
            admission: Arc::new(NoLimits),
            notify: Arc::new(|| {}),
            retry_backoff_ms: 0,
        })
        .unwrap();
    Stage {
        dir,
        gate,
        forge,
        approve,
        key_approved: Mutex::new(true),
        store,
        journal,
        engine,
    }
}

fn item(version: &str) -> ItemRef {
    ItemRef {
        kind: "work-item".into(),
        source_id: "tracker".into(),
        key: "W-1".into(),
        title: "Fix the login".into(),
        url: None,
        version: Some(version.into()),
    }
}

impl Stage {
    fn definition(&self) -> automation::model::Automation {
        automation::parse_automation(&self.approve.0.lock().unwrap()).unwrap()
    }

    fn set_definition(&self, text: &str) {
        *self.approve.0.lock().unwrap() = text.to_owned();
    }

    fn document(&self) -> Result<automation::publish::AutoPostDocument, String> {
        ap::document(ID, &self.definition(), &self.forge.sources())
    }

    fn turn_on_as(&self, shown: &str, gate: &dyn Gate) -> Result<(), String> {
        let current = || self.document();
        let approved = || {
            if *self.key_approved.lock().unwrap() {
                Ok(())
            } else {
                Err("automation `ship` is not approved".to_owned())
            }
        };
        self.store.turn_on(ID, shown, &current, &approved, gate)
    }

    /// Turn automatic posting on with the key: the first answer asks for
    /// it, the person touches, the second goes through.
    fn turn_on(&self) {
        let shown = self.document().unwrap().hash;
        match self.turn_on_as(&shown, &*self.gate) {
            Err(e) if e.starts_with(TOUCH_REQUIRED) => {
                self.gate
                    .approve(request(&e)["id"].as_str().unwrap())
                    .unwrap();
                self.turn_on_as(&shown, &*self.gate).unwrap();
            }
            other => other.unwrap(),
        }
    }

    fn start(&self, version: &str) -> String {
        self.engine
            .start_run(StartRun {
                automation_id: ID.into(),
                trigger: Trigger::WorkItem,
                item: item(version),
                facts: Facts::new(),
                linked_run: None,
                from_source: Default::default(),
            })
            .unwrap()
    }

    fn run(&self, id: &str) -> RunDto {
        self.engine.run(id).unwrap()
    }

    fn until(&self, id: &str, done: impl Fn(&RunDto) -> bool) -> RunDto {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            while self.engine.step_once().unwrap() {}
            let run = self.run(id);
            if done(&run) {
                return run;
            }
            assert!(
                Instant::now() < deadline,
                "the run did not get there: {run:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn settled(&self, id: &str) -> RunDto {
        self.until(id, |r| r.state == "waiting-person" || r.state == "done")
    }

    fn drafts(&self) -> Drafts<'_> {
        Drafts {
            store: &self.journal,
            forge: &*self.forge,
        }
    }

    fn continue_gate(&self, id: &str) {
        let run = self.run(id);
        let gate = run.gates.first().expect("an open gate").id.clone();
        self.engine
            .act(id, run.revision, RunAction::Continue { gate })
            .unwrap();
    }
}

fn of_kind<'a>(run: &'a RunDto, kind: &str) -> &'a DraftDto {
    run.drafts
        .iter()
        .find(|d| d.kind == kind)
        .unwrap_or_else(|| panic!("no {kind} draft: {:?}", run.drafts))
}

/// The person approves a push with the key in the stand-in.
fn person_approves(_: &Action<'_>) -> Result<(), String> {
    Ok(())
}

#[test]
fn with_automatic_posting_off_every_post_and_push_waits_for_the_person() {
    let s = stage();
    let id = s.start("v:1");
    let run = s.settled(&id);
    assert_eq!(run.state, "waiting-person", "{run:?}");
    assert!(
        s.forge.did().is_empty(),
        "nothing posted or pushed by itself"
    );
    assert_eq!(run.drafts.len(), 2, "{:?}", run.drafts);
    let push = of_kind(&run, "push").clone();
    let pr = of_kind(&run, "pr").clone();
    assert_eq!(push.status, "pending");
    assert_eq!(pr.payload["head"], BRANCH);
    assert_eq!(pr.payload["base"], "main");
    assert_eq!(pr.payload["draft"], true);

    // The pull request goes only once its branch is pushed.
    let d = s.drafts();
    let err = d
        .post(pr.id, Some("d-1"), false, &person_approves)
        .unwrap_err();
    assert!(err.contains("push its branch first"), "{err}");
    // Edited by the person first, then pushed with their approval.
    d.edit(push.id, Some(BRANCH), "Fix the login (edited)")
        .unwrap();
    assert_eq!(
        d.post(push.id, None, false, &person_approves).unwrap(),
        Some("c0ffee".into())
    );
    assert_eq!(*s.forge.approvals.lock().unwrap(), 1);
    // A forge write the person did not confirm is refused by the gate.
    assert!(d.post(pr.id, None, false, &person_approves).is_err());
    assert_eq!(
        d.post(pr.id, Some("d-1"), false, &person_approves).unwrap(),
        Some("acme/app#7".into())
    );
    let human = CallActor::human().header_value();
    assert_eq!(
        s.forge.did(),
        vec![
            Did::Push {
                branch: BRANCH.into(),
                by: human.clone()
            },
            Did::Post {
                op: "open-pr".into(),
                repo: "acme/app".into(),
                by: human.clone()
            },
        ]
    );
    let run = s.run(&id);
    assert!(run
        .drafts
        .iter()
        .all(|d| d.status == "posted" && d.posted_by.as_deref() == Some(human.as_str())));
    assert_eq!(of_kind(&run, "push").body, "Fix the login (edited)");
    // Posted twice is refused.
    assert!(d.post(pr.id, Some("d-1"), false, &person_approves).is_err());
    s.continue_gate(&id);
    let run = s.until(&id, |r| r.state == "done");
    assert_eq!(run.state, "done");
}

#[test]
fn with_automatic_posting_on_only_the_bound_configuration_posts_as_the_run() {
    let s = stage();
    s.turn_on();
    let id = s.start("v:1");
    let run = s.until(&id, |r| r.state == "done" || r.state == "waiting-person");
    assert_eq!(run.state, "done", "{run:?}");
    let me = format!("automation:{id}");
    assert_eq!(
        s.forge.did(),
        vec![
            Did::Push {
                branch: BRANCH.into(),
                by: me.clone()
            },
            Did::Post {
                op: "open-pr".into(),
                repo: "acme/app".into(),
                by: me.clone()
            },
        ],
        "as the automation run, never as the person"
    );
    assert!(run
        .drafts
        .iter()
        .all(|d| d.status == "posted" && d.posted_by.as_deref() == Some(me.as_str())));
    assert_eq!(
        of_kind(&run, "pr").posted_ref.as_deref(),
        Some("acme/app#7")
    );

    // Negative control: turned off again, the next run waits.
    s.store.turn_off(ID, &*s.gate).unwrap();
    let next = s.start("v:1");
    assert_eq!(s.settled(&next).state, "waiting-person");
    assert_eq!(s.forge.did().len(), 2, "nothing more");
}

/// Each field the grant binds, changed after it was approved: posting waits
/// for the person again. The unchanged definition is the negative control.
#[test]
fn changing_any_bound_field_stops_automatic_posting() {
    let changes: [(&str, &str, &str); 7] = [
        ("repository pattern", "repos: \"acme/*\"", "repos: \"*/*\""),
        (
            "branch prefix",
            "branch_prefix: auto/",
            "branch_prefix: autom/",
        ),
        (
            "allowed writes",
            "writes: [push, open-pr]",
            "writes: [push, open-pr, reply]",
        ),
        ("forge", "forge: forge", "forge: other"),
        ("mode", "{ mode: draft }", "{ mode: ready }"),
        (
            "addressee",
            "{ mode: draft }",
            "{ mode: draft, address_to: someone }",
        ),
        ("nothing", "label: Ship", "label: Ship"),
    ];
    for (what, from, to) in changes {
        let s = stage();
        s.turn_on();
        assert!(SHIP.contains(from), "{what}");
        s.set_definition(&SHIP.replace(from, to));
        let id = s.start("v:1");
        let run = s.settled(&id);
        if what == "nothing" {
            assert_eq!(run.state, "done", "{what}: {run:?}");
            assert_eq!(s.forge.did().len(), 2, "{what}");
        } else {
            assert_eq!(run.state, "waiting-person", "{what}: {run:?}");
            assert!(s.forge.did().is_empty(), "{what}: {:?}", s.forge.did());
            assert!(
                run.reason.as_deref().unwrap_or("").contains("wait"),
                "{what}: {:?}",
                run.reason
            );
        }
    }
}

/// The forge's source moving an allowed write to another broker service is
/// a change of what the grant covers too.
#[test]
fn a_forge_write_moved_to_another_service_stops_automatic_posting() {
    let s = stage();
    s.turn_on();
    // Negative control: as approved, a run posts on its own.
    let first = s.start("v:1");
    assert_eq!(s.settled(&first).state, "done");
    assert_eq!(s.forge.did().len(), 2);
    *s.forge.service.lock().unwrap() = "elsewhere".into();
    let id = s.start("v:1");
    assert_eq!(s.settled(&id).state, "waiting-person");
    assert_eq!(s.forge.did().len(), 2, "nothing more");
}

/// A record written by hand for the definition as it is now has no grant
/// behind it and counts for nothing; one shown hash that no longer matches
/// is refused before the key is asked.
#[test]
fn a_hand_written_record_or_a_stale_page_turns_nothing_on() {
    let s = stage();
    let doc = s.document().unwrap();
    std::fs::create_dir_all(s.dir.path().join("automation")).unwrap();
    std::fs::write(
        s.dir.path().join("automation").join(ap::FILE),
        serde_json::to_string(&json!({ID: {"hash": doc.hash, "bytes": doc.bytes}})).unwrap(),
    )
    .unwrap();
    let id = s.start("v:1");
    assert_eq!(s.settled(&id).state, "waiting-person");
    assert!(s.forge.did().is_empty());

    let err = s.turn_on_as("not-the-shown-hash", &*s.gate).unwrap_err();
    assert!(!err.starts_with(TOUCH_REQUIRED), "{err}");

    // Negative control: turned on with the key, the next run posts.
    s.turn_on();
    let next = s.start("v:1");
    assert_eq!(s.settled(&next).state, "done");
    assert_eq!(s.forge.did().len(), 2);
}

/// A push to the remote's default branch is refused for the automation
/// and for the person alike.
#[test]
fn a_push_to_the_default_branch_is_refused_with_or_without_automatic_posting() {
    let s = stage();
    s.turn_on();
    // A remote whose default branch is the run's own branch.
    *s.forge.default_branch.lock().unwrap() = Some(BRANCH.into());
    let id = s.start("v:1");
    let run = s.settled(&id);
    assert_eq!(run.state, "waiting-person", "{run:?}");
    assert!(s.forge.did().is_empty());
    let push = of_kind(&run, "push").clone();
    let err = s
        .drafts()
        .post(push.id, None, false, &person_approves)
        .unwrap_err();
    assert!(err.contains("default branch"), "{err}");
    assert!(s.forge.did().is_empty());
    assert_eq!(*s.forge.approvals.lock().unwrap(), 0, "not even asked");
    // Negative control: another default, and the person's push goes.
    *s.forge.default_branch.lock().unwrap() = Some("main".into());
    assert!(s
        .drafts()
        .post(push.id, None, false, &person_approves)
        .is_ok());
}

/// A draft made against an older version of its item asks before it is
/// posted, even with automatic posting on.
#[test]
fn a_draft_against_an_older_item_version_asks_before_posting() {
    let s = stage();
    s.turn_on();
    let old = s.start("v:1");
    // Started later: its version is the newest the automation has seen.
    std::thread::sleep(Duration::from_millis(20));
    let new = s.start("v:2");
    let newer = s.settled(&new);
    assert_eq!(newer.state, "done", "{newer:?}");
    let older = s.settled(&old);
    assert_eq!(older.state, "waiting-person", "{older:?}");
    let push = of_kind(&older, "push").clone();
    assert!(push.older_item);
    assert!(!of_kind(&newer, "push").older_item);
    let pushes_before = s.forge.did().len();
    let err = s
        .drafts()
        .post(push.id, None, false, &person_approves)
        .unwrap_err();
    assert!(err.contains("item changed"), "{err}");
    assert_eq!(s.forge.did().len(), pushes_before);
    s.drafts()
        .post(push.id, None, true, &person_approves)
        .unwrap();
    assert_eq!(s.forge.did().len(), pushes_before + 1);
}

/// A discarded draft is kept 30 days and then deleted; one still waiting
/// is never deleted.
#[test]
fn posted_and_discarded_drafts_are_kept_thirty_days_and_waiting_ones_until_closed() {
    let s = stage();
    let id = s.start("v:1");
    let run = s.settled(&id);
    let push = of_kind(&run, "push").clone();
    s.drafts().discard(push.id).unwrap();
    assert!(s.drafts().discard(push.id).is_err(), "already closed");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let day = 24 * 60 * 60 * 1000;
    assert_eq!(purge_drafts(&s.journal, now + 29 * day).unwrap(), 0);
    assert_eq!(purge_drafts(&s.journal, now + 31 * day).unwrap(), 1);
    let run = s.run(&id);
    assert_eq!(run.drafts.len(), 1, "the waiting one is kept");
    assert_eq!(run.drafts[0].kind, "pr");
    assert_eq!(purge_drafts(&s.journal, now + 3650 * day).unwrap(), 0);
}

/// Automatic posting is turned on only for an automation whose definition
/// is approved with the key: refused before the key is asked otherwise, and
/// nothing is recorded.
#[test]
fn automatic_posting_is_turned_on_only_for_a_key_approved_automation() {
    let s = stage();
    *s.key_approved.lock().unwrap() = false;
    let shown = s.document().unwrap().hash;
    let err = s.turn_on_as(&shown, &*s.gate).unwrap_err();
    assert!(
        !err.starts_with(TOUCH_REQUIRED),
        "the key is not even asked: {err}"
    );
    assert!(err.contains("approved"), "{err}");
    assert!(!s.store.was_on(ID));
    let id = s.start("v:1");
    assert_eq!(s.settled(&id).state, "waiting-person");
    assert!(s.forge.did().is_empty());

    // Negative control: approved, the same request asks for the key and
    // goes through.
    *s.key_approved.lock().unwrap() = true;
    s.turn_on();
    assert!(s.store.was_on(ID));
}

/// Publish a draft pull request, then wait at a `ci` gate whose failure
/// routes to a fix step (`fix_row`) and back.
fn ci_definition(rows: &str) -> String {
    SHIP.replacen(
        "      - otherwise: { mode: draft }\n    next: [{ otherwise: done }]\n",
        &format!(
            "      - otherwise: {{ mode: draft }}\n    next: [{{ otherwise: ready }}]\n  ready:\n    kind: script\n    run: builtin:classify\n    gate: ci\n    next:\n{rows}  fix:\n    kind: script\n    run: builtin:classify\n    next: [{{ otherwise: ready }}]\n"
        ),
        1,
    )
}

const FIX_ROUTE: &str =
    "      - when: { result: fail, visits: { lt: 50 } }\n        goto: fix\n      - otherwise: done\n";

fn failing() -> Checks {
    Checks {
        state: "failing".into(),
        failing: vec![FailingCheck {
            name: "build".into(),
            url: Some("https://ci.example/build/1".into()),
        }],
    }
}

fn passing() -> Checks {
    Checks {
        state: "passing".into(),
        failing: Vec::new(),
    }
}

fn visits_of(run: &RunDto, step: &str) -> usize {
    run.visits.iter().filter(|v| v.step == step).count()
}

fn ci_stage(rows: &str) -> Stage {
    let s = stage();
    let text = ci_definition(rows);
    assert!(text.contains("gate: ci"), "{text}");
    s.set_definition(&text);
    s.turn_on();
    s
}

/// Failing checks at a `ci` gate are a result the step's routing reads: the
/// run goes to the fix step with the failing checks as findings (name and
/// link) and facts, and once they pass it goes on.
#[test]
fn failing_checks_at_a_ci_gate_route_to_the_fix_step_with_the_failing_checks() {
    let s = ci_stage(FIX_ROUTE);
    *s.forge.checks.lock().unwrap() = vec![failing(), passing()];
    let id = s.start("v:1");
    let run = s.until(&id, |r| r.state == "done" || r.state == "parked");
    assert_eq!(run.state, "done", "{run:?}");
    assert_eq!(visits_of(&run, "fix"), 1);
    let ready = run.visits.iter().find(|v| v.step == "ready").unwrap();
    assert_eq!(ready.result.as_deref(), Some("fail"));
    assert_eq!(ready.findings.len(), 1);
    assert!(
        ready.findings[0].claim.contains("`build`"),
        "{:?}",
        ready.findings
    );
    // Negative control: checks passing from the start never visit the fix
    // step.
    let s = ci_stage(FIX_ROUTE);
    *s.forge.checks.lock().unwrap() = vec![passing()];
    let id = s.start("v:1");
    let run = s.until(&id, |r| r.state == "done" || r.state == "parked");
    assert_eq!(run.state, "done", "{run:?}");
    assert_eq!(visits_of(&run, "fix"), 0);
}

/// Without a row that takes the failure (only `otherwise`), failing checks
/// fail the step as before: the run does not go on as if they passed.
#[test]
fn failing_checks_without_a_route_for_them_fail_the_step() {
    let s = ci_stage("      - otherwise: done\n");
    *s.forge.checks.lock().unwrap() = vec![failing()];
    let id = s.start("v:1");
    let run = s.until(&id, |r| r.state == "done" || r.state == "parked");
    assert_eq!(run.state, "parked", "{run:?}");
    assert!(
        run.reason.as_deref().unwrap_or("").contains("failed"),
        "{:?}",
        run.reason
    );
    assert_eq!(visits_of(&run, "fix"), 0);
}

/// A fix that never makes the checks pass is stopped after a bounded
/// number of rounds, even when the definition's own limit is higher.
#[test]
fn a_fix_and_recheck_loop_is_stopped_by_the_round_limit() {
    let s = ci_stage(FIX_ROUTE);
    *s.forge.checks.lock().unwrap() = vec![failing()];
    let id = s.start("v:1");
    let run = s.until(&id, |r| r.state == "done" || r.state == "parked");
    assert_eq!(run.state, "parked", "{run:?}");
    assert!(
        run.reason.as_deref().unwrap_or("").contains("rounds"),
        "{:?}",
        run.reason
    );
    assert_eq!(visits_of(&run, "fix"), MAX_CI_ROUNDS);
    assert_eq!(visits_of(&run, "ready"), MAX_CI_ROUNDS + 1);
}
