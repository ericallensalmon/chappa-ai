//! A script stack's own seeds through the source: the work item page lists
//! what the `seed` script offers and takes only those names; after an up
//! the seed script runs with the item's chosen names (and never one the
//! definition does not offer); a failing seed is a warning: the job ends
//! done with warnings, the stack stays up, the item raises an alert and
//! offers to run only the failed seeds again; a saved state records the
//! seeds that applied and the ones that failed apart.

mod common;

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

use chappa_stack::records::{self, JobRecord, JobStatus};
use chappa_stack::runjob::{run_job, EXIT_DONE, EXIT_REFUSED};
use chappa_stack::server::Source;
use chappa_stack::world::{ManualClock, World};
use common::*;
use stack_core::cli::{CliOutput, FakeCli};
use stack_core::intent::ActiveRecord;
use stack_core::probe::FakeHttp;
use stack_core::script::{ScriptRuns, ScriptVerb};
use stack_core::states::SeedChoice;
use stack_core::workspace::{ItemRecord, ItemRef, SeedsRun};

const NOW: &str = "2026-11-15T12:00:00Z";

const YML: &str = "stacks:\n  app:\n    components:\n      app:\n        driver: script\n        up: [node, up.js]\n        seed: [node, seed.js]\n        seeds:\n          demo: A demo user and two orders\n          empty: Only the schema\n";

/// Two script components, each with its own seed script.
const TWO: &str = "stacks:\n  app:\n    components:\n      app:\n        driver: script\n        up: [node, up.js]\n        seed: [node, seed.js]\n        seeds:\n          demo: A demo user and two orders\n          empty: Only the schema\n      worker:\n        driver: script\n        up: [node, wup.js]\n        seed: [node, wseed.js]\n        seeds:\n          jobs: Three queued jobs\n";

fn action<'a>(list: &'a Value, id: &str) -> Option<&'a Value> {
    list.as_array()?.iter().find(|a| a["id"] == id)
}

fn work_row(src: &Source) -> Value {
    src.work.invalidate();
    src.refresh_work();
    get(src, "/api/work").1["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["key"] == "ABC-1")
        .cloned()
        .expect("the item row")
}

fn work_act(src: &Source, id: &str, params: &Value) -> (u16, Value) {
    post(
        src,
        "/api/actions",
        &json!({ "id": id, "target": { "view": "work", "key": "ABC-1" }, "params": params, "confirmed": true }),
        true,
    )
}

fn run(world: &World, dir: &Path, reply: &Value) -> (i32, String) {
    let id = reply["jobId"]
        .as_str()
        .unwrap_or_else(|| panic!("no job: {reply}"));
    let mut pane = Vec::new();
    let code = run_job(world, dir, id, &mut pane);
    (code, String::from_utf8(pane).unwrap())
}

/// The project defined by `yml` with item ABC-1 bound to slot 0, asking
/// for `seeds` of each component.
fn staged_with(yml: &str, seeds: &[(&str, &[&str])]) -> (Project, PathBuf) {
    let p = Project::with(yml, &[]);
    let item_dir: PathBuf = p.work().join("ABC-1");
    fs::create_dir_all(&item_dir).unwrap();
    let mut rec = ItemRecord::new(
        ItemRef {
            source: "tracker".into(),
            key: "ABC-1".into(),
        },
        "ABC-1",
        NOW,
    );
    for (component, names) in seeds {
        if names.is_empty() {
            continue;
        }
        rec.data_seeds.insert(
            component.to_string(),
            names
                .iter()
                .map(|s| SeedChoice {
                    name: s.to_string(),
                    params: Default::default(),
                })
                .collect(),
        );
    }
    rec.save(&item_dir).unwrap();
    let mut a = ActiveRecord::load(&gate(&p.dir)).unwrap();
    a.set(0, "ABC-1", "app-0", NOW);
    a.save(&gate(&p.dir)).unwrap();
    (p, item_dir)
}

/// The project with item ABC-1 bound to slot 0, asking for `seeds` of the
/// script component.
fn staged(seeds: &[&str]) -> (Project, PathBuf) {
    staged_with(YML, &[("app", seeds)])
}

fn item(dir: &Path) -> ItemRecord {
    ItemRecord::load(dir).unwrap().unwrap()
}

/// Accept `up` of the script component `component` from its row.
fn accept_up(src: &Source, component: &str) -> Value {
    let e = get(src, "/api/environment").1;
    let row = e["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == component)
        .unwrap()
        .clone();
    let up = action(&row["actions"], "up")
        .unwrap_or_else(|| panic!("up on the row: {row}"))
        .clone();
    let (status, reply) = post(
        src,
        "/api/actions",
        &json!({ "id": "up", "target": { "view": "environment", "key": component }, "params": up["params"], "confirmed": true }),
        true,
    );
    assert_eq!(status, 202, "{reply}");
    reply
}

/// Bring the script component up from its row, run the job.
fn up(src: &Source, f: &Fakes, dir: &Path) -> (i32, String) {
    let reply = accept_up(src, "app");
    run(&f.world, dir, &reply)
}

fn seed_calls(f: &Fakes, script: &str) -> Vec<Vec<String>> {
    f.cli
        .with(|c| c.calls_matching(&["node", script]))
        .iter()
        .map(|i| i.argv())
        .collect()
}

fn badge<'a>(row: &'a Value, text: &str) -> Option<&'a Value> {
    row["badges"].as_array()?.iter().find(|b| b["text"] == text)
}

fn seeds_banner(row: &Value) -> Option<&Value> {
    row["banners"]
        .as_array()?
        .iter()
        .find(|b| b["id"] == "seeds-ABC-1")
}

/// The item's page lists each seed the script offers, with its line, and
/// takes only those names; a listed one is accepted (the control).
#[test]
fn the_item_page_lists_a_scripts_seeds_and_refuses_an_unknown_seed_name() {
    let (p, item_dir) = staged(&[]);
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &p.dir);
    let r = work_row(&src);
    let set = action(&r["actions"], "set-seeds")
        .unwrap_or_else(|| panic!("set-seeds on the item: {}", r["actions"]))
        .clone();
    assert_eq!(
        set["inputs"][0]["options"],
        json!([
            { "value": "app/demo", "label": "app: demo — A demo user and two orders" },
            { "value": "app/empty", "label": "app: empty — Only the schema" },
        ])
    );
    for bad in ["app/bogus", "app/demo; rm -rf /", "app/-rf", "other/demo"] {
        let (status, body) = work_act(&src, "set-seeds", &json!({ "seeds": [bad] }));
        assert_eq!(
            (status, body["kind"].as_str()),
            (400, Some("bad-input")),
            "{bad}: {body}"
        );
    }
    assert!(item(&item_dir).data_seeds.is_empty());
    let (status, body) = work_act(&src, "set-seeds", &json!({ "seeds": ["app/demo"] }));
    assert_eq!(status, 200, "{body}");
    assert_eq!(item(&item_dir).data_seeds["app"][0].name, "demo");
}

/// After an up, the seed script runs with the chosen names, after the up
/// script; a name the item holds that the definition does not offer is
/// never passed on.
#[test]
fn after_up_the_seed_script_runs_with_only_the_offered_names_the_item_chose() {
    let (p, item_dir) = staged(&["demo", "--evil", "empty", "demo"]);
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &p.dir);
    let (code, pane) = up(&src, &f, &p.dir);
    assert_eq!(code, EXIT_DONE, "{pane}");
    assert_eq!(
        seed_calls(&f, "seed.js"),
        [["node", "seed.js", "demo", "empty"]]
    );
    let lines = f.cli.with(|c| c.lines());
    let up_at = lines.iter().position(|l| l.contains("up.js")).unwrap();
    let seed_at = lines.iter().position(|l| l.contains("seed.js")).unwrap();
    assert!(up_at < seed_at, "{lines:?}");
    let run = &item(&item_dir).seeds_run["app"];
    assert!(run.ok, "{run:?}");
    assert_eq!(run.seeds, ["demo", "empty"]);
    // The seed run is not a verb: the script's last verb is still `up`.
    let runs = ScriptRuns::load(&p.work(), "app-0");
    assert_eq!(runs.components["app"].verb, ScriptVerb::Up);
    // Without a chosen seed, no seed script runs (the control for the
    // filter above: nothing is invented either).
    let (p, _) = staged(&[]);
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &p.dir);
    let (code, pane) = up(&src, &f, &p.dir);
    assert_eq!(code, EXIT_DONE, "{pane}");
    assert!(seed_calls(&f, "seed.js").is_empty());
}

/// A failing seed is a warning: the job ends done with warnings (exit code
/// 0, its own status, never plain `done`), the up it followed stands, the
/// Environment's last-job alert is amber and names it, agents reading the
/// job see `outcome: "warnings"` with the list, the pane's record gets a
/// summary saying so, and the item carries an amber badge and an alert
/// banner with the log and Run seeds again.
#[test]
fn a_failing_seed_ends_the_job_done_with_warnings_and_raises_an_alert_on_the_item() {
    let (p, item_dir) = staged(&["demo"]);
    let f = fakes(
        FakeCli::new().failing(&["node", "seed.js"], 3, "no database yet"),
        FakeHttp::default(),
    );
    let src = source(f.world.clone(), &p.dir);
    let reply = accept_up(&src, "app");
    let id = reply["jobId"].as_str().unwrap().to_string();
    let (code, pane) = run(&f.world, &p.dir, &reply);
    assert_eq!(code, EXIT_DONE, "{pane}");
    assert!(pane.contains("done with warnings"), "{pane}");
    assert!(
        pane.contains("\u{1b}]777;summary;**Done with warnings.**"),
        "{pane}"
    );
    // The up stands.
    let runs = ScriptRuns::load(&p.work(), "app-0");
    assert_eq!(runs.components["app"].verb, ScriptVerb::Up);
    assert!(runs.components["app"].ok);

    // The job record and what agents read of it.
    let rec = JobRecord::load(&p.work(), &id).unwrap().unwrap();
    assert_eq!(rec.status, JobStatus::DoneWithWarnings);
    assert_eq!(rec.status.as_str(), "done-with-warnings");
    assert_eq!(rec.exit_code, Some(EXIT_DONE));
    assert_eq!(rec.warnings.len(), 1, "{:?}", rec.warnings);
    assert!(
        rec.warnings[0].starts_with("app: seeds demo failed: ")
            && rec.warnings[0].contains("exited with code 3"),
        "{:?}",
        rec.warnings
    );
    let (status, state) = get(&src, &format!("/api/jobs/{id}"));
    assert_eq!(status, 200);
    assert_eq!(state["state"], "done", "{state}");
    assert_eq!(state["outcome"], "warnings", "{state}");
    assert_eq!(state["warnings"], json!(rec.warnings), "{state}");
    assert!(
        state["summary"]
            .as_str()
            .unwrap()
            .starts_with("Done with warnings: app: seeds demo failed"),
        "{state}"
    );
    // The app's exit report hears the same.
    let (status, answer) = post(
        &src,
        &format!("/api/jobs/{id}"),
        &json!({ "exitCode": 0, "endedUtc": NOW, "output": "" }),
        true,
    );
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["outcome"], "warnings", "{answer}");
    assert_eq!(answer["warnings"], json!(rec.warnings), "{answer}");
    assert_eq!(
        JobRecord::load(&p.work(), &id).unwrap().unwrap().status,
        JobStatus::DoneWithWarnings
    );

    // The Environment: the last job is amber and says why.
    let (_, env) = get(&src, "/api/environment");
    assert_eq!(env["job"]["last"]["status"], "done-with-warnings");
    assert_eq!(env["job"]["last"]["warnings"], json!(rec.warnings));
    let alert = env["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "job")
        .expect("a job alert");
    assert_eq!(alert["severity"], "warn", "{alert}");
    let text = alert["text"].as_str().unwrap();
    assert!(
        text.contains("done with warnings") && text.contains("app: seeds demo failed"),
        "{alert}"
    );

    // The item: how it went, an amber badge, the alert banner.
    let seeds = &item(&item_dir).seeds_run["app"];
    assert!(!seeds.ok);
    assert_eq!(seeds.failed_seeds(), ["demo"]);
    assert_eq!(seeds.job.as_deref(), Some(id.as_str()));
    assert!(
        seeds
            .error
            .as_deref()
            .unwrap_or("")
            .contains("exited with code 3"),
        "{seeds:?}"
    );
    let r = work_row(&src);
    let b = badge(&r, "app: seeds failed").unwrap_or_else(|| panic!("{}", r["badges"]));
    assert_eq!(b["tone"], "warn");
    let banner = seeds_banner(&r).unwrap_or_else(|| panic!("{}", r["banners"]));
    assert_eq!(banner["tone"], "warn");
    assert!(
        banner["lines"][0]
            .as_str()
            .unwrap()
            .starts_with("app: demo — "),
        "{banner}"
    );
    let again = action(&banner["actions"], "seeds-again").expect("Run seeds again");
    assert_eq!(again["mutates"], true);
    assert!(
        again["confirm"].as_str().unwrap().contains("app: demo"),
        "{again}"
    );
    let log = action(&banner["actions"], "seed-log").expect("the seed log");
    assert_eq!(log["kind"], "terminal");
    assert_eq!(
        log["command"][2],
        JobRecord::log_path(&p.work(), &id).display().to_string()
    );
    // A job that ended done says nothing more (the control).
    let mut plain = rec.clone();
    plain.status = JobStatus::Done;
    plain.warnings.clear();
    let state = records::api_state(&plain, false);
    assert_eq!(state["state"], "done");
    assert!(state.get("outcome").is_none() && state.get("warnings").is_none());
}

/// Run seeds again runs only the seeds that failed: one component's seed
/// script failed and the other's applied, so only the failed one runs
/// again; once it applies, the alert is gone and the job is plainly done.
#[test]
fn run_seeds_again_runs_only_the_failed_seeds_and_clears_the_alert() {
    let (p, item_dir) = staged_with(TWO, &[("app", &["demo"]), ("worker", &["jobs"])]);
    let f = fakes(
        FakeCli::new().failing(&["node", "wseed.js"], 2, "queue not ready"),
        FakeHttp::default(),
    );
    let src = source(f.world.clone(), &p.dir);
    for c in ["app", "worker"] {
        let reply = accept_up(&src, c);
        let (code, pane) = run(&f.world, &p.dir, &reply);
        assert_eq!(code, EXIT_DONE, "{c}: {pane}");
    }
    let rec = item(&item_dir);
    assert!(rec.seeds_run["app"].ok);
    assert_eq!(rec.seeds_run["worker"].failed_seeds(), ["jobs"]);
    let r = work_row(&src);
    let banner = seeds_banner(&r).expect("the alert");
    let again = action(&banner["actions"], "seeds-again").unwrap().clone();
    assert!(
        again["confirm"].as_str().unwrap().contains("worker: jobs")
            && !again["confirm"].as_str().unwrap().contains("app: demo"),
        "{again}"
    );

    // It is confirmed like any run.
    let (status, body) = post(
        &src,
        "/api/actions",
        &json!({ "id": "seeds-again", "target": { "view": "work", "key": "ABC-1" }, "params": again["params"] }),
        true,
    );
    assert_eq!(
        (status, body["kind"].as_str()),
        (409, Some("confirmation-required"))
    );

    f.cli
        .0
        .lock()
        .unwrap()
        .add(&["node", "wseed.js"], CliOutput::success(""));
    f.cli.with(|c| c.clear_calls());
    let (status, reply) = work_act(&src, "seeds-again", &again["params"]);
    assert_eq!(status, 202, "{reply}");
    let id = reply["jobId"].as_str().unwrap().to_string();
    let (code, pane) = run(&f.world, &p.dir, &reply);
    assert_eq!(code, EXIT_DONE, "{pane}");
    assert_eq!(seed_calls(&f, "wseed.js"), [["node", "wseed.js", "jobs"]]);
    assert!(
        seed_calls(&f, "seed.js").is_empty(),
        "the applied seeds stay"
    );
    // Nothing else ran: no up of either component.
    let lines = f.cli.with(|c| c.lines());
    assert!(!lines.iter().any(|l| l.contains("up.js")), "{lines:?}");
    let job = JobRecord::load(&p.work(), &id).unwrap().unwrap();
    assert_eq!(job.status, JobStatus::Done);
    assert!(job.warnings.is_empty());
    let rec = item(&item_dir);
    assert!(rec.seeds_run["worker"].ok, "{:?}", rec.seeds_run);
    assert_eq!(rec.seeds_run["worker"].job.as_deref(), Some(id.as_str()));
    assert!(rec.seeds_run["app"].ok);
    let r = work_row(&src);
    assert!(seeds_banner(&r).is_none(), "{}", r["banners"]);
    assert_eq!(badge(&r, "worker: seeds jobs").unwrap()["tone"], "muted");
}

/// Run seeds again is offered and accepted only while the item is the
/// slot's, only for seeds that failed, and only names the definition
/// offers and the item still chooses: a failed name planted in the
/// item's record that the definition does not offer never reaches the
/// seed script, and a call's own params add nothing.
#[test]
fn run_seeds_again_runs_only_offered_failed_names_and_only_while_the_item_is_active() {
    let (p, item_dir) = staged(&["demo", "--evil"]);
    let mut rec = item(&item_dir);
    rec.seeds_run.insert(
        "app".into(),
        SeedsRun {
            seeds: vec!["demo".into(), "--evil".into(), "empty".into()],
            ok: false,
            ended_utc: NOW.into(),
            error: Some("exited with code 3".into()),
            failed: Vec::new(),
            job: None,
        },
    );
    rec.save(&item_dir).unwrap();
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &p.dir);
    let r = work_row(&src);
    let banner = seeds_banner(&r).expect("the alert");
    // No job id on record: no log to offer.
    assert!(action(&banner["actions"], "seed-log").is_none());
    let again = action(&banner["actions"], "seeds-again").unwrap().clone();
    let (status, reply) = work_act(
        &src,
        "seeds-again",
        &json!({ "item": "ABC-1", "seeds": { "app": ["--evil", "empty"] } }),
    );
    assert_eq!(status, 202, "{reply}");
    let (code, pane) = run(&f.world, &p.dir, &reply);
    assert_eq!(code, EXIT_DONE, "{pane}");
    // `--evil` is not offered, `empty` is not chosen: only `demo` runs.
    assert_eq!(seed_calls(&f, "seed.js"), [["node", "seed.js", "demo"]]);
    assert!(
        again["confirm"].as_str().unwrap().contains("app: demo."),
        "{again}"
    );

    // Not the slot's: not offered, and refused.
    let mut rec = item(&item_dir);
    rec.seeds_run.get_mut("app").unwrap().ok = false;
    rec.save(&item_dir).unwrap();
    unbind_all(&p.dir);
    let r = work_row(&src);
    let banner = seeds_banner(&r).expect("the alert stays");
    assert!(
        action(&banner["actions"], "seeds-again").is_none(),
        "{banner}"
    );
    let (status, body) = work_act(&src, "seeds-again", &json!({ "item": "ABC-1" }));
    assert_eq!(
        (status, body["kind"].as_str()),
        (409, Some("not-offered")),
        "{body}"
    );
}

/// A Run seeds again job checks again when it runs: once the item left the
/// slot, or no longer chooses the seed, it runs none.
#[test]
fn a_seeds_again_job_runs_nothing_once_the_item_left_the_slot() {
    let (p, item_dir) = staged(&["demo"]);
    let mut rec = item(&item_dir);
    rec.seeds_run.insert(
        "app".into(),
        SeedsRun {
            seeds: vec!["demo".into()],
            ok: false,
            ended_utc: NOW.into(),
            error: None,
            failed: Vec::new(),
            job: None,
        },
    );
    rec.save(&item_dir).unwrap();
    let f = fakes(FakeCli::new(), FakeHttp::default());
    let src = source(f.world.clone(), &p.dir);
    let (status, reply) = work_act(&src, "seeds-again", &json!({ "item": "ABC-1" }));
    assert_eq!(status, 202, "{reply}");
    unbind_all(&p.dir);
    let (code, pane) = run(&f.world, &p.dir, &reply);
    assert_eq!(code, EXIT_REFUSED, "{pane}");
    assert!(seed_calls(&f, "seed.js").is_empty());

    // Accepted while chosen, no longer chosen when it runs.
    bind(&p.dir, 0, "ABC-1", "app-0");
    let (status, reply) = work_act(&src, "seeds-again", &json!({ "item": "ABC-1" }));
    assert_eq!(status, 202, "{reply}");
    let mut rec = item(&item_dir);
    rec.data_seeds.clear();
    rec.save(&item_dir).unwrap();
    let (code, pane) = run(&f.world, &p.dir, &reply);
    assert_eq!(code, EXIT_REFUSED, "{pane}");
    assert!(pane.contains("no seed was run"), "{pane}");
    assert!(seed_calls(&f, "seed.js").is_empty());
}

/// A saved state records the seeds the script last applied for the item,
/// and the ones that failed apart.
#[test]
fn a_saved_state_records_the_seeds_applied_and_failed_apart() {
    let (p, item_dir) = staged_with(TWO, &[("app", &["demo"]), ("worker", &["jobs"])]);
    let mut f = fakes(
        FakeCli::new().failing(&["node", "wseed.js"], 2, "queue not ready"),
        FakeHttp::default(),
    );
    f.world.clock = ManualClock::at(NOW);
    let src = source(f.world.clone(), &p.dir);
    for c in ["app", "worker"] {
        let reply = accept_up(&src, c);
        let (code, pane) = run(&f.world, &p.dir, &reply);
        assert_eq!(code, EXIT_DONE, "{c}: {pane}");
    }
    let r = work_row(&src);
    let save = action(&r["actions"], "save-state")
        .expect("Save state on the active item")
        .clone();
    let (status, reply) = work_act(&src, "save-state", &save["params"]);
    assert_eq!(status, 202, "{reply}");
    let (code, pane) = run(&f.world, &p.dir, &reply);
    assert_eq!(code, EXIT_DONE, "{pane}");
    let state: Value = serde_json::from_str(
        &fs::read_to_string(item_dir.join("states/20261115T120000Z.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["components"]["app"]["seeds"], json!(["demo"]));
    assert!(state["components"]["app"].get("seedsFailed").is_none());
    assert!(state["components"]["worker"].get("seeds").is_none());
    assert_eq!(
        state["components"]["worker"]["seedsFailed"],
        json!(["jobs"])
    );
}
