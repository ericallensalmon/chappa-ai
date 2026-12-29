//! The automation limits as settings: how many automation agents run at
//! once, the free-memory floor below which nothing new starts, the time and
//! spend budgets, the request budget for the app's own outbound calls, and
//! whether the machine is kept from idle sleep while automation has work.
//!
//! These are plain settings. They bound how much machine time and money
//! already-approved automations may use; none of them widens what an
//! automation may do (which tools, which commands, where it may write), so
//! raising one asks for nothing more than any other setting does. Every
//! value is clamped into its range when read, so a hand-edited file cannot
//! switch a cap off by writing zero or a huge number where that is not
//! allowed.
//!
//! On the wire (camelCase, under `automation` in `settings.json`):
//!
//! ```json
//! {"maxAgents": 2, "minFreeMemoryMb": 1024, "visitMinutes": 60,
//!  "runMinutes": 240, "runSpendCents": 500, "daySpendCents": 2000,
//!  "requestsPerHour": 60, "keepAwake": false}
//! ```

use serde::{Deserialize, Serialize};

/// Automation agents running at once, across every automation run.
pub const MAX_AGENTS_RANGE: (u8, u8) = (1, 16);
pub const DEFAULT_MAX_AGENTS: u8 = 2;

/// Free memory (MB) below which no visit starts. 0 turns the floor off.
pub const MIN_FREE_MEMORY_MB_RANGE: (u32, u32) = (0, 262_144);
pub const DEFAULT_MIN_FREE_MEMORY_MB: u32 = 1024;

/// How long one visit may run (minutes).
pub const VISIT_MINUTES_RANGE: (u32, u32) = (1, 1440);
pub const DEFAULT_VISIT_MINUTES: u32 = 60;

/// How long the visits of one automation run may run in all (minutes).
pub const RUN_MINUTES_RANGE: (u32, u32) = (1, 10_080);
pub const DEFAULT_RUN_MINUTES: u32 = 240;

/// What one automation run may spend, where its agent tools report cost
/// (US cents). There is no "off": a person who wants no practical cap sets
/// the top of the range.
pub const RUN_SPEND_CENTS_RANGE: (u32, u32) = (1, 10_000_000);
pub const DEFAULT_RUN_SPEND_CENTS: u32 = 500;

/// What every automation run together may spend in one local calendar day
/// (US cents).
pub const DAY_SPEND_CENTS_RANGE: (u32, u32) = (1, 10_000_000);
pub const DEFAULT_DAY_SPEND_CENTS: u32 = 2000;

/// The app's own outbound calls an automation run's steps may make to one
/// service in an hour.
pub const REQUESTS_PER_HOUR_RANGE: (u32, u32) = (1, 10_000);
pub const DEFAULT_REQUESTS_PER_HOUR: u32 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationLimits {
    pub max_agents: u8,
    pub min_free_memory_mb: u32,
    pub visit_minutes: u32,
    pub run_minutes: u32,
    pub run_spend_cents: u32,
    pub day_spend_cents: u32,
    pub requests_per_hour: u32,
    /// Keep the machine from idle sleep while automation runs are running
    /// or queued inside their run window. Off by default.
    pub keep_awake: bool,
}

impl Default for AutomationLimits {
    fn default() -> Self {
        Self {
            max_agents: DEFAULT_MAX_AGENTS,
            min_free_memory_mb: DEFAULT_MIN_FREE_MEMORY_MB,
            visit_minutes: DEFAULT_VISIT_MINUTES,
            run_minutes: DEFAULT_RUN_MINUTES,
            run_spend_cents: DEFAULT_RUN_SPEND_CENTS,
            day_spend_cents: DEFAULT_DAY_SPEND_CENTS,
            requests_per_hour: DEFAULT_REQUESTS_PER_HOUR,
            keep_awake: false,
        }
    }
}

impl AutomationLimits {
    /// Every value inside its range.
    pub fn normalize(&mut self) {
        self.max_agents = self
            .max_agents
            .clamp(MAX_AGENTS_RANGE.0, MAX_AGENTS_RANGE.1);
        self.min_free_memory_mb = self
            .min_free_memory_mb
            .clamp(MIN_FREE_MEMORY_MB_RANGE.0, MIN_FREE_MEMORY_MB_RANGE.1);
        self.visit_minutes = self
            .visit_minutes
            .clamp(VISIT_MINUTES_RANGE.0, VISIT_MINUTES_RANGE.1);
        self.run_minutes = self
            .run_minutes
            .clamp(RUN_MINUTES_RANGE.0, RUN_MINUTES_RANGE.1);
        self.run_spend_cents = self
            .run_spend_cents
            .clamp(RUN_SPEND_CENTS_RANGE.0, RUN_SPEND_CENTS_RANGE.1);
        self.day_spend_cents = self
            .day_spend_cents
            .clamp(DAY_SPEND_CENTS_RANGE.0, DAY_SPEND_CENTS_RANGE.1);
        self.requests_per_hour = self
            .requests_per_hour
            .clamp(REQUESTS_PER_HOUR_RANGE.0, REQUESTS_PER_HOUR_RANGE.1);
    }

    /// A copy with every value inside its range.
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.normalize();
        out
    }
}

/// `automation` on the wire: anything that is not a readable map of these
/// fields loads as the defaults (each field on its own: one bad value does
/// not reset the others), so a hand edit never fails the whole settings
/// file.
pub fn deserialize_lenient<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<AutomationLimits, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let mut out = AutomationLimits::default();
    let Some(map) = value.as_object() else {
        return Ok(out);
    };
    let num = |key: &str| {
        map.get(key)
            .and_then(serde_json::Value::as_f64)
            .filter(|n| n.is_finite())
            .map(|n| n.round().max(0.0))
    };
    if let Some(n) = num("maxAgents") {
        out.max_agents = n.min(f64::from(u8::MAX)) as u8;
    }
    let set = |key: &str, field: &mut u32| {
        if let Some(n) = num(key) {
            *field = n.min(f64::from(u32::MAX)) as u32;
        }
    };
    set("minFreeMemoryMb", &mut out.min_free_memory_mb);
    set("visitMinutes", &mut out.visit_minutes);
    set("runMinutes", &mut out.run_minutes);
    set("runSpendCents", &mut out.run_spend_cents);
    set("daySpendCents", &mut out.day_spend_cents);
    set("requestsPerHour", &mut out.requests_per_hour);
    if let Some(b) = map.get("keepAwake").and_then(serde_json::Value::as_bool) {
        out.keep_awake = b;
    }
    out.normalize();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Holder {
        #[serde(deserialize_with = "deserialize_lenient", default)]
        automation: AutomationLimits,
    }

    fn read(json: &str) -> AutomationLimits {
        serde_json::from_str::<Holder>(json).unwrap().automation
    }

    #[test]
    fn the_defaults_are_conservative_and_keep_awake_is_off() {
        let d = AutomationLimits::default();
        assert_eq!(d.max_agents, 2);
        assert!(!d.keep_awake);
        assert_eq!(d.normalized(), d);
    }

    #[test]
    fn a_hand_edit_cannot_switch_a_cap_off_and_a_bad_value_resets_only_itself() {
        let s = read(
            r#"{"automation": {"maxAgents": 0, "runSpendCents": 0, "daySpendCents": -5,
                "visitMinutes": "x", "requestsPerHour": 1e12, "keepAwake": "yes"}}"#,
        );
        assert_eq!(s.max_agents, MAX_AGENTS_RANGE.0);
        assert_eq!(s.run_spend_cents, RUN_SPEND_CENTS_RANGE.0);
        assert_eq!(s.day_spend_cents, DAY_SPEND_CENTS_RANGE.0);
        assert_eq!(s.visit_minutes, DEFAULT_VISIT_MINUTES);
        assert_eq!(s.requests_per_hour, REQUESTS_PER_HOUR_RANGE.1);
        assert!(!s.keep_awake);
        assert_eq!(read(r#"{"automation": 7}"#), AutomationLimits::default());
        assert_eq!(read("{}"), AutomationLimits::default());
    }

    #[test]
    fn the_memory_floor_alone_may_be_zero() {
        let s =
            read(r#"{"automation": {"minFreeMemoryMb": 0, "maxAgents": 16, "keepAwake": true}}"#);
        assert_eq!(s.min_free_memory_mb, 0);
        assert_eq!(s.max_agents, 16);
        assert!(s.keep_awake);
    }
}
