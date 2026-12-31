//! Where automation runs come from, and what happened while none could
//! run.
//!
//! # Intake
//!
//! Every fresh Work or PRs payload of a trusted source is read here: each
//! item the source owns gets its facts (computed by the app, never taken
//! from the row's text as instructions) and a version, and the person's
//! intake rules (`<config>/automation/intake.yml`) say which automations it
//! starts:
//!
//! ```yaml
//! intake:                      # first rule per automation that takes the item wins
//!   - automation: review-queue
//!     on: pr                   # work-item | pr | pr-feedback
//!     source: github           # optional: a source's id
//!     when: { pr.role: reviewing }
//! automations:                 # optional, per automation
//!   review-queue:
//!     window: "22:00-06:00"    # runs start only inside it (local time)
//!     rerun: true              # a changed item replaces a run under way
//! ```
//!
//! **Source fields.** The item fields a source's trusted manifest declares
//! are read from each row's `fields` as `source.<name>` facts
//! ([`automation::source_fields`]): a value of the wrong type or over its
//! cap is dropped, and the run it starts notes that in its audit; a
//! declared spend field is recorded on the run and counted against the
//! day's spend. Intake rules name only the listed facts; an automation
//! bound to the source (`source:`) routes on its fields.
//!
//! An item that no rule takes starts nothing. An automation still runs only
//! once it is approved, and only from an entry of its own that takes the
//! item. An automation that posts a review (`builtin:post-review`) never
//! starts on the person's own pull request (`pr.role: mine`): reviewing
//! others is not answering one's own. New review comments on the person's
//! own pull requests come in as `pr-feedback` ([`super::feedback`]).
//!
//! **One automation run per automation, item and item version.** The
//! version is the item's own `version` when its source sends one (a head
//! commit, an updated stamp), otherwise a fingerprint over the fields that
//! say the item changed. The same version never starts a second run. A
//! changed version marks every draft the earlier runs left stale (posting
//! one then needs a confirmation), and:
//! - with `rerun`, supersedes an earlier run under way and starts at once;
//! - without it, starts at once unless an earlier run is still under way or
//!   holds a draft: then the new run waits for the person ("Run now").
//!
//! **Run windows.** A run of an automation with a window starts only while
//! the window is open; it is queued until then (when the app starts, a
//! window open now releases it). The loop checks the window again whenever
//! the hold ends, so a machine that slept through the opening never starts
//! a run outside it.
//!
//! # What was missed
//!
//! The engine writes a heartbeat about once a minute. A heartbeat older
//! than [`GAP_MS`] means it could not run: at start, the gap since the last
//! heartbeat is recorded as `closed` (the app exited cleanly) or `stopped`
//! (it ended without exiting: a crash, a power loss); while the app is open,
//! as `slept`. Each gap is compared with the runs that were under way or
//! queued: a run that could have moved is marked delayed, a run whose
//! window opened and closed inside the gap is marked as having missed it.
//! The Automation tab and Needs you say so with the times, and "Run now"
//! starts what a window or a changed item holds, still under the limits.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use automation::eval::{all_hold, entry_for};
use automation::facts::{self as fact_list, FactScope, FactValue, Facts};
use automation::model::{Automation, Condition, Trigger};
use automation::source_fields::Declared;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    insert_new_run, iso, Core, Engine, FromSource, StartRun, ENGINE_ACTOR, PERSON_ACTOR, RUNS_SHOWN,
};
use crate::automation_runs::{self as store, Audit, DraftRow, ItemRef, NewDraft, RunRow, RunState};
use crate::coordination::{now_ms, CoordError, Result};

/// How often the engine beats.
pub const BEAT_MS: i64 = 60_000;

/// A heartbeat older than this means the engine could not run.
pub const GAP_MS: i64 = 5 * 60_000;

/// `not_before` of a run that waits for the person to start it.
pub const HELD: i64 = i64::MAX;

/// Gap causes.
pub const CAUSE_CLOSED: &str = "closed";
pub const CAUSE_STOPPED: &str = "stopped";
pub const CAUSE_SLEPT: &str = "slept";

/// The intake file, under the config folder.
pub const INTAKE_DIR: &str = "automation";
pub const INTAKE_FILE: &str = "intake.yml";

/// Caps on what one payload or rule file brings.
pub const ITEMS_MAX: usize = 1000;
pub const RULES_MAX: usize = 256;
pub const VERSION_MAX: usize = 200;
const KEY_MAX: usize = 256;
const TITLE_MAX: usize = 512;
const TEXT_FACT_MAX: usize = 256;
const LABELS_MAX: usize = 64;
const URL_MAX: usize = 2048;
const DAY_MS: i64 = 86_400_000;

// ---- the clock -------------------------------------------------------------------

/// The engine's time: the wall clock, which a test can move forward, hold
/// still, and pin to a time zone.
#[derive(Debug, Default)]
pub struct Clock {
    shift_ms: AtomicI64,
    /// Where a held clock stands; `None`: it runs with the wall clock.
    held: Mutex<Option<i64>>,
    /// Minutes east of UTC; `None`: the system's.
    zone: Mutex<Option<i32>>,
}

impl Clock {
    pub fn now(&self) -> i64 {
        let base = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or_else(now_ms);
        base.saturating_add(self.shift_ms.load(Ordering::Relaxed))
    }

    /// Minutes east of UTC at `at`.
    pub fn offset(&self, at: i64) -> i32 {
        match *self.zone.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(z) => z,
            None => system_offset_min(at),
        }
    }
}

#[cfg(unix)]
fn system_offset_min(at: i64) -> i32 {
    let t = (at / 1000) as libc::time_t;
    // SAFETY: `tm` is a plain C struct, all zeroes is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers name live locals; `localtime_r` writes only
    // `tm` and does not keep either pointer.
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    if ok {
        (tm.tm_gmtoff / 60) as i32
    } else {
        0
    }
}

#[cfg(windows)]
fn system_offset_min(_at: i64) -> i32 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut tzi = TIME_ZONE_INFORMATION::default();
    // SAFETY: the pointer names a live local the call fills in.
    let id = unsafe { GetTimeZoneInformation(&mut tzi) };
    let bias = match id {
        1 => tzi.Bias + tzi.StandardBias,
        2 => tzi.Bias + tzi.DaylightBias,
        0 => tzi.Bias,
        _ => 0,
    };
    -bias
}

#[cfg(not(any(unix, windows)))]
fn system_offset_min(_at: i64) -> i32 {
    0
}

// ---- run windows -------------------------------------------------------------------

/// A daily window in local time, `from` to `to` (minutes of the day); one
/// that ends before it starts runs past midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub from: u32,
    pub to: u32,
}

fn minute_of(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl Window {
    /// `"22:00-06:00"`.
    pub fn parse(text: &str) -> std::result::Result<Window, String> {
        let bad = || format!("`{text}` is not a run window: write it as 22:00-06:00");
        let (from, to) = text.split_once('-').ok_or_else(bad)?;
        let w = Window {
            from: minute_of(from).ok_or_else(bad)?,
            to: minute_of(to).ok_or_else(bad)?,
        };
        if w.from == w.to {
            return Err(format!("the run window `{text}` is empty"));
        }
        Ok(w)
    }

    pub fn text(&self) -> String {
        format!(
            "{:02}:{:02}-{:02}:{:02}",
            self.from / 60,
            self.from % 60,
            self.to / 60,
            self.to % 60
        )
    }

    /// Every opening of the window that overlaps `[start, end)`, as
    /// `(opens, closes)` in epoch milliseconds, earliest first.
    pub fn occurrences(&self, start: i64, end: i64, offset_min: i32) -> Vec<(i64, i64)> {
        let off = i64::from(offset_min) * 60_000;
        let first = (start + off).div_euclid(DAY_MS) - 1;
        let last = (end + off).div_euclid(DAY_MS);
        let mut out = Vec::new();
        for day in first..=last {
            let base = day * DAY_MS - off;
            let opens = base + i64::from(self.from) * 60_000;
            let closes = if self.to > self.from {
                base + i64::from(self.to) * 60_000
            } else {
                base + DAY_MS + i64::from(self.to) * 60_000
            };
            if opens < end && closes > start {
                out.push((opens, closes));
            }
        }
        out
    }

    pub fn is_open(&self, at: i64, offset_min: i32) -> bool {
        !self.occurrences(at, at + 1, offset_min).is_empty()
    }

    /// When the window is next open: `at` itself while it is.
    pub fn next_open(&self, at: i64, offset_min: i32) -> i64 {
        if self.is_open(at, offset_min) {
            return at;
        }
        self.occurrences(at, at + 2 * DAY_MS, offset_min)
            .into_iter()
            .map(|(o, _)| o)
            .find(|o| *o >= at)
            .unwrap_or(at)
    }
}

// ---- what holds or delayed a run (its `delayed` column) -----------------------------

/// A run held for its automation's window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowHold {
    pub window: String,
    /// The person asked for it to run now, window or not.
    #[serde(default)]
    pub run_now: bool,
}

/// A run held until the person starts it: its item changed while an
/// earlier run of it was under way or waited on them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferHold {
    pub after: String,
}

/// A run the engine could not move for a while.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Late {
    pub gap: i64,
    /// `delayed` or `missed-window`.
    pub kind: String,
    pub from: i64,
    pub to: i64,
    pub cause: String,
    #[serde(default)]
    pub window_opened: Option<i64>,
    #[serde(default)]
    pub window_closed: Option<i64>,
}

pub const LATE_DELAYED: &str = "delayed";
pub const LATE_MISSED: &str = "missed-window";

/// Everything a run's `delayed` column holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<OfferHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late: Option<Late>,
}

impl Delay {
    pub fn of(run: &RunRow) -> Delay {
        run.delayed
            .as_ref()
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    pub fn to_value(&self) -> Option<Value> {
        if *self == Delay::default() {
            None
        } else {
            serde_json::to_value(self).ok()
        }
    }

    /// The window that still holds the run, if one does.
    pub fn holding_window(&self) -> Option<Window> {
        self.window
            .as_ref()
            .filter(|w| !w.run_now)
            .and_then(|w| Window::parse(&w.window).ok())
    }
}

/// What the tab shows of a run's hold and lateness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LateDto {
    pub kind: String,
    pub from_utc: String,
    pub to_utc: String,
    pub cause: String,
    pub window_opened_utc: Option<String>,
    pub window_closed_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelayDto {
    /// The run window it waits for, as `22:00-06:00`.
    pub window: Option<String>,
    /// When it may start (the window's opening), while it is held.
    pub until_utc: Option<String>,
    /// It waits for the person to start it (the item changed).
    pub offer: bool,
    pub late: Option<LateDto>,
}

pub fn delay_dto(run: &RunRow) -> Option<DelayDto> {
    let d = Delay::of(run);
    if d == Delay::default() {
        return None;
    }
    let held = run.state == RunState::Queued;
    Some(DelayDto {
        window: d.holding_window().filter(|_| held).map(|w| w.text()),
        until_utc: run
            .not_before
            .filter(|t| held && *t != HELD && d.offer.is_none())
            .map(iso),
        offer: held && d.offer.is_some(),
        late: d.late.map(|l| LateDto {
            kind: l.kind,
            from_utc: iso(l.from),
            to_utc: iso(l.to),
            cause: l.cause,
            window_opened_utc: l.window_opened.map(iso),
            window_closed_utc: l.window_closed.map(iso),
        }),
    })
}

/// How a run was late for gap `[start, end)`, if it was: a run that was
/// queued or under way then could have moved, unless it waited for its
/// window (and the window did not open then) or for the person.
pub fn late_for(
    run: &RunRow,
    delay: &Delay,
    start: i64,
    end: i64,
    offset_min: i32,
) -> Option<Late> {
    if run.created_at >= end
        || !matches!(
            run.state,
            RunState::Queued | RunState::Running | RunState::WaitingExternal
        )
        || (run.state == RunState::Queued && delay.offer.is_some())
    {
        return None;
    }
    let from = start.max(run.created_at);
    let mut late = Late {
        gap: 0,
        kind: LATE_DELAYED.into(),
        from: start,
        to: end,
        cause: String::new(),
        window_opened: None,
        window_closed: None,
    };
    if run.state == RunState::Queued {
        if let Some(w) = delay.holding_window() {
            let (opened, closed) = *w.occurrences(from, end, offset_min).first()?;
            late.window_opened = Some(opened);
            late.window_closed = Some(closed);
            if !w.is_open(end, offset_min) {
                late.kind = LATE_MISSED.into();
            }
        }
    }
    Some(late)
}

/// One notice: a period automation could not run, and what it held up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissedNoticeDto {
    pub gap: i64,
    pub from_utc: String,
    pub to_utc: String,
    /// `closed`, `stopped` or `slept`.
    pub cause: String,
    /// Runs that could have moved and did not.
    pub delayed: Vec<String>,
    /// Runs whose window opened and closed inside the period.
    pub missed: Vec<String>,
    /// How many windows were missed (an automation's window on one day is
    /// one, however many runs waited for it).
    pub missed_windows: usize,
    /// The runs "Run now" would start: those still held.
    pub held: Vec<String>,
}

// ---- intake rules --------------------------------------------------------------------

/// One rule: items of `on` (from `source`, when given) that `when` takes
/// start `automation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub automation: String,
    pub on: Trigger,
    pub source: Option<String>,
    pub when: Vec<Condition>,
}

/// Per automation: its run window, and whether a changed item replaces a
/// run under way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prefs {
    pub window: Option<Window>,
    pub rerun: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntakeConfig {
    pub rules: Vec<Rule>,
    pub prefs: BTreeMap<String, Prefs>,
}

impl IntakeConfig {
    pub fn prefs_of(&self, id: &str) -> Prefs {
        self.prefs.get(id).cloned().unwrap_or_default()
    }

    /// Every automation the file names.
    pub fn named(&self) -> BTreeSet<String> {
        self.rules
            .iter()
            .map(|r| r.automation.clone())
            .chain(self.prefs.keys().cloned())
            .collect()
    }

    /// The automations an item starts, in rule order, each once.
    pub fn automations_for(&self, inc: &Incoming) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for r in &self.rules {
            if r.on != inc.trigger || out.contains(&r.automation) {
                continue;
            }
            if let Some(s) = &r.source {
                if s != &inc.manifest_id && s != &inc.item.source_id {
                    continue;
                }
            }
            if all_hold(&r.when, &inc.facts) {
                out.push(r.automation.clone());
            }
        }
        out
    }
}

fn only_keys(
    m: &stack_core::yaml::Mapping,
    allowed: &[&str],
    path: &str,
) -> std::result::Result<(), String> {
    for k in m.keys() {
        let k = k.as_str().unwrap_or("");
        if !allowed.contains(&k) {
            return Err(format!(
                "{path}: unknown key `{k}` (known: {})",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

fn name_at(v: Option<&stack_core::yaml::Value>, path: &str) -> std::result::Result<String, String> {
    let s = v
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{path}: an automation id is required"))?;
    if !automation::parse::is_name(s) {
        return Err(format!("{path}: `{s}` is not an automation id"));
    }
    Ok(s.to_owned())
}

/// Read an intake file.
pub fn parse_intake(text: &str) -> std::result::Result<IntakeConfig, String> {
    use stack_core::yaml::Value as Y;
    let mut out = IntakeConfig::default();
    if text.trim().is_empty() {
        return Ok(out);
    }
    let v: Y = stack_core::yaml::from_str(text).map_err(|e| e.to_string())?;
    if v.is_null() {
        return Ok(out);
    }
    let top = v.as_mapping().ok_or("the intake file must be a map")?;
    only_keys(top, &["intake", "automations"], "the intake file")?;
    if let Some(rules) = top.get("intake").filter(|r| !r.is_null()) {
        let rules = rules
            .as_sequence()
            .ok_or("intake: must be a list of rules")?;
        if rules.len() > RULES_MAX {
            return Err(format!("intake: more than {RULES_MAX} rules"));
        }
        for (i, r) in rules.iter().enumerate() {
            let path = format!("intake[{i}]");
            let m = r.as_mapping().ok_or(format!("{path}: a rule is a map"))?;
            only_keys(m, &["automation", "on", "source", "when"], &path)?;
            let automation = name_at(m.get("automation"), &format!("{path}.automation"))?;
            let on_text = m.get("on").and_then(|v| v.as_str()).ok_or(format!(
                "{path}.on: work-item, pr or pr-feedback is required"
            ))?;
            let on = match Trigger::parse(on_text) {
                Some(t @ (Trigger::WorkItem | Trigger::Pr | Trigger::PrFeedback)) => t,
                _ => {
                    return Err(format!(
                        "{path}.on: `{on_text}` is not work-item, pr or pr-feedback"
                    ))
                }
            };
            let source = match m.get("source") {
                None | Some(Y::Null) => None,
                Some(s) => Some(
                    s.as_str()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or(format!("{path}.source: must be a source's id"))?
                        .to_owned(),
                ),
            };
            let when = match m.get("when") {
                None | Some(Y::Null) => Vec::new(),
                Some(w) => automation::parse::conditions(w, &format!("{path}.when"))
                    .map_err(|e| e.to_string())?,
            };
            for c in &when {
                let Condition::Compare(cmp) = c;
                match fact_list::fact(&cmp.field) {
                    Some(d) if d.scope == FactScope::Item => {}
                    _ => {
                        return Err(format!(
                            "{path}.when: `{}` is not a fact an item arrives with",
                            cmp.field
                        ))
                    }
                }
            }
            out.rules.push(Rule {
                automation,
                on,
                source,
                when,
            });
        }
    }
    if let Some(all) = top.get("automations").filter(|a| !a.is_null()) {
        let all = all.as_mapping().ok_or("automations: must be a map")?;
        for (k, body) in all.iter() {
            let path = format!("automations.{}", k.as_str().unwrap_or("?"));
            let id = name_at(Some(k), &path)?;
            let m = body.as_mapping().ok_or(format!("{path}: must be a map"))?;
            only_keys(m, &["window", "rerun"], &path)?;
            let window = match m.get("window") {
                None | Some(Y::Null) => None,
                Some(w) => Some(Window::parse(
                    w.as_str()
                        .ok_or(format!("{path}.window: write it as 22:00-06:00"))?,
                )?),
            };
            let rerun = match m.get("rerun") {
                None | Some(Y::Null) => false,
                Some(b) => b.as_bool().ok_or(format!("{path}.rerun: true or false"))?,
            };
            out.prefs.insert(id, Prefs { window, rerun });
        }
    }
    Ok(out)
}

/// The intake file as last read, read again when it changes.
#[derive(Default)]
pub struct IntakeState {
    inner: Mutex<IntakeInner>,
}

#[derive(Default)]
struct IntakeInner {
    path: Option<PathBuf>,
    stamp: Option<(std::time::SystemTime, u64)>,
    config: IntakeConfig,
    problem: Option<String>,
}

impl IntakeState {
    pub fn set_path(&self, path: PathBuf) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.path = Some(path);
        inner.stamp = None;
    }

    /// Use `config` as the rules (tests and headless use).
    pub fn set_config(&self, config: IntakeConfig) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.path = None;
        inner.config = config;
        inner.problem = None;
    }

    /// The rules now. A file that cannot be read keeps none in force
    /// (nothing starts) and says why.
    pub fn config(&self) -> IntakeConfig {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path) = inner.path.clone() else {
            return inner.config.clone();
        };
        let stamp = std::fs::metadata(&path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        if stamp.is_some() && stamp == inner.stamp {
            return inner.config.clone();
        }
        inner.stamp = stamp;
        match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                inner.config = IntakeConfig::default();
                inner.problem = None;
            }
            Err(e) => {
                inner.config = IntakeConfig::default();
                inner.problem = Some(format!("the intake rules cannot be read: {e}"));
            }
            Ok(text) => match parse_intake(&text) {
                Ok(c) => {
                    inner.config = c;
                    inner.problem = None;
                }
                Err(e) => {
                    inner.config = IntakeConfig::default();
                    inner.problem = Some(format!(
                        "the intake rules are not used, so no item starts an automation: {e}"
                    ));
                }
            },
        }
        inner.config.clone()
    }

    pub fn problem(&self) -> Option<String> {
        self.config();
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .problem
            .clone()
    }
}

// ---- items, their facts and versions -------------------------------------------------

/// An item arriving from a source, with what the app computed of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Incoming {
    pub trigger: Trigger,
    pub item: ItemRef,
    /// The id the source's manifest gives itself (`item.source`).
    pub manifest_id: String,
    pub facts: Facts,
    /// A pull request's repository and source branch.
    pub repo: Option<String>,
    pub head: Option<String>,
    /// The run that delegated the work this pull request came from.
    pub linked_run: Option<String>,
    /// What reading its source fields left besides facts.
    pub from_source: FromSource,
}

fn bounded(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn text_of<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn set_text(f: &mut Facts, name: &str, v: Option<&str>) {
    if let Some(v) = v {
        let _ = f.set(name, FactValue::Text(bounded(v, TEXT_FACT_MAX)));
    }
}

fn age_days(row: &Value, now: i64) -> Option<i64> {
    let created = stack_core::compose::parse_utc(text_of(row, "created")?)?;
    let created = i64::try_from(created).ok()?.checked_mul(1000)?;
    Some(((now - created).max(0)) / DAY_MS)
}

/// A branch as a bare name.
fn bare(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}

/// The fields whose change makes a new version, when a source sends no
/// `version` of its own.
pub const WORK_FINGERPRINT: [&str; 5] = ["title", "type", "status", "labels", "lastTouchedUtc"];
pub const PR_FINGERPRINT: [&str; 5] = [
    "title",
    "state",
    "sourceBranch",
    "targetBranch",
    "lastTouchedUtc",
];

/// An item's version: its source's `version` (`v:`), else a fingerprint of
/// the fields in [`WORK_FINGERPRINT`] or [`PR_FINGERPRINT`] (`fp:`). The
/// prefixes keep the two from ever being equal.
pub fn item_version(view: &str, row: &Value) -> String {
    if let Some(v) = text_of(row, "version").filter(|v| v.len() <= VERSION_MAX) {
        return format!("v:{v}");
    }
    use sha2::{Digest, Sha256};
    let fields: &[&str] = if view == "prs" {
        &PR_FINGERPRINT
    } else {
        &WORK_FINGERPRINT
    };
    let mut parts = Vec::new();
    for f in fields {
        let mut v = row.get(*f).cloned().unwrap_or(Value::Null);
        if let Value::Array(items) = &mut v {
            let mut texts: Vec<String> = items.iter().map(|i| i.to_string()).collect();
            texts.sort();
            *items = texts.into_iter().map(Value::String).collect();
        }
        parts.push(json!([f, v]));
    }
    let digest = Sha256::digest(Value::Array(parts).to_string().as_bytes());
    let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!("fp:{hex}")
}

/// The `items` of a payload.
fn items(payload: &Value) -> &[Value] {
    payload
        .get("items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// One row of a source's `view` (`work` or `prs`) as an incoming item, if
/// the source owns it (a work entry adding to another source's item is
/// not an item of its own), for a source that declares no fields.
pub fn incoming(
    source_id: &str,
    manifest_id: &str,
    view: &str,
    row: &Value,
    now: i64,
) -> Option<Incoming> {
    incoming_with(source_id, manifest_id, view, row, now, &Declared::default())
}

/// [`incoming`], with the row's `fields` read against what its source
/// declares: each declared field a `source.<name>` fact, a dropped value a
/// note, the spend field its value. Undeclared fields are ignored.
pub fn incoming_with(
    source_id: &str,
    manifest_id: &str,
    view: &str,
    row: &Value,
    now: i64,
    declared: &Declared,
) -> Option<Incoming> {
    let reading = automation::source_fields::read(declared, row.get("fields"));
    let from_source = FromSource {
        notes: reading.notes,
        spend_micros: reading.spend_micros,
    };
    let mut f = reading.facts;
    set_text(&mut f, "item.source", Some(manifest_id));
    let url = text_of(row, "url")
        .filter(|u| u.len() <= URL_MAX && (u.starts_with("https://") || u.starts_with("http://")))
        .map(str::to_owned);
    if let Some(days) = age_days(row, now) {
        let _ = f.set("item.age_days", FactValue::Number(days));
    }
    let version = Some(item_version(view, row));
    match view {
        "work" => {
            if row.get("ref").is_some_and(|r| !r.is_null()) {
                return None;
            }
            let key = text_of(row, "key").filter(|k| k.len() <= KEY_MAX)?;
            let _ = f.set("item.kind", FactValue::text("work-item"));
            let labels: Vec<String> = row
                .get("labels")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(LABELS_MAX)
                .map(|l| bounded(l, TEXT_FACT_MAX))
                .collect();
            let _ = f.set("item.labels", FactValue::List(labels));
            set_text(&mut f, "item.type", text_of(row, "type"));
            set_text(
                &mut f,
                "item.status",
                row.get("status").and_then(|s| text_of(s, "label")),
            );
            if let Some(mine) = row.get("assignedToMe").and_then(Value::as_bool) {
                let _ = f.set("item.assigned_to_me", FactValue::Flag(mine));
            }
            Some(Incoming {
                trigger: Trigger::WorkItem,
                item: ItemRef {
                    kind: "work-item".into(),
                    source_id: source_id.to_owned(),
                    key: key.to_owned(),
                    title: bounded(text_of(row, "title").unwrap_or(""), TITLE_MAX),
                    url,
                    version,
                },
                manifest_id: manifest_id.to_owned(),
                facts: f,
                repo: None,
                head: None,
                linked_run: None,
                from_source,
            })
        }
        "prs" => {
            let (forge, repo, number) = (
                text_of(row, "forge")?,
                text_of(row, "repo")?,
                text_of(row, "number")?,
            );
            let key = crate::sources::actions::pr_key(forge, repo, number);
            if key.len() > KEY_MAX {
                return None;
            }
            let _ = f.set("item.kind", FactValue::text("pr"));
            set_text(&mut f, "item.repo", Some(repo));
            set_text(&mut f, "item.status", text_of(row, "state"));
            set_text(&mut f, "pr.state", text_of(row, "state"));
            set_text(
                &mut f,
                "pr.role",
                text_of(row, "role").filter(|r| matches!(*r, "mine" | "reviewing")),
            );
            set_text(
                &mut f,
                "pr.author",
                row.get("author").and_then(|a| text_of(a, "name")),
            );
            set_text(&mut f, "pr.target", text_of(row, "targetBranch").map(bare));
            let head = text_of(row, "sourceBranch").map(bare);
            set_text(&mut f, "pr.head", head);
            set_text(
                &mut f,
                "pr.checks",
                row.get("checks")
                    .and_then(|c| text_of(c, "state"))
                    .filter(|s| matches!(*s, "pending" | "passing" | "failing")),
            );
            if let Some(n) = row
                .get("threads")
                .and_then(|t| t.get("needsMe"))
                .and_then(Value::as_u64)
            {
                let _ = f.set(
                    "pr.threads.needs_me",
                    FactValue::Number(i64::try_from(n).unwrap_or(i64::MAX)),
                );
            }
            let _ = f.set("origin.delegated", FactValue::Flag(false));
            Some(Incoming {
                trigger: Trigger::Pr,
                item: ItemRef {
                    kind: "pr".into(),
                    source_id: source_id.to_owned(),
                    key,
                    title: bounded(text_of(row, "title").unwrap_or(""), TITLE_MAX),
                    url,
                    version,
                },
                manifest_id: manifest_id.to_owned(),
                facts: f,
                repo: Some(repo.to_owned()),
                head: head.map(str::to_owned),
                linked_run: None,
                from_source,
            })
        }
        _ => None,
    }
}

/// Every item a payload's source owns, at most [`ITEMS_MAX`], with the
/// fields its source declares read ([`incoming_with`]).
pub fn incoming_all(
    source_id: &str,
    manifest_id: &str,
    view: &str,
    payload: &Value,
    now: i64,
    declared: &Declared,
) -> Vec<Incoming> {
    items(payload)
        .iter()
        .filter_map(|row| incoming_with(source_id, manifest_id, view, row, now, declared))
        .take(ITEMS_MAX)
        .collect()
}

/// A run whose steps were handed to a delegate, as a pull request's origin
/// is matched against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginRun {
    pub run_id: String,
    pub delegate: String,
    pub branch: Option<String>,
    pub repo: Option<String>,
}

pub fn origin_run(run: &RunRow) -> Option<OriginRun> {
    Some(OriginRun {
        run_id: run.id.clone(),
        delegate: run.executor.strip_prefix("delegate:")?.to_owned(),
        branch: run.run_facts["run.branch"]
            .as_str()
            .map(|b| bare(b).to_owned()),
        repo: run.item_facts["item.repo"].as_str().map(str::to_owned),
    })
}

/// The delegated run a pull request came from: one whose working branch
/// is the pull request's source branch, in the same repository when the
/// run knows its repository. A branch name alone, or a work key in the
/// title, is not enough: anyone can name a branch.
pub fn origin_of<'a>(
    repo: Option<&str>,
    head: Option<&str>,
    runs: &'a [OriginRun],
) -> Option<&'a OriginRun> {
    let head = bare(head?);
    runs.iter().find(|r| {
        r.branch.as_deref() == Some(head)
            && match (r.repo.as_deref(), repo) {
                (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                (Some(_), None) => false,
                (None, _) => true,
            }
    })
}

/// Set an incoming pull request's origin facts from the delegated runs.
pub fn apply_origin(inc: &mut Incoming, runs: &[OriginRun]) {
    if inc.trigger != Trigger::Pr {
        return;
    }
    if let Some(o) = origin_of(inc.repo.as_deref(), inc.head.as_deref(), runs) {
        let _ = inc.facts.set("origin.delegated", FactValue::Flag(true));
        set_text(&mut inc.facts, "origin.delegate", Some(&o.delegate));
        set_text(&mut inc.facts, "origin.run", Some(&o.run_id));
        inc.linked_run = Some(o.run_id.clone());
    }
}

/// The trigger a person's "Start automation" uses: the automation's manual
/// entry when one takes the item, else the entry for the item's own kind.
pub fn manual_trigger(a: &Automation, kind: Trigger, facts: &Facts) -> Option<Trigger> {
    [Trigger::Manual, kind]
        .into_iter()
        .find(|t| entry_for(a, *t, facts).is_some())
}

// ---- one run per item version ----------------------------------------------------------

/// An earlier run of the same automation and item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prior {
    pub id: String,
    pub version: Option<String>,
    pub state: RunState,
    /// Held until the person starts it.
    pub offer: bool,
    /// Drafts it left that wait for the person.
    pub open_drafts: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// This version already has its run.
    Same(String),
    Refuse(String),
    Start {
        /// Earlier runs the new one replaces.
        supersede: Vec<String>,
        /// Earlier runs whose waiting drafts are now stale.
        stale: Vec<String>,
        /// Hold the new run for the person: this earlier run is under way
        /// or waits on them.
        offer_after: Option<String>,
    },
}

/// Whether version `version` of an item starts a run, given its earlier
/// runs. `manual`: a person asked for it.
pub fn decide(prior: &[Prior], version: &str, rerun: bool, manual: bool) -> Decision {
    let same: Vec<&Prior> = prior
        .iter()
        .filter(|p| p.version.as_deref() == Some(version) && p.state != RunState::Superseded)
        .collect();
    if let Some(p) = same.iter().find(|p| p.state.is_live()) {
        return Decision::Same(p.id.clone());
    }
    // A finished run of this version is its one run; only a person asks
    // for another.
    if !manual {
        if let Some(p) = same.first() {
            return Decision::Same(p.id.clone());
        }
    }
    let older: Vec<&Prior> = prior
        .iter()
        .filter(|p| p.version.as_deref() != Some(version))
        .collect();
    let stale: Vec<String> = older
        .iter()
        .filter(|p| p.open_drafts > 0)
        .map(|p| p.id.clone())
        .collect();
    // A run held for the person never ran: a newer version replaces it.
    let mut supersede: Vec<String> = older
        .iter()
        .filter(|p| p.offer && p.state.is_live())
        .map(|p| p.id.clone())
        .collect();
    let busy: Vec<&Prior> = older
        .iter()
        .copied()
        .filter(|p| !p.offer && p.state.is_live())
        .collect();
    if rerun {
        supersede.extend(busy.iter().map(|p| p.id.clone()));
        return Decision::Start {
            supersede,
            stale,
            offer_after: None,
        };
    }
    if manual {
        if !busy.is_empty() {
            return Decision::Refuse(
                "an earlier automation run of this item is under way; stop it first".into(),
            );
        }
        return Decision::Start {
            supersede,
            stale,
            offer_after: None,
        };
    }
    let waiting = busy.first().map(|p| p.id.clone()).or_else(|| {
        older
            .iter()
            .rev()
            .find(|p| p.open_drafts > 0)
            .map(|p| p.id.clone())
    });
    Decision::Start {
        supersede,
        stale,
        offer_after: waiting,
    }
}

/// How a start is made.
#[derive(Debug, Clone, Default)]
pub struct StartPolicy {
    pub rerun: bool,
    pub window: Option<Window>,
    /// A person asked for it: no window, never held for them.
    pub manual: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntakeOutcome {
    Started(String),
    /// Written, and held (for its window, or for the person).
    Held(String),
    /// This item version already has its run.
    Same(String),
}

impl IntakeOutcome {
    pub fn run_id(&self) -> &str {
        match self {
            IntakeOutcome::Started(id) | IntakeOutcome::Held(id) | IntakeOutcome::Same(id) => id,
        }
    }
}

/// What "Run now" names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunNow<'a> {
    Run(&'a str),
    /// Every run a notice lists.
    Gap(i64),
}

/// An automation a person can start on an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOptionDto {
    pub id: String,
    pub label: String,
}

/// Supersede `run`: it ends, its started visit fails as superseded, its
/// gates close. Answers the agent row to stop.
fn supersede_in(
    tx: &Transaction<'_>,
    run: &mut RunRow,
    by: &str,
    now: i64,
) -> Result<Option<(u32, String)>> {
    if !run.state.is_live() {
        return Ok(None);
    }
    let mut agent = None;
    if let Some(mut v) = store::visits_of(tx, &run.id)?.pop() {
        if v.state == store::VisitState::Started {
            if let (Some(pid), Some(uuid)) = (v.agent_process_id, v.agent_uuid.clone()) {
                agent = Some((pid, uuid));
            }
            v.state = store::VisitState::Failed;
            v.error = Some("superseded: the item changed".into());
            v.ended_at = Some(now);
            store::save_visit(tx, &v)?;
        }
    }
    store::resolve_open_gates(tx, &run.id, "superseded", ENGINE_ACTOR, now)?;
    run.state = RunState::Superseded;
    run.reason = Some("the item changed and a newer automation run took over".into());
    run.ended_at = Some(now);
    run.not_before = None;
    store::save_run(tx, run, now)?;
    store::audit(
        tx,
        &Audit {
            run_id: Some(&run.id),
            action: "run-superseded",
            actor: ENGINE_ACTOR,
            detail: Some(json!({ "by": by })),
            ..Audit::default()
        },
        now,
    )?;
    Ok(agent)
}

/// Record gap `[start, end)` and mark every run it held up.
fn record_gap_in(
    tx: &Transaction<'_>,
    start: i64,
    end: i64,
    cause: &str,
    now: i64,
    offset_min: i32,
) -> Result<i64> {
    let gap = store::insert_gap(tx, start, end, cause, now)?;
    let live = [
        RunState::Queued,
        RunState::Running,
        RunState::WaitingExternal,
    ];
    for mut run in store::runs_in(tx, &live)? {
        let mut d = Delay::of(&run);
        let Some(mut late) = late_for(&run, &d, start, end, offset_min) else {
            continue;
        };
        late.gap = gap;
        late.cause = cause.to_owned();
        d.late = Some(late);
        run.delayed = d.to_value();
        store::save_run(tx, &mut run, now)?;
    }
    store::audit(
        tx,
        &Audit {
            action: "engine-gap",
            actor: ENGINE_ACTOR,
            detail: Some(json!({ "gap": gap, "from": start, "to": end, "cause": cause })),
            ..Audit::default()
        },
        now,
    )?;
    Ok(gap)
}

pub(super) fn notices_of(tx: &Transaction<'_>) -> Result<Vec<MissedNoticeDto>> {
    let gaps = store::open_gaps(tx, 20)?;
    if gaps.is_empty() {
        return Ok(Vec::new());
    }
    let runs = store::recent_runs(tx, RUNS_SHOWN)?;
    let mut out = Vec::new();
    for g in gaps {
        let mut n = MissedNoticeDto {
            gap: g.id,
            from_utc: iso(g.start_at),
            to_utc: iso(g.end_at),
            cause: g.cause.clone(),
            delayed: Vec::new(),
            missed: Vec::new(),
            missed_windows: 0,
            held: Vec::new(),
        };
        let mut windows = BTreeSet::new();
        for run in &runs {
            let d = Delay::of(run);
            let Some(late) = d.late.as_ref().filter(|l| l.gap == g.id) else {
                continue;
            };
            if late.kind == LATE_MISSED {
                n.missed.push(run.id.clone());
                windows.insert((run.automation_id.clone(), late.window_opened));
            } else {
                n.delayed.push(run.id.clone());
            }
            let waits = d.holding_window().is_some()
                || d.offer.is_some()
                || run.not_before.is_some_and(|t| t > g.end_at);
            if run.state == RunState::Queued && waits {
                n.held.push(run.id.clone());
            }
        }
        n.missed_windows = windows.len();
        if !n.delayed.is_empty() || !n.missed.is_empty() {
            out.push(n);
        }
    }
    Ok(out)
}

// ---- the engine's side -------------------------------------------------------------------

impl Core {
    /// At start: the time since the last heartbeat, when it is long, is a
    /// gap; a clean exit after that heartbeat says the app was closed.
    pub(super) fn note_start(&self, now: i64) -> Result<()> {
        let offset = self.clock.offset(now);
        self.tx(|tx| {
            let (beat, clean) = store::heartbeat(tx)?;
            if let Some(h) = beat.filter(|h| now - h > GAP_MS) {
                let (start, cause) = match clean {
                    Some(c) if c >= h => (c, CAUSE_CLOSED),
                    _ => (h, CAUSE_STOPPED),
                };
                record_gap_in(tx, start, now, cause, now, offset)?;
            }
            store::set_heartbeat(tx, now)
        })?;
        self.last_beat.store(now, Ordering::Relaxed);
        Ok(())
    }

    pub(super) fn beat_if_due(&self) {
        let now = self.clock.now();
        if now - self.last_beat.load(Ordering::Relaxed) < BEAT_MS {
            return;
        }
        if let Err(err) = self.beat_at(now) {
            log::error!("[automation] heartbeat: {err}");
        }
    }

    pub(super) fn beat_at(&self, now: i64) -> Result<Option<i64>> {
        let offset = self.clock.offset(now);
        let _guard = self.lock();
        let gap = self.tx(|tx| {
            let (beat, _) = store::heartbeat(tx)?;
            let gap = match beat.filter(|h| now - h > GAP_MS) {
                Some(h) => Some(record_gap_in(tx, h, now, CAUSE_SLEPT, now, offset)?),
                None => None,
            };
            store::set_heartbeat(tx, now)?;
            Ok(gap)
        })?;
        self.last_beat.store(now, Ordering::Relaxed);
        if gap.is_some() {
            (self.notify)();
        }
        Ok(gap)
    }

    /// A queued run held for its window when the hold ended and the window
    /// is not open (the machine slept through its opening, or it closed
    /// again): held until it next opens. Answers whether it was held.
    pub(super) fn hold_for_window(&self, run: &RunRow, now: i64) -> Result<bool> {
        if run.state != RunState::Queued {
            return Ok(false);
        }
        let Some(window) = Delay::of(run).holding_window() else {
            return Ok(false);
        };
        let offset = self.clock.offset(now);
        if window.is_open(now, offset) {
            return Ok(false);
        }
        let mut run = run.clone();
        run.not_before = Some(window.next_open(now, offset));
        run.reason = Some(format!("waits for its run window ({})", window.text()));
        self.tx(|tx| store::save_run(tx, &mut run, now))?;
        Ok(true)
    }

    pub(super) fn intake_start(
        &self,
        req: StartRun,
        policy: &StartPolicy,
    ) -> Result<IntakeOutcome> {
        let now = self.clock.now();
        let (mut run, at, kind, from) = self.prepare_run(req, now)?;
        let offset = self.clock.offset(now);
        let _guard = self.lock();
        let (outcome, agents) = self.tx(|tx| {
            let mut prior = Vec::new();
            for p in store::runs_of_item(tx, &run.automation_id, &run.item)? {
                // Feedback runs are batches of comments, not versions of
                // the pull request.
                if p.trigger == super::feedback::TRIGGER {
                    continue;
                }
                prior.push(Prior {
                    version: p.item.version.clone(),
                    state: p.state,
                    offer: Delay::of(&p).offer.is_some(),
                    open_drafts: store::open_drafts_of(tx, &p.id)?,
                    id: p.id,
                });
            }
            let version = run.item.version.clone().unwrap_or_default();
            let (supersede, stale, offer_after) =
                match decide(&prior, &version, policy.rerun, policy.manual) {
                    Decision::Same(id) => return Ok((IntakeOutcome::Same(id), Vec::new())),
                    Decision::Refuse(why) => return Err(CoordError::Invalid(why)),
                    Decision::Start {
                        supersede,
                        stale,
                        offer_after,
                    } => (supersede, stale, offer_after),
                };
            let mut agents = Vec::new();
            for id in &supersede {
                if let Some(mut old) = store::load_run(tx, id)? {
                    agents.extend(supersede_in(tx, &mut old, &run.id, now)?);
                }
            }
            for id in &stale {
                let n = store::stale_drafts_of(tx, id, now)?;
                if n > 0 {
                    store::audit(
                        tx,
                        &Audit {
                            run_id: Some(id),
                            action: "drafts-stale",
                            actor: ENGINE_ACTOR,
                            detail: Some(json!({ "drafts": n, "version": version })),
                            ..Audit::default()
                        },
                        now,
                    )?;
                }
            }
            let mut delay = Delay::default();
            let mut held = false;
            if let Some(after) = offer_after {
                delay.offer = Some(OfferHold { after });
                run.not_before = Some(HELD);
                run.reason = Some(
                    "the item changed while an earlier run of it was under way or waited on you; Run now starts this one"
                        .into(),
                );
                held = true;
            }
            if let Some(w) = policy.window.filter(|_| !policy.manual) {
                delay.window = Some(WindowHold {
                    window: w.text(),
                    run_now: false,
                });
                if !held && !w.is_open(now, offset) {
                    run.not_before = Some(w.next_open(now, offset));
                    run.reason = Some(format!("waits for its run window ({})", w.text()));
                    held = true;
                }
            }
            run.delayed = delay.to_value();
            insert_new_run(tx, &run, &at, kind, &from, now)?;
            let id = run.id.clone();
            Ok((
                if held {
                    IntakeOutcome::Held(id)
                } else {
                    IntakeOutcome::Started(id)
                },
                agents,
            ))
        })?;
        for (pid, uuid) in agents {
            if self.agent_live(pid, &uuid) {
                self.launcher.stop(pid);
            }
        }
        Ok(outcome)
    }

    pub(super) fn run_now(&self, target: RunNow<'_>, now: i64) -> Result<usize> {
        let _guard = self.lock();
        let (n, agents) = self.tx(|tx| {
            let runs: Vec<RunRow> = match target {
                RunNow::Run(id) => vec![store::load_run(tx, id)?
                    .ok_or_else(|| CoordError::NotFound(format!("no automation run `{id}`")))?],
                RunNow::Gap(g) => store::runs_in(tx, &[RunState::Queued])?
                    .into_iter()
                    .filter(|r| Delay::of(r).late.is_some_and(|l| l.gap == g))
                    .collect(),
            };
            let mut n = 0;
            let mut agents = Vec::new();
            for mut run in runs {
                if run.state != RunState::Queued {
                    continue;
                }
                let mut d = Delay::of(&run);
                let mut changed = false;
                if let Some(w) = d.window.as_mut().filter(|w| !w.run_now) {
                    w.run_now = true;
                    changed = true;
                }
                if d.offer.take().is_some() {
                    changed = true;
                    // The person chose this version: earlier runs of the
                    // item still under way give way to it.
                    for mut old in store::runs_of_item(tx, &run.automation_id, &run.item)? {
                        if old.id != run.id && old.state.is_live() {
                            agents.extend(supersede_in(tx, &mut old, &run.id, now)?);
                        }
                    }
                }
                if run.not_before.is_some_and(|t| t > now) {
                    run.not_before = None;
                    changed = true;
                }
                if !changed {
                    continue;
                }
                run.reason = None;
                run.delayed = d.to_value();
                store::save_run(tx, &mut run, now)?;
                store::audit(
                    tx,
                    &Audit {
                        run_id: Some(&run.id),
                        action: "run-now",
                        actor: PERSON_ACTOR,
                        ..Audit::default()
                    },
                    now,
                )?;
                n += 1;
            }
            if let RunNow::Gap(g) = target {
                store::notice_gap(tx, g, now)?;
            }
            Ok((n, agents))
        })?;
        for (pid, uuid) in agents {
            if self.agent_live(pid, &uuid) {
                self.launcher.stop(pid);
            }
        }
        Ok(n)
    }

    pub(super) fn notices(&self) -> Result<Vec<MissedNoticeDto>> {
        self.tx(notices_of)
    }
}

impl Engine {
    /// Read the intake rules from `path` (read again whenever it changes).
    pub fn set_intake_file(&self, path: PathBuf) {
        self.intake.set_path(path);
    }

    /// Use `config` as the intake rules.
    pub fn set_intake(&self, config: IntakeConfig) {
        self.intake.set_config(config);
    }

    /// Why the intake rules are not in force, when they are not.
    pub fn intake_problem(&self) -> Option<String> {
        self.intake.problem()
    }

    /// Move the engine's clock `shift_ms` ahead of the wall clock and pin
    /// its time zone to `utc_offset_min` minutes east of UTC: what a test
    /// of run windows and missed time runs under.
    pub fn pin_clock(&self, shift_ms: i64, utc_offset_min: i32) {
        self.clock.shift_ms.store(shift_ms, Ordering::Relaxed);
        *self.clock.zone.lock().unwrap_or_else(|e| e.into_inner()) = Some(utc_offset_min);
    }

    /// Hold the engine's clock at `at`: it stands there, moved only by
    /// [`Engine::pin_clock`], so a test reads the same times on every run.
    pub fn hold_clock(&self, at: i64) {
        *self.clock.held.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
    }

    /// The engine's time now.
    pub fn now(&self) -> i64 {
        self.clock.now()
    }

    fn origins(&self) -> Result<Vec<OriginRun>> {
        let core = self.core()?;
        core.tx(|tx| {
            Ok(store::delegated_runs(tx, 200)?
                .iter()
                .filter_map(origin_run)
                .collect())
        })
    }

    /// A fresh payload of a trusted source's `view`: every item it owns
    /// that an intake rule takes starts (or is matched to) a run of each
    /// automation the rules name. Answers what each start did. For a
    /// source that declares no fields; [`Engine::intake_payload_with`]
    /// reads them.
    pub fn intake_payload(
        &self,
        source_id: &str,
        manifest_id: &str,
        view: &str,
        payload: &Value,
    ) -> Result<Vec<IntakeOutcome>> {
        self.intake_payload_with(source_id, manifest_id, view, payload, &Declared::default())
    }

    /// [`Engine::intake_payload`], with each row's fields read against what
    /// the source declares.
    pub fn intake_payload_with(
        &self,
        source_id: &str,
        manifest_id: &str,
        view: &str,
        payload: &Value,
        declared: &Declared,
    ) -> Result<Vec<IntakeOutcome>> {
        let cfg = self.intake.config();
        if cfg.rules.is_empty() || !matches!(view, "work" | "prs") {
            return Ok(Vec::new());
        }
        let core = self.core()?;
        let now = self.clock.now();
        let mut incoming = incoming_all(source_id, manifest_id, view, payload, now, declared);
        if view == "prs" {
            let origins = self.origins()?;
            for inc in &mut incoming {
                apply_origin(inc, &origins);
            }
        }
        let mut approved: HashMap<String, Option<bool>> = HashMap::new();
        let mut out = Vec::new();
        for inc in incoming {
            for id in cfg.automations_for(&inc) {
                // `Some(reviews others)` for an approved automation.
                let ok = *approved.entry(id.clone()).or_insert_with(|| {
                    core.approvals
                        .approved(&id)
                        .ok()
                        .map(|a| super::feedback::reviews_others(&a.automation))
                });
                let Some(reviews_others) = ok else {
                    continue;
                };
                if reviews_others && super::feedback::is_own(&inc.facts) {
                    continue;
                }
                let prefs = cfg.prefs_of(&id);
                let req = StartRun {
                    automation_id: id.clone(),
                    trigger: inc.trigger,
                    item: inc.item.clone(),
                    facts: inc.facts.clone(),
                    linked_run: inc.linked_run.clone(),
                    from_source: inc.from_source.clone(),
                };
                let policy = StartPolicy {
                    rerun: prefs.rerun,
                    window: prefs.window,
                    manual: false,
                };
                match core.intake_start(req, &policy) {
                    Ok(o) => out.push(o),
                    Err(err) => {
                        log::debug!("[automation] {id} not started for {}: {err}", inc.item.key)
                    }
                }
            }
        }
        if view == "prs" {
            out.extend(self.feedback_payload(
                core,
                &cfg,
                (source_id, manifest_id, declared),
                payload,
                now,
            )?);
        }
        if out.iter().any(|o| !matches!(o, IntakeOutcome::Same(_))) {
            core.inbox.wake();
            (core.notify)();
        }
        Ok(out)
    }

    /// The review comments a PRs payload lists on the person's own pull
    /// requests, to every approved automation an `on: pr-feedback` rule
    /// names for them.
    fn feedback_payload(
        &self,
        core: &Core,
        cfg: &IntakeConfig,
        (source_id, manifest_id, declared): (&str, &str, &Declared),
        payload: &Value,
        now: i64,
    ) -> Result<Vec<IntakeOutcome>> {
        use super::feedback::{comments_of_row, standing_of_row};
        if !cfg.rules.iter().any(|r| r.on == Trigger::PrFeedback) {
            return Ok(Vec::new());
        }
        let origins = self.origins()?;
        let mut out = Vec::new();
        for row in items(payload).iter().take(ITEMS_MAX) {
            let Some(mut inc) = incoming_with(source_id, manifest_id, "prs", row, now, declared)
            else {
                continue;
            };
            if !super::feedback::is_own(&inc.facts) {
                continue;
            }
            let comments = comments_of_row(row);
            if comments.is_empty() {
                continue;
            }
            apply_origin(&mut inc, &origins);
            inc.trigger = Trigger::PrFeedback;
            let standing = standing_of_row(row);
            for id in cfg.automations_for(&inc) {
                match core.feedback_intake(&id, &inc, &comments, &standing) {
                    Ok(o) => out.extend(o),
                    Err(err) => log::debug!(
                        "[automation] {id} took no feedback on {}: {err}",
                        inc.item.key
                    ),
                }
            }
        }
        Ok(out)
    }

    /// The automations a person can start on `inc`: approved ones (or ones
    /// the intake file names) with an entry that takes it.
    pub fn start_options(&self, inc: &Incoming) -> Result<Vec<StartOptionDto>> {
        let core = self.core()?;
        let mut inc = inc.clone();
        if inc.trigger == Trigger::Pr {
            apply_origin(&mut inc, &self.origins()?);
        }
        let mut ids: BTreeSet<String> = core.approvals.listed().into_iter().collect();
        ids.extend(self.intake.config().named());
        let mut out = Vec::new();
        for id in ids {
            let Ok(a) = core.approvals.approved(&id) else {
                continue;
            };
            if super::feedback::reviews_others(&a.automation) && super::feedback::is_own(&inc.facts)
            {
                continue;
            }
            if manual_trigger(&a.automation, inc.trigger, &inc.facts).is_some() {
                out.push(StartOptionDto {
                    label: a.automation.label.clone().unwrap_or_else(|| id.clone()),
                    id,
                });
            }
        }
        Ok(out)
    }

    /// A person's "Start automation" on an item: now, outside any window,
    /// still under the limits. Answers the run's id.
    pub fn start_item(&self, inc: &Incoming, automation_id: &str) -> Result<String> {
        let core = self.core()?;
        let mut inc = inc.clone();
        if inc.trigger == Trigger::Pr {
            apply_origin(&mut inc, &self.origins()?);
        }
        let approved = core
            .approvals
            .approved(automation_id)
            .map_err(CoordError::Forbidden)?;
        if super::feedback::reviews_others(&approved.automation)
            && super::feedback::is_own(&inc.facts)
        {
            return Err(CoordError::Invalid(format!(
                "`{automation_id}` reviews other people's pull requests, and this one is yours"
            )));
        }
        let trigger =
            manual_trigger(&approved.automation, inc.trigger, &inc.facts).ok_or_else(|| {
                CoordError::Invalid(format!("no entry of `{automation_id}` takes this item"))
            })?;
        let req = StartRun {
            automation_id: automation_id.to_owned(),
            trigger,
            item: inc.item.clone(),
            facts: inc.facts.clone(),
            linked_run: inc.linked_run.clone(),
            from_source: inc.from_source.clone(),
        };
        let policy = StartPolicy {
            rerun: self.intake.config().prefs_of(automation_id).rerun,
            window: None,
            manual: true,
        };
        let outcome = core.intake_start(req, &policy)?;
        core.inbox.wake();
        (core.notify)();
        match outcome {
            IntakeOutcome::Same(_) => Err(CoordError::Invalid(
                "this item already has a run of that automation under way".into(),
            )),
            IntakeOutcome::Started(id) | IntakeOutcome::Held(id) => Ok(id),
        }
    }

    /// "Run now": start what a window or a changed item holds, now, still
    /// under the limits. Answers how many runs it released.
    pub fn run_now(&self, target: RunNow<'_>) -> Result<usize> {
        let core = self.core()?;
        let n = core.run_now(target, self.clock.now())?;
        core.inbox.wake();
        (core.notify)();
        Ok(n)
    }

    /// Dismiss a missed-time notice.
    pub fn dismiss_missed(&self, gap: i64) -> Result<()> {
        let core = self.core()?;
        let now = self.clock.now();
        core.tx(|tx| store::notice_gap(tx, gap, now))?;
        (core.notify)();
        Ok(())
    }

    /// The notices of periods automation could not run, newest first.
    pub fn missed_notices(&self) -> Result<Vec<MissedNoticeDto>> {
        self.core()?.notices()
    }

    /// Beat as of `now`: a heartbeat older than [`GAP_MS`] before it is a
    /// gap (the machine slept). Answers the gap recorded.
    pub fn beat_at(&self, now: i64) -> Result<Option<i64>> {
        self.core()?.beat_at(now)
    }

    /// The app is exiting cleanly.
    pub fn mark_clean_exit(&self) {
        self.mark_clean_exit_at(self.clock.now());
    }

    pub fn mark_clean_exit_at(&self, now: i64) {
        let Ok(core) = self.core() else {
            return;
        };
        if let Err(err) = core.tx(|tx| store::set_clean_exit(tx, now)) {
            log::error!("[automation] {err}");
        }
    }

    /// Leave a draft on a run, made against the run's item version.
    pub fn add_draft(
        &self,
        run_id: &str,
        kind: &str,
        title: Option<&str>,
        body: &str,
    ) -> Result<i64> {
        let core = self.core()?;
        let now = self.clock.now();
        let _guard = core.lock();
        core.tx(|tx| {
            let run = store::load_run(tx, run_id)?
                .ok_or_else(|| CoordError::NotFound(format!("no automation run `{run_id}`")))?;
            store::insert_draft(
                tx,
                &NewDraft {
                    run_id,
                    kind,
                    item_version: run.item.version.as_deref(),
                    title,
                    body,
                    ..NewDraft::default()
                },
                now,
            )
        })
    }

    /// A draft about to be posted. Refused once it was posted or
    /// discarded, and while it is stale (its item changed after it was
    /// made) unless the person confirmed posting it anyway.
    pub fn draft_for_posting(&self, id: i64, confirm_stale: bool) -> Result<DraftRow> {
        let core = self.core()?;
        core.tx(|tx| {
            let d = store::load_draft(tx, id)?
                .ok_or_else(|| CoordError::NotFound(format!("no draft {id}")))?;
            if matches!(
                d.status.as_str(),
                store::DRAFT_POSTED | store::DRAFT_DISCARDED
            ) {
                return Err(CoordError::Invalid(format!(
                    "that draft was already {}",
                    d.status
                )));
            }
            if d.status == store::DRAFT_STALE && !confirm_stale {
                return Err(CoordError::Invalid(
                    "the item changed after this draft was made; confirm to post it anyway".into(),
                ));
            }
            Ok(d)
        })
    }
}

// ---- the app's wiring and the webview's commands ----------------------------------------

/// Hear every fresh Work and PRs payload of a trusted source, read the
/// intake rules from the config folder, and check automations bound to a
/// source against the fields its trusted manifest declares.
pub fn install_app(app: &tauri::AppHandle, config_dir: &std::path::Path) {
    use tauri::Manager;
    let engine = app.state::<Engine>().inner().clone();
    engine.set_intake_file(config_dir.join(INTAKE_DIR).join(INTAKE_FILE));
    let sources = app.state::<crate::sources::Sources>();
    let declaring = sources.inner().clone();
    crate::automation_approval::set_source_fields(Arc::new(move |manifest_id: &str| {
        declaring.declared_fields(manifest_id)
    }));
    sources.set_payload_listener(Arc::new(move |heard: &crate::sources::Heard| {
        if let Err(err) = engine.intake_payload_with(
            &heard.source_id,
            &heard.manifest_id,
            &heard.view,
            &heard.payload,
            &heard.fields,
        ) {
            log::debug!("[automation] intake: {err}");
        }
    }));
}

fn item_of(
    sources: &crate::sources::Sources,
    source_id: &str,
    view: &str,
    key: &str,
    now: i64,
) -> std::result::Result<Incoming, String> {
    let (manifest_id, row) = sources.owned_item(source_id, view, key)?;
    let declared = sources.fields_of(source_id);
    incoming_with(source_id, &manifest_id, view, &row, now, &declared)
        .ok_or_else(|| format!("`{key}` is not an item automation can start on"))
}

/// The automations a person can start on a Work or PRs row.
#[tauri::command]
pub async fn automation_start_options(
    window: tauri::Window,
    engine: tauri::State<'_, Engine>,
    sources: tauri::State<'_, crate::sources::Sources>,
    source_id: String,
    view: String,
    key: String,
) -> std::result::Result<Vec<StartOptionDto>, String> {
    crate::sources::main_window_only(&window)?;
    let engine = engine.inner().clone();
    let sources = sources.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let inc = item_of(&sources, &source_id, &view, &key, engine.now())?;
        engine.start_options(&inc).map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// "Start automation" on a Work or PRs row. The item and its facts are read
/// from the source's own payload, never from the webview.
#[tauri::command]
pub async fn automation_start(
    window: tauri::Window,
    engine: tauri::State<'_, Engine>,
    sources: tauri::State<'_, crate::sources::Sources>,
    source_id: String,
    view: String,
    key: String,
    automation_id: String,
) -> std::result::Result<String, String> {
    crate::sources::main_window_only(&window)?;
    let engine = engine.inner().clone();
    let sources = sources.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let inc = item_of(&sources, &source_id, &view, &key, engine.now())?;
        engine
            .start_item(&inc, &automation_id)
            .map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// "Run now" on one run, or on every run a missed-time notice lists.
#[tauri::command]
pub async fn automation_run_now(
    window: tauri::Window,
    engine: tauri::State<'_, Engine>,
    run_id: Option<String>,
    gap: Option<i64>,
) -> std::result::Result<usize, String> {
    crate::sources::main_window_only(&window)?;
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let target = match (&run_id, gap) {
            (Some(id), None) => RunNow::Run(id),
            (None, Some(g)) => RunNow::Gap(g),
            _ => return Err("name one run or one notice".to_owned()),
        };
        engine.run_now(target).map_err(String::from)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Dismiss a missed-time notice.
#[tauri::command]
pub async fn automation_dismiss_missed(
    window: tauri::Window,
    engine: tauri::State<'_, Engine>,
    gap: i64,
) -> std::result::Result<(), String> {
    crate::sources::main_window_only(&window)?;
    let engine = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || engine.dismiss_missed(gap).map_err(String::from))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600_000;

    #[test]
    fn a_window_past_midnight_is_open_across_it_and_closed_by_day() {
        let w = Window::parse("22:00-06:00").unwrap();
        let day = 20_000 * DAY_MS;
        assert!(w.is_open(day + 23 * H, 0));
        assert!(w.is_open(day + 2 * H, 0));
        assert!(!w.is_open(day + 12 * H, 0));
        assert_eq!(w.next_open(day + 12 * H, 0), day + 22 * H);
        // An hour east of UTC, 22:00 local is 21:00 UTC.
        assert_eq!(w.next_open(day + 12 * H, 60), day + 21 * H);
        assert_eq!(
            w.occurrences(day + 12 * H, day + 30 * H, 0),
            vec![(day + 22 * H, day + 30 * H)]
        );
        assert!(Window::parse("10:00-10:00").is_err());
        assert!(Window::parse("25:00-01:00").is_err());
        assert_eq!(Window::parse("9:05-17:30").unwrap().text(), "09:05-17:30");
    }

    #[test]
    fn a_source_version_wins_and_a_fingerprint_follows_the_fields_that_say_it_changed() {
        let row = json!({"key": "W-1", "title": "a", "labels": ["x", "y"], "assignedToMe": true});
        let same_labels_other_order =
            json!({"key": "W-1", "title": "a", "labels": ["y", "x"], "assignedToMe": false});
        let retitled = json!({"key": "W-1", "title": "b", "labels": ["x", "y"]});
        assert_eq!(
            item_version("work", &row),
            item_version("work", &same_labels_other_order)
        );
        assert_ne!(item_version("work", &row), item_version("work", &retitled));
        assert!(item_version("work", &row).starts_with("fp:"));
        let versioned = json!({"key": "W-1", "title": "a", "version": "abc123"});
        assert_eq!(item_version("work", &versioned), "v:abc123");
    }

    #[test]
    fn an_overlay_entry_is_not_an_item_and_a_pr_is_keyed_by_forge_repo_and_number() {
        let overlay = json!({"key": "W-1", "ref": {"source": "t", "key": "W-1"}});
        assert!(incoming("s", "m", "work", &overlay, 0).is_none());
        let pr = json!({"forge": "github", "repo": "o/r", "number": "#4", "title": "T",
            "role": "reviewing", "sourceBranch": "refs/heads/feat", "state": "open",
            "author": {"name": "someone"}, "url": "javascript:alert(1)"});
        let inc = incoming("s", "m", "prs", &pr, 0).unwrap();
        assert_eq!(inc.item.key, "github:o/r:#4");
        assert_eq!(inc.item.url, None);
        assert_eq!(inc.facts.get("pr.head"), Some(&FactValue::text("feat")));
        assert_eq!(
            inc.facts.get("origin.delegated"),
            Some(&FactValue::Flag(false))
        );
    }

    #[test]
    fn a_pull_request_is_delegated_only_by_its_own_branch_in_the_runs_repository() {
        let runs = vec![OriginRun {
            run_id: "r1".into(),
            delegate: "helper".into(),
            branch: Some("auto/r1".into()),
            repo: Some("o/r".into()),
        }];
        assert_eq!(
            origin_of(Some("o/r"), Some("auto/r1"), &runs).map(|r| r.run_id.as_str()),
            Some("r1")
        );
        // The same branch name on another repository is not that work.
        assert!(origin_of(Some("other/r"), Some("auto/r1"), &runs).is_none());
        assert!(origin_of(Some("o/r"), Some("auto/r2"), &runs).is_none());
        assert!(origin_of(None, Some("auto/r1"), &runs).is_none());
    }

    fn prior(id: &str, version: &str, state: RunState) -> Prior {
        Prior {
            id: id.into(),
            version: Some(version.into()),
            state,
            offer: false,
            open_drafts: 0,
        }
    }

    #[test]
    fn the_same_version_is_one_run_and_a_changed_one_starts_or_waits_for_the_person() {
        let done = [prior("a", "v1", RunState::Done)];
        assert_eq!(
            decide(&done, "v1", false, false),
            Decision::Same("a".into())
        );
        assert_eq!(
            decide(&done, "v2", false, false),
            Decision::Start {
                supersede: vec![],
                stale: vec![],
                offer_after: None
            }
        );
        let live = [prior("a", "v1", RunState::Running)];
        assert_eq!(
            decide(&live, "v2", false, false),
            Decision::Start {
                supersede: vec![],
                stale: vec![],
                offer_after: Some("a".into())
            }
        );
        assert_eq!(
            decide(&live, "v2", true, false),
            Decision::Start {
                supersede: vec!["a".into()],
                stale: vec![],
                offer_after: None
            }
        );
        assert!(matches!(
            decide(&live, "v2", false, true),
            Decision::Refuse(_)
        ));
        let mut drafted = prior("a", "v1", RunState::Done);
        drafted.open_drafts = 1;
        assert_eq!(
            decide(&[drafted], "v2", false, false),
            Decision::Start {
                supersede: vec![],
                stale: vec!["a".into()],
                offer_after: Some("a".into())
            }
        );
    }

    #[test]
    fn intake_rules_read_and_refuse_what_they_cannot_mean() {
        let cfg = parse_intake(
            "intake:\n  - automation: review\n    on: pr\n    when: { pr.role: reviewing }\nautomations:\n  review:\n    window: \"22:00-06:00\"\n    rerun: true\n",
        )
        .unwrap();
        assert_eq!(cfg.rules.len(), 1);
        assert_eq!(
            cfg.prefs_of("review").window,
            Some(Window {
                from: 22 * 60,
                to: 6 * 60
            })
        );
        assert!(cfg.prefs_of("review").rerun);
        assert!(parse_intake("intake:\n  - automation: a\n    on: manual\n").is_err());
        assert!(
            parse_intake("intake:\n  - automation: a\n    on: pr\n    when: { visits: 1 }\n")
                .is_err()
        );
        assert!(parse_intake("intake:\n  - automation: a\n    on: pr\n    gate: none\n").is_err());
        assert!(parse_intake("").unwrap().rules.is_empty());
    }
}
