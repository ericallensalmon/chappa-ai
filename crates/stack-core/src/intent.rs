//! What each instance is *meant* to be running.
//!
//! Status alone cannot tell a crashed service from one somebody stopped on
//! purpose, and a health check cannot either (it only says how to judge a
//! running one). So every verb that changes an instance — up, start, stop,
//! down, a mode switch — writes the desired state of every component here,
//! and status compares it with what the engine reports: not running but
//! wanted is `stopped-problem`, not running and not wanted is
//! `stopped-idle`. A component stopped by hand outside the stack keeps its
//! recorded intent and therefore shows as a problem until it is started
//! again or stopped through the stack. That is deliberate: the stack's own
//! view is the source of truth.
//!
//! The intent record is a file under the stack project's work folder
//! (`.work/instances/<stack>-<slot>.json`), written atomically (temp file +
//! rename) so a crash mid-write leaves the previous record, never a
//! truncated one.
//!
//! The active work item per slot ([`ActiveRecord`]) decides which item's
//! folders a stack builds from and which folders its safety blocks cover,
//! so it lives in the app-private gate storage ([`crate::gate_store`]),
//! where nothing working in the project can rewrite it. Older versions
//! kept it in `.work/active.json`; that file is still read, for one
//! release, when the storage has no record yet ([`ActiveRecord::load_or_legacy`]),
//! and the reader says so. It is never written any more.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::definition::Mode;
use crate::gate_store::{GateProject, Scope};
use crate::jobs::JobStep;
use crate::planner::Plan;

pub const INSTANCES_DIR: &str = "instances";
/// The work-folder file older versions kept the active items in.
pub const ACTIVE_FILE: &str = "active.json";
/// The active items' record in the gate storage (project scope).
pub const ACTIVE_RECORD: &str = "active";

/// Desired state of one component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Desired {
    Running,
    Stopped,
    /// Never brought up, or removed by `down`.
    #[default]
    Absent,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentIntent {
    #[serde(default)]
    pub desired: Desired,
    /// Per reported row of a script component, what a verb run on that row
    /// asked for (`stop` on one row, `up` of picked rows). It overrides
    /// `desired` for that row only, until a verb on the whole component
    /// clears it.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub rows: IndexMap<String, Desired>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentRecord {
    pub instance: String,
    pub stack: String,
    pub slot: u32,
    /// The bound work item, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<String>,
    #[serde(default)]
    pub components: IndexMap<String, ComponentIntent>,
    pub updated_utc: String,
}

#[derive(Debug, thiserror::Error)]
pub enum IntentError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(transparent)]
    Gate(#[from] crate::gate_store::GateError),
}

/// `<stack>-<slot>`: also the compose project prefix and the terraform workspace.
pub fn instance_id(stack: &str, slot: u32) -> String {
    format!("{stack}-{slot}")
}

impl IntentRecord {
    pub fn new(stack: &str, slot: u32, now_utc: &str) -> Self {
        Self {
            instance: instance_id(stack, slot),
            stack: stack.to_string(),
            slot,
            item: None,
            placement: None,
            components: IndexMap::new(),
            updated_utc: now_utc.to_string(),
        }
    }

    pub fn path(work_dir: &Path, instance: &str) -> PathBuf {
        work_dir
            .join(INSTANCES_DIR)
            .join(format!("{instance}.json"))
    }

    /// `Ok(None)` when no record exists yet: a fresh instance wants nothing.
    pub fn load(work_dir: &Path, instance: &str) -> Result<Option<Self>, IntentError> {
        let path = Self::path(work_dir, instance);
        read_json(&path)
    }

    pub fn save(&self, work_dir: &Path) -> Result<PathBuf, IntentError> {
        let path = Self::path(work_dir, &self.instance);
        write_json_atomic(&path, self)?;
        Ok(path)
    }

    pub fn desired(&self, component: &str) -> Desired {
        self.components
            .get(component)
            .map(|c| c.desired)
            .unwrap_or_default()
    }

    /// Fold a plan's outcome in: desired states, modes and refs of every
    /// component the plan touched. Called when the plan was applied, so the
    /// record describes what the user asked for, whether or not the engine
    /// then kept it that way.
    pub fn record_plan(&mut self, plan: &Plan, now_utc: &str) {
        for (name, desired) in &plan.desired {
            let c = self.components.entry(name.clone()).or_default();
            c.desired = *desired;
            // A verb on the whole component replaces what was asked of its
            // rows one by one.
            if !plan.row_desired.contains_key(name) {
                c.rows.clear();
            }
        }
        for (name, rows) in &plan.row_desired {
            let c = self.components.entry(name.clone()).or_default();
            for (row, desired) in rows {
                c.rows.insert(row.clone(), *desired);
            }
        }
        for (name, mode) in &plan.modes {
            self.components.entry(name.clone()).or_default().mode = Some(*mode);
        }
        for (name, git_ref) in &plan.refs {
            self.components.entry(name.clone()).or_default().git_ref = Some(git_ref.clone());
        }
        if let Some(channel) = &plan.channel {
            for (name, mode) in &plan.modes {
                if *mode == Mode::Prebuilt {
                    self.components.entry(name.clone()).or_default().channel =
                        Some(channel.clone());
                }
            }
        }
        self.updated_utc = now_utc.to_string();
    }
}

/// Which work item each slot is working on.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ActiveRecord {
    /// Keyed by slot number (as a string: JSON object keys).
    #[serde(default)]
    pub slots: IndexMap<String, ActiveSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSlot {
    pub item: String,
    pub instance: String,
    pub since_utc: String,
    /// Who recorded the binding without bringing anything up from it
    /// ([`ActiveRecord::set_without_up`]); `None` once an activation or an
    /// up has run from it. While set, what runs may still be built from
    /// whatever the slot ran before, and the Environment says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub without_up_by: Option<String>,
}

impl ActiveRecord {
    /// Where older versions kept it, under the work folder.
    pub fn legacy_path(work_dir: &Path) -> PathBuf {
        work_dir.join(ACTIVE_FILE)
    }

    /// The record in the gate storage; none is an empty record.
    pub fn load(gate: &GateProject) -> Result<Self, IntentError> {
        Ok(gate
            .read(Scope::Project, ACTIVE_RECORD)?
            .unwrap_or_default())
    }

    /// The record in the gate storage, or, while there is none, the file
    /// an older version left in `work_dir` (read only). The flag is true
    /// when the second was used, so the caller can show it as such and
    /// trust it no further than a hint.
    pub fn load_or_legacy(
        gate: &GateProject,
        work_dir: &Path,
    ) -> Result<(Self, bool), IntentError> {
        if let Some(rec) = gate.read(Scope::Project, ACTIVE_RECORD)? {
            return Ok((rec, false));
        }
        match read_json::<ActiveRecord>(&Self::legacy_path(work_dir)) {
            Ok(Some(rec)) if !rec.slots.is_empty() => Ok((rec, true)),
            _ => Ok((ActiveRecord::default(), false)),
        }
    }

    pub fn save(&self, gate: &GateProject) -> Result<(), IntentError> {
        gate.write(Scope::Project, ACTIVE_RECORD, self)?;
        Ok(())
    }

    /// The job step that saves this record, for a plan that binds an item.
    pub fn save_step(&self, gate: &GateProject) -> JobStep {
        JobStep::write_gate(
            "active item",
            gate.project_dir(),
            ACTIVE_RECORD,
            serde_json::to_value(self).expect("active serializes"),
        )
    }

    pub fn get(&self, slot: u32) -> Option<&ActiveSlot> {
        self.slots.get(&slot.to_string())
    }

    /// The binding an activation records: what runs is built from it.
    pub fn set(&mut self, slot: u32, item: &str, instance: &str, now_utc: &str) {
        self.slots.insert(
            slot.to_string(),
            ActiveSlot {
                item: item.to_string(),
                instance: instance.to_string(),
                since_utc: now_utc.to_string(),
                without_up_by: None,
            },
        );
    }

    /// The binding `actor` records without running anything: the slot
    /// works on `item` from now on, but nothing was rebuilt from it yet.
    pub fn set_without_up(
        &mut self,
        slot: u32,
        item: &str,
        instance: &str,
        now_utc: &str,
        actor: &str,
    ) {
        self.slots.insert(
            slot.to_string(),
            ActiveSlot {
                item: item.to_string(),
                instance: instance.to_string(),
                since_utc: now_utc.to_string(),
                without_up_by: Some(actor.to_string()),
            },
        );
    }

    /// An up ran from `slot`'s binding: it is no longer "without up".
    /// Whether anything changed.
    pub fn mark_up(&mut self, slot: u32) -> bool {
        match self.slots.get_mut(&slot.to_string()) {
            Some(s) if s.without_up_by.is_some() => {
                s.without_up_by = None;
                true
            }
            _ => false,
        }
    }

    pub fn clear(&mut self, slot: u32) -> Option<ActiveSlot> {
        self.slots.shift_remove(&slot.to_string())
    }

    /// Slots currently bound to `item`.
    pub fn slots_for(&self, item: &str) -> Vec<u32> {
        self.slots
            .iter()
            .filter(|(_, s)| s.item == item)
            .filter_map(|(k, _)| k.parse().ok())
            .collect()
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>, IntentError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(IntentError::Io {
                path: path.to_path_buf(),
                source,
            })
        }
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|source| IntentError::Json {
            path: path.to_path_buf(),
            source,
        })
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), IntentError> {
    let io_err = |source: io::Error| IntentError::Io {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_err)?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|source| IntentError::Json {
        path: path.to_path_buf(),
        source,
    })?;
    let tmp = path.with_extension("json.tmp");
    let _turn = crate::atomic_file::lock_path(path);
    let result = crate::atomic_file::retry_contended(|| fs::write(&tmp, text.as_bytes()))
        .and_then(|()| crate::atomic_file::rename_over(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(io_err)
}

/// Seconds since the epoch as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_utc(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil-from-days (proleptic Gregorian), valid for the whole u64 range we use.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Now, as the records store it.
pub fn utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_utc(secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::{Plan, Verb};

    const NOW: &str = "2026-03-01T10:00:00Z";

    #[test]
    fn instance_id_shape() {
        assert_eq!(instance_id("app", 0), "app-0");
        assert_eq!(instance_id("app", 12), "app-12");
    }

    #[test]
    fn fresh_instance_wants_nothing() {
        let r = IntentRecord::new("app", 1, NOW);
        assert_eq!(r.instance, "app-1");
        assert_eq!(r.desired("api"), Desired::Absent);
    }

    #[test]
    fn load_missing_is_none_and_save_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(IntentRecord::load(dir.path(), "app-0").unwrap().is_none());
        let mut r = IntentRecord::new("app", 0, NOW);
        r.item = Some("KEY-12".into());
        r.components.insert(
            "api".into(),
            ComponentIntent {
                desired: Desired::Running,
                rows: IndexMap::new(),
                mode: Some(Mode::Source),
                git_ref: Some("feature/x".into()),
                channel: None,
            },
        );
        r.components.insert(
            "db".into(),
            ComponentIntent {
                desired: Desired::Stopped,
                ..Default::default()
            },
        );
        let path = r.save(dir.path()).unwrap();
        assert_eq!(path, IntentRecord::path(dir.path(), "app-0"));
        assert!(path.ends_with(Path::new(INSTANCES_DIR).join("app-0.json")));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"ref\": \"feature/x\""), "{text}");
        assert!(text.contains("\"updatedUtc\""));
        assert!(
            !text.contains("channel"),
            "absent optionals are not written"
        );
        let back = IntentRecord::load(dir.path(), "app-0").unwrap().unwrap();
        assert_eq!(back, r);
        assert!(
            !path.with_extension("json.tmp").exists(),
            "temp file is renamed away"
        );
    }

    #[test]
    fn save_replaces_an_existing_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = IntentRecord::new("app", 0, NOW);
        r.save(dir.path()).unwrap();
        r.components.insert(
            "api".into(),
            ComponentIntent {
                desired: Desired::Running,
                ..Default::default()
            },
        );
        r.save(dir.path()).unwrap();
        assert_eq!(
            IntentRecord::load(dir.path(), "app-0")
                .unwrap()
                .unwrap()
                .desired("api"),
            Desired::Running
        );
    }

    #[test]
    fn corrupt_record_is_an_error_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = IntentRecord::path(dir.path(), "app-0");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ not json").unwrap();
        let e = IntentRecord::load(dir.path(), "app-0").unwrap_err();
        assert!(matches!(e, IntentError::Json { .. }));
        assert!(e.to_string().contains("app-0.json"));
    }

    #[test]
    fn record_plan_folds_desired_modes_and_refs() {
        let mut r = IntentRecord::new("app", 0, NOW);
        let mut plan = Plan::empty("app-0", Verb::Up, "fp");
        plan.desired.insert("api".into(), Desired::Running);
        plan.desired.insert("db".into(), Desired::Running);
        plan.modes.insert("api".into(), Mode::Source);
        plan.refs.insert("api".into(), "feature/x".into());
        r.record_plan(&plan, "2026-03-01T11:00:00Z");
        assert_eq!(r.desired("api"), Desired::Running);
        assert_eq!(r.components["api"].mode, Some(Mode::Source));
        assert_eq!(r.components["api"].git_ref.as_deref(), Some("feature/x"));
        assert_eq!(r.components["db"].mode, None);
        assert_eq!(r.updated_utc, "2026-03-01T11:00:00Z");

        let mut stop = Plan::empty("app-0", Verb::Stop, "fp");
        stop.desired.insert("api".into(), Desired::Stopped);
        r.record_plan(&stop, NOW);
        assert_eq!(r.desired("api"), Desired::Stopped);
        assert_eq!(
            r.components["api"].mode,
            Some(Mode::Source),
            "mode survives a stop"
        );
        assert_eq!(r.desired("db"), Desired::Running);
    }

    #[test]
    fn active_record_shape_and_ops() {
        let dir = tempfile::tempdir().unwrap();
        let gate = crate::gate_store::GateStore::new(dir.path().join("gate")).project(dir.path());
        let mut a = ActiveRecord::load(&gate).unwrap();
        assert!(a.slots.is_empty());
        a.set(0, "KEY-12", "app-0", NOW);
        a.set(2, "KEY-12", "app-2", NOW);
        a.set(1, "KEY-7", "app-1", NOW);
        a.save(&gate).unwrap();
        assert!(
            !dir.path().join(ACTIVE_FILE).exists(),
            "never in the work folder"
        );
        let json: serde_json::Value = gate.read(Scope::Project, ACTIVE_RECORD).unwrap().unwrap();
        assert_eq!(json["slots"]["0"]["item"], "KEY-12");
        assert_eq!(json["slots"]["0"]["instance"], "app-0");
        assert_eq!(json["slots"]["0"]["sinceUtc"], NOW);
        let back = ActiveRecord::load(&gate).unwrap();
        assert_eq!(back, a);
        assert_eq!(back.get(1).unwrap().item, "KEY-7");
        assert_eq!(back.slots_for("KEY-12"), vec![0, 2]);
        let mut b = back;
        assert!(b.clear(1).is_some());
        assert!(b.clear(1).is_none());
        assert!(b.get(1).is_none());
    }

    /// A binding recorded without an up names who recorded it until an
    /// activation replaces it or an up marks it; a record written before
    /// the field existed reads as an ordinary binding.
    #[test]
    fn a_binding_without_up_names_its_actor_until_an_up() {
        let mut a = ActiveRecord::default();
        a.set_without_up(0, "KEY-1", "app-0", NOW, "agent:7");
        assert_eq!(a.get(0).unwrap().without_up_by.as_deref(), Some("agent:7"));
        let json = serde_json::to_value(&a).unwrap();
        assert_eq!(json["slots"]["0"]["withoutUpBy"], "agent:7");
        assert!(a.mark_up(0));
        assert!(!a.mark_up(0), "already marked");
        assert!(!a.mark_up(3), "no such slot");
        assert!(a.get(0).unwrap().without_up_by.is_none());
        let json = serde_json::to_value(&a).unwrap();
        assert!(json["slots"]["0"].get("withoutUpBy").is_none());
        a.set_without_up(0, "KEY-1", "app-0", NOW, "human:me");
        a.set(0, "KEY-1", "app-0", NOW);
        assert!(
            a.get(0).unwrap().without_up_by.is_none(),
            "activation clears it"
        );
        let old: ActiveRecord = serde_json::from_str(
            r#"{"slots":{"0":{"item":"K","instance":"app-0","sinceUtc":"t"}}}"#,
        )
        .unwrap();
        assert!(old.get(0).unwrap().without_up_by.is_none());
    }

    /// The work-folder file of an older version is read only while the
    /// storage has no record, says it was used, and is never written.
    #[test]
    fn the_work_folder_active_file_is_only_a_read_only_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join(".work");
        let gate = crate::gate_store::GateStore::new(dir.path().join("gate")).project(dir.path());
        let (none, legacy) = ActiveRecord::load_or_legacy(&gate, &work).unwrap();
        assert!(none.slots.is_empty() && !legacy);
        fs::create_dir_all(&work).unwrap();
        fs::write(
            ActiveRecord::legacy_path(&work),
            r#"{"slots":{"0":{"item":"OLD-1","instance":"app-0","sinceUtc":"t"}}}"#,
        )
        .unwrap();
        let (old, legacy) = ActiveRecord::load_or_legacy(&gate, &work).unwrap();
        assert!(legacy);
        assert_eq!(old.get(0).unwrap().item, "OLD-1");
        assert!(
            ActiveRecord::load(&gate).unwrap().slots.is_empty(),
            "never trusted as the record"
        );
        let mut now = ActiveRecord::default();
        now.set(0, "NEW-2", "app-0", NOW);
        now.save(&gate).unwrap();
        let (rec, legacy) = ActiveRecord::load_or_legacy(&gate, &work).unwrap();
        assert!(!legacy);
        assert_eq!(rec.get(0).unwrap().item, "NEW-2");
        let file = fs::read_to_string(ActiveRecord::legacy_path(&work)).unwrap();
        assert!(file.contains("OLD-1"), "the old file is left alone");
    }

    #[test]
    fn utc_formatting_at_known_points() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(format_utc(1_709_251_199), "2024-02-29T23:59:59Z");
        assert_eq!(format_utc(1_767_225_600), "2026-01-01T00:00:00Z");
        let now = utc_now();
        assert_eq!(now.len(), 20);
        assert!(now.ends_with('Z'));
        assert!(now.starts_with("20"));
    }
}
