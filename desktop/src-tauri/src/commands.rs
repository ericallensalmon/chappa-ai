//! Frontend-facing IPC commands + DTOs. This layer is plumbing:
//! every command resolves a `TermId` to its `TermHandle` and forwards to
//! term-core. The serde derives here are the wire contract — they must decode
//! exactly the JSON shapes in `desktop/ui/src/ipc.ts`: keys are internally
//! tagged on `kind`, mods are the
//! term-core `Mods` bitmask as a plain number, selection ops are internally
//! tagged on `op`, and points are `{row, col}`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use project_model::settings::{split_command_line, Settings};
use serde::{Deserialize, Serialize};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, State};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_notification::NotificationExt;
use term_core::actor::{Point, SearchNavDir, SelectionKind, SelectionOp, Side};
use term_core::keys::{Key, KeyEvent, Mods, MouseEvent, MouseKind};
use term_core::pty::PtySpec;

use project_model::records::{new_record_id, RecordKind, Run, TailKind, TerminalRecord};

use crate::records::{RecordError, Records, Scope};
use crate::registry::{
    actor_config, emit_created, AfterStop, AppCreatedBroadcast, ChannelSink, CreatedEvent,
    EventSink, NullSink, RailRow, RecordBinding, Registry, RunRecorder, TermId,
};
use crate::settings::SettingsState;

// ---- DTOs ------------------------------------------------------------------

/// Wire form of `keys::Key`, internally tagged to match
/// `ui/src/ipc.ts::KeyDto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KeyDto {
    Char { ch: char },
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F { n: u8 },
}

impl KeyDto {
    fn to_key(self) -> Key {
        match self {
            KeyDto::Char { ch } => Key::Char(ch),
            KeyDto::Enter => Key::Enter,
            KeyDto::Tab => Key::Tab,
            KeyDto::Backspace => Key::Backspace,
            KeyDto::Escape => Key::Escape,
            KeyDto::Up => Key::Up,
            KeyDto::Down => Key::Down,
            KeyDto::Left => Key::Left,
            KeyDto::Right => Key::Right,
            KeyDto::Home => Key::Home,
            KeyDto::End => Key::End,
            KeyDto::PageUp => Key::PageUp,
            KeyDto::PageDown => Key::PageDown,
            KeyDto::Insert => Key::Insert,
            KeyDto::Delete => Key::Delete,
            KeyDto::F { n } => Key::F(n),
        }
    }
}

/// `{key, mods}` with `mods` the `Mods` bitmask (shift=1 alt=2 ctrl=4 super=8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct KeyEventDto {
    pub key: KeyDto,
    pub mods: u8,
}

/// Wire form of `keys::MouseKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseKindDto {
    Press,
    Release,
    Drag,
    Move,
    WheelUp,
    WheelDown,
}

/// Wire form of `keys::MouseEvent` (0-based viewport cells).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct MouseEventDto {
    pub kind: MouseKindDto,
    pub button: u8,
    pub col: u16,
    pub row: u16,
    pub mods: u8,
}

/// Wire form of `pty::PtySpec`. `env` is a flat map; the webview can't read
/// `$SHELL`, so an empty `command` means "platform default shell".
#[derive(Debug, Clone, Deserialize)]
pub struct PtySpecDto {
    pub command: String,
    pub args: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub env: Option<HashMap<String, String>>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    /// Name of a settings shell profile. Consulted ONLY when
    /// `command` is empty; an unknown or DISABLED name falls back to
    /// `default_shell()` (today's behavior), never to an error.
    pub profile: Option<String>,
}

/// Wire form of `actor::SelectionKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionKindDto {
    Simple,
    Block,
    Lines,
    Semantic,
}

/// Wire form of `actor::Side`: the half of the cell under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideDto {
    Left,
    Right,
}

/// Wire form of `actor::SelectionOp`, internally tagged on `op`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SelectionOpDto {
    Start {
        point: PointDto,
        side: SideDto,
        kind: SelectionKindDto,
    },
    Update {
        point: PointDto,
        side: SideDto,
        kind: SelectionKindDto,
    },
    /// Scroll by `delta` lines (positive = up into history), then extend
    /// the selection to `point` in the scrolled view, as one actor message.
    ScrollUpdate {
        delta: i32,
        point: PointDto,
        side: SideDto,
        kind: SelectionKindDto,
    },
    All,
    Clear,
}

/// Viewport point, row 0 = top of screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct PointDto {
    pub row: i32,
    pub col: u16,
}

/// Wire form of the actor's `FrameStats` (debug HUD). Keys are camelCase to
/// match `ui/src/ipc.ts::DebugStatsDto`.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugStatsDto {
    pub frames_sent: u64,
    pub bytes_sent: u64,
    pub damage_rows_last: u32,
    pub coalesced_ticks: u64,
    pub outstanding: bool,
}

// ---- conversions -----------------------------------------------------------

/// Rebuild the `Mods` bitmask (private inner field, so combine constants).
fn mods_from_bits(bits: u8) -> Mods {
    let mut m = Mods::EMPTY;
    if bits & 1 != 0 {
        m = m | Mods::SHIFT;
    }
    if bits & 2 != 0 {
        m = m | Mods::ALT;
    }
    if bits & 4 != 0 {
        m = m | Mods::CTRL;
    }
    if bits & 8 != 0 {
        m = m | Mods::SUPER;
    }
    m
}

fn to_mouse(dto: MouseEventDto) -> MouseEvent {
    MouseEvent {
        kind: match dto.kind {
            MouseKindDto::Press => MouseKind::Press,
            MouseKindDto::Release => MouseKind::Release,
            MouseKindDto::Drag => MouseKind::Drag,
            MouseKindDto::Move => MouseKind::Move,
            MouseKindDto::WheelUp => MouseKind::WheelUp,
            MouseKindDto::WheelDown => MouseKind::WheelDown,
        },
        button: dto.button,
        col: dto.col,
        row: dto.row,
        mods: mods_from_bits(dto.mods),
    }
}

/// The user's shell. Windows: pwsh (PowerShell 7) when it's on PATH, else
/// powershell.exe — pwsh is an optional install and CreateProcessW does not
/// search PATH the way a shell would, so probe the PATH entries ourselves.
/// Elsewhere: `$SHELL` falling back to /bin/zsh on macOS (its default shell)
/// and /bin/sh otherwise. The webview cannot read `$SHELL` (or PATH), which
/// is why this policy lives Rust-side. Shared with the control surface
/// (`spawn_terminal` with no command).
pub(crate) fn default_shell() -> String {
    if cfg!(windows) {
        let has_pwsh = std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| dir.join("pwsh.exe").is_file())
        });
        if has_pwsh {
            "pwsh.exe".into()
        } else {
            "powershell.exe".into()
        }
    } else {
        let fallback = if cfg!(target_os = "macos") {
            "/bin/zsh"
        } else {
            "/bin/sh"
        };
        std::env::var("SHELL").unwrap_or_else(|_| fallback.into())
    }
}

/// Resolve the spawn spec. Adds ONE branch: an empty `command` plus a
/// `profile` naming an ENABLED settings profile spawns that profile's command
/// line (split on whitespace into program + args — see
/// `project_model::settings::split_command_line` for the naive-split caveat).
/// Empty command with no (or an unknown/disabled) profile keeps today's
/// `default_shell()` behavior unchanged.
pub(crate) fn to_pty_spec(dto: PtySpecDto, settings: &Settings) -> PtySpec {
    let (command, mut args) = if dto.command.is_empty() {
        match dto
            .profile
            .as_deref()
            .and_then(|name| settings.enabled_profile(name))
            // A profile whose command line splits to an EMPTY program (a
            // hand-edited file) must not spawn an empty command — degrade to
            // the default shell like an unknown profile does.
            .map(|profile| split_command_line(&profile.command))
            .filter(|(program, _)| !program.is_empty())
        {
            Some(split) => split,
            None => (default_shell(), Vec::new()),
        }
    } else {
        (dto.command.clone(), Vec::new())
    };
    // Caller-supplied args append to whatever the profile's line contributed.
    args.extend(dto.args.unwrap_or_default());
    PtySpec {
        command,
        args,
        cwd: dto.cwd.map(PathBuf::from),
        env: dto.env.unwrap_or_default().into_iter().collect(),
        cols: dto.cols.unwrap_or(80),
        rows: dto.rows.unwrap_or(24),
        handoff: None,
        run_as: None,
    }
}

fn to_point(p: PointDto) -> Point {
    Point::new((p.row).into(), (p.col as usize).into())
}

fn to_selection_kind(kind: SelectionKindDto) -> SelectionKind {
    match kind {
        SelectionKindDto::Simple => SelectionKind::Simple,
        SelectionKindDto::Block => SelectionKind::Block,
        SelectionKindDto::Lines => SelectionKind::Lines,
        SelectionKindDto::Semantic => SelectionKind::Semantic,
    }
}

fn to_side(side: SideDto) -> Side {
    match side {
        SideDto::Left => Side::Left,
        SideDto::Right => Side::Right,
    }
}

fn to_selection_op(op: SelectionOpDto) -> SelectionOp {
    match op {
        SelectionOpDto::Start { point, side, kind } => SelectionOp::Start {
            point: to_point(point),
            side: to_side(side),
            kind: to_selection_kind(kind),
        },
        SelectionOpDto::Update { point, side, kind } => SelectionOp::Update {
            point: to_point(point),
            side: to_side(side),
            kind: to_selection_kind(kind),
        },
        SelectionOpDto::ScrollUpdate {
            delta,
            point,
            side,
            kind,
        } => SelectionOp::ScrollUpdate {
            delta,
            point: to_point(point),
            side: to_side(side),
            kind: to_selection_kind(kind),
        },
        SelectionOpDto::All => SelectionOp::All,
        SelectionOpDto::Clear => SelectionOp::Clear,
    }
}

/// Resolve a `TermId` to its handle, or a clean error string for the promise.
fn handle_for(registry: &Registry, id: TermId) -> Result<term_core::actor::TermHandle, String> {
    registry
        .handle(id)
        .ok_or_else(|| format!("no such terminal: {id}"))
}

// ---- commands --------------------------------------------------------------

/// Spawn a terminal and wire up its event pump. Binary frames arrive on
/// `frames`; JSON events go out under the `term://*` global event names.
///
/// A shell with no explicit `command` is a durable TERMINAL record (its
/// profile and cwd are enough to open the same shell again). It is filed
/// under `project_id` when the webview opened it from a project's terminals
/// section, else in the workspace bucket. A terminal running an explicit
/// command (a one-off) has no record: its restart recipe is
/// not a shell's.
// Tauri injects each managed state and each IPC field as its own argument;
// grouping the fields would change what the webview sends.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub fn create_terminal(
    app: AppHandle,
    registry: State<'_, Registry>,
    settings: State<'_, SettingsState>,
    records: State<'_, Records>,
    spec: PtySpecDto,
    scrollback: Option<usize>,
    project_id: Option<u32>,
    frames: Channel<InvokeResponseBody>,
) -> Result<TermId, String> {
    // Both live-settable actor controls are also seeded at SPAWN, so
    // a terminal opened after a settings change starts out correct.
    let settings = settings.snapshot();
    let scope = project_id.map_or(Scope::Workspace, Scope::Project);
    if spec.command.is_empty() {
        let record = TerminalRecord {
            record_id: new_record_id()?,
            // A profile spawn labels the rail row with the profile name; a
            // plain default-shell spawn keeps the historical "shell".
            name: spec.profile.clone().unwrap_or_else(|| "shell".to_owned()),
            shell_profile: spec.profile.clone(),
            cwd: spec.cwd.clone(),
            last_run: None,
        };
        if let Err(e) = records.add_terminal_record(scope, record.clone()) {
            log::warn!(
                "[terminals] shell \"{}\" leaves no record: {e}",
                record.name
            );
            return spawn_plain_terminal(&app, &registry, &settings, spec, scrollback, frames);
        }
        let sink: Arc<dyn EventSink> = Arc::new(ChannelSink::new(frames, app.clone()));
        return spawn_terminal_record_with(
            &registry,
            &settings,
            &records,
            scope,
            &record,
            scrollback,
            sink,
            Some(&app),
        )
        .map_err(String::from);
    }
    spawn_plain_terminal(&app, &registry, &settings, spec, scrollback, frames)
}

/// A record-less terminal running an explicit command.
fn spawn_plain_terminal(
    app: &AppHandle,
    registry: &Registry,
    settings: &Settings,
    spec: PtySpecDto,
    scrollback: Option<usize>,
    frames: Channel<InvokeResponseBody>,
) -> Result<TermId, String> {
    let name = spec.command.clone();
    let cfg = actor_config(to_pty_spec(spec, settings), scrollback, settings);
    let id = registry.create_terminal(
        cfg,
        Arc::new(ChannelSink::new(frames, app.clone())),
        Some(app.clone()),
        name.clone(),
    )?;
    // Every successful spawn broadcasts `term://created`. The
    // frontend KNOWS this id (it initiated the spawn) and dedupes by id, so
    // this only matters for backend-created terminals — but the broadcast is
    // unconditional-by-design here because "which webview spawned it" is not
    // something callers should have to special-case.
    emit_created(
        &AppCreatedBroadcast(app.clone()),
        CreatedEvent {
            term_id: id,
            name,
            kind: "terminal",
            project_id: None,
            agent_tool_id: None,
            run_as: None,
            parent_process_id: None,
            record_id: None,
            last_run: None,
            record_kind: None,
        },
    );
    Ok(id)
}

/// Run a terminal record: a fresh run on the record (store head + ledger
/// row, before the terminal exists), the shell its profile and cwd name,
/// then `term://created` so the webview binds the terminal to the record's
/// row. `frames` is the webview's channel when the frontend asked; a
/// headless start reads back through the control surface.
pub(crate) fn spawn_terminal_record(
    registry: &Registry,
    settings: &Settings,
    records: &Records,
    scope: Scope,
    record: &TerminalRecord,
    frames: Option<Channel<InvokeResponseBody>>,
    app: Option<&AppHandle>,
) -> Result<TermId, RecordError> {
    let sink: Arc<dyn EventSink> = match (frames, app) {
        (Some(frames), Some(app)) => Arc::new(ChannelSink::new(frames, app.clone())),
        _ => Arc::new(NullSink),
    };
    spawn_terminal_record_with(registry, settings, records, scope, record, None, sink, app)
}

#[allow(clippy::too_many_arguments)]
fn spawn_terminal_record_with(
    registry: &Registry,
    settings: &Settings,
    records: &Records,
    scope: Scope,
    record: &TerminalRecord,
    scrollback: Option<usize>,
    sink: Arc<dyn EventSink>,
    app: Option<&AppHandle>,
) -> Result<TermId, RecordError> {
    let run_uuid = crate::control_http::random_hex(16)
        .map_err(|e| format!("cannot generate a run uuid: {e}"))?;
    let run = Run::begin(
        run_uuid.clone(),
        term_core::actor::epoch_ms(),
        TailKind::Text,
    );
    records.begin_run(scope, RecordKind::Terminal, &record.record_id, &run)?;
    let spec = to_pty_spec(
        PtySpecDto {
            command: String::new(),
            args: None,
            cwd: record.cwd.clone(),
            env: None,
            cols: None,
            rows: None,
            profile: record.shell_profile.clone(),
        },
        settings,
    );
    let cfg = actor_config(spec, scrollback, settings);
    let binding = RecordBinding {
        record_id: record.record_id.clone(),
        run_uuid: run_uuid.clone(),
    };
    let id = match registry.create_recorded_terminal(
        cfg,
        sink,
        app.cloned(),
        record.name.clone(),
        binding,
    ) {
        Ok(id) => id,
        Err(e) => {
            // The run began in the store but no terminal ever ran it.
            records.run_stopped(&record.record_id, &run_uuid, term_core::actor::epoch_ms());
            return Err(RecordError::Internal(e));
        }
    };
    // A project's shell is attributed to the project on the live entry too,
    // so the terminal list and the mount reconcile file its row there.
    if let Scope::Project(project_id) = scope {
        registry.set_project_shell(id, project_id);
    }
    if let Some(app) = app {
        emit_created(
            &AppCreatedBroadcast(app.clone()),
            CreatedEvent {
                term_id: id,
                name: record.name.clone(),
                kind: "terminal",
                project_id: scope.project_id(),
                agent_tool_id: None,
                run_as: None,
                parent_process_id: None,
                record_id: Some(record.record_id.clone()),
                last_run: registry.run_head(id),
                record_kind: None,
            },
        );
    }
    Ok(id)
}

#[tauri::command]
pub fn write_key(registry: State<'_, Registry>, id: TermId, ev: KeyEventDto) -> Result<(), String> {
    // The person's own keystroke: it also says whether their line holds
    // unsent text (see `person_draft`).
    registry.person_key(
        id,
        KeyEvent {
            key: ev.key.to_key(),
            mods: mods_from_bits(ev.mods),
        },
    )
}

#[tauri::command]
pub fn paste(registry: State<'_, Registry>, id: TermId, text: String) -> Result<(), String> {
    registry.person_paste(id, &text)
}

#[tauri::command]
pub fn mouse(registry: State<'_, Registry>, id: TermId, ev: MouseEventDto) -> Result<(), String> {
    handle_for(&registry, id)?.mouse(to_mouse(ev));
    Ok(())
}

#[tauri::command]
pub fn resize(
    registry: State<'_, Registry>,
    id: TermId,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let handle = handle_for(&registry, id)?;
    handle.resize(cols, rows);
    registry.set_size(id, cols, rows);
    Ok(())
}

#[tauri::command]
pub fn scroll(registry: State<'_, Registry>, id: TermId, delta: i32) -> Result<(), String> {
    handle_for(&registry, id)?.scroll(delta);
    Ok(())
}

#[tauri::command]
pub fn set_display_offset(
    registry: State<'_, Registry>,
    id: TermId,
    offset: usize,
) -> Result<(), String> {
    handle_for(&registry, id)?.set_display_offset(offset);
    Ok(())
}

#[tauri::command]
pub fn ack(registry: State<'_, Registry>, id: TermId, seq: u32) -> Result<(), String> {
    handle_for(&registry, id)?.ack(seq);
    Ok(())
}

#[tauri::command]
pub fn request_full(registry: State<'_, Registry>, id: TermId) -> Result<(), String> {
    handle_for(&registry, id)?.request_full();
    Ok(())
}

#[tauri::command]
pub fn selection(
    registry: State<'_, Registry>,
    id: TermId,
    op: SelectionOpDto,
) -> Result<(), String> {
    handle_for(&registry, id)?.selection(to_selection_op(op));
    Ok(())
}

/// Serialize the current selection and mirror it onto the OS clipboard. The
/// text is already rtrimmed per line by the actor (trailing cell padding).
///
/// `skip_whitespace_only` (default false) is the copy-on-select
/// guard: "SKIP whitespace-only selections (accidental micro-drags must not
/// replace the clipboard)". When it is on and the selection trims to nothing,
/// this returns `Ok(None)` WITHOUT touching the clipboard.
#[tauri::command]
pub fn copy_selection(
    app: AppHandle,
    registry: State<'_, Registry>,
    id: TermId,
    skip_whitespace_only: Option<bool>,
) -> Result<Option<String>, String> {
    let handle = handle_for(&registry, id)?;
    let text = handle.copy_selection();
    if skip_whitespace_only.unwrap_or(false) && text.as_deref().is_none_or(|t| t.trim().is_empty())
    {
        return Ok(None);
    }
    if let Some(text) = &text {
        let _ = app.clipboard().write_text(text.clone());
    }
    Ok(text)
}

/// Put `text` on the OS clipboard. The frontend calls this to apply a
/// terminal's OSC 52 store once the `clipboardWrites` setting (and, in `ask`
/// mode, the user) has allowed it. It grants nothing the webview could not
/// already do through `navigator.clipboard`, but works without a user gesture
/// or window focus, which an `allow`-mode write from a background terminal
/// has neither of.
#[tauri::command]
pub fn write_clipboard_text(app: AppHandle, text: String) -> Result<(), String> {
    if text.len() > crate::registry::OSC52_MAX_BYTES {
        return Err(format!(
            "clipboard text is {} bytes; the cap is {}",
            text.len(),
            crate::registry::OSC52_MAX_BYTES
        ));
    }
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}

/// The most clipboard text handed to the webview, in characters.
pub const CLIPBOARD_READ_MAX_CHARS: usize = 64 * 1024;

/// The clipboard's text, for the person's own "Start work from text"
/// action (a button or its hotkey): the webview calls this only from that
/// action, and only the main window may. Longer text is cut at
/// [`CLIPBOARD_READ_MAX_CHARS`]; no text (an image, nothing) is empty.
#[tauri::command]
pub fn read_clipboard_text(window: tauri::Window, app: AppHandle) -> Result<String, String> {
    crate::sources::main_window_only(&window)?;
    let text = app.clipboard().read_text().unwrap_or_default();
    Ok(text.chars().take(CLIPBOARD_READ_MAX_CHARS).collect())
}

#[tauri::command]
pub fn search(
    registry: State<'_, Registry>,
    id: TermId,
    regex: Option<String>,
) -> Result<(), String> {
    handle_for(&registry, id)?.search(regex);
    Ok(())
}

/// Wire form of `actor::SearchNavDir`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchNavDirDto {
    Next,
    Prev,
}

/// Move the viewport to the next/previous regex match. Wraps
/// around; no-op when no matches.
#[tauri::command]
pub fn search_nav(
    registry: State<'_, Registry>,
    id: TermId,
    dir: SearchNavDirDto,
) -> Result<(), String> {
    let dir = match dir {
        SearchNavDirDto::Next => SearchNavDir::Next,
        SearchNavDirDto::Prev => SearchNavDir::Prev,
    };
    handle_for(&registry, id)?.search_nav(dir);
    Ok(())
}

/// Actor-side frame statistics for the debug HUD. Async because
/// the round-trip into the actor thread can block for as long as one
/// byte-drain pass: a sync command runs on the MAIN thread, where that wait
/// also stalls every queued `ack` — the HUD polling froze the frame stream
/// under flood. Errors propagate as a rejected promise the HUD swallows.
#[tauri::command]
pub async fn debug_stats(
    registry: State<'_, Registry>,
    id: TermId,
) -> Result<DebugStatsDto, String> {
    let handle = handle_for(&registry, id)?;
    let stats = tauri::async_runtime::spawn_blocking(move || handle.stats())
        .await
        .map_err(|e| e.to_string())?;
    Ok(DebugStatsDto {
        frames_sent: stats.frames_sent,
        bytes_sent: stats.bytes_sent,
        damage_rows_last: stats.damage_rows_last,
        coalesced_ticks: stats.coalesced_ticks,
        outstanding: stats.outstanding,
    })
}

/// Close a terminal. Answers the container-side verification
/// (`gone | still-present | container-down | unresolved`) for a docker-exec
/// agent, `null` for anything else — the UI toasts a non-`gone` answer.
///
/// Async + `spawn_blocking` (the `spawn_agent` / `debug_stats` pattern): a
/// docker-exec close runs the TERM → poll → KILL → poll sequence inline —
/// several docker calls and up to TERM_GRACE + KILL_GRACE of waiting — and a
/// sync command would run all of that on the webview's MAIN thread, freezing
/// the window for the duration (the `pick_directory` lesson).
#[tauri::command]
pub async fn close_terminal(
    registry: State<'_, Registry>,
    id: TermId,
) -> Result<Option<String>, String> {
    let registry = registry.inner().clone();
    let outcome = tauri::async_runtime::spawn_blocking(move || registry.close(id))
        .await
        .map_err(|e| e.to_string())?;
    match outcome {
        Some(outcome) => Ok(outcome.verification.map(|v| v.as_str().to_owned())),
        None => Err(format!("no such terminal: {id}")),
    }
}

/// Stop a terminal the way its kind is stopped: a source job's pane gets
/// its clean stop (Ctrl+C, then the kill at the end of the grace) and
/// closes once it is over — the answer, `stopping`, comes at once; anything
/// else closes now (`closed`). While a stop is under way `force` (Force
/// stop) cuts it short. `unknown`: no such terminal.
#[tauri::command]
pub fn stop_terminal(
    registry: State<'_, Registry>,
    id: TermId,
    force: Option<bool>,
) -> crate::registry::StopTerminal {
    let registry = registry.inner().clone();
    if registry.has_stop_plan(id) {
        return registry.stop_terminal(id, force.unwrap_or(false), AfterStop::Close);
    }
    // A plain close can wait on a docker exec: never on the main thread.
    std::thread::spawn(move || registry.stop_terminal(id, false, AfterStop::Close));
    crate::registry::StopTerminal::Closed
}

/// Fire one OS notification. Deliberately dumb: the UI's pure
/// decision function decides WHEN — "pump keeps emitting raw events —
/// filtering happens at the decision function, so levels change with zero Rust
/// churn" — and this only fires. It carries no level, no term id and no
/// suppression logic of its own.
#[tauri::command]
pub fn os_notify(app: AppHandle, title: String, body: String) -> Result<(), String> {
    app.notification()
        .builder()
        .title(&title)
        .body(&body)
        .show()
        .map_err(|e| e.to_string())
}

/// Snapshot for the process rail: every live terminal with its status-vocabulary
/// status and exit code, PLUS the kind/binding facts the
/// frontend reconciles/adopts from. The rail hydrates from this so an entry is
/// never stuck at "starting" after the pump's status event raced the create.
#[tauri::command]
pub fn list_terminals(registry: State<'_, Registry>) -> Vec<RailRow> {
    registry.list_rows()
}

/// Swap a webview's frames channel in as the sink for an EXISTING
/// terminal (a backend-spawned terminal the frontend adopted as a rail row).
/// The actor's `request_full` fires so the first frame is a FULL, then
/// input/resize/scroll work exactly as for a frontend-spawned panel. Returns
/// the terminal's row facts (name, kind, geometry, project/agent binding).
/// Attaching to a missing id is a clear error; re-attach is idempotent.
#[tauri::command]
pub fn attach_terminal(
    app: AppHandle,
    registry: State<'_, Registry>,
    id: TermId,
    frames: Channel<InvokeResponseBody>,
) -> Result<RailRow, String> {
    let sink: Arc<dyn crate::registry::EventSink> = Arc::new(ChannelSink::new(frames, app.clone()));
    registry.attach_terminal(id, sink)
}

/// Convenience spawn for a fresh shell panel: the platform default shell
/// (pwsh/powershell on Windows, $SHELL elsewhere — see `default_shell`),
/// optionally rooted at `cwd`. `command: ""` makes create_terminal resolve the
/// same policy, so this is just a nicer entry point for Ctrl+Shift+T.
///
/// `profile` picks one of the settings shell profiles instead — the
/// rail's new-terminal menu passes the name of an enabled profile.
// Tauri injects each managed state and each IPC field as its own argument;
// grouping the fields would change what the webview sends.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub fn spawn_shell(
    app: AppHandle,
    registry: State<'_, Registry>,
    settings: State<'_, SettingsState>,
    records: State<'_, Records>,
    cwd: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
    profile: Option<String>,
    frames: Channel<InvokeResponseBody>,
) -> Result<TermId, String> {
    create_terminal(
        app,
        registry,
        settings,
        records,
        PtySpecDto {
            command: String::new(),
            args: None,
            cwd,
            env: None,
            cols,
            rows,
            profile,
        },
        None,
        None,
        frames,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use project_model::settings::ShellProfile;

    fn dto(command: &str, profile: Option<&str>) -> PtySpecDto {
        PtySpecDto {
            command: command.to_owned(),
            args: None,
            cwd: None,
            env: None,
            cols: None,
            rows: None,
            profile: profile.map(|p| p.to_owned()),
        }
    }

    fn settings_with(profiles: Vec<ShellProfile>) -> Settings {
        Settings {
            shell_profiles: profiles,
            ..Settings::default()
        }
    }

    #[test]
    fn empty_command_with_an_enabled_profile_spawns_that_profile() {
        let settings = settings_with(vec![ShellProfile {
            name: "Windows PowerShell".into(),
            command: "powershell.exe -NoLogo".into(),
            enabled: true,
        }]);
        let spec = to_pty_spec(dto("", Some("Windows PowerShell")), &settings);
        assert_eq!(spec.command, "powershell.exe");
        assert_eq!(spec.args, vec!["-NoLogo".to_owned()]);
    }

    #[test]
    fn disabled_or_unknown_profile_falls_back_to_the_default_shell() {
        let settings = settings_with(vec![ShellProfile {
            name: "Git Bash".into(),
            command: "bash.exe".into(),
            enabled: false,
        }]);
        // A disabled profile must never resolve...
        let spec = to_pty_spec(dto("", Some("Git Bash")), &settings);
        assert_eq!(spec.command, default_shell());
        assert!(spec.args.is_empty());
        // ...nor an unknown name, and neither is an error.
        let spec = to_pty_spec(dto("", Some("nope")), &settings);
        assert_eq!(spec.command, default_shell());
    }

    #[test]
    fn an_explicit_command_ignores_the_profile_entirely() {
        let settings = settings_with(vec![ShellProfile {
            name: "P".into(),
            command: "other.exe".into(),
            enabled: true,
        }]);
        let spec = to_pty_spec(dto("htop", Some("P")), &settings);
        assert_eq!(spec.command, "htop");
        assert!(spec.args.is_empty());
    }

    #[test]
    fn no_profile_keeps_todays_default_shell_behavior_unchanged() {
        let spec = to_pty_spec(dto("", None), &Settings::default());
        assert_eq!(spec.command, default_shell());
        assert_eq!(spec.cols, 80);
        assert_eq!(spec.rows, 24);
    }

    #[test]
    fn scroll_update_reaches_the_actor_as_one_selection_op() {
        let json = r#"{"op":"scroll_update","delta":-3,"point":{"row":23,"col":7},"side":"left","kind":"lines"}"#;
        let dto: SelectionOpDto = serde_json::from_str(json).expect("the wire form parses");
        assert_eq!(
            to_selection_op(dto),
            SelectionOp::ScrollUpdate {
                delta: -3,
                point: Point::new(23.into(), 7.into()),
                side: Side::Left,
                kind: SelectionKind::Lines,
            }
        );
    }

    #[test]
    fn selection_points_carry_the_half_of_the_cell() {
        let json = r#"{"op":"start","point":{"row":1,"col":4},"side":"right","kind":"simple"}"#;
        let dto: SelectionOpDto = serde_json::from_str(json).expect("the wire form parses");
        assert_eq!(
            to_selection_op(dto),
            SelectionOp::Start {
                point: Point::new(1.into(), 4.into()),
                side: Side::Right,
                kind: SelectionKind::Simple,
            }
        );
        let json = r#"{"op":"update","point":{"row":1,"col":0},"side":"left","kind":"simple"}"#;
        let dto: SelectionOpDto = serde_json::from_str(json).expect("the wire form parses");
        assert_eq!(
            to_selection_op(dto),
            SelectionOp::Update {
                point: Point::new(1.into(), 0.into()),
                side: Side::Left,
                kind: SelectionKind::Simple,
            }
        );
        // The side is part of the point: an op without one is refused.
        let json = r#"{"op":"update","point":{"row":1,"col":0},"kind":"simple"}"#;
        assert!(serde_json::from_str::<SelectionOpDto>(json).is_err());
    }
}
