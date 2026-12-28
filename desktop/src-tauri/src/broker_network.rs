//! Which credential broker services may send their token over plain http
//! to a server on the person's own network. The broker sends a token over
//! https, or plain http to this machine; a server at home often has
//! neither, only `http` on a private address. Whoever is on that network
//! can then read the token and change the replies, so it is a stopgap
//! setting, and the right setup is https on the server:
//!
//! - nothing is allowed until the person allows it: per service, one exact
//!   host and port;
//! - allowing one takes the person's key, and a stored entry counts only
//!   with the signed grant for exactly that service and that host: a
//!   hand-written record allows nothing. Taking one back asks nothing and
//!   drops its grant;
//! - only a host on a private network can be allowed, and the broker checks
//!   that again at every request ([`broker::http::PrivateOnly`]), so a name
//!   that later points at a public address carries the token nowhere.

use std::collections::BTreeMap;

use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use stack_core::gate_store::{GateProject, Scope};

use crate::sources::links::{check_lan_host, parse_lan_host, HostResolver, SystemResolver};
use crate::touch_gate::Action;

/// The record the entries are kept in (app-private gate storage).
pub const RECORD: &str = "broker-plain-http";

/// What is said wherever the setting is offered or in force.
pub const WARNING: &str = "The token travels unencrypted: anyone on that network can read it \
     and change the replies. The right setup is https on the server, with a certificate the \
     system trusts; this is a stopgap until then.";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    /// Service name to its one allowed `host:port`.
    services: BTreeMap<String, String>,
}

/// Whether the person's signed grant covers `(kind, target, hash)`.
pub type Granted<'a> = &'a dyn Fn(ActionKind, &str, &str) -> bool;

/// What the grant of `host` for `service` covers: both.
pub fn grant_hash(service: &str, host: &str) -> String {
    crate::touch_gate::content_hash(&("broker-plain-http", service, host))
}

/// The entries as stored (an unreadable record reads as none).
pub fn stored(store: &GateProject) -> BTreeMap<String, String> {
    store
        .read::<Stored>(Scope::Project, RECORD)
        .ok()
        .flatten()
        .unwrap_or_default()
        .services
}

fn write(store: &GateProject, services: BTreeMap<String, String>) -> Result<(), String> {
    store
        .write(Scope::Project, RECORD, &Stored { services })
        .map_err(|e| e.to_string())
}

fn counts(service: &str, host: &str, granted: Granted<'_>) -> bool {
    granted(
        ActionKind::BrokerPlainHttp,
        service,
        &grant_hash(service, host),
    )
}

/// Whether `service` may send its token over plain http to exactly `host`
/// now: the stored entry for it names that host, with the person's grant.
pub fn allowed_in(store: &GateProject, granted: Granted<'_>, service: &str, host: &str) -> bool {
    stored(store)
        .get(service)
        .is_some_and(|h| h == host && counts(service, h, granted))
}

/// Allow `service` to send its token over plain http to the host and port
/// in `text`: it must be on a private network now, then the person's key,
/// then the record. One host per service: another one replaces it (and its
/// grant is dropped).
pub fn allow(
    store: &GateProject,
    require: &dyn Fn(&Action<'_>) -> Result<(), String>,
    granted: Granted<'_>,
    forget: &dyn Fn(ActionKind, &str, &str),
    resolver: &dyn HostResolver,
    service: &str,
    text: &str,
) -> Result<(), String> {
    if !broker::policy::valid_service_name(service) {
        return Err(format!("`{service}` is not a service name"));
    }
    let host = parse_lan_host(text)?;
    check_lan_host(&host, resolver)?;
    let mut services = stored(store);
    let before = services.get(service).cloned();
    if before.as_deref() == Some(host.as_str()) && counts(service, &host, granted) {
        return Ok(());
    }
    require(&Action {
        kind: ActionKind::BrokerPlainHttp,
        target: service,
        content_hash: &grant_hash(service, &host),
        description: &format!(
            "Let the service {service} send its token over plain http to {host}. {WARNING}"
        ),
    })?;
    services.insert(service.to_owned(), host.clone());
    write(store, services)?;
    if let Some(old) = before.filter(|h| *h != host) {
        forget(
            ActionKind::BrokerPlainHttp,
            service,
            &grant_hash(service, &old),
        );
    }
    Ok(())
}

/// Stop allowing `service` plain http. Needs no key; its grant is dropped,
/// so allowing it again asks again.
pub fn remove(
    store: &GateProject,
    forget: &dyn Fn(ActionKind, &str, &str),
    service: &str,
) -> Result<(), String> {
    let mut services = stored(store);
    let Some(host) = services.remove(service) else {
        return Ok(());
    };
    write(store, services)?;
    forget(
        ActionKind::BrokerPlainHttp,
        service,
        &grant_hash(service, &host),
    );
    Ok(())
}

fn app_store() -> Result<GateProject, String> {
    stack_core::gate_store::GateStore::installed()
        .map(|s| s.app())
        .map_err(|e| e.to_string())
}

/// The broker's question, as the app answers it.
pub fn allowed(service: &str, host: &str) -> bool {
    app_store()
        .map(|s| allowed_in(&s, &crate::touch_gate::granted, service, host))
        .unwrap_or(false)
}

/// Gated: the first answer is the gate's "touch required", the window has
/// the person approve, then asks again. Async: a name is looked up first,
/// which must not hold the UI thread.
#[tauri::command]
pub async fn broker_allow_plain_http(
    window: tauri::Window,
    service: String,
    host: String,
) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        allow(
            &app_store()?,
            &crate::touch_gate::require,
            &crate::touch_gate::granted,
            &crate::touch_gate::forget,
            &SystemResolver::default(),
            &service,
            &host,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn broker_remove_plain_http(window: tauri::Window, service: String) -> Result<(), String> {
    crate::sources::main_window_only(&window)?;
    remove(&app_store()?, &crate::touch_gate::forget, &service)
}
