//! Pull request pages and the forge hosts behind them (the `forge` crate,
//! wired to the window).
//!
//! The person's hosts live in `<config>/forges.json`; personal access
//! tokens in the OS keychain, through the credential broker's store, under
//! accounts of their own; command-line tokens only in this process. The
//! cache repositories live under the app's data folder, the viewed marks in
//! `<config>/pr-viewed.json`.
//!
//! Every command answers the main window only, and none of them carries a
//! token: tokens are write-only from the window's side, and the replies
//! are the `forge` crate's plain structs, whose texts have any token the
//! forge echoed removed. Agents have no route to any of this.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use forge::cache::Cache;
use forge::client::NetTransport;
use forge::hosts::{parse_pr_url, ForgeHost, HostList, PrRef, SignIn};
use forge::model::{Check, DiffPage, ForgeKind};
use forge::secret::AppTokens;
use forge::session::{
    host_for, test_sign_in, FileEntry, OpenedPr, PrSession, SignInTest, ThreadSet, ViewedStore,
};
use serde::Serialize;

/// Pull requests kept open at once; the oldest is dropped past it.
const KEPT_SESSIONS: usize = 8;

pub struct Forges {
    hosts_file: PathBuf,
    hosts: Mutex<HostList>,
    tokens: AppTokens,
    cache: Cache,
    viewed: ViewedStore,
    sessions: Mutex<Vec<(String, Arc<PrSession>)>>,
}

static INSTALLED: OnceLock<Arc<Forges>> = OnceLock::new();

/// Set up the forges over the app's folders. Once.
pub fn install(config_dir: &Path, data_dir: &Path) {
    let hosts_file = config_dir.join("forges.json");
    let hosts = HostList::load(&hosts_file).unwrap_or_else(|e| {
        log::error!("[forges] {e}; the default hosts are used");
        HostList::default()
    });
    let f = Forges {
        hosts_file,
        hosts: Mutex::new(hosts),
        tokens: AppTokens::new(Arc::new(broker::secrets::Keychain)),
        cache: Cache::new(data_dir.join("pr-cache")),
        viewed: ViewedStore::new(config_dir.join("pr-viewed.json")),
        sessions: Mutex::new(Vec::new()),
    };
    if INSTALLED.set(Arc::new(f)).is_err() {
        log::error!("[forges] already installed");
    }
}

fn window_only(window: &tauri::Window) -> Result<Arc<Forges>, String> {
    if window.label() != crate::sources::MAIN_WINDOW_LABEL {
        return Err("pull requests answer the main window only".to_owned());
    }
    INSTALLED
        .get()
        .cloned()
        .ok_or_else(|| "pull requests are not set up".to_owned())
}

/// Network and git work: off the main thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

impl Forges {
    fn lock_hosts(&self) -> std::sync::MutexGuard<'_, HostList> {
        self.hosts.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn host(&self, kind: ForgeKind, host: &str) -> Result<ForgeHost, String> {
        self.lock_hosts()
            .find(kind, host)
            .cloned()
            .ok_or_else(|| format!("{host} is not in the list of forge hosts"))
    }

    fn session(&self, id: &str) -> Result<Arc<PrSession>, String> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s.clone())
            .ok_or_else(|| "this pull request is no longer open: open it again".to_owned())
    }

    fn keep(&self, s: PrSession) -> Result<String, String> {
        let mut bytes = [0u8; 12];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut all = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|(_, x)| x.pr != s.pr);
        all.push((id.clone(), Arc::new(s)));
        while all.len() > KEPT_SESSIONS {
            all.remove(0);
        }
        Ok(id)
    }
}

/// A host as Settings lists it: never a token, only whether one is kept.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostDto {
    #[serde(flatten)]
    pub host: ForgeHost,
    pub token_kept: bool,
}

#[tauri::command]
pub fn forge_hosts(window: tauri::Window) -> Result<Vec<HostDto>, String> {
    let f = window_only(&window)?;
    let hosts = f.lock_hosts().hosts.clone();
    Ok(hosts
        .into_iter()
        .map(|h| HostDto {
            token_kept: h.sign_in == SignIn::Token && f.tokens.has_pat(h.kind, &h.host),
            host: h,
        })
        .collect())
}

/// Add a host or change one (same kind and host).
#[tauri::command]
pub fn forge_save_host(window: tauri::Window, host: ForgeHost) -> Result<(), String> {
    let f = window_only(&window)?;
    let mut list = f.lock_hosts();
    let mut next = list.clone();
    next.upsert(host)?;
    next.save(&f.hosts_file)?;
    *list = next;
    Ok(())
}

/// Remove a host and the token kept for it.
#[tauri::command]
pub fn forge_remove_host(
    window: tauri::Window,
    kind: ForgeKind,
    host: String,
) -> Result<(), String> {
    let f = window_only(&window)?;
    let mut list = f.lock_hosts();
    let mut next = list.clone();
    next.remove(kind, &host);
    next.save(&f.hosts_file)?;
    *list = next;
    f.tokens.clear_pat(kind, &host)
}

/// Keep a personal access token for a host. Write-only: nothing reads it
/// back to the window.
#[tauri::command]
pub fn forge_set_token(
    window: tauri::Window,
    kind: ForgeKind,
    host: String,
    token: String,
) -> Result<(), String> {
    let f = window_only(&window)?;
    f.host(kind, &host)?;
    f.tokens.set_pat(kind, &host, &token)
}

#[tauri::command]
pub fn forge_clear_token(
    window: tauri::Window,
    kind: ForgeKind,
    host: String,
) -> Result<(), String> {
    window_only(&window)?.tokens.clear_pat(kind, &host)
}

/// Sign in to a host and say as whom.
#[tauri::command]
pub async fn forge_test(
    window: tauri::Window,
    kind: ForgeKind,
    host: String,
) -> Result<SignInTest, String> {
    let f = window_only(&window)?;
    let h = f.host(kind, &host)?;
    blocking(move || {
        let r = test_sign_in(&h, &NetTransport, &f.tokens);
        if r.is_err() {
            f.tokens.forget_cli(&h);
        }
        r
    })
    .await
}

/// Open a pull request by its web address, or by its parts.
#[tauri::command]
pub async fn pr_open(
    window: tauri::Window,
    url: Option<String>,
    pr: Option<PrRef>,
) -> Result<OpenedPr, String> {
    let f = window_only(&window)?;
    let r = match (url, pr) {
        (Some(u), _) => parse_pr_url(&u)?,
        (None, Some(p)) => p,
        (None, None) => return Err("name a pull request".to_owned()),
    };
    let host = host_for(&f.lock_hosts(), &r)?;
    blocking(move || {
        let s =
            PrSession::open(&host, &r, &NetTransport, &f.tokens, &f.cache).inspect_err(|_| {
                f.tokens.forget_cli(&host);
            })?;
        let id = f.keep(s)?;
        Ok(f.session(&id)?.opened(&id))
    })
    .await
}

#[tauri::command]
pub fn pr_files(window: tauri::Window, id: String) -> Result<Vec<FileEntry>, String> {
    let f = window_only(&window)?;
    Ok(f.session(&id)?.file_entries(&f.viewed))
}

#[tauri::command]
pub async fn pr_file_diff(
    window: tauri::Window,
    id: String,
    path: String,
    page: usize,
) -> Result<DiffPage, String> {
    let f = window_only(&window)?;
    let s = f.session(&id)?;
    blocking(move || s.file_diff(&path, page)).await
}

#[tauri::command]
pub async fn pr_threads(window: tauri::Window, id: String) -> Result<ThreadSet, String> {
    let f = window_only(&window)?;
    let s = f.session(&id)?;
    blocking(move || s.threads(&NetTransport, &f.tokens)).await
}

#[tauri::command]
pub async fn pr_checks(window: tauri::Window, id: String) -> Result<Vec<Check>, String> {
    let f = window_only(&window)?;
    let s = f.session(&id)?;
    blocking(move || s.checks(&NetTransport, &f.tokens)).await
}

/// Mark a file viewed as its content is now, or clear the mark.
#[tauri::command]
pub fn pr_set_viewed(
    window: tauri::Window,
    id: String,
    path: String,
    viewed: bool,
) -> Result<(), String> {
    let f = window_only(&window)?;
    f.session(&id)?.set_viewed(&f.viewed, &path, viewed)
}

#[tauri::command]
pub fn pr_close(window: tauri::Window, id: String) -> Result<(), String> {
    let f = window_only(&window)?;
    f.sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(i, _)| *i != id);
    Ok(())
}
