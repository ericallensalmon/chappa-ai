//! Custom stack actions through the source: offered with a confirm that
//! lists every exact command they may run and one choice per parameter,
//! run as a job with the chosen value as one argv word, refused for a
//! value off the list, while another change runs, for an agent unless the
//! action lets agents ask (and then only with the person's approval), and
//! once the definition changed since it was trusted. An alert's fix may
//! name one, labelled from the definition.

mod common;

use serde_json::{json, Value};
use std::fs;
use std::path::Path;

use chappa_stack::records::{JobRecord, JobStatus};
use chappa_stack::runjob::{run_job, EXIT_DONE, EXIT_REFUSED};
use chappa_stack::server::{manifest_id, DefinitionPin, Source};
use common::person::{shared_gate, stack_of, LAUNCH_KEY, PERSON};
use common::*;
use person_gate::grant::ActionKind;
use person_gate::proof::{self, PersonProof, PROOF_FIELD};
use stack_core::cli::FakeCli;
use stack_core::probe::FakeHttp;

const ENV: &str = "/api/environment";

const YML: &str = r#"
stacks:
  app:
    actions:
      pull:
        label: Pull images
        say: Pull fresh images from the chosen environment
        run: [node, scripts/pull.js, "{param:env}", --slot, "{slot}"]
        params:
          env: { choices: [qa, staging, "two words", "{slot}"], default: qa }
      tidy:
        run: [node, scripts/tidy.js]
        agents: true
    components:
      api:
        driver: script
        up: [node, scripts/up.js]
        status: [node, scripts/status.js]
        actions:
          reindex:
            label: Reindex
            run: [node, scripts/reindex.js]
"#;

const STATUS: &str = r#"{"components":[{"state":"up"}]}"#;

fn env(src: &Source) -> Value {
    get(src, ENV).1
}

fn action<'a>(list: &'a Value, id: &str) -> Option<&'a Value> {
    list.as_array()?.iter().find(|a| a["id"] == id)
}

fn row<'a>(env: &'a Value, id: &str) -> &'a Value {
    env["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("no row {id} in {}", env["components"]))
}

fn call(id: &str, key: Option<&str>, params: Value) -> Value {
    json!({ "id": id, "target": { "view": "environment", "key": key }, "params": params, "confirmed": true })
}

/// POST as the person.
fn act(src: &Source, body: &Value) -> (u16, Value) {
    post_as(src, "/api/actions", body, true, Some(PERSON))
}

fn run(world: &chappa_stack::world::World, dir: &Path, reply: &Value) -> (i32, String) {
    let id = reply["jobId"]
        .as_str()
        .unwrap_or_else(|| panic!("no job: {reply}"));
    let mut pane = Vec::new();
    let code = run_job(world, dir, id, &mut pane);
    (code, String::from_utf8(pane).unwrap())
}

fn pulls(f: &Fakes) -> Vec<Vec<String>> {
    f.cli
        .with(|c| c.calls_matching(&["node", "scripts/pull.js"]))
        .iter()
        .map(|i| i.argv())
        .collect()
}

fn setup() -> (Project, Fakes, std::sync::Arc<Source>) {
    let p = Project::with(YML, &[]);
    let f = fakes(
        FakeCli::new().on(&["node", "scripts/status.js"], STATUS),
        FakeHttp::default(),
    );
    let src = source(f.world.clone(), &p.dir);
    (p, f, src)
}

/// `body` with the approval the app attaches once the person approved an
/// agent's ask for a stack action: the launch MAC and their signed grant.
fn approved_for_agent(src: &Source, body: &Value) -> Value {
    let id = body["id"].as_str().unwrap();
    let hash = proof::call_hash(body);
    let nonce = proof::new_nonce().unwrap();
    let p = PersonProof {
        mac: Some(proof::launch_mac(&LAUNCH_KEY, id, &hash, &nonce, &src.addr)),
        grant: Some(shared_gate().approve(
            ActionKind::AgentStackAction,
            &proof::call_target(&manifest_id(&stack_of(src)), body),
            &hash,
        )),
        window: false,
        nonce,
    };
    let mut out = body.clone();
    out[PROOF_FIELD] = serde_json::to_value(p).unwrap();
    out
}

#[test]
fn a_custom_action_is_offered_with_every_command_it_may_run_and_runs_the_chosen_one() {
    let (p, f, src) = setup();
    let e = env(&src);
    let pull = action(&e["actions"], "action:pull")
        .unwrap_or_else(|| panic!("the stack's action: {}", e["actions"]))
        .clone();
    assert_eq!(pull["label"], "Pull images");
    assert_eq!(pull["kind"], "endpoint");
    assert_eq!(pull["mutates"], true);
    assert_eq!(
        pull["confirm"],
        "Pull fresh images from the chosen environment.\nRuns, by what you choose:\n  env qa: node scripts/pull.js qa --slot 0\n  env staging: node scripts/pull.js staging --slot 0\n  env two words: node scripts/pull.js \"two words\" --slot 0\n  env {slot}: node scripts/pull.js {slot} --slot 0"
    );
    assert_eq!(
        pull["inputs"],
        json!([{ "name": "param:env", "label": "env", "kind": "choice", "required": true,
                 "options": [{ "value": "qa", "label": "qa" }, { "value": "staging", "label": "staging" },
                             { "value": "two words", "label": "two words" }, { "value": "{slot}", "label": "{slot}" }],
                 "default": "qa" }])
    );
    // A component's action is on its row (its ⋯ menu).
    let reindex = action(&row(&e, "api")["actions"], "action:reindex").unwrap();
    assert_eq!(reindex["label"], "Reindex");
    assert!(action(&e["actions"], "action:reindex").is_none());

    let mut params = pull["params"].clone();
    params["param:env"] = json!("staging");
    let (status, reply) = act(&src, &call("action:pull", None, params));
    assert_eq!(status, 202, "{reply}");
    // The job record: the action, its confirm with what was chosen.
    let rec = JobRecord::load(&p.work(), reply["jobId"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(rec.action, "action:pull");
    assert!(
        rec.confirm
            .ends_with("Chosen: env staging: node scripts/pull.js staging --slot 0"),
        "{}",
        rec.confirm
    );
    let (code, pane) = run(&f.world, &p.dir, &reply);
    assert_eq!(code, EXIT_DONE, "{pane}");
    assert!(
        pane.contains("$ node scripts/pull.js staging --slot 0"),
        "{pane}"
    );
    assert_eq!(
        pulls(&f),
        [["node", "scripts/pull.js", "staging", "--slot", "0"]]
    );
    let rec = JobRecord::load(&p.work(), reply["jobId"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(rec.status, JobStatus::Done);

    // Nothing chosen: the default.
    let e = env(&src);
    let pull = action(&e["actions"], "action:pull").unwrap().clone();
    let (status, reply) = act(&src, &call("action:pull", None, pull["params"].clone()));
    assert_eq!(status, 202, "{reply}");
    run(&f.world, &p.dir, &reply);
    assert_eq!(
        pulls(&f)[1],
        ["node", "scripts/pull.js", "qa", "--slot", "0"]
    );
}

/// A value is one argv word, exactly the choice: one with a space is not
/// split, one that looks like a placeholder is not expanded.
#[test]
fn a_custom_action_parameter_is_one_argv_word_never_split_or_expanded() {
    let (p, f, src) = setup();
    for (choice, word) in [("two words", "two words"), ("{slot}", "{slot}")] {
        let e = env(&src);
        let mut params = action(&e["actions"], "action:pull").unwrap()["params"].clone();
        params["param:env"] = json!(choice);
        let (status, reply) = act(&src, &call("action:pull", None, params));
        assert_eq!(status, 202, "{reply}");
        let (code, pane) = run(&f.world, &p.dir, &reply);
        assert_eq!(code, EXIT_DONE, "{pane}");
        assert_eq!(
            pulls(&f).last().unwrap(),
            &["node", "scripts/pull.js", word, "--slot", "0"],
            "{choice}"
        );
    }
}

/// Anything but one of the choices is refused before a job exists, and
/// nothing runs; a choice from the list is accepted (the control).
#[test]
fn a_custom_action_refuses_a_choice_outside_its_list() {
    let (p, f, src) = setup();
    let e = env(&src);
    let base = action(&e["actions"], "action:pull").unwrap()["params"].clone();
    for bad in [
        json!("prod"),
        json!("qa; rm -rf /"),
        json!("qa --force"),
        json!(["qa"]),
        json!(7),
    ] {
        let mut params = base.clone();
        params["param:env"] = bad.clone();
        let (status, body) = act(&src, &call("action:pull", None, params));
        assert_eq!(
            (status, body["kind"].as_str()),
            (400, Some("bad-input")),
            "{bad}: {body}"
        );
    }
    // A parameter the action does not have.
    let mut params = base.clone();
    params["param:other"] = json!("x");
    let (status, body) = act(&src, &call("action:pull", None, params));
    assert_eq!(
        (status, body["kind"].as_str()),
        (400, Some("bad-input")),
        "{body}"
    );
    assert!(
        !p.work().join("jobs").exists()
            || fs::read_dir(p.work().join("jobs")).unwrap().count() == 0
    );
    assert!(pulls(&f).is_empty());
    // Negative control: a listed value goes through.
    let mut params = base;
    params["param:env"] = json!("staging");
    let (status, body) = act(&src, &call("action:pull", None, params));
    assert_eq!(status, 202, "{body}");
}

/// One change of the instance at a time: while another job holds the
/// instance, a custom action is refused as busy.
#[test]
fn a_custom_action_is_refused_while_another_change_runs() {
    let (_p, _f, src) = setup();
    let e = env(&src);
    let tidy = action(&e["actions"], "action:tidy").unwrap().clone();
    let (status, first) = act(&src, &call("action:tidy", None, tidy["params"].clone()));
    assert_eq!(status, 202, "{first}");
    let e = env(&src);
    let pull = action(&e["actions"], "action:pull").unwrap().clone();
    let (status, body) = act(&src, &call("action:pull", None, pull["params"].clone()));
    assert_eq!(
        (status, body["kind"].as_str()),
        (409, Some("busy")),
        "{body}"
    );
}

/// An agent (or a call naming no one) never runs an action that does not
/// let agents ask; one that does still needs the person's approval of
/// exactly that call. The person's own call needs neither (the control).
#[test]
fn an_agent_runs_a_custom_action_only_when_it_lets_agents_ask_and_the_person_approves() {
    let (_p, _f, src) = setup();
    let e = env(&src);
    let pull = action(&e["actions"], "action:pull").unwrap().clone();
    let body = call("action:pull", None, pull["params"].clone());
    for actor in [Some("agent:12 (worker)"), None] {
        let (status, reply) = post_as(&src, "/api/actions", &body, true, actor);
        assert_eq!(
            (status, reply["kind"].as_str()),
            (403, Some("agents-not-allowed")),
            "{actor:?}: {reply}"
        );
        // Not even with an approval attached.
        let (status, reply) = post_as(
            &src,
            "/api/actions",
            &approved_for_agent(&src, &body),
            true,
            actor,
        );
        assert_eq!(status, 403, "{reply}");
    }

    let tidy = action(&e["actions"], "action:tidy").unwrap().clone();
    let body = call("action:tidy", None, tidy["params"].clone());
    let agent = Some("agent:12 (worker)");
    let (status, reply) = post_as(&src, "/api/actions", &body, true, agent);
    assert_eq!(
        (status, reply["kind"].as_str()),
        (403, Some(chappa_stack::person::PROOF_KIND)),
        "{reply}"
    );
    // An approval of another kind does not count.
    let mut other = body.clone();
    let hash = proof::call_hash(&body);
    let nonce = proof::new_nonce().unwrap();
    other[PROOF_FIELD] = serde_json::to_value(PersonProof {
        mac: Some(proof::launch_mac(
            &LAUNCH_KEY,
            "action:tidy",
            &hash,
            &nonce,
            &src.addr,
        )),
        grant: Some(shared_gate().approve(
            ActionKind::DestructiveStack,
            &proof::call_target(&manifest_id(&stack_of(&src)), &body),
            &hash,
        )),
        window: false,
        nonce,
    })
    .unwrap();
    let (status, reply) = post_as(&src, "/api/actions", &other, true, agent);
    assert_eq!(status, 403, "{reply}");
    // With the person's approval of exactly this call: a job.
    let (status, reply) = post_as(
        &src,
        "/api/actions",
        &approved_for_agent(&src, &body),
        true,
        agent,
    );
    assert_eq!(status, 202, "{reply}");
}

#[test]
fn the_persons_own_call_runs_an_action_without_an_approval() {
    let (_p, _f, src) = setup();
    let e = env(&src);
    let pull = action(&e["actions"], "action:pull").unwrap().clone();
    let (status, reply) = post_as(
        &src,
        "/api/actions",
        &call("action:pull", None, pull["params"].clone()),
        true,
        Some(PERSON),
    );
    assert_eq!(status, 202, "{reply}");
}

/// A changed action is a changed definition: refused until the person
/// trusts it again, and a job accepted before the change does not run.
#[test]
fn a_changed_custom_action_is_refused_until_trusted_again() {
    let (p, f, src) = setup();
    let trusted = stack_core::trust::definition_trust(&p.dir)
        .unwrap()
        .unwrap()
        .hash;
    src.set_definition_pin(DefinitionPin::Trusted(trusted));
    let e = env(&src);
    let pull = action(&e["actions"], "action:pull").unwrap().clone();
    let (status, accepted) = act(&src, &call("action:pull", None, pull["params"].clone()));
    assert_eq!(status, 202, "{accepted}");

    fs::write(
        p.dir.join("chappa.yml"),
        YML.replace("scripts/pull.js", "scripts/other.js"),
    )
    .unwrap();
    let (status, body) = act(&src, &call("action:pull", None, pull["params"].clone()));
    assert_eq!(
        (status, body["kind"].as_str()),
        (409, Some(chappa_stack::server::UNTRUSTED_KIND)),
        "{body}"
    );
    let (code, pane) = run(&f.world, &p.dir, &accepted);
    assert_eq!(code, EXIT_REFUSED, "{pane}");
    assert!(f.cli.with(|c| c.calls_matching(&["node"])).iter().all(|i| {
        let a = i.argv();
        !a.contains(&"scripts/pull.js".to_string()) && !a.contains(&"scripts/other.js".to_string())
    }));
}

/// A status alert may name a declared custom action as its fix: the fix
/// names the button drawn for it, labelled from the definition; one the
/// definition does not declare drops (the alert stays).
#[test]
fn an_alert_may_offer_a_declared_custom_action_labelled_from_the_definition() {
    let status = r#"{"components":[{"state":"up"}],
      "alerts":[
        {"tone":"warn","text":"images are stale","fix":{"action":"pull"}},
        {"tone":"warn","text":"the index is behind","fix":{"action":"reindex","component":"api"}},
        {"tone":"warn","text":"nothing declares this","fix":{"action":"explode"}}]}"#;
    let p = Project::with(YML, &[]);
    let f = fakes(
        FakeCli::new().on(&["node", "scripts/status.js"], status),
        FakeHttp::default(),
    );
    let src = source(f.world.clone(), &p.dir);
    env(&src);
    src.background.refresh_once(&f.world);
    let e = env(&src);
    let alerts = e["alerts"].as_array().unwrap();
    let fix_of = |text: &str| {
        alerts
            .iter()
            .find(|a| a["text"] == text)
            .unwrap_or_else(|| panic!("the alert `{text}` stays: {alerts:?}"))["fix"]
            .clone()
    };
    assert_eq!(
        fix_of("images are stale"),
        json!({ "custom": "pull", "key": null, "action": "action:pull", "label": "Pull images" })
    );
    assert_eq!(
        fix_of("the index is behind"),
        json!({ "custom": "reindex", "component": "api", "key": "api", "action": "action:reindex", "label": "Reindex" })
    );
    assert!(fix_of("nothing declares this").is_null());
}
