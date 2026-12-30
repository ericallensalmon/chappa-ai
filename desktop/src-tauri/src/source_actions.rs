//! Running a source's actions: the glue between the source registry (which
//! holds the cached payloads, the trust records and the HTTP client) and
//! the rest of the app (agent spawns, terminals, the opener, the journal).
//!
//! Every action is looked up in the source's CACHED payload by view, key
//! and id — the webview names an action, never its contents — and judged
//! again here before anything runs, so a view cannot be talked into an
//! action the payload does not carry. An item action (one a source offers
//! on ANOTHER source's row) is looked up the same way in the declaring
//! source's trusted manifest, against the owner's cached row. Then, per
//! kind:
//!
//! - `link`: the trusted-host check (https, or plain http to this
//!   machine), then the OS opener;
//! - `panel`: fetched from the payload-named path and returned; the page
//!   is kept, so its own actions are looked up and run the same way under
//!   the view name `panel:<path>`;
//! - `endpoint`: `POST {actions}` with `confirmed: true` only when the
//!   dialog was accepted, and, for a row fed by more than one source, the
//!   owning source and its row in `target` (see `sources::CallTarget`); `200` is done, `202 {jobId}` is polled from a
//!   thread, `202 {jobId, run}` spawns the run's argv in a pane of the
//!   source's project and reports the exit back, `503` is "may or may not
//!   have happened" and is never retried;
//! - `agent`: the tool resolved by name, the folder checked against the cwd
//!   roots, the prompt shown first (per the source's prompt policy), then
//!   the ordinary agent spawn with `working_dir`, `env` and the source as
//!   the journal actor;
//! - `terminal`: the argv (or the default shell) in the checked folder.
//!
//! Launches and endpoint calls are journaled under actor `source:<id>`
//! (the manifest's `source.id`): on the launched row for agents and
//! terminals, on the source's own process row for endpoint calls.
//!
//! Every endpoint call also tells the source who asked for it, in the
//! `X-Chappa-Actor` header (`sources::CallActor`): `human:<OS user>` for
//! the actions the person runs from the views. Only the webview's own
//! commands run source actions today; no control route or MCP tool does,
//! so no call is sent as `agent:<id>` yet ([`run_action_as`] takes the
//! caller for when one does).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, State};
use term_core::actor::epoch_ms;
use term_core::pty::PtySpec;

use crate::agent_tools::AgentToolsState;
use crate::agents::{spawn_agent_with, SpawnAgentRequest, SpawnContext};
use crate::projects::Projects;
use crate::records::{Records, Scope};
use crate::registry::{
    actor_config, emit_created, AfterStop, AppCreatedBroadcast, CreatedEvent, ExitHandler,
    NullSink, RecordBinding, Registry, TermId,
};
use crate::roots::{check_cwd, Root};
use crate::settings::SettingsState;
use crate::sources::actions::{
    action_verdict, agent_launch_hash, check_env_values, check_input_values, reject_hidden,
    resolve_tool, validate_env, NoteRule, SourceAction, VerdictContext,
};
use crate::sources::{
    iso_utc, main_window_only, ActionDto, CallActor, CallTarget, JobRecord, PromptPolicy,
    SourceInfo, Sources, SourcesListing,
};
use project_model::records::{
    new_record_id, JobRecord as ProjectJobRecord, RecordKind, Run, TailKind,
};

/// A run's pane dump in the exit report is capped here, with a marker.
pub const OUTPUT_CAP_BYTES: usize = 4 * 1024 * 1024;
pub const OUTPUT_TRUNCATED_MARKER: &str = "\n[output truncated: the pane dump exceeded 4 MiB]";
/// A polled job is asked about this often, and given up on after this long
/// without an answer (its record then reads `lost`).
pub const JOB_POLL_EVERY: Duration = Duration::from_secs(1);
pub const JOB_POLL_MAX_SILENCE: Duration = Duration::from_secs(120);
/// What a 503 means to the user. Never auto-retried.
pub const UNCERTAIN_MESSAGE: &str =
    "The action may or may not have happened; check the source before retrying.";

/// Everything the runner reaches for.
#[derive(Clone)]
pub struct ActionDeps {
    pub registry: Registry,
    pub tools: AgentToolsState,
    pub settings: SettingsState,
    pub projects: Projects,
    pub records: Records,
    pub sources: Sources,
    /// The app, for broadcasts. `None` in tests: rows are then created but
    /// not announced.
    pub app: Option<AppHandle>,
}

/// What `source_run_action` answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionOutcome {
    /// `200`: the source did it.
    Done { message: Option<String> },
    /// `202 {jobId}`: started; the record is updated as it is polled.
    Job { job_id: String },
    /// `202 {jobId, run}`: started, and the job's CLI runs in this pane.
    Run { job_id: String, term_id: TermId },
    /// `503`: nobody knows.
    Uncertain { message: String },
    /// A link opened.
    Opened { url: String },
    /// A panel's page.
    Panel { payload: Value },
    /// An agent or terminal row was launched (`what` = agent | terminal).
    Launched { term_id: TermId, what: &'static str },
}

/// The journal actor for a source.
pub fn actor_for(info: &SourceInfo) -> String {
    format!("source:{}", info.manifest_id)
}

/// Cap a pane dump for the exit report. Cuts on a character boundary and
/// appends the marker when anything was dropped.
pub fn cap_output(lines: &[String], cap: usize) -> String {
    let mut text = lines.join("\n");
    if text.len() <= cap {
        return text;
    }
    let mut cut = cap;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text.push_str(OUTPUT_TRUNCATED_MARKER);
    text
}

/// The roots an action of `info`'s source may use: its project's (every
/// open project's for an attached source) plus the roots it was trusted
/// with itself. A command of the workspace file (launched, of no project)
/// also works in the file's own folder, the folder its content was trusted
/// in.
fn roots_for(deps: &ActionDeps, info: &SourceInfo) -> Vec<Root> {
    source_roots(&deps.projects, info)
}

/// [`roots_for`] over the projects alone.
pub fn source_roots(projects: &Projects, info: &SourceInfo) -> Vec<Root> {
    let mut roots = projects.cwd_roots(info.project_id, Some(&info.id));
    if let (None, Some(file), Some(_)) = (info.project_id, &info.project_path, &info.command) {
        if let Some(folder) = file.parent() {
            roots.push(Root::new(
                folder,
                crate::roots::RootKind::Source {
                    source_id: info.id.clone(),
                },
            ));
        }
    }
    roots
}

/// Why a call of `info`'s source is refused because it is a stack runner
/// whose definition is not the trusted one: any call that `mutates`. Read
/// calls (views, panels, links, non-mutating endpoints) are never refused
/// for it.
pub fn untrusted_stack_refusal(
    projects: &Projects,
    info: &SourceInfo,
    mutates: bool,
) -> Option<String> {
    if !mutates {
        return None;
    }
    projects.stack_refusal(info.project_id?, Some(info.command.as_deref()?))
}

/// Run `action_id` of `key` in `view` of the source `source_id`, for the
/// person at the app.
pub fn run_action(
    deps: &ActionDeps,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    action_id: &str,
    confirmed: bool,
    note: Option<&str>,
) -> Result<ActionOutcome, String> {
    run_action_as(
        deps,
        &CallActor::human(),
        source_id,
        view,
        key,
        action_id,
        confirmed,
        note,
    )
}

/// What the person answered in an action's dialog besides the confirm:
/// the note and the input values (`{name: value}`) of an endpoint, and for
/// an `agent` action the launch digest (`prompt_hash` of its [`ActionDto`])
/// of the prompt the dialog displayed.
///
/// [`ActionDto`]: crate::sources::ActionDto
#[derive(Debug, Clone, Copy, Default)]
pub struct Answers<'a> {
    pub confirmed: bool,
    pub note: Option<&'a str>,
    pub values: Option<&'a Value>,
    pub prompt_hash: Option<&'a str>,
}

/// An action that asks its source for its question when clicked, made
/// into the one the person answered: the question, inputs and params the
/// last preview of exactly this action on this row showed. Without one (or
/// with one taken or too old) it is refused before anything is sent: the
/// dialog never showed what the call would do.
fn with_shown_preview(
    deps: &ActionDeps,
    action: SourceAction,
    slot: &str,
) -> Result<SourceAction, String> {
    if !crate::sources::actions::needs_preview(&action) {
        return Ok(action);
    }
    let shown = deps.sources.take_preview(slot).ok_or_else(|| {
        format!(
            "`{}` was not shown with its question just now; click it again",
            action.id()
        )
    })?;
    crate::sources::actions::apply_preview(action, &shown)
}

/// [`run_action`] with the dialog's input values.
pub fn run_action_with(
    deps: &ActionDeps,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    action_id: &str,
    answers: Answers<'_>,
) -> Result<ActionOutcome, String> {
    run_action_with_as(
        deps,
        &CallActor::human(),
        source_id,
        view,
        key,
        action_id,
        answers,
    )
}

/// [`run_action_with`] on behalf of `caller` (its `X-Chappa-Actor`): the
/// same lookup, the same shown-question rule and every check of
/// [`run_action`], only who the source is told asked differs.
pub fn run_action_with_as(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    action_id: &str,
    answers: Answers<'_>,
) -> Result<ActionOutcome, String> {
    let (action, info, target) = deps
        .sources
        .action_for_call(source_id, view, key, action_id)?;
    let action = with_shown_preview(
        deps,
        action,
        &crate::sources::preview_slot(source_id, view, key, None, action_id),
    )?;
    run_found(
        deps, caller, source_id, view, key, action, info, target, answers,
    )
}

/// [`run_item_action`] with the dialog's input values.
pub fn run_item_action_with(
    deps: &ActionDeps,
    source_id: &str,
    view: &str,
    owner: &str,
    key: &str,
    action_id: &str,
    answers: Answers<'_>,
) -> Result<ActionOutcome, String> {
    run_item_action_with_as(
        deps,
        &CallActor::human(),
        source_id,
        view,
        owner,
        key,
        action_id,
        answers,
    )
}

/// [`run_item_action_with`] on behalf of `caller` (its `X-Chappa-Actor`):
/// the same lookup in the declaring source's trusted manifest and every
/// check, only who the source is told asked differs.
#[allow(clippy::too_many_arguments)]
pub fn run_item_action_with_as(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    view: &str,
    owner: &str,
    key: &str,
    action_id: &str,
    answers: Answers<'_>,
) -> Result<ActionOutcome, String> {
    let (action, info, target) = deps
        .sources
        .item_action(source_id, view, owner, key, action_id)?;
    let action = with_shown_preview(
        deps,
        action,
        &crate::sources::preview_slot(source_id, view, Some(key), Some(owner), action_id),
    )?;
    run_found(
        deps,
        caller,
        source_id,
        view,
        Some(key),
        action,
        info,
        target,
        answers,
    )
}

/// What [`preview_action`] answers the dialog.
pub type PreviewDto = crate::sources::actions::Preview;

/// Ask the source for the question of an action that declares `preview`
/// (`source_id`'s action `action_id` on `view` row `key`, or its item action
/// there on `owner`'s row): `POST {actions}` with `preview: true` and the
/// call's target, never `confirmed`. The answer is checked, kept for the
/// confirmed call, and returned for the dialog. A source must change
/// nothing for a preview; the app sends nothing that would let it.
pub fn preview_action(
    deps: &ActionDeps,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    owner: Option<&str>,
    action_id: &str,
) -> Result<PreviewDto, String> {
    preview_action_as(
        deps,
        &CallActor::human(),
        source_id,
        view,
        key,
        owner,
        action_id,
    )
}

/// [`preview_action`] on behalf of `caller` (its `X-Chappa-Actor`).
pub fn preview_action_as(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    owner: Option<&str>,
    action_id: &str,
) -> Result<PreviewDto, String> {
    let (action, info, target) = match (owner, key) {
        (Some(owner), Some(key)) => deps
            .sources
            .item_action(source_id, view, owner, key, action_id)?,
        (Some(_), None) => return Err("an item action needs the row's key".into()),
        (None, key) => deps
            .sources
            .action_for_call(source_id, view, key, action_id)?,
    };
    let SourceAction::Endpoint {
        id,
        params,
        mutates,
        disabled,
        preview: true,
        ..
    } = action
    else {
        return Err(format!(
            "`{action_id}` does not ask its source for its question"
        ));
    };
    if let Some(why) = disabled {
        return Err(why);
    }
    if let Some(why) = untrusted_stack_refusal(&deps.projects, &info, mutates) {
        return Err(why);
    }
    let mut body = json!({ "id": id, "target": target.body(view, key), "preview": true });
    if let Some(params) = params {
        body["params"] = params;
    }
    let reply = deps.sources.call_endpoint(source_id, &body, caller)?;
    if reply.status != 200 {
        let why = reply.body["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("the source answered {}", reply.status));
        return Err(why);
    }
    let shown = crate::sources::actions::parse_preview_reply(&reply.body)
        .map_err(|why| format!("{}: {why}", info.label))?;
    deps.sources.keep_preview(
        crate::sources::preview_slot(source_id, view, key, owner, &id),
        shown.clone(),
    );
    Ok(shown)
}

/// [`run_action`] on behalf of `caller` (sent to the source as its
/// `X-Chappa-Actor`).
#[allow(clippy::too_many_arguments)]
pub fn run_action_as(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    action_id: &str,
    confirmed: bool,
    note: Option<&str>,
) -> Result<ActionOutcome, String> {
    let (action, info, target) = deps
        .sources
        .action_for_call(source_id, view, key, action_id)?;
    run_found(
        deps,
        caller,
        source_id,
        view,
        key,
        action,
        info,
        target,
        Answers {
            confirmed,
            note,
            ..Answers::default()
        },
    )
}

/// Run `action_id` under `key` in `source_id`'s cached `view` for
/// `caller`, with `answers` (the confirm and the input values): what the
/// control surface's stack-action route runs for the person or an agent.
pub fn run_action_for(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    action_id: &str,
    answers: Answers<'_>,
) -> Result<ActionOutcome, String> {
    let (action, info, target) = deps
        .sources
        .action_for_call(source_id, view, key, action_id)?;
    run_found(
        deps, caller, source_id, view, key, action, info, target, answers,
    )
}

/// Whether `id` is a stack's custom action: `action:<name>`, or a
/// several-row script's `<component>:action:<name>`.
pub fn is_custom_action_id(id: &str) -> bool {
    let rest = match id.split_once(':') {
        Some(("action", _)) => id,
        Some((_, rest)) => rest,
        None => return false,
    };
    rest.strip_prefix("action:").is_some_and(|n| !n.is_empty())
}

/// Run the item action `action_id` that `source_id` offers on the `view`
/// row `key` of the source `owner`. The call goes to `source_id` and its
/// target names the owner and carries the owner's row.
#[allow(clippy::too_many_arguments)]
pub fn run_item_action(
    deps: &ActionDeps,
    source_id: &str,
    view: &str,
    owner: &str,
    key: &str,
    action_id: &str,
    confirmed: bool,
    note: Option<&str>,
) -> Result<ActionOutcome, String> {
    let (action, info, target) = deps
        .sources
        .item_action(source_id, view, owner, key, action_id)?;
    run_found(
        deps,
        &CallActor::human(),
        source_id,
        view,
        Some(key),
        action,
        info,
        target,
        Answers {
            confirmed,
            note,
            ..Answers::default()
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn run_found(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    view: &str,
    key: Option<&str>,
    action: SourceAction,
    info: SourceInfo,
    target: CallTarget,
    answers: Answers<'_>,
) -> Result<ActionOutcome, String> {
    let Answers {
        confirmed,
        note,
        values,
        prompt_hash,
    } = answers;
    let tools = deps.tools.list();
    let roots = roots_for(deps, &info);
    let lan = crate::lan_links::allowed();
    let verdict = action_verdict(
        &action,
        &VerdictContext {
            tools: &tools,
            roots: &roots,
            link_hosts: &info.link_hosts,
            lan: &lan,
        },
    );
    if !verdict.enabled {
        return Err(verdict
            .reason
            .unwrap_or_else(|| "the action is not available".into()));
    }
    let actor = actor_for(&info);
    match action {
        SourceAction::Link { url, .. } => {
            deps.sources.link_check(source_id, &url)?;
            tauri_plugin_opener::open_url(&url, None::<&str>)
                .map_err(|e| format!("could not open {url}: {e}"))?;
            Ok(ActionOutcome::Opened { url })
        }
        SourceAction::Panel { endpoint, .. } => Ok(ActionOutcome::Panel {
            payload: deps.sources.panel(source_id, &endpoint)?,
        }),
        SourceAction::Endpoint {
            id,
            label: action_label,
            mutates,
            confirm,
            params,
            note: rule,
            inputs,
            disabled,
            preview,
        } => {
            // The verdict above refuses it already; said again here, next to
            // the call, so no later change to the verdict can send it.
            if let Some(why) = disabled {
                return Err(why);
            }
            // Its question is the one its source writes when it is clicked;
            // a run that did not go through that question is not sent.
            if preview {
                return Err(format!(
                    "`{id}` must be shown with its question first; click it again"
                ));
            }
            if mutates && confirm.is_none() {
                return Err("a mutating action without a confirm text is not offered".into());
            }
            // A stack runner whose definition is not the trusted one is
            // read-only: acknowledgements are changes too. The runner
            // refuses as well; this keeps the call from being sent.
            if let Some(why) = untrusted_stack_refusal(&deps.projects, &info, mutates) {
                return Err(why);
            }
            if mutates && !confirmed {
                return Err(format!(
                    "`{id}` changes something and must be confirmed first"
                ));
            }
            let note = note.map(str::trim).filter(|n| !n.is_empty());
            if rule == Some(NoteRule::Required) && note.is_none() {
                return Err(format!("`{id}` needs a note"));
            }
            // Values the action asks for are checked against what it
            // declared before anything is sent; the source checks again.
            let params = check_input_values(&inputs, values, params)
                .map_err(|why| format!("`{id}`: {why}"))?;
            let mut body = json!({ "id": id, "target": target.body(view, key) });
            if let Some(params) = params {
                body["params"] = params;
            }
            if let Some(note) = note {
                body["note"] = Value::String(note.to_owned());
            }
            // Set by the app, only after the dialog; a non-mutating action
            // needs none and sends none.
            if mutates && confirmed {
                body["confirmed"] = Value::Bool(true);
            }
            // Acknowledgements and actions that destroy data need the person's
            // key, over exactly this call (its plan fingerprint, inputs and
            // note), before it is sent; the proof goes with it, and the
            // stack runner checks it again.
            // The prompt names the source as it is shown everywhere else, and
            // both labels come from its manifest: hidden characters visible.
            let label = format!(
                "{}: {}",
                deps.sources
                    .gate_name(source_id)
                    .unwrap_or_else(|| stack_core::trust::visible(&info.label)),
                stack_core::trust::visible(&action_label)
            );
            if let Some(kind) = crate::touch_gate::source_action_kind(&id) {
                attach_person_proof(deps, caller, source_id, &info, &label, kind, &mut body)?;
            }
            let mut reply = deps.sources.call_endpoint(source_id, &body, caller)?;
            // A workflow move only a person may make: the runner says so, and
            // the call goes again with the person's proof once they touched
            // the key (the first answer changed nothing).
            if reply.status == 403
                && reply.body["kind"] == PERSON_PROOF_KIND
                && body.get(person_gate::proof::PROOF_FIELD).is_none()
                && person_gate::proof::is_workflow_action(&id)
            {
                attach_person_proof(
                    deps,
                    caller,
                    source_id,
                    &info,
                    &label,
                    person_gate::grant::ActionKind::PersonMove,
                    &mut body,
                )?;
                reply = deps.sources.call_endpoint(source_id, &body, caller)?;
            }
            // A custom stack action an agent asked for, which its definition
            // lets agents ask for: the runner wants the person's approval of
            // exactly this run. Until they give it, this raises the gate's
            // request and the agent's call ends waiting for it.
            if reply.status == 403
                && reply.body["kind"] == PERSON_PROOF_KIND
                && body.get(person_gate::proof::PROOF_FIELD).is_none()
                && matches!(caller, CallActor::Agent(_))
                && is_custom_action_id(&id)
            {
                attach_person_proof(
                    deps,
                    caller,
                    source_id,
                    &info,
                    &label,
                    person_gate::grant::ActionKind::AgentStackAction,
                    &mut body,
                )?;
                reply = deps.sources.call_endpoint(source_id, &body, caller)?;
            }
            journal_endpoint(
                deps,
                &info,
                &actor,
                &format!(
                    "action `{id}` on {view}{} → {}",
                    key.map(|k| format!("/{k}")).unwrap_or_default(),
                    reply.status
                ),
            );
            match reply.status {
                200 => {
                    if id == CANCEL_JOB_ACTION {
                        stop_cancelled_job_panes(
                            deps,
                            source_id,
                            body["params"]["jobId"].as_str(),
                            key,
                        );
                    }
                    // What the source just did may show in its views now.
                    deps.sources.refresh_soon(source_id);
                    Ok(ActionOutcome::Done {
                        message: reply.body["message"].as_str().map(str::to_owned),
                    })
                }
                202 => {
                    let job_id = reply.body["jobId"]
                        .as_str()
                        .filter(|j| !j.trim().is_empty())
                        .ok_or("the source answered 202 without a jobId")?
                        .to_owned();
                    let run = reply.body.get("run").filter(|r| r.is_object()).cloned();
                    // The view shows the job (and its verbs disabled) now,
                    // not at the next poll.
                    deps.sources.refresh_soon(source_id);
                    let label = run
                        .as_ref()
                        .and_then(|r| r["title"].as_str())
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{}: {action_label}", info.label));
                    let record = JobRecord {
                        job_id: job_id.clone(),
                        label: Some(label),
                        action_id: id.clone(),
                        view: view.to_owned(),
                        key: key.map(str::to_owned),
                        started_utc: iso_utc(epoch_ms()),
                        state: "running".into(),
                        run: run.is_some(),
                        term_id: None,
                        exit_code: None,
                        ended_utc: None,
                        log: None,
                        summary: None,
                    };
                    deps.sources.job_started(source_id, record);
                    match run {
                        Some(run) => {
                            let origin = JobOrigin {
                                action_id: &id,
                                action_label: &action_label,
                                view,
                                key,
                            };
                            let term_id = match spawn_job_run(
                                deps, source_id, &info, &job_id, &origin, &run, &actor,
                            ) {
                                Ok(t) => t,
                                Err(e) => {
                                    report_spawn_failure(&deps.sources, source_id, &job_id, &e);
                                    return Err(e);
                                }
                            };
                            deps.sources
                                .job_update(source_id, &job_id, |j| j.term_id = Some(term_id));
                            Ok(ActionOutcome::Run { job_id, term_id })
                        }
                        None => {
                            poll_job(deps.sources.clone(), source_id.to_owned(), job_id.clone());
                            Ok(ActionOutcome::Job { job_id })
                        }
                    }
                }
                503 => {
                    let detail = reply.body["message"].as_str().filter(|m| !m.is_empty());
                    Ok(ActionOutcome::Uncertain {
                        message: match detail {
                            Some(d) => format!("{UNCERTAIN_MESSAGE} ({d})"),
                            None => UNCERTAIN_MESSAGE.to_owned(),
                        },
                    })
                }
                _ => Err(reply.as_error().to_string()),
            }
        }
        SourceAction::Agent {
            label,
            cwd,
            prompt,
            tool,
            title,
            env,
            ..
        } => {
            let tool = resolve_tool(&tools, tool.as_deref())?;
            let cwd = check_cwd(&roots, &cwd).into_result()?;
            validate_env(&env)?;
            check_env_values(&env)?;
            reject_hidden("the prompt", &prompt)?;
            // Approval is of the exact launch, not of the action id: the
            // payload may have been replaced (or the id reused on another
            // row) since the dialog drew its text.
            let launch = agent_launch_hash(&prompt, &cwd, tool, &env);
            if prompt_hash.is_some_and(|shown| shown != launch) {
                return Err(format!(
                    "the prompt of `{label}` changed after it was shown; open the action again to see the new text"
                ));
            }
            let accepted_now = confirmed && prompt_hash == Some(launch.as_str());
            if !accepted_now && deps.sources.prompt_needs_dialog(source_id, &launch)? {
                return Err(format!(
                    "the prompt of `{label}` must be shown and accepted before it runs"
                ));
            }
            let req = SpawnAgentRequest {
                agent_tool_id: tool.id,
                project_id: info.project_id,
                name: Some(title.unwrap_or(label)),
                prompt: Some(prompt),
                working_dir: Some(cwd.display().to_string()),
                env: env.into_iter().collect::<IndexMap<String, String>>(),
                journal_actor: Some(actor.clone()),
                ..SpawnAgentRequest::default()
            };
            let ctx = SpawnContext {
                registry: &deps.registry,
                tools: &deps.tools,
                settings: &deps.settings,
                projects: &deps.projects,
                records: &deps.records,
                actor: None,
                caller: Default::default(),
            };
            let resp = spawn_agent_with(ctx, req, Arc::new(NullSink), deps.app.clone())?;
            if accepted_now {
                deps.sources.mark_prompt_shown(source_id, &launch)?;
            }
            Ok(ActionOutcome::Launched {
                term_id: resp.process_id,
                what: "agent",
            })
        }
        SourceAction::Terminal {
            label,
            cwd,
            command,
            env,
            ..
        } => {
            let cwd = check_cwd(&roots, &cwd).into_result()?;
            validate_env(&env)?;
            check_env_values(&env)?;
            let term_id = spawn_terminal_row(
                deps, &info, &label, &command, &cwd, &env, &actor, None, None,
            )?;
            Ok(ActionOutcome::Launched {
                term_id,
                what: "terminal",
            })
        }
    }
}

/// How the stack runner refuses a call that needs the person's proof.
pub const PERSON_PROOF_KIND: &str = "person-proof-required";

/// Attach the person's proof (see `person_gate::proof`) to the gated call
/// `body` to `source_id`: the gate asks the person first (a call that did
/// not start in the app's window waits for Approve in the list) and hands
/// out what they signed; the launch MAC names this call, this source's
/// address and a fresh nonce, keyed by the runner's launch key. Nothing is
/// attached without the gate's approval: an error leaves `body` as it was.
fn attach_person_proof(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    info: &SourceInfo,
    description: &str,
    kind: person_gate::grant::ActionKind,
    body: &mut Value,
) -> Result<(), String> {
    use person_gate::proof;
    let requester = match caller {
        CallActor::Human(_) => crate::touch_gate::Requester::Window,
        CallActor::Agent(who) => crate::touch_gate::Requester::Other {
            who: format!("agent {who}"),
        },
        CallActor::Automation(run) => crate::touch_gate::Requester::Other {
            who: format!("automation run {run}"),
        },
    };
    let hash = proof::call_hash(body);
    let approved = crate::touch_gate::require_signed(
        &crate::touch_gate::Action {
            kind,
            target: &proof::call_target(&info.manifest_id, body),
            content_hash: &hash,
            description,
        },
        &requester,
        false,
    )?;
    let (instance, key) = deps
        .sources
        .proof_binding(source_id)
        .ok_or_else(|| format!("no source {source_id}"))?;
    let nonce = proof::new_nonce().map_err(|e| e.to_string())?;
    let id = body["id"].as_str().unwrap_or_default().to_owned();
    let p = proof::PersonProof {
        mac: key.map(|k| proof::launch_mac(&k, &id, &hash, &nonce, &instance)),
        window: approved.as_ref().is_some_and(|(_, w)| *w),
        grant: approved.map(|(g, _)| g),
        nonce,
    };
    body[proof::PROOF_FIELD] = serde_json::to_value(p).map_err(|e| e.to_string())?;
    Ok(())
}

/// An endpoint call's journal line lands on the source's own process row
/// (a launched source); an attached source has no row, so the log gets it.
fn journal_endpoint(deps: &ActionDeps, info: &SourceInfo, actor: &str, text: &str) {
    match info.term_id {
        Some(term_id) => deps.registry.record_input_as(
            term_id,
            0,
            text.to_owned(),
            false,
            Some(actor),
            Some("endpoint"),
        ),
        None => log::info!("[sources] {actor}: {text}"),
    }
}

/// The durable record a terminal row runs for: a job's pane is a `job`
/// record, bound before the spawn so even an instant exit lands on it.
struct RowRecord {
    binding: RecordBinding,
    kind: RecordKind,
}

/// A terminal row in the source's project running `argv` (empty = the
/// default shell) in `cwd`, journaled under the source. `on_exit` is the
/// job runner's exit hook and `record` its job record when the row is a
/// job's run.
#[allow(clippy::too_many_arguments)]
fn spawn_terminal_row(
    deps: &ActionDeps,
    info: &SourceInfo,
    name: &str,
    argv: &[String],
    cwd: &std::path::Path,
    env: &BTreeMap<String, String>,
    actor: &str,
    on_exit: Option<ExitHandler>,
    record: Option<RowRecord>,
) -> Result<TermId, String> {
    let settings = deps.settings.snapshot();
    let spec = if argv.is_empty() {
        crate::commands::to_pty_spec(
            crate::commands::PtySpecDto {
                command: String::new(),
                args: None,
                cwd: Some(cwd.display().to_string()),
                env: Some(env.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
                cols: None,
                rows: None,
                profile: None,
            },
            &settings,
        )
    } else {
        PtySpec {
            command: argv[0].clone(),
            args: argv[1..].to_vec(),
            cwd: Some(cwd.to_path_buf()),
            env: env.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            cols: 80,
            rows: 24,
            handoff: None,
            run_as: None,
        }
    };
    let cfg = actor_config(spec.clone(), None, &settings);
    let (binding, record_kind) = match record {
        Some(r) => (Some(r.binding), Some(r.kind)),
        None => (None, None),
    };
    let id = deps.registry.create_terminal_with_exit(
        cfg,
        Arc::new(NullSink),
        deps.app.clone(),
        name.to_owned(),
        on_exit,
        binding.clone(),
    )?;
    if let Some(project_id) = info.project_id {
        deps.registry.set_project_shell(id, project_id);
    }
    let launch = format!(
        "launch {} {} in {}",
        spec.command,
        stack_core::credentials::mask_argv(&spec.args)
            .iter()
            .map(|a| project_model::words::quote_word(a))
            .collect::<Vec<_>>()
            .join(" "),
        crate::roots::display(cwd)
    );
    deps.registry
        .record_input_as(id, 0, launch, false, Some(actor), Some("launch"));
    if let Some(app) = &deps.app {
        emit_created(
            &AppCreatedBroadcast(app.clone()),
            CreatedEvent {
                term_id: id,
                name: name.to_owned(),
                kind: "terminal",
                project_id: info.project_id,
                agent_tool_id: None,
                run_as: None,
                parent_process_id: None,
                record_id: binding.map(|b| b.record_id),
                last_run: deps.registry.run_head(id),
                record_kind,
            },
        );
    }
    Ok(id)
}

/// The `run` block of a 202 reply, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBlock {
    pub argv: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub title: Option<String>,
    /// The grace period the source gives the job's pane, in seconds
    /// (`run.stopGrace`); `None` = the app's setting.
    pub stop_grace: Option<u32>,
}

pub fn parse_run_block(run: &Value) -> Result<RunBlock, String> {
    let argv: Vec<String> = run["argv"]
        .as_array()
        .ok_or("the job's `run.argv` must be a list")?
        .iter()
        .map(|w| {
            w.as_str()
                .map(str::to_owned)
                .ok_or_else(|| "the job's `run.argv` must hold strings".to_owned())
        })
        .collect::<Result<_, _>>()?;
    if argv.first().is_none_or(|w| w.trim().is_empty()) {
        return Err("the job's `run.argv` names no program".into());
    }
    let cwd = run["cwd"]
        .as_str()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .ok_or("the job's `run.cwd` must be a folder")?
        .to_owned();
    let mut env = BTreeMap::new();
    match run.get("env") {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            for (k, v) in map {
                env.insert(
                    k.clone(),
                    v.as_str()
                        .ok_or_else(|| format!("the job's env `{k}` must be a string"))?
                        .to_owned(),
                );
            }
        }
        Some(_) => return Err("the job's `run.env` must be an object of strings".into()),
    }
    validate_env(&env)?;
    check_env_values(&env)?;
    let stop_grace = match run.get("stopGrace") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|g| u32::try_from(g).ok())
                .filter(|g| *g <= project_model::settings::STOP_GRACE_S_RANGE.1)
                .ok_or_else(|| {
                    format!(
                        "the job's `run.stopGrace` must be a whole number of seconds from 0 to {}",
                        project_model::settings::STOP_GRACE_S_RANGE.1
                    )
                })?,
        ),
    };
    Ok(RunBlock {
        argv,
        cwd,
        env,
        stop_grace,
        title: run["title"]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned),
    })
}

/// Which action of which view started a job (what its record says).
struct JobOrigin<'a> {
    action_id: &'a str,
    action_label: &'a str,
    view: &'a str,
    key: Option<&'a str>,
}

/// Spawn a job's `run` in a pane of the source's project; on exit the
/// pane's text (capped) goes back to the source as the job's exit report.
///
/// The pane is a durable `job` record (in the source's project, or the
/// workspace for an attached source): its run — start, end, exit code, the
/// automatic tail, a summary the job posts — outlives the pane, so the
/// dashboard and the record card show it like any other run. The record
/// keeps the source's job id; the source's own job log stays the source's.
/// A record the store refuses only costs the history: the job still runs.
#[allow(clippy::too_many_arguments)]
fn spawn_job_run(
    deps: &ActionDeps,
    source_id: &str,
    info: &SourceInfo,
    job_id: &str,
    origin: &JobOrigin<'_>,
    run: &Value,
    actor: &str,
) -> Result<TermId, String> {
    let run = parse_run_block(run)?;
    let roots = roots_for(deps, info);
    let cwd = check_cwd(&roots, &run.cwd).into_result()?;
    let title = run
        .title
        .clone()
        .unwrap_or_else(|| format!("{} job {job_id}", info.label));
    let record = job_record(
        deps, source_id, info, job_id, origin, &title, &run.argv, &cwd,
    );
    let (sources, registry, source_id, job_id_owned) = (
        deps.sources.clone(),
        deps.registry.clone(),
        source_id.to_owned(),
        job_id.to_owned(),
    );
    let on_exit: ExitHandler = Arc::new(move |term_id, exit_code, _closed| {
        let (sources, registry, source_id, job_id) = (
            sources.clone(),
            registry.clone(),
            source_id.clone(),
            job_id_owned.clone(),
        );
        // Off the pump thread: a POST to the source must not stall the
        // terminal's event stream.
        std::thread::spawn(move || {
            report_job_exit(&sources, &registry, &source_id, &job_id, term_id, exit_code)
        });
    });
    let record_id = record.as_ref().map(|r| r.binding.record_id.clone());
    let run_uuid = record.as_ref().map(|r| r.binding.run_uuid.clone());
    match spawn_terminal_row(
        deps,
        info,
        &title,
        &run.argv,
        &cwd,
        &run.env,
        actor,
        Some(on_exit),
        record,
    ) {
        Ok(id) => {
            // Closing the pane stops the job cleanly, and everything it
            // started goes with the pane however it closes.
            let plan = crate::stop_plans::job(&deps.settings.snapshot(), run.stop_grace);
            deps.registry.set_stop_plan(id, plan);
            Ok(id)
        }
        Err(e) => {
            // The run began in the store but no terminal ever ran it.
            if let (Some(record_id), Some(run_uuid)) = (record_id, run_uuid) {
                use crate::registry::RunRecorder;
                deps.records.run_stopped(&record_id, &run_uuid, epoch_ms());
            }
            Err(e)
        }
    }
}

/// A cancel the source took: the job's pane, while it still runs, is
/// stopped the way closing it stops it, so it ends even when the program in
/// it does not end by itself. The pane stays, showing how the job ended
/// (nobody asked for it to close); its record keeps the last screen.
fn stop_cancelled_job_panes(
    deps: &ActionDeps,
    source_id: &str,
    job_id: Option<&str>,
    key: Option<&str>,
) {
    for term_id in cancelled_job_panes(&deps.sources.jobs(source_id), job_id, key) {
        // Only a pane that takes a clean stop: never a hard close here.
        if deps.registry.has_stop_plan(term_id) {
            deps.registry.stop_terminal(term_id, false, AfterStop::Keep);
        }
    }
}

/// The panes a cancel of `jobs` (one source's) reaches: the pane of the job
/// `job_id`, or without one (the source cancels the job of the row `key`)
/// of every job started on that row; only panes this app runs a job in
/// that is still running. The panes come from the app's own job records,
/// never from what the source answered, so a source cannot reach any other
/// terminal.
fn cancelled_job_panes(jobs: &[JobRecord], job_id: Option<&str>, key: Option<&str>) -> Vec<TermId> {
    jobs.iter()
        .filter(|j| j.run && j.state == "running")
        .filter(|j| match job_id {
            Some(id) => j.job_id == id,
            None => key.is_some() && j.key.as_deref() == key,
        })
        .filter_map(|j| j.term_id)
        .collect()
}

/// Write the job's record and its first (only) run before the pane exists.
#[allow(clippy::too_many_arguments)]
fn job_record(
    deps: &ActionDeps,
    source_id: &str,
    info: &SourceInfo,
    job_id: &str,
    origin: &JobOrigin<'_>,
    title: &str,
    argv: &[String],
    cwd: &std::path::Path,
) -> Option<RowRecord> {
    let scope = info.project_id.map_or(Scope::Workspace, Scope::Project);
    let made = (|| -> Result<RowRecord, String> {
        let record = ProjectJobRecord {
            record_id: new_record_id()?,
            name: title.to_owned(),
            source_id: source_id.to_owned(),
            source_label: info.label.clone(),
            action_id: origin.action_id.to_owned(),
            action_label: origin.action_label.to_owned(),
            view: origin.view.to_owned(),
            key: origin.key.map(str::to_owned),
            job_id: job_id.to_owned(),
            argv: argv.to_vec(),
            cwd: Some(crate::roots::display(cwd)),
            last_run: None,
        };
        let record_id = record.record_id.clone();
        deps.records.add_job_record(scope, record)?;
        let run_uuid = crate::control_http::random_hex(16)
            .map_err(|e| format!("cannot generate a run uuid: {e}"))?;
        deps.records.begin_run(
            scope,
            RecordKind::Job,
            &record_id,
            &Run::begin(run_uuid.clone(), epoch_ms(), TailKind::Text),
        )?;
        Ok(RowRecord {
            binding: RecordBinding {
                record_id,
                run_uuid,
            },
            kind: RecordKind::Job,
        })
    })();
    match made {
        Ok(r) => Some(r),
        Err(e) => {
            log::warn!(
                "[sources] job {job_id} of {}: its pane leaves no record: {e}",
                info.label
            );
            None
        }
    }
}

/// The job's pane never opened: tell the source why (`POST {jobs}/{id}`
/// with `error`, so the job does not wait as `pending` for a runner that
/// will not come), and end the app's record of it.
fn report_spawn_failure(sources: &Sources, source_id: &str, job_id: &str, why: &str) {
    let ended = iso_utc(epoch_ms());
    let report = json!({
        "exitCode": null,
        "endedUtc": ended,
        "output": "",
        "error": format!("the job's pane did not open: {why}"),
    });
    if let Err(e) = sources.job_report(source_id, job_id, &report) {
        log::warn!("[sources] job {job_id}: the spawn failure did not reach the source: {e}");
    }
    sources.job_update(source_id, job_id, |j| {
        j.state = "failed".into();
        j.ended_utc = Some(ended.clone());
        j.log = Some(format!("the job's pane did not open: {why}"));
    });
    sources.refresh_soon(source_id);
}

/// `POST {jobs}/{id}` with `{exitCode, endedUtc, output}` once the run's
/// pane exited, and the job record's end.
fn report_job_exit(
    sources: &Sources,
    registry: &Registry,
    source_id: &str,
    job_id: &str,
    term_id: TermId,
    exit_code: Option<i32>,
) {
    let output = registry
        .handle(term_id)
        .map(|h| cap_output(&h.dump_text(10_000), OUTPUT_CAP_BYTES))
        .unwrap_or_default();
    let code = exit_code.unwrap_or(-1);
    let ended = iso_utc(epoch_ms());
    let report = json!({ "exitCode": code, "endedUtc": ended, "output": output });
    let mut state = if code == 0 { "done" } else { "failed" };
    let mut summary = None;
    let note = match sources.job_report(source_id, job_id, &report) {
        Ok(reply) if (200..300).contains(&reply.status) => {
            summary = (code == 0)
                .then(|| crate::sources::job_summary(&reply.body))
                .flatten();
            state = crate::sources::job_end_state(state, &reply.body);
            None
        }
        Ok(reply) => Some(format!("the exit report was refused: {}", reply.as_error())),
        Err(e) => Some(format!("the exit report did not reach the source: {e}")),
    };
    if let Some(n) = &note {
        log::warn!("[sources] job {job_id}: {n}");
    }
    sources.job_update(source_id, job_id, |j| {
        j.state = state.into();
        j.exit_code = Some(code);
        j.ended_utc = Some(ended.clone());
        j.log = note;
        j.summary = summary;
    });
    // The view's last-job line and the verbs come back now.
    sources.refresh_soon(source_id);
}

/// Poll `GET jobs/{id}` until `done` / `failed`, updating the record; a
/// source silent for [`JOB_POLL_MAX_SILENCE`] leaves the job `lost`.
fn poll_job(sources: Sources, source_id: String, job_id: String) {
    let thread_name = format!("source job {job_id}");
    std::thread::Builder::new()
        .name(thread_name.clone())
        .spawn(move || {
            let mut last_answer = Instant::now();
            loop {
                if sources.is_shutting_down() {
                    return;
                }
                std::thread::sleep(JOB_POLL_EVERY);
                match sources.job_get(&source_id, &job_id) {
                    Ok(status) => {
                        last_answer = Instant::now();
                        let state = status["state"].as_str().unwrap_or("").to_owned();
                        let log = status["log"].as_str().map(str::to_owned);
                        if state == "done" || state == "failed" {
                            let state = crate::sources::job_end_state(&state, &status).to_owned();
                            let summary = (state != "failed")
                                .then(|| crate::sources::job_summary(&status))
                                .flatten();
                            sources.job_update(&source_id, &job_id, |j| {
                                j.state = state.clone();
                                j.log = log.clone();
                                j.ended_utc = Some(iso_utc(epoch_ms()));
                                j.summary = summary.clone();
                            });
                            sources.refresh_soon(&source_id);
                            return;
                        }
                    }
                    Err(e) => {
                        if last_answer.elapsed() >= JOB_POLL_MAX_SILENCE {
                            sources.job_update(&source_id, &job_id, |j| {
                                j.state = "lost".into();
                                j.log = Some(format!(
                                    "the source stopped answering about this job: {e}"
                                ));
                                j.ended_utc = Some(iso_utc(epoch_ms()));
                            });
                            return;
                        }
                    }
                }
            }
        })
        .map(|_| ())
        .unwrap_or_else(|e| log::error!("[sources] cannot start the {thread_name} poller: {e}"));
}

fn deps_of(
    registry: &State<'_, Registry>,
    tools: &State<'_, AgentToolsState>,
    settings: &State<'_, SettingsState>,
    projects: &State<'_, Projects>,
    records: &State<'_, Records>,
    sources: &State<'_, Sources>,
    app: AppHandle,
) -> ActionDeps {
    ActionDeps {
        registry: registry.inner().clone(),
        tools: tools.inner().clone(),
        settings: settings.inner().clone(),
        projects: projects.inner().clone(),
        records: records.inner().clone(),
        sources: sources.inner().clone(),
        app: Some(app),
    }
}

// ---- Tauri commands (main window only) ---------------------------------------------

/// The judged actions under `key` in a source's cached `view`, or on a
/// fetched panel page (`panel:<path>`). With `owner`: the item actions the
/// source offers on the row `key` of that other source.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn source_actions(
    window: tauri::Window,
    sources: State<'_, Sources>,
    tools: State<'_, AgentToolsState>,
    projects: State<'_, Projects>,
    source_id: String,
    view: String,
    key: Option<String>,
    owner: Option<String>,
) -> Result<Vec<ActionDto>, String> {
    main_window_only(&window)?;
    let info = sources.info(&source_id)?;
    let roots = source_roots(&projects, &info);
    match (owner, key) {
        (Some(owner), Some(key)) => {
            sources.item_actions(&source_id, &view, &owner, &key, &tools.list(), &roots)
        }
        (Some(_), None) => Err("an item action needs the row's key".into()),
        (None, key) => sources.actions(&source_id, &view, key.as_deref(), &tools.list(), &roots),
    }
}

/// Ask a source for the question of an action that declares `preview`
/// (see [`preview_action`]). Async: it calls the source.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn source_preview_action(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    tools: State<'_, AgentToolsState>,
    settings: State<'_, SettingsState>,
    projects: State<'_, Projects>,
    records: State<'_, Records>,
    sources: State<'_, Sources>,
    source_id: String,
    view: String,
    key: Option<String>,
    action_id: String,
    owner: Option<String>,
) -> Result<PreviewDto, String> {
    main_window_only(&window)?;
    let deps = deps_of(
        &registry, &tools, &settings, &projects, &records, &sources, app,
    );
    tauri::async_runtime::spawn_blocking(move || {
        preview_action(
            &deps,
            &source_id,
            &view,
            key.as_deref(),
            owner.as_deref(),
            &action_id,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Run one action. Async: it may call the source, spawn a process and
/// wait on an agent's ready gate.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn source_run_action(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    tools: State<'_, AgentToolsState>,
    settings: State<'_, SettingsState>,
    projects: State<'_, Projects>,
    records: State<'_, Records>,
    sources: State<'_, Sources>,
    source_id: String,
    view: String,
    key: Option<String>,
    action_id: String,
    confirmed: bool,
    note: Option<String>,
    owner: Option<String>,
    values: Option<Value>,
    prompt_hash: Option<String>,
) -> Result<ActionOutcome, String> {
    main_window_only(&window)?;
    let deps = deps_of(
        &registry, &tools, &settings, &projects, &records, &sources, app,
    );
    tauri::async_runtime::spawn_blocking(move || {
        let answers = Answers {
            confirmed,
            note: note.as_deref(),
            values: values.as_ref(),
            prompt_hash: prompt_hash.as_deref(),
        };
        match (owner, key) {
            (Some(owner), Some(key)) => {
                run_item_action_with(&deps, &source_id, &view, &owner, &key, &action_id, answers)
            }
            (Some(_), None) => Err("an item action needs the row's key".into()),
            (None, key) => run_action_with(
                &deps,
                &source_id,
                &view,
                key.as_deref(),
                &action_id,
                answers,
            ),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The action a stack source stops a running job with (`params.jobId`).
pub const CANCEL_JOB_ACTION: &str = "cancel-job";

/// What [`source_cancel_job`] answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelOutcome {
    /// The source took the request; the job's pane ends by itself once
    /// the job stopped.
    pub accepted: bool,
    pub message: String,
}

/// Ask `source_id` to stop its job `job_id` (the person confirmed it, from
/// closing the job's pane). A source that cannot cancel answers so, and the
/// caller decides whether to close the pane anyway.
pub fn cancel_job(
    deps: &ActionDeps,
    source_id: &str,
    job_id: &str,
) -> Result<CancelOutcome, String> {
    let info = deps.sources.info(source_id)?;
    let body = json!({
        "id": CANCEL_JOB_ACTION,
        "target": { "view": "environment", "key": null },
        "params": { "jobId": job_id },
        "confirmed": true,
    });
    let reply = deps
        .sources
        .call_endpoint(source_id, &body, &CallActor::human())?;
    journal_endpoint(
        deps,
        &info,
        &actor_for(&info),
        &format!("cancel job {job_id} → {}", reply.status),
    );
    deps.sources.refresh_soon(source_id);
    Ok(if (200..300).contains(&reply.status) {
        stop_cancelled_job_panes(deps, source_id, Some(job_id), None);
        CancelOutcome {
            accepted: true,
            message: reply.body["message"]
                .as_str()
                .unwrap_or("Cancelling the job.")
                .to_owned(),
        }
    } else {
        CancelOutcome {
            accepted: false,
            message: reply.as_error().to_string(),
        }
    })
}

/// Cancel a source's job (closing its running pane asks first).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn source_cancel_job(
    window: tauri::Window,
    app: AppHandle,
    registry: State<'_, Registry>,
    tools: State<'_, AgentToolsState>,
    settings: State<'_, SettingsState>,
    projects: State<'_, Projects>,
    records: State<'_, Records>,
    sources: State<'_, Sources>,
    source_id: String,
    job_id: String,
) -> Result<CancelOutcome, String> {
    main_window_only(&window)?;
    let deps = deps_of(
        &registry, &tools, &settings, &projects, &records, &sources, app,
    );
    tauri::async_runtime::spawn_blocking(move || cancel_job(&deps, &source_id, &job_id))
        .await
        .map_err(|e| e.to_string())?
}

/// One job's record (as last polled or reported).
#[tauri::command]
pub fn source_job(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    job_id: String,
) -> Result<JobRecord, String> {
    main_window_only(&window)?;
    sources
        .job(&source_id, &job_id)
        .ok_or_else(|| format!("source {source_id} has no job {job_id}"))
}

/// A panel's page from a payload-named path. Re-call while it is open.
#[tauri::command]
pub async fn source_panel(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    path: String,
) -> Result<Value, String> {
    main_window_only(&window)?;
    let sources = sources.inner().clone();
    tauri::async_runtime::spawn_blocking(move || sources.panel(&source_id, &path))
        .await
        .map_err(|e| e.to_string())?
}

/// Open a link a trusted source handed over, after the host check (https,
/// or plain http to this machine). Async: a plain-http name is looked up
/// first, which must not hold the UI thread.
#[tauri::command]
pub async fn open_source_link(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    url: String,
) -> Result<(), String> {
    main_window_only(&window)?;
    let sources = sources.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        sources.link_check(&source_id, &url)?;
        tauri_plugin_opener::open_url(&url, None::<&str>)
            .map_err(|e| format!("could not open {url}: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `first_time` | `always`: when a source's agent prompts are shown.
#[tauri::command]
pub fn set_source_prompt_policy(
    window: tauri::Window,
    sources: State<'_, Sources>,
    source_id: String,
    policy: String,
) -> Result<SourcesListing, String> {
    main_window_only(&window)?;
    let policy = PromptPolicy::parse(&policy)
        .ok_or_else(|| format!("`{policy}` is not a prompt policy (first_time | always)"))?;
    sources.set_prompt_policy(&source_id, policy)?;
    Ok(sources.listing())
}

// ---- forge writes --------------------------------------------------------

/// The previews of forge writes the app asked for, waiting for their
/// confirmation (see [`crate::sources::writes::Previews`]).
fn write_previews() -> &'static crate::sources::writes::Previews {
    static PREVIEWS: std::sync::OnceLock<crate::sources::writes::Previews> =
        std::sync::OnceLock::new();
    PREVIEWS.get_or_init(Default::default)
}

/// The source's `{kind, message}` refusal, or its status.
fn refusal_text(reply: &crate::sources::client::PostReply) -> String {
    reply.body["message"]
        .as_str()
        .map(|m| m.chars().take(500).collect())
        .unwrap_or_else(|| format!("the source answered {}", reply.status))
}

/// Ask `source_id` for the preview of `write` (its declared write endpoint,
/// `preview: true`, never `confirmed`): the title, the forge call and the
/// text exactly as it would be posted, with the kind label and addressee
/// the app added. The source changes nothing for it. The preview is kept
/// for the one confirmed call [`run_write`] may make of exactly this write.
pub fn preview_write(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    write: crate::sources::writes::ForgeWrite,
    addressing: &crate::sources::writes::Addressing,
) -> Result<crate::sources::writes::WritePreview, String> {
    use crate::sources::writes::Confirmation;
    use crate::sources::writes::{compose, digest, gate, parse_preview_reply, request_body};
    let write = compose(write, addressing)?;
    let expected = digest(source_id, &write);
    let (writes, services) = deps.sources.write_target(source_id)?;
    let endpoint = gate(
        &writes,
        write.op(),
        caller,
        &services,
        Confirmation::Preview,
        &expected,
        false,
    )?;
    let reply = deps.sources.post_write(
        source_id,
        &endpoint.path,
        &request_body(&write, false),
        caller,
    )?;
    if reply.status != 200 {
        return Err(refusal_text(&reply));
    }
    let shown = parse_preview_reply(&reply.body, expected.clone())?;
    write_previews().keep(&expected, Instant::now());
    Ok(shown)
}

/// Post `write` through `source_id`'s declared write endpoint, for the
/// person who confirmed the preview whose digest is `confirmed`. Refused
/// before anything is sent for an agent, for an operation the source does
/// not declare (or declares without a broker service it also declares
/// under its `needs`), without a confirmation, or with one of anything but
/// exactly this write as the app previewed it. The source sends the forge
/// call through that broker service, whose rules decide it and whose audit
/// log records it, and holds it while the forge limits requests. `503` is
/// "may or may not have happened" and is never retried.
pub fn run_write(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    write: crate::sources::writes::ForgeWrite,
    addressing: &crate::sources::writes::Addressing,
    confirmed: Option<&str>,
) -> Result<ActionOutcome, String> {
    run_write_numbered(deps, caller, source_id, write, addressing, confirmed).map(|w| w.outcome)
}

/// How a write went, and the number of what it opened when the source
/// says (a pull request's).
#[derive(Debug, Clone, PartialEq)]
pub struct WriteDone {
    pub outcome: ActionOutcome,
    pub number: Option<u64>,
}

/// [`run_write`], with the number of what the write opened.
pub fn run_write_numbered(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    write: crate::sources::writes::ForgeWrite,
    addressing: &crate::sources::writes::Addressing,
    confirmed: Option<&str>,
) -> Result<WriteDone, String> {
    use crate::sources::writes::{compose, digest, gate, Confirmation};
    let write = compose(write, addressing)?;
    let expected = digest(source_id, &write);
    let (writes, services) = deps.sources.write_target(source_id)?;
    // A kept preview is used up only by a confirmation naming exactly this
    // write; any other confirmation leaves it for the right one.
    let shown =
        confirmed == Some(expected.as_str()) && write_previews().take(&expected, Instant::now());
    let endpoint = gate(
        &writes,
        write.op(),
        caller,
        &services,
        Confirmation::Call(confirmed),
        &expected,
        shown,
    )?;
    send_write(deps, caller, source_id, &write, endpoint)
}

/// Post `write` for automation run `proof.run()` without asking anyone:
/// the app supplies the confirmation because a kept grant, approved with
/// the security key, covers the automation's publishing configuration as it
/// is now (`proof`). Refused before anything is sent for a write outside
/// it (another operation, a repository the pattern does not cover, a head
/// branch outside the prefix), for a source other than the grant's forge,
/// and by every rule a person's write passes too: declared, through a
/// broker service the source declares, a trusted stack. The source is told
/// the automation run asked (`automation:<run>`), never the person.
pub fn run_write_auto(
    deps: &ActionDeps,
    proof: &crate::sources::writes::AutoPostProof,
    source_id: &str,
    write: crate::sources::writes::ForgeWrite,
    addressing: &crate::sources::writes::Addressing,
) -> Result<WriteDone, String> {
    use crate::sources::writes::{compose, gate, Confirmation};
    let write = compose(write, addressing)?;
    if let Some(why) = proof.refusal(&write) {
        return Err(why);
    }
    let info = deps.sources.info(source_id)?;
    if info.manifest_id != proof.forge() {
        return Err(format!(
            "this source is `{}`, not the forge `{}` the automatic posting covers",
            info.manifest_id,
            proof.forge()
        ));
    }
    let caller = CallActor::Automation(proof.run().to_owned());
    let (writes, services) = deps.sources.write_target(source_id)?;
    let endpoint = gate(
        &writes,
        write.op(),
        &caller,
        &services,
        Confirmation::AutoPost(proof),
        "",
        false,
    )?;
    send_write(deps, &caller, source_id, &write, endpoint)
}

/// The confirmed call of a write that passed its gate.
fn send_write(
    deps: &ActionDeps,
    caller: &CallActor,
    source_id: &str,
    write: &crate::sources::writes::ForgeWrite,
    endpoint: &crate::sources::writes::WriteEndpoint,
) -> Result<WriteDone, String> {
    use crate::sources::writes::request_body;
    let info = deps.sources.info(source_id)?;
    if let Some(why) = untrusted_stack_refusal(&deps.projects, &info, true) {
        return Err(why);
    }
    let reply = deps.sources.post_write(
        source_id,
        &endpoint.path,
        &request_body(write, true),
        caller,
    )?;
    journal_endpoint(
        deps,
        &info,
        &actor_for(&info),
        &format!(
            "write `{}` for {} through `{}` → {}",
            write.op().as_str(),
            caller.header_value(),
            endpoint.service.as_deref().unwrap_or(""),
            reply.status
        ),
    );
    match reply.status {
        200 => {
            deps.sources.refresh_soon(source_id);
            Ok(WriteDone {
                outcome: ActionOutcome::Done {
                    message: reply.body["message"].as_str().map(str::to_owned),
                },
                number: reply.body["number"].as_u64().filter(|n| *n > 0),
            })
        }
        503 => Ok(WriteDone {
            outcome: ActionOutcome::Uncertain {
                message: UNCERTAIN_MESSAGE.into(),
            },
            number: None,
        }),
        _ => Err(refusal_text(&reply)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, key: Option<&str>, run: bool, state: &str, term_id: Option<u32>) -> JobRecord {
        JobRecord {
            job_id: id.into(),
            label: None,
            action_id: "deploy".into(),
            view: "environment".into(),
            key: key.map(str::to_owned),
            started_utc: String::new(),
            state: state.into(),
            run,
            term_id,
            exit_code: None,
            ended_utc: None,
            log: None,
            summary: None,
        }
    }

    /// A cancel reaches only the pane of the job it names (or of the jobs
    /// started on the row it names) while that job runs in a pane here:
    /// never a polled job's, an ended job's, another job's, or anything
    /// when it names neither.
    #[test]
    fn a_cancel_stops_only_the_pane_of_the_running_job_it_names() {
        let jobs = vec![
            job("j1", Some("dev"), true, "running", Some(10)),
            job("j2", Some("dev"), true, "done", Some(11)),
            job("j3", Some("qa"), true, "running", Some(12)),
            job("j4", Some("dev"), false, "running", None),
            job("j5", Some("dev"), false, "running", Some(14)),
        ];
        assert_eq!(cancelled_job_panes(&jobs, Some("j1"), None), vec![10]);
        assert_eq!(cancelled_job_panes(&jobs, Some("j1"), Some("qa")), vec![10]);
        assert!(cancelled_job_panes(&jobs, Some("j2"), None).is_empty());
        assert!(cancelled_job_panes(&jobs, Some("j5"), None).is_empty());
        assert!(cancelled_job_panes(&jobs, Some("nope"), None).is_empty());
        assert_eq!(cancelled_job_panes(&jobs, None, Some("dev")), vec![10]);
        assert_eq!(cancelled_job_panes(&jobs, None, Some("qa")), vec![12]);
        assert!(cancelled_job_panes(&jobs, None, None).is_empty());
    }

    #[test]
    fn output_is_capped_on_a_char_boundary_with_a_marker() {
        let lines = vec!["abc".to_owned(), "déf".to_owned()];
        assert_eq!(cap_output(&lines, 100), "abc\ndéf");
        // The cap falls inside the two-byte `é`: the cut backs off to `d`.
        let capped = cap_output(&lines, 5);
        assert_eq!(capped, format!("abc\nd{OUTPUT_TRUNCATED_MARKER}"));
        assert_eq!(cap_output(&[], 10), "");
    }

    #[test]
    fn run_blocks_are_checked_field_by_field() {
        let ok = parse_run_block(&json!({"argv": ["node", "-e", "1"], "cwd": "/srv/x", "env": {"CHAPPA_STACK_SLOT": "1"}, "title": "Seed"})).unwrap();
        assert_eq!(ok.argv, ["node", "-e", "1"]);
        assert_eq!(ok.title.as_deref(), Some("Seed"));
        assert_eq!(ok.env["CHAPPA_STACK_SLOT"], "1");
        assert!(parse_run_block(&json!({"argv": [], "cwd": "/x"}))
            .unwrap_err()
            .contains("no program"));
        assert!(parse_run_block(&json!({"argv": "node x", "cwd": "/x"}))
            .unwrap_err()
            .contains("list"));
        assert!(parse_run_block(&json!({"argv": ["node"]}))
            .unwrap_err()
            .contains("cwd"));
        assert!(
            parse_run_block(&json!({"argv": ["node"], "cwd": "/x", "env": {"bad name": "1"}}))
                .unwrap_err()
                .contains("env name")
        );
    }

    /// A job's own grace period comes through as whole seconds up to a
    /// minute; anything else refuses the job rather than run it with a
    /// period the source did not mean.
    #[test]
    fn a_run_block_grace_period_is_whole_seconds_up_to_a_minute() {
        let with =
            |g: Value| parse_run_block(&json!({"argv": ["node"], "cwd": "/x", "stopGrace": g}));
        assert_eq!(
            parse_run_block(&json!({"argv": ["node"], "cwd": "/x"}))
                .unwrap()
                .stop_grace,
            None
        );
        assert_eq!(with(Value::Null).unwrap().stop_grace, None);
        assert_eq!(with(json!(0)).unwrap().stop_grace, Some(0));
        assert_eq!(with(json!(60)).unwrap().stop_grace, Some(60));
        for bad in [
            json!(61),
            json!(-1),
            json!(2.5),
            json!("10"),
            json!(u64::MAX),
        ] {
            assert!(
                with(bad.clone()).unwrap_err().contains("stopGrace"),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_actor_names_the_manifest_id() {
        let info = SourceInfo {
            id: "0123".into(),
            manifest_id: "fixture".into(),
            label: "Fixture".into(),
            key: "k".into(),
            project_id: Some(1),
            project_path: Some(std::path::PathBuf::from("/p")),
            command: Some("fixture".into()),
            term_id: None,
            link_hosts: vec![],
        };
        assert_eq!(actor_for(&info), "source:fixture");
    }
}
