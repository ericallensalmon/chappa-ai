//! The limits automation runs go under: a global cap on automation agents
//! running at once, a free-memory floor below which nothing new starts,
//! time budgets per visit and per automation run, spend budgets per run and
//! per day where the agent tool reports cost, and a request budget per
//! service for the app's own outbound calls an automation run's steps make.
//!
//! They come from the person's settings (Settings ▸ Agents ▸ Automation),
//! never from an automation's definition or from the intake rules: those
//! are files an agent could edit, so nothing in them can raise a cap or
//! switch one off. A run the intake rules start is a run like any other and
//! is admitted, timed and charged the same way.
//!
//! Raising a cap is a plain setting: a cap bounds machine time, memory and
//! money for automations the person already approved, and a higher one
//! lets them do no other thing than before.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use automation::model::StepKind;
use project_model::automation_limits::{AutomationLimits, DEFAULT_REQUESTS_PER_HOUR};

use crate::agent_tools::{AgentTool, ToolType};
use crate::automation_engine::{Admission, Admit, AdmitRequest, Budgets};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;

/// A US cent in millionths of a dollar (how cost is stored).
pub const CENT_MICROS: i64 = 10_000;

/// The run-level budgets the limits set.
pub fn budgets_of(l: &AutomationLimits) -> Budgets {
    let l = l.normalized();
    Budgets {
        visit_ms: Some(i64::from(l.visit_minutes) * MINUTE_MS),
        run_ms: Some(i64::from(l.run_minutes) * MINUTE_MS),
        run_spend_micros: Some(i64::from(l.run_spend_cents) * CENT_MICROS),
    }
}

/// Whether a visit may start now under `l`, given what runs already and
/// the free memory `free_mb` reads (`None`: it could not be read).
pub fn admit_under(
    l: &AutomationLimits,
    req: &AdmitRequest<'_>,
    free_mb: impl FnOnce() -> Option<u64>,
) -> Admit {
    let l = l.normalized();
    if l.min_free_memory_mb > 0 {
        let floor = u64::from(l.min_free_memory_mb);
        match free_mb() {
            Some(free) if free >= floor => {}
            Some(free) => {
                return Admit::Wait(format!(
                    "waits for memory: {free} MB free, under the {floor} MB floor"
                ))
            }
            None => return Admit::Wait(
                "waits: the free memory cannot be read, and nothing starts under the memory floor"
                    .into(),
            ),
        }
    }
    if req.kind == StepKind::Agent {
        let cap = usize::from(l.max_agents);
        if req.running_agents >= cap {
            return Admit::Wait(format!(
                "waits for an agent slot: {} automation agent{} run already (the limit is {cap})",
                req.running_agents,
                if req.running_agents == 1 { "" } else { "s" }
            ));
        }
        let day = i64::from(l.day_spend_cents) * CENT_MICROS;
        if req.spent_today_micros >= day {
            return Admit::Wait(format!(
                "waits for tomorrow: automation spent {} today, its daily budget of {}",
                dollars(req.spent_today_micros),
                dollars(day)
            ));
        }
    }
    Admit::Go
}

/// `$1.23` from millionths of a dollar.
pub fn dollars(micros: i64) -> String {
    let cents = micros.max(0) / CENT_MICROS;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// How long `ms` is, in whole minutes, for a reason a person reads.
pub fn minutes(ms: i64) -> String {
    let m = (ms / MINUTE_MS).max(1);
    if m == 1 {
        "1 minute".into()
    } else {
        format!("{m} minutes")
    }
}

/// The free memory now, in MB (`None` when it cannot be read).
pub fn free_memory_mb() -> Option<u64> {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let bytes = sys.available_memory();
    (bytes > 0).then_some(bytes / (1024 * 1024))
}

/// The limits the app runs with: read from the settings on every question,
/// so a changed setting applies to the next visit.
pub struct AppLimits {
    pub limits: Arc<dyn Fn() -> AutomationLimits + Send + Sync>,
    pub free_memory_mb: Arc<dyn Fn() -> Option<u64> + Send + Sync>,
}

impl AppLimits {
    pub fn from_settings(settings: crate::settings::SettingsState) -> AppLimits {
        AppLimits {
            limits: Arc::new(move || settings.snapshot().automation),
            free_memory_mb: Arc::new(free_memory_mb),
        }
    }
}

impl Admission for AppLimits {
    fn admit(&self, req: &AdmitRequest<'_>) -> Admit {
        admit_under(&(self.limits)(), req, || (self.free_memory_mb)())
    }

    fn budgets(&self) -> Budgets {
        budgets_of(&(self.limits)())
    }

    fn keep_awake(&self) -> bool {
        (self.limits)().keep_awake
    }
}

// ---- the request budget ------------------------------------------------------------

/// The app's own outbound calls automation runs make, per service, over the
/// last hour. Reads stay with each source's own limiter; this bounds what
/// automation sends.
pub struct RequestBudget {
    per_hour: Mutex<Arc<dyn Fn() -> u32 + Send + Sync>>,
    calls: Mutex<HashMap<String, VecDeque<i64>>>,
}

impl RequestBudget {
    pub fn new(per_hour: Arc<dyn Fn() -> u32 + Send + Sync>) -> RequestBudget {
        RequestBudget {
            per_hour: Mutex::new(per_hour),
            calls: Mutex::new(HashMap::new()),
        }
    }

    /// Read the hourly budget from `per_hour` from now on.
    pub fn set_source(&self, per_hour: Arc<dyn Fn() -> u32 + Send + Sync>) {
        *self.per_hour.lock().unwrap_or_else(|e| e.into_inner()) = per_hour;
    }

    /// Count one call to `service` at `now`, or refuse it (counting
    /// nothing) when the last hour's calls used the budget.
    pub fn take(&self, service: &str, now: i64) -> Result<(), String> {
        let limit = {
            let f = self.per_hour.lock().unwrap_or_else(|e| e.into_inner());
            usize::try_from(f().max(1)).unwrap_or(usize::MAX)
        };
        let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
        let seen = calls.entry(service.to_owned()).or_default();
        while seen.front().is_some_and(|t| *t <= now - HOUR_MS) {
            seen.pop_front();
        }
        if seen.len() >= limit {
            let next = seen.front().copied().unwrap_or(now) + HOUR_MS;
            return Err(format!(
                "refused: automation runs made {} calls to `{service}` in the last hour, its request budget; the next one is allowed in {}",
                seen.len(),
                minutes((next - now).max(MINUTE_MS))
            ));
        }
        seen.push_back(now);
        Ok(())
    }
}

fn requests() -> &'static RequestBudget {
    static REQUESTS: OnceLock<RequestBudget> = OnceLock::new();
    REQUESTS.get_or_init(|| RequestBudget::new(Arc::new(|| DEFAULT_REQUESTS_PER_HOUR)))
}

/// Read the request budget from the person's settings.
pub fn install_requests(settings: crate::settings::SettingsState) {
    requests().set_source(Arc::new(move || {
        settings
            .snapshot()
            .automation
            .normalized()
            .requests_per_hour
    }));
}

/// Count one outbound call an automation run's step makes to `service`, or
/// refuse it.
pub fn take_request(service: &str) -> Result<(), String> {
    requests().take(service, crate::coordination::now_ms())
}

// ---- the model a step asks for ---------------------------------------------------------

/// The longest model name passed on.
pub const MODEL_MAX: usize = 128;

/// Why `model` cannot be passed to an agent tool as a model name, if it
/// cannot. It comes from an automation's values table, so it must be one
/// plain word: never a switch of its own (`--…`), never two words, nothing
/// a shell or a reader would see differently from what is passed.
pub fn model_word_refusal(model: &str) -> Option<String> {
    let ok_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/' | '@');
    if model.is_empty() || model.len() > MODEL_MAX {
        return Some(format!("a model name is 1 to {MODEL_MAX} characters"));
    }
    if model.starts_with('-') {
        return Some(format!("`{model}` is not a model name: it starts with `-`"));
    }
    if !model.chars().all(ok_char) {
        return Some("a model name is letters, digits and . _ - : / @ only".to_owned());
    }
    None
}

/// The model switch an agent tool takes, if it can be asked for a model.
pub fn model_switch(tool_type: ToolType) -> Option<&'static str> {
    match tool_type {
        ToolType::Claude | ToolType::Codex | ToolType::Gemini => Some("--model"),
        ToolType::Opencode => Some("-m"),
        _ => None,
    }
}

/// The model a tool's own arguments already choose, as written.
fn own_model(args: &[String]) -> Option<&str> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "-m" || a == "--model" {
            return it.next().map(String::as_str);
        }
        if let Some(m) = a.strip_prefix("--model=") {
            return Some(m);
        }
    }
    None
}

/// The arguments that ask `tool` for `model`, or why it cannot be asked.
/// A tool whose own arguments already name a model gets nothing added when
/// that is the model asked for, and is refused otherwise: two model
/// switches on one command line leave which one wins to the CLI.
pub fn model_args(tool: &AgentTool, model: &str) -> Result<Vec<String>, String> {
    if let Some(why) = model_word_refusal(model) {
        return Err(why);
    }
    let Some(switch) = model_switch(tool.tool_type) else {
        return Err(format!(
            "the agent tool `{}` cannot be asked for a model, and the step asks for `{model}`",
            tool.name
        ));
    };
    match own_model(&tool.args) {
        Some(m) if m == model => Ok(Vec::new()),
        Some(m) => Err(format!(
            "the agent tool `{}` already runs the model `{m}`, and the step asks for `{model}`",
            tool.name
        )),
        None => Ok(vec![switch.to_owned(), model.to_owned()]),
    }
}
