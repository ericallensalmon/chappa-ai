//! Automation templates, with the real gate (software authenticator): a
//! copy is inert until approved with the key, an unmapped role keeps it
//! from being activated, a later template version never changes an active
//! automation without the key, and a project's templates are offered only
//! while the project is trusted as it is on disk.

use std::path::Path;
use std::sync::Arc;

use app_lib::agent_tools::{AgentTool, AgentToolsState, ToolType};
use app_lib::automation_approval::{Proposals, Standing, Store};
use app_lib::automation_templates::{
    self as at, project_key, project_templates, shipped_offers, Offered, ProjectTemplates,
    ORIGINS_FILE, SHIPPED,
};
use app_lib::touch_gate::{TouchGate, TOUCH_REQUIRED};
use automation::template::parse_templates;
use person_gate::authenticator::{Attachment, Authenticator};
use person_gate::soft::{test_roots, Mode as SoftMode, SoftAuthenticator};
use serde_json::Value;
use stack_core::gate_store::GateStore;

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

/// A template like one a project offers, at `version`, whose worker is
/// told `prompt`.
fn tiny(version: u32, prompt: &str) -> String {
    format!(
        r#"
automation_templates:
  tiny:
    version: {version}
    automation:
      label: Tiny
      entry: [{{ on: manual, at: work }}]
      steps:
        work:
          kind: agent
          role: worker
          prompt: "{prompt}"
          next: [{{ otherwise: done }}]
    examples:
      - name: it runs once
        on: manual
        ends: done
        path: [work]
"#
    )
}

fn offered(from: &str, text: &str) -> Vec<Offered> {
    parse_templates(text)
        .unwrap()
        .into_iter()
        .map(|t| Offered::new(from, "Project demo", t))
        .collect()
}

struct Fx {
    dir: tempfile::TempDir,
    tools: AgentToolsState,
    tool: u32,
    gate: Arc<TouchGate>,
    store: Store,
}

/// An empty store, one saved agent tool, nothing mapped, a gate set up.
fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("automation");
    std::fs::create_dir_all(&root).unwrap();
    let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
    let mut t = AgentTool::template(ToolType::Custom);
    t.name = "agent".into();
    t.program = "agent".into();
    let tool = tools.upsert(t).unwrap().id;
    let store = Store::new(root);
    let gate = gate(dir.path());
    Fx {
        dir,
        tools,
        tool,
        gate,
        store,
    }
}

impl Fx {
    fn saved(&self) -> Vec<AgentTool> {
        self.tools.list()
    }

    fn file(&self, id: &str) -> std::path::PathBuf {
        self.store.dir().join(format!("{id}.yml"))
    }

    fn shown(&self, id: &str) -> String {
        self.store
            .review(id, &self.saved(), &*self.gate)
            .unwrap()
            .shown
            .hash
    }

    /// Approve with the key: the first answer asks for it, the person
    /// touches, the second goes through.
    fn approve(&self, id: &str) -> Result<(), String> {
        let shown = self.shown(id);
        let tools = self.tools.clone();
        let saved = move || tools.list();
        match self.store.approve(id, &shown, &saved, &*self.gate) {
            Err(e) if e.starts_with(TOUCH_REQUIRED) => {
                self.gate
                    .approve(request(&e)["id"].as_str().unwrap())
                    .unwrap();
                self.store.approve(id, &shown, &saved, &*self.gate)
            }
            other => other,
        }
    }

    fn approved_hash(&self, id: &str) -> Option<String> {
        self.store
            .approved(id, &self.saved(), &*self.gate)
            .ok()
            .map(|a| a.hash)
    }

    fn standing(&self, id: &str) -> Standing {
        self.store
            .list(&self.saved(), &*self.gate)
            .into_iter()
            .find(|l| l.id == id)
            .unwrap()
            .standing
    }
}

/// A copy of a template whose role is not mapped to an agent tool cannot
/// be approved, so it starts nothing; once the role is mapped, the key
/// approves it.
#[test]
fn a_template_with_an_unmapped_role_cannot_be_activated() {
    let f = fx();
    let offers = shipped_offers();
    at::use_template(
        &f.store,
        &offers,
        SHIPPED,
        "review-requests",
        "reviews",
        &*f.gate,
    )
    .unwrap();
    assert!(f.file("reviews").exists(), "the copy is in the store");
    assert_eq!(f.standing("reviews"), Standing::Problem);
    let page = f.store.review("reviews", &f.saved(), &*f.gate).unwrap();
    assert!(
        page.problems
            .iter()
            .any(|p| p.contains("role `reviewer` is not mapped")),
        "{:?}",
        page.problems
    );

    let err = f.approve("reviews").unwrap_err();
    assert!(
        !err.starts_with(TOUCH_REQUIRED) && err.contains("not mapped"),
        "refused before the key is asked: {err}"
    );
    assert!(f.approved_hash("reviews").is_none());

    // The setup screen says which roles the template still needs.
    let setup = at::setup(&f.store, &offers, Vec::new(), &f.saved());
    let t = setup
        .templates
        .iter()
        .find(|t| t.id == "review-requests")
        .unwrap();
    assert_eq!(t.unmapped, ["reviewer"]);
    assert_eq!(t.copies, ["reviews"]);

    // Negative control: mapped, the key activates it.
    f.store.set_role("reviewer", Some(f.tool)).unwrap();
    f.approve("reviews").unwrap();
    assert!(f.approved_hash("reviews").is_some());
    assert_eq!(f.standing("reviews"), Standing::Approved);
}

/// A copy is written as a new automation with where it came from, inert
/// until approved; an id in use is refused, and the setup screen suggests
/// the next free one.
#[test]
fn using_a_template_copies_it_inert_with_its_origin() {
    let f = fx();
    f.store.set_role("reviewer", Some(f.tool)).unwrap();
    let offers = shipped_offers();
    at::use_template(
        &f.store,
        &offers,
        SHIPPED,
        "review-requests",
        "review-requests",
        &*f.gate,
    )
    .unwrap();
    assert_eq!(f.standing("review-requests"), Standing::New);
    assert!(f.approved_hash("review-requests").is_none());

    let origin = at::origins(&f.store).remove("review-requests").unwrap();
    assert_eq!(origin.from, SHIPPED);
    assert_eq!(origin.template, "review-requests");
    assert_eq!(origin.version, 1);
    let t = offers
        .iter()
        .find(|o| o.template.id == "review-requests")
        .unwrap();
    assert_eq!(origin.hash, t.template.hash());

    let err = at::use_template(
        &f.store,
        &offers,
        SHIPPED,
        "review-requests",
        "review-requests",
        &*f.gate,
    )
    .unwrap_err();
    assert!(err.contains("already"), "{err}");
    let setup = at::setup(&f.store, &offers, Vec::new(), &f.saved());
    let t = setup
        .templates
        .iter()
        .find(|t| t.id == "review-requests")
        .unwrap();
    assert_eq!(t.suggested_id, "review-requests-2");
    assert!(at::use_template(&f.store, &offers, SHIPPED, "nope", "x", &*f.gate).is_err());
}

/// An approval left behind for an id whose file was deleted does not carry
/// over to a new copy written under that id: the copy asks again.
#[test]
fn a_template_copy_never_inherits_an_old_approval_of_its_id() {
    let f = fx();
    f.store.set_role("reviewer", Some(f.tool)).unwrap();
    let offers = shipped_offers();
    let copy =
        |id: &str| at::use_template(&f.store, &offers, SHIPPED, "review-requests", id, &*f.gate);
    copy("reviews").unwrap();
    f.approve("reviews").unwrap();
    assert!(f.approved_hash("reviews").is_some(), "approved as copied");

    std::fs::remove_file(f.file("reviews")).unwrap();
    copy("reviews").unwrap();
    assert!(
        f.approved_hash("reviews").is_none(),
        "the same text copied again is not approved"
    );
    assert_eq!(f.standing("reviews"), Standing::New);
}

/// A new version of the template an active automation was copied from is
/// offered for review and changes nothing: the store and the approval stay
/// as they were until the person approves the new version with the key.
#[test]
fn a_template_update_never_changes_an_active_automation_without_approval() {
    let f = fx();
    f.store.set_role("worker", Some(f.tool)).unwrap();
    let from = project_key(&f.dir.path().join("demo"));
    let v1 = offered(&from, &tiny(1, "Do it."));
    at::use_template(&f.store, &v1, &from, "tiny", "tiny", &*f.gate).unwrap();
    f.approve("tiny").unwrap();
    let approved = f.approved_hash("tiny").unwrap();
    let before = std::fs::read(f.file("tiny")).unwrap();
    let copies = at::copies(&f.store, &v1);
    assert!(!copies[0].update, "nothing to take yet");

    // The template changes.
    let v2 = offered(&from, &tiny(2, "Do it twice."));
    let copies = at::copies(&f.store, &v2);
    assert_eq!((copies[0].update, copies[0].latest), (true, Some(2)));
    let all = Proposals::default();
    let pid = at::offer_update(&f.store, &v2, &all, "tiny").unwrap();
    assert_eq!(
        std::fs::read(f.file("tiny")).unwrap(),
        before,
        "not written"
    );
    assert_eq!(
        f.approved_hash("tiny").as_deref(),
        Some(approved.as_str()),
        "the active automation is exactly as approved"
    );
    assert!(all.waiting().iter().any(|w| w.id == pid));

    // Its page draws the change against the approved version.
    let page = all.review(&pid, &f.store, &f.saved(), &*f.gate).unwrap();
    assert!(page.previous.is_some(), "reviewed as a change");
    assert!(page.shown.bytes.contains("Do it twice."));
    let tools = f.tools.clone();
    let saved = move || tools.list();
    let err = all
        .approve(&pid, &page.shown.hash, &f.store, &saved, &*f.gate)
        .unwrap_err();
    assert_eq!(request(&err)["kind"], "automation-activate");
    assert_eq!(
        std::fs::read(f.file("tiny")).unwrap(),
        before,
        "not without the key"
    );
    assert_eq!(f.approved_hash("tiny").as_deref(), Some(approved.as_str()));

    // Negative control: with the key the new version is stored and active.
    f.gate
        .approve(request(&err)["id"].as_str().unwrap())
        .unwrap();
    all.approve(&pid, &page.shown.hash, &f.store, &saved, &*f.gate)
        .unwrap();
    assert_ne!(std::fs::read(f.file("tiny")).unwrap(), before);
    assert_eq!(
        f.approved_hash("tiny").as_deref(),
        Some(page.shown.hash.as_str())
    );
    let copies = at::copies(&f.store, &v2);
    assert_eq!((copies[0].update, copies[0].version), (false, 2));
    assert_eq!(at::origins(&f.store)["tiny"].version, 2);
}

/// Keeping one's copy over a template version stops offering that version,
/// and a later one is offered again.
#[test]
fn keeping_a_copy_over_a_template_version_stops_offering_it() {
    let f = fx();
    let from = project_key(&f.dir.path().join("demo"));
    let v1 = offered(&from, &tiny(1, "Do it."));
    at::use_template(&f.store, &v1, &from, "tiny", "tiny", &*f.gate).unwrap();
    let v2 = offered(&from, &tiny(2, "Do it twice."));
    assert!(at::copies(&f.store, &v2)[0].update);
    at::keep_mine(&f.store, &v2, "tiny").unwrap();
    assert!(!at::copies(&f.store, &v2)[0].update);
    let v3 = offered(&from, &tiny(3, "Do it three times."));
    assert!(at::copies(&f.store, &v3)[0].update);
    assert!(f.store.dir().join(ORIGINS_FILE).exists());
}

fn project(dir: &Path, prompt: &str) -> std::path::PathBuf {
    let root = dir.join("demo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("chappa.yml"),
        format!("name: demo\n{}", tiny(1, prompt).trim_start()),
    )
    .unwrap();
    root
}

/// A project's templates are offered only while the project is trusted as
/// its file is on disk now: untrusted, or edited since it was trusted, it
/// offers nothing.
#[test]
fn a_project_template_is_offered_only_while_the_project_is_trusted_as_it_is_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let root = project(dir.path(), "Do it.");
    let trusted = app_lib::stack_trust::trust_hash_on_disk(&root).unwrap();
    let is_trusted = |h: &str| h == trusted;

    // Negative control: trusted as it is, it is offered.
    match project_templates(&root, &is_trusted) {
        ProjectTemplates::Offered(list) => assert_eq!(list[0].id, "tiny"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        project_templates(&root, &|_| false),
        ProjectTemplates::Untrusted
    ));

    // Edited after it was trusted: nothing is offered.
    project(dir.path(), "Do something else.");
    let now = project_templates(&root, &is_trusted);
    assert!(matches!(now, ProjectTemplates::Untrusted), "{now:?}");
    let (offers, held) = at::offers(vec![("demo".into(), root.clone(), now)]);
    assert!(offers.iter().all(|o| o.from == SHIPPED), "only the shipped");
    assert_eq!(held.len(), 1);

    // A project file without templates offers nothing and is not listed.
    std::fs::write(root.join("chappa.yml"), "name: demo\n").unwrap();
    assert!(matches!(
        project_templates(&root, &|_| true),
        ProjectTemplates::None
    ));
}
