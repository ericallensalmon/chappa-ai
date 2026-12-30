//! An open pull request page: what the window's commands answer.
//!
//! [`PrSession::open`] reads the pull request from its forge and fetches
//! its head and target into the cache; the file list, the diffs, the
//! threads and the checks are then answered from the session. Every reply
//! is a plain struct of the forge's and the repository's text: the token
//! is never part of one, and every text from the forge has it removed
//! before it is kept (see [`crate::client`]).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::cache::{Cache, CacheRepo, Fetched};
use crate::client::{Client, Transport};
use crate::forge::forge_for;
use crate::hosts::{ForgeHost, HostList, PrRef};
use crate::model::{ChangedFile, Check, DiffPage, PrDetail, Thread};
use crate::secret::Tokens;

/// Rows on one page of a file's diff.
pub const PAGE_ROWS: usize = 2000;
/// Diffs kept per session, the last ones read.
const KEPT_DIFFS: usize = 16;

/// What opening a pull request answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedPr {
    /// The session the other commands name.
    pub id: String,
    pub pr: PrRef,
    pub detail: PrDetail,
    /// Whether the diff comes from git objects (else the files are the
    /// forge's list and no diff can be shown).
    pub diff_available: bool,
    /// The commits the diff is between, when it is available.
    pub base: Option<String>,
    pub head: Option<String>,
    /// Why the diff is missing or what to know about it.
    pub notes: Vec<String>,
}

/// A changed file and whether the person marked this content viewed.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    #[serde(flatten)]
    pub file: ChangedFile,
    pub viewed: bool,
}

/// The threads, sorted for the page.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSet {
    /// Anchored at a line of a file in the change.
    pub inline: Vec<Thread>,
    /// Written on code that has changed since (or on a file no longer in
    /// the change).
    pub outdated: Vec<Thread>,
    /// The conversation and file-level comments.
    pub general: Vec<Thread>,
}

/// One open pull request.
pub struct PrSession {
    pub host: ForgeHost,
    pub pr: PrRef,
    pub detail: PrDetail,
    pub files: Vec<ChangedFile>,
    repo: Option<CacheRepo>,
    pub fetched: Option<Fetched>,
    pub notes: Vec<String>,
    diffs: Mutex<Vec<(String, Arc<crate::cache::FileView>)>>,
}

/// Find the configured host `r` is on.
pub fn host_for(hosts: &HostList, r: &PrRef) -> Result<ForgeHost, String> {
    hosts.find(r.kind, &r.host).cloned().ok_or_else(|| {
        format!(
            "{} is not a {} host the app signs in to: add it in Settings, Credentials, Forges",
            r.host,
            r.kind.label()
        )
    })
}

impl PrSession {
    /// Read `r` from its forge and fetch its diff into `cache`. A forge
    /// error is an error; a fetch error leaves the forge's file list and a
    /// note.
    pub fn open(
        host: &ForgeHost,
        r: &PrRef,
        transport: &dyn Transport,
        tokens: &dyn Tokens,
        cache: &Cache,
    ) -> Result<PrSession, String> {
        Self::open_with(
            host,
            r,
            transport,
            tokens,
            cache,
            crate::cache::PROTOCOLS,
            None,
        )
    }

    /// [`PrSession::open`] with the protocols a fetch may use and the git
    /// URL to fetch from in place of the forge's (tests).
    pub fn open_with(
        host: &ForgeHost,
        r: &PrRef,
        transport: &dyn Transport,
        tokens: &dyn Tokens,
        cache: &Cache,
        protocols: &[&str],
        git_url: Option<&str>,
    ) -> Result<PrSession, String> {
        host.check()?;
        r.check()?;
        let secret = tokens.token(host)?;
        let client = Client::new(host.kind, &host.api_base, transport, secret.clone())?;
        let forge = forge_for(host, r, &client)?;
        let detail = forge.detail()?;
        let mut notes = Vec::new();
        let redact = |t: &str| client.redact(t);
        let fetched = (|| -> Result<(CacheRepo, Fetched, Vec<ChangedFile>), String> {
            let mut plan = forge.fetch_plan(&detail, &host.git_origin())?;
            if let Some(u) = git_url {
                plan.url = u.to_owned();
            }
            let repo = cache.repo(&format!("{}|{}|{}", r.kind.word(), r.host, r.repo))?;
            let auth = secret.as_ref().map(|s| s.git_header(host.kind));
            let fetched =
                cache.fetch_pr_with(&repo, &plan, r.number, auth.as_deref(), protocols)?;
            let files = repo.changes(&fetched.base, &fetched.head)?;
            Ok((repo, fetched, files))
        })();
        let (repo, fetched, files) = match fetched {
            Ok((repo, f, files)) => {
                notes.extend(f.notes.iter().cloned());
                (Some(repo), Some(f), files)
            }
            Err(e) => {
                notes.push(format!(
                    "The diff could not be read from git ({}); the file list is the forge's.",
                    redact(&e)
                ));
                let files = forge
                    .files(&detail)
                    .map(|l| l.iter().map(ChangedFile::from_api).collect())
                    .unwrap_or_else(|e| {
                        notes.push(redact(&e));
                        Vec::new()
                    });
                (None, None, files)
            }
        };
        Ok(PrSession {
            host: host.clone(),
            pr: r.clone(),
            detail,
            files,
            repo,
            fetched,
            notes,
            diffs: Mutex::new(Vec::new()),
        })
    }

    pub fn opened(&self, id: &str) -> OpenedPr {
        OpenedPr {
            id: id.to_owned(),
            pr: self.pr.clone(),
            detail: self.detail.clone(),
            diff_available: self.repo.is_some(),
            base: self.fetched.as_ref().map(|f| f.base.clone()),
            head: self.fetched.as_ref().map(|f| f.head.clone()),
            notes: self.notes.clone(),
        }
    }

    /// The files with their viewed marks.
    pub fn file_entries(&self, viewed: &ViewedStore) -> Vec<FileEntry> {
        let marks = viewed.marks(&self.pr.key());
        self.files
            .iter()
            .map(|f| FileEntry {
                viewed: f
                    .content_id()
                    .is_some_and(|id| marks.get(&f.path) == Some(&id)),
                file: f.clone(),
            })
            .collect()
    }

    fn file(&self, path: &str) -> Result<&ChangedFile, String> {
        self.files
            .iter()
            .find(|f| f.path == path)
            .ok_or_else(|| format!("`{path}` is not a file of this pull request"))
    }

    /// Page `page` of `path`'s diff.
    pub fn file_diff(&self, path: &str, page: usize) -> Result<DiffPage, String> {
        let f = self.file(path)?;
        let Some(repo) = &self.repo else {
            return Ok(DiffPage {
                path: path.to_owned(),
                kind: "unavailable".into(),
                old_blob: None,
                new_blob: None,
                first_row: 0,
                rows: Vec::new(),
                page: 0,
                pages: 1,
                total_rows: 0,
                notes: vec!["The diff could not be read from git for this pull request.".into()],
            });
        };
        let view = {
            let kept = self.diffs.lock().unwrap_or_else(|e| e.into_inner());
            kept.iter().find(|(p, _)| p == path).map(|(_, v)| v.clone())
        };
        let view = match view {
            Some(v) => v,
            None => {
                let v = Arc::new(repo.file_view(f)?);
                let mut kept = self.diffs.lock().unwrap_or_else(|e| e.into_inner());
                kept.retain(|(p, _)| p != path);
                kept.push((path.to_owned(), v.clone()));
                if kept.len() > KEPT_DIFFS {
                    kept.remove(0);
                }
                v
            }
        };
        let total = view.rows.len();
        let pages = total.div_ceil(PAGE_ROWS).max(1);
        let page = page.min(pages - 1);
        let rows = view
            .rows
            .iter()
            .skip(page * PAGE_ROWS)
            .take(PAGE_ROWS)
            .cloned()
            .collect();
        Ok(DiffPage {
            path: path.to_owned(),
            kind: view.kind.clone(),
            old_blob: f.old_blob.clone(),
            new_blob: f.new_blob.clone(),
            first_row: page * PAGE_ROWS,
            rows,
            page,
            pages,
            total_rows: total,
            notes: view.notes.clone(),
        })
    }

    /// The threads, read from the forge now and sorted.
    pub fn threads(
        &self,
        transport: &dyn Transport,
        tokens: &dyn Tokens,
    ) -> Result<ThreadSet, String> {
        let secret = tokens.token(&self.host)?;
        let client = Client::new(self.host.kind, &self.host.api_base, transport, secret)?;
        let forge = forge_for(&self.host, &self.pr, &client)?;
        Ok(sort_threads(forge.threads(&self.detail)?, &self.files))
    }

    /// The checks, read from the forge now.
    pub fn checks(
        &self,
        transport: &dyn Transport,
        tokens: &dyn Tokens,
    ) -> Result<Vec<Check>, String> {
        let secret = tokens.token(&self.host)?;
        let client = Client::new(self.host.kind, &self.host.api_base, transport, secret)?;
        let forge = forge_for(&self.host, &self.pr, &client)?;
        forge.checks(&self.detail)
    }

    /// Mark `path` viewed (as its content is now) or not.
    pub fn set_viewed(&self, viewed: &ViewedStore, path: &str, on: bool) -> Result<(), String> {
        let f = self.file(path)?;
        let id = f
            .content_id()
            .ok_or("this file has no content to mark (the diff is not available)")?;
        viewed.set(&self.pr.key(), path, on.then_some(id.as_str()))
    }
}

/// Threads sorted into inline, outdated and general: a thread on a file
/// no longer in the change is outdated too.
pub fn sort_threads(list: Vec<Thread>, files: &[ChangedFile]) -> ThreadSet {
    let mut set = ThreadSet::default();
    for mut t in list {
        match &t.path {
            None => set.general.push(t),
            Some(p) => {
                let in_change = files.iter().any(|f| &f.path == p);
                if t.outdated || !in_change {
                    t.outdated = true;
                    set.outdated.push(t);
                } else if t.line.is_none() {
                    set.general.push(t);
                } else {
                    set.inline.push(t);
                }
            }
        }
    }
    set
}

/// The viewed marks: per pull request, per path, the content id the mark
/// was made on.
pub struct ViewedStore {
    file: PathBuf,
    marks: Mutex<Option<BTreeMap<String, BTreeMap<String, String>>>>,
}

/// The most pull requests whose marks are kept.
const KEPT_PRS: usize = 500;

#[derive(Default, Serialize, Deserialize)]
struct ViewedFile {
    #[serde(default)]
    prs: BTreeMap<String, BTreeMap<String, String>>,
}

impl ViewedStore {
    pub fn new(file: impl Into<PathBuf>) -> Self {
        ViewedStore {
            file: file.into(),
            marks: Mutex::new(None),
        }
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    fn with<T>(&self, f: impl FnOnce(&mut BTreeMap<String, BTreeMap<String, String>>) -> T) -> T {
        let mut guard = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(|| {
            std::fs::read_to_string(&self.file)
                .ok()
                .and_then(|t| serde_json::from_str::<ViewedFile>(&t).ok())
                .map(|v| v.prs)
                .unwrap_or_default()
        });
        f(map)
    }

    /// The marks of pull request `key`, path to content id.
    pub fn marks(&self, key: &str) -> HashMap<String, String> {
        self.with(|m| {
            m.get(key)
                .map(|x| x.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default()
        })
    }

    /// Set (`Some(content id)`) or clear a mark, and write the file.
    pub fn set(&self, key: &str, path: &str, id: Option<&str>) -> Result<(), String> {
        let text = self.with(|m| {
            match id {
                Some(id) => {
                    m.entry(key.to_owned())
                        .or_default()
                        .insert(path.to_owned(), id.to_owned());
                }
                None => {
                    if let Some(x) = m.get_mut(key) {
                        x.remove(path);
                        if x.is_empty() {
                            m.remove(key);
                        }
                    }
                }
            }
            while m.len() > KEPT_PRS {
                let first = m.keys().next().cloned();
                match first {
                    Some(k) => m.remove(&k),
                    None => break,
                };
            }
            serde_json::to_string(&ViewedFile { prs: m.clone() })
        });
        let text = text.map_err(|e| e.to_string())?;
        crate::hosts::write_file(&self.file, text.as_bytes())
    }
}

/// What the sign-in test of a host found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInTest {
    /// Who the sign-in is, as the forge names them.
    pub who: String,
    pub host: String,
}

/// Ask `host` who its sign-in is. Azure DevOps needs the organization.
pub fn test_sign_in(
    host: &ForgeHost,
    transport: &dyn Transport,
    tokens: &dyn Tokens,
) -> Result<SignInTest, String> {
    host.check()?;
    let secret = tokens.token(host)?;
    if secret.is_none() {
        return Err(format!(
            "{} is set to sign in with nothing; public repositories only",
            host.host
        ));
    }
    let client = Client::new(host.kind, &host.api_base, transport, secret)?;
    let who = match host.kind {
        crate::model::ForgeKind::Github => crate::github::whoami(&client)?,
        crate::model::ForgeKind::Ado => {
            let org = host.organization.as_deref().ok_or(
                "name an organization for the test: Azure DevOps answers per organization",
            )?;
            crate::ado::whoami(&client, org)?
        }
    };
    Ok(SignInTest {
        who: client.redact(&who),
        host: host.host.clone(),
    })
}
