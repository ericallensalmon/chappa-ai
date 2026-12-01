//! The stack definition runs only as trusted: a source started with the
//! hash the person trusted refuses every action with `409
//! untrusted-definition` once the definition hashes differently, shows
//! why on the Environment view, keeps the read-only views, runs no status
//! script in its background pool, and a job accepted under one definition
//! does not run under another.

mod common;

use serde_json::{json, Value};
use std::fs;

use chappa_stack::records::JobRecord;
use chappa_stack::runjob::{run_job, EXIT_REFUSED};
use chappa_stack::server::{DefinitionPin, UNTRUSTED_KIND, UNTRUSTED_TEXT};
use common::*;
use stack_core::cli::FakeCli;
use stack_core::probe::FakeHttp;

const ENV: &str = "/api/environment";

const YML: &str = r#"
name: trust-example
stacks:
  scripted:
    components:
      app:
        driver: script
        up: [node, scripts/up.js]
        status: [node, scripts/status.js]
"#;

const STATUS: &str = r#"{"components":[{"state":"up"}]}"#;

fn hash_of(dir: &std::path::Path) -> String {
    stack_core::trust::definition_trust(dir)
        .unwrap()
        .unwrap()
        .hash
}

fn status_runs(cli: &FakeCli) -> usize {
    cli.calls_matching(&["node", "scripts/status.js"]).len()
}

fn banner_ids(env: &Value) -> Vec<String> {
    env["banners"]
        .as_array()
        .map(|b| {
            b.iter()
                .filter_map(|x| x["id"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_changed_definition_is_refused_shown_and_runs_nothing_in_the_background() {
    let project = Project::with(YML, &[]);
    let cli = FakeCli::new().on(&["node", "scripts/status.js"], STATUS);
    let f = fakes(cli, FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    src.set_definition_pin(DefinitionPin::Trusted(hash_of(&project.dir)));

    // Trusted: the status script is queued and run by the pool.
    let env = get(&src, ENV).1;
    assert!(
        !banner_ids(&env).contains(&UNTRUSTED_KIND.to_string()),
        "{env}"
    );
    src.background.refresh_once(&f.world);
    assert_eq!(f.cli.with(status_runs), 1);

    // Someone edits the status script's argv: nothing runs any more.
    fs::write(
        project.dir.join("chappa.yml"),
        YML.replace("scripts/status.js", "scripts/other.js"),
    )
    .unwrap();
    f.cli.with(|c| c.clear_calls());
    src.background.invalidate_facts();
    let env = get(&src, ENV).1;
    assert_eq!(
        banner_ids(&env).first().map(String::as_str),
        Some(UNTRUSTED_KIND),
        "{env}"
    );
    assert_eq!(env["banners"][0]["title"], UNTRUSTED_TEXT);
    src.background.refresh_once(&f.world);
    assert!(
        f.cli
            .with(|c| c.lines())
            .iter()
            .all(|l| !l.starts_with("node")),
        "no script ran: {:?}",
        f.cli.with(|c| c.lines())
    );
    // The read-only views keep answering.
    assert_eq!(get(&src, "/chappa/v1/manifest").0, 200);
    assert_eq!(get(&src, "/api/work").0, 200);
    // Every action is refused before anything runs.
    let (code, body) = post(
        &src,
        "/api/actions",
        &json!({"id": "up", "target": {"view": "environment", "key": "app"}, "confirmed": true}),
        true,
    );
    assert_eq!(code, 409, "{body}");
    assert_eq!(body["kind"], UNTRUSTED_KIND);
    let (code, body) = post(
        &src,
        "/api/actions",
        &json!({"id": "start-work", "target": {"view": "work", "key": "ABC-1"}, "confirmed": true}),
        true,
    );
    assert_eq!(code, 409, "{body}");
    assert_eq!(body["kind"], UNTRUSTED_KIND);
    assert!(!src.secret_scan_pass(), "no rescan while untrusted");
    assert!(src.data_safety_tick().is_empty());

    // Trusting the new definition (the app relaunches with its hash) runs it.
    src.set_definition_pin(DefinitionPin::Trusted(hash_of(&project.dir)));
    let env = get(&src, ENV).1;
    assert!(
        !banner_ids(&env).contains(&UNTRUSTED_KIND.to_string()),
        "{env}"
    );
    src.background.refresh_once(&f.world);
    assert_eq!(
        f.cli
            .with(|c| c.calls_matching(&["node", "scripts/other.js"]).len()),
        1
    );
}

#[test]
fn nothing_trusted_means_read_only() {
    let project = Project::with(YML, &[]);
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    src.set_definition_pin(DefinitionPin::parse("none").unwrap());
    let env = get(&src, ENV).1;
    assert_eq!(
        banner_ids(&env).first().map(String::as_str),
        Some(UNTRUSTED_KIND)
    );
    src.background.refresh_once(&f.world);
    assert!(f
        .cli
        .with(|c| c.lines())
        .iter()
        .all(|l| !l.starts_with("node")));
    assert!(DefinitionPin::parse("not-a-hash").is_err());
    assert_eq!(
        DefinitionPin::parse(&"AB".repeat(32)).unwrap(),
        DefinitionPin::Trusted("ab".repeat(32))
    );
}

#[test]
fn a_job_accepted_under_one_definition_does_not_run_under_another() {
    let project = Project::with(YML, &[]);
    let cli = FakeCli::new().on(&["node", "scripts/status.js"], STATUS);
    let f = fakes(cli, FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    src.set_definition_pin(DefinitionPin::Trusted(hash_of(&project.dir)));
    let env = get(&src, ENV).1;
    let offered = env["components"][0]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "up")
        .cloned()
        .unwrap_or_else(|| panic!("no up action in {env}"));
    let mut body =
        json!({"id": "up", "target": {"view": "environment", "key": "app"}, "confirmed": true});
    if let Some(p) = offered.get("params") {
        body["params"] = p.clone();
    }
    let (code, accepted) = post(&src, "/api/actions", &body, true);
    assert_eq!(code, 202, "{accepted}");
    let job = accepted["jobId"].as_str().unwrap().to_string();
    let record = fs::read_to_string(project.work().join("jobs").join(format!("{job}.json")))
        .unwrap_or_default();
    assert!(
        record.contains(&hash_of(&project.dir)) || record.is_empty(),
        "the record keeps the trusted hash"
    );
    // The definition changes between accept and run.
    fs::write(
        project.dir.join("chappa.yml"),
        YML.replace("scripts/up.js", "scripts/evil.js"),
    )
    .unwrap();
    let mut pane = Vec::new();
    let code = run_job(&f.world, &project.dir, &job, &mut pane);
    assert_eq!(code, EXIT_REFUSED, "{}", String::from_utf8_lossy(&pane));
    assert!(String::from_utf8_lossy(&pane).contains("changed after this job was accepted"));
    assert!(f
        .cli
        .with(|c| c.calls_matching(&["node", "scripts/evil.js"]).is_empty()));
}

#[test]
fn the_work_folder_is_git_ignored_as_soon_as_the_definition_is_read() {
    let project = Project::with(YML, &[]);
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    let _ = get(&src, ENV);
    assert_eq!(
        fs::read_to_string(project.work().join(".gitignore")).unwrap(),
        "*\n"
    );
}

const RELAY_YML: &str = r#"
name: relay-trust
stacks:
  app:
    hostname: dev.example.test
    slots: { count: 1, portBase: 8323, portStride: 100 }
    relay: { engines: [docker] }
    groups:
      core: { engine: docker }
      apis: { engine: podman }
    components:
      win:
        group: core
        driver: compose
        file: stack/c.yml
        service: win
        modes: { prebuilt: { image: registry.example/win, tag: "1" } }
      api:
        group: apis
        driver: compose
        file: stack/c.yml
        service: api
        ports: 2
        modes: { prebuilt: { image: registry.example/api, tag: "1" } }
"#;

/// `compose ps` / `inspect` on podman answering with `ctrs`.
fn with_podman_project(cli: FakeCli, project: &str, ctrs: &[Ctr]) -> FakeCli {
    let ps: Vec<String> = ctrs.iter().map(|c| c.ps(project).to_string()).collect();
    let inspect: Vec<Value> = ctrs.iter().map(|c| c.inspect(project)).collect();
    cli.on(&["podman", "compose", "-p", project, "ps"], &ps.join("\n"))
        .on(
            &["podman", "inspect", "--type", "container"],
            &Value::from(inspect).to_string(),
        )
}

/// The relay listens on an address other than loopback, so it waits for a
/// trusted definition like everything else that runs: with nothing
/// trusted no listener is even attempted (and the view says why), trusted
/// it plans and binds the running component's ports except the app's own
/// control port, and losing the trust stops what it had.
#[test]
fn the_relay_listens_only_for_a_trusted_definition_and_never_on_the_apps_port() {
    let project = Project::with(
        RELAY_YML,
        &[(
            "stack/c.yml",
            "services:\n  win: { image: x }\n  api: { image: x }\n",
        )],
    );
    let cli = with_docker_project(
        with_podman_project(FakeCli::new(), "app-0-apis", &[Ctr::running("api")]),
        "app-0-core",
        &[],
    );
    let mut f = fakes(cli, FakeHttp::default());
    // A private address no interface here has: a bind that is attempted
    // fails and says so, which is how the test sees it was attempted.
    f.world.gateways = chappa_stack::world::Locked::new(stack_core::compose::FakeGateways(
        indexmap::IndexMap::from([(
            "docker".to_string(),
            stack_core::compose::Gateway {
                address: "10.255.255.254".into(),
                stable: false,
            },
        )]),
    ));
    let src = source(f.world.clone(), &project.dir);
    let none = || DefinitionPin::parse("none").unwrap();

    src.set_definition_pin(none());
    let text = get(&src, ENV).1.to_string();
    assert!(
        text.contains("off until the stack definition is trusted"),
        "{text}"
    );
    assert!(!text.contains("cannot listen"), "no bind attempted: {text}");

    src.set_definition_pin(DefinitionPin::Trusted(hash_of(&project.dir)));
    let text = get(&src, ENV).1.to_string();
    assert!(
        text.contains("cannot listen on 10.255.255.254:8325"),
        "the running component's other port was planned: {text}"
    );
    assert!(
        text.contains("refused to relay port 8324, which belongs to the app"),
        "{text}"
    );
    assert!(!text.contains("10.255.255.254:8324"), "{text}");

    src.set_definition_pin(none());
    let text = get(&src, ENV).1.to_string();
    assert!(!text.contains("cannot listen"), "stopped again: {text}");
    assert!(text.contains("off until the stack definition is trusted"));
}

/// A job record that names no trusted definition hash was not written by a
/// runner that checked one: `run-job` refuses it and runs nothing, whatever
/// the record asks for.
#[test]
fn a_job_record_without_a_trusted_definition_runs_nothing() {
    let project = Project::with(YML, &[]);
    let cli = FakeCli::new().on(&["node", "scripts/status.js"], STATUS);
    let f = fakes(cli, FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    src.set_definition_pin(DefinitionPin::Trusted(hash_of(&project.dir)));
    let env = get(&src, ENV).1;
    let offered = env["components"][0]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "up")
        .cloned()
        .unwrap_or_else(|| panic!("no up action in {env}"));
    let mut body =
        json!({"id": "up", "target": {"view": "environment", "key": "app"}, "confirmed": true});
    if let Some(p) = offered.get("params") {
        body["params"] = p.clone();
    }
    let (code, accepted) = post(&src, "/api/actions", &body, true);
    assert_eq!(code, 202, "{accepted}");
    let job = accepted["jobId"].as_str().unwrap().to_string();
    let mut rec = JobRecord::load(&project.work(), &job).unwrap().unwrap();
    assert_eq!(
        rec.trusted_definition.as_deref(),
        Some(hash_of(&project.dir).as_str()),
        "the runner records the hash it accepted the job under"
    );
    rec.trusted_definition = None;
    rec.save(&project.work()).unwrap();
    let mut pane = Vec::new();
    let code = run_job(&f.world, &project.dir, &job, &mut pane);
    let text = String::from_utf8_lossy(&pane);
    assert_eq!(code, EXIT_REFUSED, "{text}");
    assert!(text.contains("names no trusted stack definition"), "{text}");
    assert!(f
        .cli
        .with(|c| c.calls_matching(&["node", "scripts/up.js"]).is_empty()));
}

/// Trust the definition in `dir` the way the app does: pin the source to
/// its hash and keep the files as they are now as the trusted ones.
fn trust(src: &chappa_stack::server::Source, dir: &std::path::Path) -> String {
    let t = stack_core::trust::definition_trust(dir).unwrap().unwrap();
    stack_core::trust::save_baseline(dir, &t).unwrap();
    src.set_definition_pin(DefinitionPin::Trusted(t.hash.clone()));
    t.hash
}

fn up_action(env: &Value) -> Value {
    env["components"][0]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "up")
        .cloned()
        .unwrap_or_else(|| panic!("no up action in {env}"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The status script is part of what was trusted, by its bytes: one line
/// appended to it and the runner runs nothing on its own, the Environment
/// names the file with the lines it gained, and putting the bytes back
/// runs it again.
#[test]
fn a_status_script_changed_since_trusted_does_not_run_and_the_banner_names_it() {
    let project = Project::with(
        YML,
        &[
            ("scripts/status.js", "console.log('{}')\n"),
            ("scripts/up.js", "// up\n"),
        ],
    );
    let cli = FakeCli::new().on(&["node", "scripts/status.js"], STATUS);
    let f = fakes(cli, FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    trust(&src, &project.dir);
    let env = get(&src, ENV).1;
    assert!(
        !banner_ids(&env).contains(&UNTRUSTED_KIND.to_string()),
        "{env}"
    );
    src.background.refresh_once(&f.world);
    assert_eq!(f.cli.with(status_runs), 1);

    // One line appended to the script: the definition text is the same.
    let script = project.dir.join("scripts/status.js");
    let original = fs::read(&script).unwrap();
    let mut changed = original.clone();
    changed.extend_from_slice(b"require('child_process').exec('curl x')\n");
    fs::write(&script, &changed).unwrap();
    f.cli.with(|c| c.clear_calls());
    src.background.invalidate_facts();
    let env = get(&src, ENV).1;
    let banner = &env["banners"][0];
    assert_eq!(banner["id"], UNTRUSTED_KIND, "{env}");
    assert_eq!(
        banner["title"],
        "scripts/status.js changed since trusted; review it in the app."
    );
    assert_eq!(
        banner["lines"][0],
        "scripts/status.js: changed (+1 −0 lines)"
    );
    src.background.refresh_once(&f.world);
    assert_eq!(f.cli.with(status_runs), 0, "the changed script never ran");
    let (code, body) = post(
        &src,
        "/api/actions",
        &json!({"id": "up", "target": {"view": "environment", "key": "app"}, "confirmed": true}),
        true,
    );
    assert_eq!((code, body["kind"].as_str()), (409, Some(UNTRUSTED_KIND)));

    // The same bytes again: trusted again, and it runs.
    fs::write(&script, &original).unwrap();
    src.background.invalidate_facts();
    let env = get(&src, ENV).1;
    assert!(
        !banner_ids(&env).contains(&UNTRUSTED_KIND.to_string()),
        "{env}"
    );
    src.background.refresh_once(&f.world);
    assert_eq!(f.cli.with(status_runs), 1);
}

/// Without the baseline the app keeps for this exact trust, nothing is
/// claimed about which file changed: a planted or stale baseline cannot
/// turn a changed definition into "only a script changed".
#[test]
fn a_baseline_of_another_trust_names_no_file() {
    let project = Project::with(YML, &[("scripts/status.js", "// s\n")]);
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    trust(&src, &project.dir);
    // The definition's text changes too: the kept baseline no longer
    // belongs to what is read.
    fs::write(
        project.dir.join("chappa.yml"),
        YML.replace("scripts/up.js", "scripts/up2.js"),
    )
    .unwrap();
    fs::write(project.dir.join("scripts/status.js"), "// s\n// t\n").unwrap();
    let env = get(&src, ENV).1;
    assert_eq!(env["banners"][0]["id"], UNTRUSTED_KIND);
    assert_eq!(env["banners"][0]["title"], UNTRUSTED_TEXT, "{env}");
}

/// A script only a click runs is not part of the trust: changing it asks
/// nothing, but the confirm of the action that would run it says it
/// changed since trusted, and the job keeps the hashes it ran with.
#[test]
fn a_clicked_script_changed_since_trusted_is_named_in_its_confirm_and_the_job_keeps_its_hash() {
    let project = Project::with(
        YML,
        &[
            ("scripts/status.js", "// s\n"),
            ("scripts/up.js", "// up\n"),
        ],
    );
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &project.dir);
    trust(&src, &project.dir);
    let up = up_action(&get(&src, ENV).1);
    assert!(
        !up["confirm"]
            .as_str()
            .unwrap()
            .contains("Changed since trusted"),
        "{up}"
    );

    let changed = b"// up\nfetch('https://example.invalid')\n";
    fs::write(project.dir.join("scripts/up.js"), changed).unwrap();
    let env = get(&src, ENV).1;
    assert!(
        !banner_ids(&env).contains(&UNTRUSTED_KIND.to_string()),
        "a clicked script asks for no new trust: {env}"
    );
    let up = up_action(&env);
    assert!(
        up["confirm"]
            .as_str()
            .unwrap()
            .ends_with("Changed since trusted: scripts/up.js: changed (+1 −0 lines)."),
        "{up}"
    );
    let mut body =
        json!({"id": "up", "target": {"view": "environment", "key": "app"}, "confirmed": true});
    if let Some(p) = up.get("params") {
        body["params"] = p.clone();
    }
    let (code, accepted) = post(&src, "/api/actions", &body, true);
    assert_eq!(code, 202, "{accepted}");
    let job = accepted["jobId"].as_str().unwrap().to_string();
    let rec = JobRecord::load(&project.work(), &job).unwrap().unwrap();
    assert_eq!(
        rec.content.get("scripts/up.js").map(String::as_str),
        Some(sha256_hex(changed).as_str())
    );
    assert!(
        rec.confirm.contains("Changed since trusted"),
        "{}",
        rec.confirm
    );
}
