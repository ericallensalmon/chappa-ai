//! A script stack's own seeds through the source: the work item page lists
//! what the `seed` script offers and takes only those names; after an up
//! the seed script runs with the item's chosen names (and never one the
//! definition does not offer); a failing seed is reported on the item and
//! fails the job without stopping the stack; a saved state records the
//! seeds that were applied.

mod common;

use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

use chappa_stack::runjob::{run_job, EXIT_DONE, EXIT_FAILED};
use chappa_stack::server::Source;
use chappa_stack::world::{ManualClock, World};
use common::*;
use stack_core::cli::FakeCli;
use stack_core::intent::ActiveRecord;
use stack_core::probe::FakeHttp;
use stack_core::script::{ScriptRuns, ScriptVerb};
use stack_core::states::SeedChoice;
use stack_core::workspace::{ItemRecord, ItemRef};

const NOW: &str = "2026-11-15T12:00:00Z";

const YML: &str = "stacks:\n  app:\n    components:\n      app:\n        driver: script\n        up: [node, up.js]\n        seed: [node, seed.js]\n        seeds:\n          demo: A demo user and two orders\n          empty: Only the schema\n";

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

/// The project with item ABC-1 bound to slot 0, asking for `seeds` of the
/// script component.
fn staged(seeds: &[&str]) -> (Project, PathBuf) {
    let p = Project::with(YML, &[]);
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
    if !seeds.is_empty() {
        rec.data_seeds.insert(
            "app".into(),
            seeds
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

fn item(dir: &Path) -> ItemRecord {
    ItemRecord::load(dir).unwrap().unwrap()
}

/// Bring the script component up from its row, run the job.
fn up(src: &Source, f: &Fakes, dir: &Path) -> (i32, String) {
    let e = get(src, "/api/environment").1;
    let row = e["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "app")
        .unwrap()
        .clone();
    let up = action(&row["actions"], "up")
        .unwrap_or_else(|| panic!("up on the row: {row}"))
        .clone();
    let (status, reply) = post(
        src,
        "/api/actions",
        &json!({ "id": "up", "target": { "view": "environment", "key": "app" }, "params": up["params"], "confirmed": true }),
        true,
    );
    assert_eq!(status, 202, "{reply}");
    run(&f.world, dir, &reply)
}

fn seed_calls(f: &Fakes) -> Vec<Vec<String>> {
    f.cli
        .with(|c| c.calls_matching(&["node", "seed.js"]))
        .iter()
        .map(|i| i.argv())
        .collect()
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
    assert_eq!(seed_calls(&f), [["node", "seed.js", "demo", "empty"]]);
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
    assert!(seed_calls(&f).is_empty());
}

/// A failing seed is reported on the item and fails the job, but the up
/// it followed stands.
#[test]
fn a_failing_seed_is_reported_on_the_item_and_leaves_the_stack_up() {
    let (p, item_dir) = staged(&["demo"]);
    let f = fakes(
        FakeCli::new().failing(&["node", "seed.js"], 3, "no database yet"),
        FakeHttp::default(),
    );
    let src = source(f.world.clone(), &p.dir);
    let (code, pane) = up(&src, &f, &p.dir);
    assert_eq!(code, EXIT_FAILED, "{pane}");
    assert!(pane.contains("the item's seeds did not all run"), "{pane}");
    let runs = ScriptRuns::load(&p.work(), "app-0");
    assert_eq!(runs.components["app"].verb, ScriptVerb::Up);
    assert!(runs.components["app"].ok);
    let run = &item(&item_dir).seeds_run["app"];
    assert!(!run.ok);
    assert!(
        run.error
            .as_deref()
            .unwrap_or("")
            .contains("exited with code 3"),
        "{run:?}"
    );
    let r = work_row(&src);
    let badges: Vec<&str> = r["badges"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|b| b["text"].as_str())
        .collect();
    assert!(badges.contains(&"app: seeds failed"), "{badges:?}");
}

/// A saved state records the seeds the script last applied for the item.
#[test]
fn a_saved_state_records_the_seeds_the_script_applied() {
    let (p, item_dir) = staged(&["demo"]);
    let mut f = fakes(FakeCli::new(), FakeHttp::default());
    f.world.clock = ManualClock::at(NOW);
    let src = source(f.world.clone(), &p.dir);
    let (code, pane) = up(&src, &f, &p.dir);
    assert_eq!(code, EXIT_DONE, "{pane}");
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
}
