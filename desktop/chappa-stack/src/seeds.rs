//! Which state seeds a work item asks for, chosen on its overlay.
//!
//! A component's `data.stateSeeds` are named scenarios (argv hooks, some
//! with `{param:x}` placeholders). An item records the ones it wants in
//! `item.json` `dataSeeds`; they are replayed after scrub and seed when
//! the component's data is rebuilt from its recipe, and every saved state
//! records them.
//!
//! A script component offers seeds of its own: its `seeds:` (name → one
//! line), run by its `seed` script with the chosen names appended after
//! up, resume and a rebuild of it. They are chosen the same way; only a
//! name it offers is ever passed to the script.
//!
//! | action | where | does |
//! |---|---|---|
//! | `set-seeds` | overlay, when a component of the stack defines state seeds | an endpoint with inputs: a `multi` listing every `<component>/<seed>`, and one `text` input per `{param:x}` of each seed; the call writes `dataSeeds` (nothing runs) |
//! | `seeds-again` | the item's failed-seeds banner, while the item is the slot's | a job (it holds the instance, confirmed like other runs) that runs only the seeds that failed, through the same seed path; only names the item still chooses and the definition offers |
//! | `seed-log` | the same banner | a terminal following the log of the job that ran them |
//!
//! **A failed seed is a warning.** The job it ran in ends `done with
//! warnings` (never `failed`): the stack stays up. The item carries an
//! amber `<component>: seeds failed` badge and a banner naming each failed
//! seed and why; a saved state records the seeds that applied and the
//! ones that failed apart.
//!
//! Input names: `seeds` for the choice; `param:<component>/<seed>/<name>`
//! for a parameter. Every value is checked here again (the app checks it
//! against the inputs first): a choice must be one offered, a chosen
//! seed's parameter must be given, printable, at most [`PARAM_CAP`]
//! characters. Parameters only ever fill one argv word; no shell sees them.

use indexmap::IndexMap;
use serde_json::{json, Value};
use std::path::Path;

use stack_core::definition::{DataStrategy, DriverKind};
use stack_core::placeholders::{references, Placeholder};
use stack_core::states::{RecipeRecord, SeedChoice};
use stack_core::workspace::ItemRecord;

use crate::project::Loaded;
use crate::workspaces::{refused, Accepted};

pub const SET_SEEDS_ID: &str = "set-seeds";
/// The failed-seeds alert's action that runs them once more.
pub const SEEDS_AGAIN_ID: &str = "seeds-again";
/// The failed-seeds alert's terminal that follows the job's log.
pub const SEED_LOG_ID: &str = "seed-log";
/// The `multi` input's name.
pub const SEEDS_INPUT: &str = "seeds";
/// The prefix of a parameter input's name.
pub const PARAM_INPUT_PREFIX: &str = "param:";
/// The longest parameter value kept.
pub const PARAM_CAP: usize = 200;

/// One state seed a component defines, with the parameters its argv uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedDef {
    pub component: String,
    pub name: String,
    pub params: Vec<String>,
    /// A script component's one line saying what the seed puts in.
    pub description: Option<String>,
}

impl SeedDef {
    /// `<component>/<seed>`: the option value.
    pub fn value(&self) -> String {
        format!("{}/{}", self.component, self.name)
    }

    fn param_input(&self, param: &str) -> String {
        format!("{PARAM_INPUT_PREFIX}{}/{param}", self.value())
    }
}

/// Every state seed of the stack, in definition order.
pub fn seed_defs(loaded: &Loaded) -> Vec<SeedDef> {
    let mut out = Vec::new();
    for (component, def) in &loaded.stack.components {
        let Some(d) = &def.data else {
            continue;
        };
        for (name, argv) in &d.state_seeds {
            let mut params: Vec<String> = Vec::new();
            for word in argv {
                for p in references(word).unwrap_or_default() {
                    if let Placeholder::Param(x) = p {
                        if !params.contains(&x) {
                            params.push(x);
                        }
                    }
                }
            }
            out.push(SeedDef {
                component: component.clone(),
                name: name.clone(),
                params,
                description: None,
            });
        }
    }
    // A script component's own seeds, which its `seed` script runs.
    for (component, def) in &loaded.stack.components {
        if def.driver != DriverKind::Script || def.seed.is_none() {
            continue;
        }
        for (name, line) in &def.seeds {
            out.push(SeedDef {
                component: component.clone(),
                name: name.clone(),
                params: Vec::new(),
                description: Some(line.clone()).filter(|l| !l.trim().is_empty()),
            });
        }
    }
    out
}

/// How `d` is listed: `component: name`, and a script seed's line.
fn option_label(d: &SeedDef) -> String {
    match &d.description {
        Some(line) => format!("{}: {} — {line}", d.component, d.name),
        None => format!("{}: {}", d.component, d.name),
    }
}

/// "db: three-categories (count 3)", per chosen seed; "none".
pub fn describe(rec: &ItemRecord) -> String {
    let parts: Vec<String> = rec
        .data_seeds
        .iter()
        .flat_map(|(c, list)| {
            list.iter().map(move |s| {
                if s.params.is_empty() {
                    format!("{c}: {}", s.name)
                } else {
                    format!(
                        "{c}: {} ({})",
                        s.name,
                        s.params
                            .iter()
                            .map(|(k, v)| format!("{k} {v}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            })
        })
        .collect();
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join("; ")
    }
}

/// The `set-seeds` action of `rec`'s overlay, when the stack has any state
/// seeds. Its defaults are what the item asks for now.
pub fn overlay_action(loaded: &Loaded, rec: &ItemRecord) -> Option<Value> {
    let defs = seed_defs(loaded);
    if defs.is_empty() {
        return None;
    }
    let chosen = |d: &SeedDef| {
        rec.data_seeds
            .get(&d.component)
            .and_then(|l| l.iter().find(|s| s.name == d.name))
    };
    let mut inputs = vec![json!({
        "name": SEEDS_INPUT,
        "label": "State seeds",
        "kind": "multi",
        "options": defs
            .iter()
            .map(|d| json!({ "value": d.value(), "label": option_label(d) }))
            .collect::<Vec<_>>(),
        "default": defs
            .iter()
            .filter(|d| chosen(d).is_some())
            .map(SeedDef::value)
            .collect::<Vec<_>>(),
    })];
    for d in &defs {
        for p in &d.params {
            let mut input = json!({
                "name": d.param_input(p),
                "label": format!("{}: {} — {p}", d.component, d.name),
                "kind": "text",
                "max": PARAM_CAP,
            });
            if let Some(v) = chosen(d).and_then(|s| s.params.get(p)) {
                input["default"] = Value::String(v.clone());
            }
            inputs.push(input);
        }
    }
    Some(json!({
        "kind": "endpoint",
        "id": SET_SEEDS_ID,
        "label": "State seeds",
        "mutates": true,
        "confirm": format!(
            "Set the state seeds {} asks for (now: {}). They run after scrub and seed whenever a component's data is rebuilt from its recipe (a resume, or an up while the item is active); a script component's run through its seed script after up, resume or a rebuild of it. Every saved state records them. A parameter is needed only for a seed that is chosen.",
            rec.item_ref.key,
            describe(rec)
        ),
        "params": {},
        "inputs": inputs,
    }))
}

fn printable(v: &str) -> bool {
    !v.chars().any(char::is_control)
}

/// Accept (or refuse) `set-seeds`: check the values against the stack's
/// seeds and write them to `item.json`.
pub fn accept(
    loaded: &Loaded,
    dir: &Path,
    rec: &mut ItemRecord,
    params: &Value,
    confirmed: bool,
    now_utc: &str,
) -> Accepted {
    let defs = seed_defs(loaded);
    if defs.is_empty() {
        return refused(409, "not-offered", "this stack defines no state seeds");
    }
    if !confirmed {
        return refused(
            409,
            "confirmation-required",
            "a mutating action must be confirmed",
        );
    }
    let picked: Vec<&str> = match params.get(SEEDS_INPUT) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => {
            let mut out = Vec::new();
            for v in list {
                let Some(s) = v.as_str() else {
                    return refused(400, "bad-input", "`seeds` must be a list of strings");
                };
                out.push(s);
            }
            out
        }
        Some(_) => return refused(400, "bad-input", "`seeds` must be a list of strings"),
    };
    let mut seeds: IndexMap<String, Vec<SeedChoice>> = IndexMap::new();
    for value in picked {
        let Some(d) = defs.iter().find(|d| d.value() == value) else {
            return refused(
                400,
                "bad-input",
                format!("`{value}` is not a state seed of this stack"),
            );
        };
        let list = seeds.entry(d.component.clone()).or_default();
        if list.iter().any(|s| s.name == d.name) {
            continue;
        }
        let mut chosen = SeedChoice {
            name: d.name.clone(),
            params: IndexMap::new(),
        };
        for p in &d.params {
            let raw = params.get(d.param_input(p)).and_then(Value::as_str);
            let v = raw.map(str::trim).unwrap_or("");
            if v.is_empty() {
                return refused(
                    400,
                    "bad-input",
                    format!("{}: {} needs a value for {p}", d.component, d.name),
                );
            }
            if v.chars().count() > PARAM_CAP || !printable(v) {
                return refused(
                    400,
                    "bad-input",
                    format!(
                        "{}: {} — {p} must be printable and at most {PARAM_CAP} characters",
                        d.component, d.name
                    ),
                );
            }
            chosen.params.insert(p.clone(), v.to_string());
        }
        list.push(chosen);
    }
    rec.data_seeds = seeds;
    rec.updated_utc = now_utc.to_string();
    if let Err(e) = rec.save(dir) {
        return refused(500, "workspace", e);
    }
    Accepted::Done(format!(
        "{} asks for these state seeds: {}",
        rec.item_ref.key,
        describe(rec)
    ))
}

// ------------------------------------------------------- failed seeds

/// The seeds of `rec` that failed when they last ran and may run again:
/// per component, the names the item still chooses and the definition
/// still offers, in the item's order, each once.
pub fn failed_offered(loaded: &Loaded, rec: &ItemRecord) -> IndexMap<String, Vec<String>> {
    let defs = seed_defs(loaded);
    let mut out: IndexMap<String, Vec<String>> = IndexMap::new();
    for (c, run) in &rec.seeds_run {
        let failed = run.failed_seeds();
        let mut names: Vec<String> = Vec::new();
        for s in rec.data_seeds.get(c).into_iter().flatten() {
            let offered = defs.iter().any(|d| &d.component == c && d.name == s.name);
            if offered && failed.contains(&s.name) && !names.contains(&s.name) {
                names.push(s.name.clone());
            }
        }
        if !names.is_empty() {
            out.insert(c.clone(), names);
        }
    }
    out
}

/// What a `Run seeds again` job runs, checked against the definition and
/// the item as they are when it runs: the script components' seed names,
/// and the recipe components' state seeds (with the item's parameters).
/// A name the definition no longer offers, or the item no longer chooses,
/// is left out.
#[allow(clippy::type_complexity)]
pub fn rerun_split(
    loaded: &Loaded,
    rec: &ItemRecord,
    wanted: &IndexMap<String, Vec<String>>,
) -> (
    Vec<(String, Vec<String>)>,
    Vec<(String, Option<RecipeRecord>)>,
) {
    let mut scripts = Vec::new();
    let mut recipes = Vec::new();
    for (c, names) in wanted {
        let Some(def) = loaded.stack.components.get(c) else {
            continue;
        };
        let chosen: Vec<&SeedChoice> = rec
            .data_seeds
            .get(c)
            .into_iter()
            .flatten()
            .filter(|s| names.contains(&s.name))
            .collect();
        if def.driver == DriverKind::Script && def.seed.is_some() {
            let mut list: Vec<String> = Vec::new();
            for s in chosen {
                if def.seeds.contains_key(&s.name) && !list.contains(&s.name) {
                    list.push(s.name.clone());
                }
            }
            if !list.is_empty() {
                scripts.push((c.clone(), list));
            }
            continue;
        }
        let Some(d) = def
            .data
            .as_ref()
            .filter(|d| d.strategy == DataStrategy::Recipe)
        else {
            continue;
        };
        let mut seeds: Vec<SeedChoice> = Vec::new();
        for s in chosen {
            if d.state_seeds.contains_key(&s.name) && !seeds.iter().any(|x| x.name == s.name) {
                seeds.push(s.clone());
            }
        }
        if !seeds.is_empty() {
            recipes.push((
                c.clone(),
                Some(RecipeRecord {
                    seeds,
                    ..Default::default()
                }),
            ));
        }
    }
    (scripts, recipes)
}

/// "app: demo, empty — exited with code 3", per component whose seeds did
/// not all apply.
fn failed_lines(rec: &ItemRecord) -> Vec<String> {
    rec.seeds_run
        .iter()
        .filter(|(_, r)| !r.ok)
        .map(|(c, r)| {
            let names = r.failed_seeds().join(", ");
            let why: String = r
                .error
                .as_deref()
                .unwrap_or("it failed")
                .chars()
                .take(300)
                .collect();
            format!("{c}: {names} — {why}")
        })
        .collect()
}

/// The `Run seeds again` confirm.
fn again_confirm(rec: &ItemRecord, wanted: &IndexMap<String, Vec<String>>) -> String {
    let list: Vec<String> = wanted
        .iter()
        .map(|(c, names)| format!("{c}: {}", names.join(", ")))
        .collect();
    format!(
        "Run the seeds of {} that failed once more: {}. Only these run, through the same seed scripts as after an up, on the data as it is now; nothing is stopped or rebuilt.",
        rec.item_ref.key,
        list.join("; ")
    )
}

/// The item's alert while some of its seeds failed: an amber banner that
/// says which and why, with the log of the job that ran them and, while
/// the item is the slot's, `Run seeds again`.
pub fn failed_banner(exe: &Path, loaded: &Loaded, rec: &ItemRecord, active: bool) -> Option<Value> {
    let lines = failed_lines(rec);
    if lines.is_empty() {
        return None;
    }
    let mut actions = Vec::new();
    let wanted = failed_offered(loaded, rec);
    if active && !wanted.is_empty() {
        actions.push(json!({
            "kind": "endpoint",
            "id": SEEDS_AGAIN_ID,
            "label": "Run seeds again",
            "mutates": true,
            "confirm": again_confirm(rec, &wanted),
            "params": { "item": rec.key },
        }));
    }
    let work_dir = loaded.work_dir();
    let job = rec
        .seeds_run
        .values()
        .filter(|r| !r.ok)
        .filter_map(|r| r.job.as_deref())
        .find(|j| crate::records::is_job_id(j));
    if let Some(job) = job {
        let log = crate::records::JobRecord::log_path(&work_dir, job);
        actions.push(json!({
            "kind": "terminal",
            "id": SEED_LOG_ID,
            "label": "Seed log",
            "cwd": loaded.dir.display().to_string(),
            "command": [exe.display().to_string(), "follow", log.display().to_string()],
        }));
    }
    Some(json!({
        "id": format!("seeds-{}", rec.key),
        "tone": "warn",
        "title": format!("{}: seeds failed; the stack is up without their data", rec.item_ref.key),
        "lines": lines,
        "actions": actions,
    }))
}

/// Accept (or refuse) `Run seeds again`: a job that runs only the seeds
/// that failed, the ones offered now, while the item is the slot's.
pub fn accept_again(loaded: &Loaded, rec: &ItemRecord, confirmed: bool) -> Accepted {
    if loaded.binding.item.as_deref() != Some(rec.key.as_str()) {
        return refused(
            409,
            "not-offered",
            format!(
                "{} is not active in slot {}; its seeds run on the stack the slot runs for it",
                rec.item_ref.key, loaded.slot
            ),
        );
    }
    let wanted = failed_offered(loaded, rec);
    if wanted.is_empty() {
        return refused(
            409,
            "not-offered",
            format!("{} has no failed seed to run again", rec.item_ref.key),
        );
    }
    if !confirmed {
        return refused(
            409,
            "confirmation-required",
            "a mutating action must be confirmed",
        );
    }
    crate::workspaces::job(
        SEEDS_AGAIN_ID,
        &rec.key,
        "Run seeds again",
        again_confirm(rec, &wanted),
        crate::records::JobWork::Seeds {
            item: rec.key.clone(),
            seeds: wanted,
        },
    )
}
