//! The credential broker in the app: its gate, its baselines, the window's
//! commands and the control surface's routes.
//!
//! Agents and scripts reach outside services through the broker only by an
//! allowlist (see the `broker` crate). Here it is wired to:
//!
//! - the security-key gate: a call a rule gates waits in the broker's list
//!   (with a notification), and the person decides from the window; every
//!   approval that needs the key goes through [`crate::touch_gate`], whose
//!   dialog opens only on the person's Approve. Loosenings (an "always
//!   allow", a service of the person's own, asking about calls the policy
//!   does not name) are kept as signed grants and count only while they
//!   verify. With the gate off for the machine (an administrator's policy)
//!   or by the person, the window's own confirmation is the decision.
//! - the projects: a project's baseline is the `broker:` section of its
//!   `chappa.yml`, read only from content the person trusted.
//! - the control surface: `POST /broker/call`, `GET /broker/calls/{id}`,
//!   `GET /broker/services`. An agent token calls for its own project only.
//!
//! Uncontained use (an agent running as the person on the host) is an
//! allowlist and an audit trail, not a boundary: such an agent can run the
//! service's CLI itself. Only an agent that cannot read the person's files
//! is kept from the credentials.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use broker::call::Call;
use broker::engine::{
    Actor, Answer, Baselines, Broker, Decision, KeyGate, NewService, OverrideScope, ProjectBaseline,
};
use person_gate::grant::ActionKind;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::control_http::{json as reply, ControlState, Params, Resp};
use crate::projects::Projects;
use crate::touch_gate::{self, Action, Mode, Requester, TouchGate};

/// What a kept loosening is granted for in the gate's records.
pub const LOOSEN_TARGET: &str = "credential-broker";
/// The event the window refreshes its broker views on.
pub const PENDING_EVENT: &str = "broker-pending-changed";
/// The longest a caller's request for a waiting call's answer waits.
const POLL_WAIT_MAX_MS: u64 = 5_000;

/// The gate as the broker sees it: the installed one, or one given (tests).
pub struct AppGate(pub Option<Arc<TouchGate>>);

impl AppGate {
    fn gate(&self) -> Option<Arc<TouchGate>> {
        self.0.clone().or_else(touch_gate::installed)
    }
}

impl KeyGate for AppGate {
    fn plain_http_allowed(&self, service: &str, host: &str) -> bool {
        crate::broker_network::allowed(service, host)
    }

    fn gate_off(&self) -> bool {
        match self.gate() {
            Some(g) => matches!(g.mode(), Mode::Unprotected | Mode::Off(_)),
            // No gate (a build without one): gated actions behave as before.
            None => true,
        }
    }

    fn approve_call(&self, target: &str, hash: &str, description: &str) -> Result<(), String> {
        let Some(g) = self.gate() else { return Ok(()) };
        g.require(
            &Action {
                kind: ActionKind::BrokerCall,
                target,
                content_hash: hash,
                description,
            },
            &Requester::Window,
        )
    }

    fn approve_loosening(&self, hash: &str, description: &str) -> Result<(), String> {
        let Some(g) = self.gate() else { return Ok(()) };
        g.require(
            &Action {
                kind: ActionKind::BrokerLoosen,
                target: LOOSEN_TARGET,
                content_hash: hash,
                description,
            },
            &Requester::Window,
        )
    }

    fn loosening_granted(&self, hash: &str) -> bool {
        match self.gate() {
            Some(g) => g.granted(ActionKind::BrokerLoosen, LOOSEN_TARGET, hash),
            None => true,
        }
    }

    fn window_minutes(&self) -> Option<u32> {
        match self.gate()?.mode() {
            Mode::On(s) => Some(s.body.settings.touch_window_minutes).filter(|m| *m > 0),
            _ => None,
        }
    }

    fn approve_credential(
        &self,
        target: &str,
        hash: &str,
        description: &str,
    ) -> Result<(), String> {
        let Some(g) = self.gate() else { return Ok(()) };
        g.require(
            &Action {
                kind: ActionKind::BrokerCredential,
                target,
                content_hash: hash,
                description,
            },
            &Requester::Window,
        )
    }
}

/// Baselines from the projects' trusted files.
pub struct AppBaselines(pub Projects);

fn baseline_of(s: crate::projects::BrokerSection) -> ProjectBaseline {
    let (services, problem) = match (&s.section, s.untrusted) {
        (_, true) => (
            Vec::new(),
            Some(
                "its broker section is not trusted yet: trust the project file to use it"
                    .to_owned(),
            ),
        ),
        (Some(v), false) => match broker::policy::parse_section(v) {
            Ok(services) => (services, None),
            Err(e) => (Vec::new(), Some(e)),
        },
        (None, false) => (Vec::new(), None),
    };
    ProjectBaseline {
        id: s.id,
        name: s.name,
        services,
        problem,
    }
}

impl Baselines for AppBaselines {
    fn project(&self, id: u32) -> Option<ProjectBaseline> {
        self.0
            .trusted_broker_sections(Some(id))
            .into_iter()
            .next()
            .map(baseline_of)
    }

    fn all(&self) -> Vec<ProjectBaseline> {
        self.0
            .trusted_broker_sections(None)
            .into_iter()
            .map(baseline_of)
            .collect()
    }
}

static INSTALLED: OnceLock<Arc<Broker>> = OnceLock::new();

/// Set this process's broker. Once.
pub fn install(b: Arc<Broker>) -> Result<(), String> {
    INSTALLED
        .set(b)
        .map_err(|_| "the credential broker is already installed".to_owned())
}

pub fn installed() -> Option<Arc<Broker>> {
    INSTALLED.get().cloned()
}

/// The app's broker over `config_dir`: the person's layer in the gate
/// storage, profiles and the audit log in `<config>/broker`, tokens in the
/// OS keychain.
pub fn create(config_dir: &std::path::Path, projects: Projects) -> Broker {
    Broker::new(
        Arc::new(AppGate(None)),
        Arc::new(AppBaselines(projects)),
        Arc::new(broker::secrets::Keychain),
        stack_core::gate_store::GateStore::new(stack_core::gate_store::root_in(config_dir)).app(),
        broker_dir(config_dir),
    )
}

pub fn broker_dir(config_dir: &std::path::Path) -> PathBuf {
    config_dir.join("broker")
}

// ---- control surface ---------------------------------------------------------

fn broker_of(state: &ControlState) -> Option<Arc<Broker>> {
    state.broker.clone().or_else(installed)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CallBody {
    service: String,
    #[serde(default)]
    argv: Option<Vec<String>>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    project: Option<u32>,
}

/// Who the caller is, for the broker: the person (with the project the
/// call names), or an agent (its own project, always). An agent naming
/// another project is refused.
fn actor_of(state: &ControlState, params: &Params, project: Option<u32>) -> Result<Actor, Resp> {
    match params.caller.grant() {
        None => Ok(Actor {
            kind: "person",
            label: "you".to_owned(),
            process_id: None,
            project,
        }),
        Some(g) => {
            if project.is_some() && project != g.project_id {
                return Err(reply(
                    403,
                    json!({"error": "forbidden: an agent token calls the broker for its own project only"}),
                ));
            }
            let name = state.registry.name_of(g.process_id);
            Ok(Actor {
                kind: "agent",
                label: match name {
                    Some(n) => format!("agent {} ({n})", g.process_id),
                    None => format!("agent {}", g.process_id),
                },
                process_id: Some(g.process_id),
                project: g.project_id,
            })
        }
    }
}

fn answer(a: Answer) -> Resp {
    let status = match &a {
        Answer::Ran(_) => 200,
        Answer::Waiting { .. } => 202,
        Answer::Denied { .. } => 403,
        Answer::Expired { .. } => 410,
        Answer::Failed { .. } => 400,
    };
    reply(status, serde_json::to_value(&a).unwrap_or(Value::Null))
}

fn no_broker() -> Resp {
    reply(
        409,
        json!({"error": "the credential broker is not running"}),
    )
}

/// `POST /broker/call`.
pub fn route_call(state: &ControlState, params: &Params, _: &str, body: &str) -> Resp {
    let Some(b) = broker_of(state) else {
        return no_broker();
    };
    let body: CallBody = match serde_json::from_str(body) {
        Ok(b) => b,
        Err(e) => return reply(400, json!({"error": format!("bad body: {e}")})),
    };
    let actor = match actor_of(state, params, body.project) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let call = match (&body.argv, &body.method, &body.path) {
        (Some(argv), None, None) => Call::cli(argv.clone()),
        (None, Some(m), Some(p)) => {
            let bytes = match &body.body {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_bytes().to_vec()),
                Some(v) => Some(serde_json::to_vec(v).unwrap_or_default()),
            };
            Call::http(m, p, bytes)
        }
        _ => Err("send `argv` for a CLI call, or `method` and `path` for an HTTP call".to_owned()),
    };
    let call = match call {
        Ok(c) => c,
        Err(e) => return reply(400, json!({"error": e})),
    };
    answer(b.call(broker::engine::Request {
        actor,
        service: body.service,
        call,
        reason: body.reason,
    }))
}

/// `GET /broker/calls/{id}`.
pub fn route_poll(state: &ControlState, params: &Params, query: &str, _: &str) -> Resp {
    let Some(b) = broker_of(state) else {
        return no_broker();
    };
    let actor = match actor_of(state, params, None) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let id = params.name.clone().unwrap_or_default();
    let wait = chappa_ai_mcp::identity::query_value(query, "wait_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(POLL_WAIT_MAX_MS);
    let until = Instant::now() + Duration::from_millis(wait);
    loop {
        let a = b.poll(&id, &actor);
        if !matches!(a, Answer::Waiting { .. }) || Instant::now() >= until {
            return answer(a);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `GET /broker/services`.
pub fn route_services(state: &ControlState, params: &Params, query: &str, _: &str) -> Resp {
    let Some(b) = broker_of(state) else {
        return no_broker();
    };
    let project =
        chappa_ai_mcp::identity::query_value(query, "project").and_then(|p| p.parse().ok());
    let actor = match actor_of(state, params, project) {
        Ok(a) => a,
        Err(r) => return r,
    };
    reply(200, json!({"services": b.services_for(actor.project)}))
}

// ---- the window's commands ------------------------------------------------------

fn window_only(window: &tauri::Window) -> Result<Arc<Broker>, String> {
    if window.label() != crate::sources::MAIN_WINDOW_LABEL {
        return Err("the credential broker answers the main window only".to_owned());
    }
    installed().ok_or_else(|| "the credential broker is not running".to_owned())
}

#[tauri::command]
pub fn broker_state(window: tauri::Window) -> Result<broker::engine::StateDto, String> {
    Ok(window_only(&window)?.state())
}

#[tauri::command]
pub fn broker_pending(window: tauri::Window) -> Result<Vec<broker::engine::PendingDto>, String> {
    Ok(window_only(&window)?.pending())
}

#[tauri::command]
pub fn broker_preview_always(
    window: tauri::Window,
    id: String,
    scope: OverrideScope,
) -> Result<broker::engine::Preview, String> {
    window_only(&window)?.preview_always(&id, scope)
}

/// `{ok: true}`, or the error as a refusal like every other gated
/// command: an approval that needs the key fails with the gate's "touch
/// required" request, the window has the person approve that, then asks
/// again.
#[tauri::command]
pub fn broker_decide(
    window: tauri::Window,
    id: String,
    decision: Decision,
    scope: Option<OverrideScope>,
) -> Result<Value, String> {
    let b = window_only(&window)?;
    let focused = window.is_focused().unwrap_or(false);
    decide_reply(&b, &id, decision, scope, focused)
}

/// What `broker_decide` answers the window, given whether it is in front.
pub fn decide_reply(
    b: &Broker,
    id: &str,
    decision: Decision,
    scope: Option<OverrideScope>,
    focused: bool,
) -> Result<Value, String> {
    b.decide(id, decision, scope, focused)?;
    Ok(json!({"ok": true}))
}

#[tauri::command]
pub fn broker_set_token(
    window: tauri::Window,
    service: String,
    token: String,
) -> Result<(), String> {
    window_only(&window)?.set_token(&service, &token)
}

#[tauri::command]
pub fn broker_clear_token(window: tauri::Window, service: String) -> Result<(), String> {
    window_only(&window)?.clear_token(&service)
}

/// Import a GitHub App's private key (the `.pem` text) and its id for a
/// service. Needs the person's key: the first answer is the gate's "touch
/// required", like every gated command. The key is never sent back.
#[tauri::command]
pub fn broker_set_github_app(
    window: tauri::Window,
    service: String,
    app_id: u64,
    key: String,
) -> Result<(), String> {
    window_only(&window)?.set_github_app(&service, app_id, &key)
}

/// Remove a service's GitHub App key (needs the person's key too).
#[tauri::command]
pub fn broker_clear_github_app(window: tauri::Window, service: String) -> Result<(), String> {
    window_only(&window)?.clear_github_app(&service)
}

/// Mint a token for the service's GitHub App and report the app and where
/// it is installed; never the token.
#[tauri::command]
pub async fn broker_test_github_app(
    window: tauri::Window,
    service: String,
) -> Result<broker::githubapp::TestReport, String> {
    let b = window_only(&window)?;
    // Network calls to GitHub: off the main thread.
    tauri::async_runtime::spawn_blocking(move || b.test_github_app(&service))
        .await
        .map_err(|e| e.to_string())?
}

/// Open a terminal pane running the service's CLI login in the broker's
/// profile for it. The person logs in there; nothing is typed for them.
#[tauri::command]
pub fn broker_login(
    window: tauri::Window,
    app: tauri::AppHandle,
    registry: tauri::State<'_, crate::registry::Registry>,
    settings: tauri::State<'_, crate::settings::SettingsState>,
    service: String,
) -> Result<u32, String> {
    use crate::registry::{
        actor_config, emit_created, AppCreatedBroadcast, CreatedEvent, NullSink, Origin,
    };
    let b = window_only(&window)?;
    let broker::engine::LoginCommand {
        program,
        args,
        env,
        dir,
    } = b.login_command(&service)?;
    let name = format!("log in: {service}");
    let cfg = actor_config(
        term_core::pty::PtySpec {
            command: program,
            args,
            cwd: Some(dir),
            env,
            cols: 100,
            rows: 30,
            handoff: None,
            run_as: None,
        },
        None,
        &settings.snapshot(),
    );
    let id = registry.create_terminal_as(
        cfg,
        Arc::new(NullSink),
        name.clone(),
        None,
        Origin::person(),
    )?;
    emit_created(
        &AppCreatedBroadcast(app),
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

#[tauri::command]
pub fn broker_add_service(window: tauri::Window, def: NewService) -> Result<(), String> {
    window_only(&window)?.add_service(def)
}

#[tauri::command]
pub fn broker_remove_service(window: tauri::Window, name: String) -> Result<(), String> {
    window_only(&window)?.remove_service(&name)
}

#[tauri::command]
pub fn broker_remove_override(window: tauri::Window, id: String) -> Result<(), String> {
    window_only(&window)?.remove_override(&id)
}

#[tauri::command]
pub fn broker_set_option(window: tauri::Window, name: String, value: Value) -> Result<(), String> {
    window_only(&window)?.set_option(&name, &value)
}

/// The audit log, newest first. `since` is an RFC 3339 time; each entry's
/// `utc` comes back the same way.
#[tauri::command]
pub fn broker_audit(
    window: tauri::Window,
    limit: Option<usize>,
    since: Option<String>,
    service: Option<String>,
) -> Result<Vec<Value>, String> {
    let b = window_only(&window)?;
    audit_reply(&b, limit, since, service)
}

/// What `broker_audit` answers the window.
pub fn audit_reply(
    b: &Broker,
    limit: Option<usize>,
    since: Option<String>,
    service: Option<String>,
) -> Result<Vec<Value>, String> {
    let since = since
        .as_deref()
        .map(|s| {
            broker::audit::parse_rfc3339(s).ok_or_else(|| format!("`{s}` is not an RFC 3339 time"))
        })
        .transpose()?;
    Ok(b.audit_log(&broker::audit::Query {
        since,
        service,
        limit,
    })
    .iter()
    .map(broker::audit::Entry::to_window)
    .collect())
}
