//! Which servers on the person's own network a source's plain-http links may
//! open on. Links are https, or plain http to this machine; a server at home
//! often has neither, only `http` on a private address. Whoever is on that
//! network can read or change what such a page shows, so it is a setting:
//!
//! - nothing is allowed until the person allows it, one exact host and port
//!   at a time;
//! - allowing one takes the person's key, and a stored host counts only with
//!   the signed grant for exactly it: a hand-written record opens nothing.
//!   Taking one back asks nothing and drops its grant;
//! - only a host on a private network can be allowed, and that is checked
//!   again each time a link is opened ([`crate::sources::links`]), so a name
//!   that later points at a public address opens nothing.

use std::cell::OnceCell;

use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use stack_core::gate_store::{GateProject, Scope};

use crate::sources::links::{check_lan_host, parse_lan_host, HostResolver, SystemResolver};
use crate::touch_gate::Action;

/// The record the hosts are kept in (app-private gate storage).
pub const RECORD: &str = "lan-links";
/// The most hosts that can be allowed.
const MAX_HOSTS: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Stored {
    hosts: Vec<String>,
}

/// Whether the person's signed grant covers `(kind, target, hash)`.
pub type Granted<'a> = &'a dyn Fn(ActionKind, &str, &str) -> bool;

/// What the grant of `host` covers.
pub fn host_hash(host: &str) -> String {
    crate::touch_gate::content_hash(&("lan-link", host))
}

/// The hosts as stored (an unreadable record reads as none).
pub fn stored(store: &GateProject) -> Vec<String> {
    store
        .read::<Stored>(Scope::Project, RECORD)
        .ok()
        .flatten()
        .unwrap_or_default()
        .hosts
}

/// Whether a stored host counts: only with the person's grant for exactly it.
fn counts(host: &str, granted: Granted<'_>) -> bool {
    granted(ActionKind::LanLinks, host, &host_hash(host))
}

/// The hosts that count.
pub fn effective(stored: Vec<String>, granted: Granted<'_>) -> Vec<String> {
    stored.into_iter().filter(|h| counts(h, granted)).collect()
}

fn write(store: &GateProject, hosts: Vec<String>) -> Result<(), String> {
    store
        .write(Scope::Project, RECORD, &Stored { hosts })
        .map_err(|e| e.to_string())
}

/// Allow plain-http links to the host and port in `text`: it must be on a
/// private network now, then the person's key, then the record.
pub fn allow(
    store: &GateProject,
    require: &dyn Fn(&Action<'_>) -> Result<(), String>,
    granted: Granted<'_>,
    resolver: &dyn HostResolver,
    text: &str,
) -> Result<(), String> {
    let host = parse_lan_host(text)?;
    check_lan_host(&host, resolver)?;
    let mut hosts = stored(store);
    let listed = hosts.contains(&host);
    if listed && counts(&host, granted) {
        return Ok(());
    }
    if !listed && hosts.len() >= MAX_HOSTS {
        return Err(format!("at most {MAX_HOSTS} hosts can be allowed"));
    }
    require(&Action {
        kind: ActionKind::LanLinks,
        target: &host,
        content_hash: &host_hash(&host),
        description: &format!(
            "Open plain http links to {host}: anyone on that network can read or change what is shown"
        ),
    })?;
    if !listed {
        hosts.push(host);
        hosts.sort();
    }
    write(store, hosts)
}

/// Stop allowing `host` (as listed). Needs no key; `forget` drops its grant,
/// so allowing it again asks again.
pub fn remove(
    store: &GateProject,
    forget: &dyn Fn(ActionKind, &str, &str),
    host: &str,
) -> Result<(), String> {
    let mut hosts = stored(store);
    hosts.retain(|h| h != host);
    write(store, hosts)?;
    forget(ActionKind::LanLinks, host, &host_hash(host));
    Ok(())
}

fn app_store() -> Result<GateProject, String> {
    stack_core::gate_store::GateStore::installed()
        .map(|s| s.app())
        .map_err(|e| e.to_string())
}

/// Whether a `host:port` is allowed now. The record is read (and its grants
/// verified) once, when the first plain-http link to such a host is judged:
/// most views have none.
pub fn allowed() -> impl Fn(&str) -> bool {
    let hosts: OnceCell<Vec<String>> = OnceCell::new();
    move |key: &str| {
        hosts
            .get_or_init(|| {
                app_store()
                    .map(|s| effective(stored(&s), &crate::touch_gate::granted))
                    .unwrap_or_default()
            })
            .iter()
            .any(|h| h == key)
    }
}

/// Settings ▸ Security: a stored host and whether it counts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanLinkDto {
    pub host: String,
    pub effective: bool,
}

fn listing(store: &GateProject) -> Vec<LanLinkDto> {
    stored(store)
        .into_iter()
        .map(|host| LanLinkDto {
            effective: counts(&host, &crate::touch_gate::granted),
            host,
        })
        .collect()
}

#[tauri::command]
pub fn lan_links(window: tauri::Window) -> Result<Vec<LanLinkDto>, String> {
    crate::sources::main_window_only(&window)?;
    Ok(listing(&app_store()?))
}

/// Gated: the first answer is the gate's "touch required", the window has
/// the person approve, then asks again. Async: a name is looked up first,
/// which must not hold the UI thread.
#[tauri::command]
pub async fn allow_lan_link(
    window: tauri::Window,
    host: String,
) -> Result<Vec<LanLinkDto>, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let store = app_store()?;
        allow(
            &store,
            &crate::touch_gate::require,
            &crate::touch_gate::granted,
            &SystemResolver::default(),
            &host,
        )?;
        Ok(listing(&store))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn remove_lan_link(window: tauri::Window, host: String) -> Result<Vec<LanLinkDto>, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    remove(&store, &crate::touch_gate::forget, &host)?;
    Ok(listing(&store))
}
