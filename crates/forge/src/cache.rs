//! Pull request diffs from git objects in an app-owned cache.
//!
//! Each remote gets a bare repository under the app's data folder, made
//! here by hand (no `git init`, so no template folder is copied in) with a
//! config of the app's own. A pull request's head and its target branch are
//! fetched into it, the base is their merge base, and every diff is read
//! from objects: nothing is checked out, so nothing in the pull request is
//! ever written as a file or run. On top of the overrides every git here
//! gets ([`stack_core::git::command`]: no hooks, no fsmonitor, no
//! machine-wide config), each git in the cache runs with:
//!
//! - no global config either (`GIT_CONFIG_GLOBAL` names a file that is
//!   never made), so no filter, diff driver, `url.*.insteadOf` rewrite,
//!   credential helper or include from anywhere applies;
//! - only https and ssh remotes (`GIT_ALLOW_PROTOCOL`), no redirect
//!   followed, no credential helper, no submodule fetched, no automatic
//!   maintenance;
//! - `info/attributes` turning every filter off, and diffs read with
//!   [`stack_core::git::NO_DIFF_HELPERS`];
//! - the sign-in token, when there is one, as an `http.<origin>/.extraHeader`
//!   in the environment of that one fetch (never on the command line), for
//!   the forge's own origin only.
//!
//! Symlinks are shown as their targets and submodules as commit changes;
//! binary and large files are named, not read into a diff.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;

use sha2::{Digest as _, Sha256};
use stack_core::content_diff::{line_rows, DiffLine, LineKind};
use stack_core::git;

use crate::forge::FetchPlan;
use crate::model::{ChangedFile, DiffRow, EntryKind};

/// The cache repository's `info/attributes`: no filter driver runs on any
/// path, whatever the pull request's `.gitattributes` says.
pub const NO_FILTERS: &str = stack_core::push::NO_FILTERS;
/// The protocols a fetch may use.
pub const PROTOCOLS: &[&str] = &["https", "ssh"];
/// The largest file shown as a diff.
pub const MAX_BLOB: u64 = 1024 * 1024;
/// The largest symlink target read.
const MAX_LINK: u64 = 4096;
/// The most changed files one pull request lists.
pub const MAX_FILES: usize = 10_000;
/// The most rows one file's diff holds.
pub const MAX_ROWS: usize = 100_000;
/// The file git is pointed at in place of the person's global config: a
/// name in the cache folder that is never made.
const NO_GLOBAL_CONFIG: &str = "no-global-config";

/// Variables a git started here must not inherit from the app: each would
/// point it at another repository, object store or config, run a program,
/// or print the sign-in header.
const INHERITED_GIT_ENV: [&str; 22] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_GLOBAL",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_EXTERNAL_DIFF",
    "GIT_PROXY_COMMAND",
    "GIT_TEMPLATE_DIR",
    "GIT_ATTR_SOURCE",
    "GIT_TRACE",
    "GIT_TRACE_CURL",
    "GIT_TRACE_PACKET",
    "GIT_CURL_VERBOSE",
    "GIT_TRACE_REDACT",
];

/// Config every git in the cache runs with, after the shared overrides.
const CACHE_CONFIG: [(&str, &str); 9] = [
    // A redirect could send the fetch, and its header, to another host.
    ("http.followRedirects", "false"),
    // An empty value clears the list: no helper program runs.
    ("credential.helper", ""),
    ("core.askPass", ""),
    ("submodule.recurse", "false"),
    ("fetch.recurseSubmodules", "false"),
    ("gc.auto", "0"),
    ("maintenance.auto", "false"),
    ("fetch.writeCommitGraph", "false"),
    ("core.fsmonitor", "false"),
];

/// The folder the cache repositories live in.
pub struct Cache {
    root: PathBuf,
    /// Tests: a file read as if it were the person's global config.
    person_config: Option<PathBuf>,
    /// One fetch at a time: two fetches into one repository would fight
    /// over its ref locks.
    fetching: Mutex<()>,
}

/// The commits a pull request's diff is between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub head: String,
    pub target: String,
    /// The merge base of the head and the target: the diff's old side.
    pub base: String,
    pub notes: Vec<String>,
}

/// One file's diff, every row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileView {
    /// `text`, `symlink`, `submodule`, `binary` or `large`.
    pub kind: String,
    pub rows: Vec<DiffRow>,
    pub notes: Vec<String>,
}

impl Cache {
    pub fn new(root: impl Into<PathBuf>) -> Cache {
        Cache {
            root: root.into(),
            person_config: None,
            fetching: Mutex::new(()),
        }
    }

    /// Tests: read `file` as if it were the person's global config, to show
    /// that nothing it defines (drivers, hooks, rewrites) is reached from
    /// a pull request's content.
    pub fn reading_person_config(mut self, file: impl Into<PathBuf>) -> Cache {
        self.person_config = Some(file.into());
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The cache repository for `key` (a forge, host and repository),
    /// made when missing.
    pub fn repo(&self, key: &str) -> Result<CacheRepo, String> {
        let hash: String = Sha256::digest(key.as_bytes())
            .iter()
            .take(12)
            .map(|b| format!("{b:02x}"))
            .collect();
        let dir = self.root.join(format!("{hash}.git"));
        let global = self
            .person_config
            .clone()
            .unwrap_or_else(|| self.root.join(NO_GLOBAL_CONFIG));
        let repo = CacheRepo { dir, global };
        repo.make(&self.root)?;
        Ok(repo)
    }

    /// Fetch `plan` for pull request `number` into `repo` and find the
    /// commits its diff is between. `auth` is the `Authorization` value for
    /// the plan's origin.
    pub fn fetch_pr(
        &self,
        repo: &CacheRepo,
        plan: &FetchPlan,
        number: u64,
        auth: Option<&str>,
    ) -> Result<Fetched, String> {
        self.fetch_pr_with(repo, plan, number, auth, PROTOCOLS)
    }

    /// [`Cache::fetch_pr`] with the protocols a fetch may use (tests reach
    /// a repository on disk).
    pub fn fetch_pr_with(
        &self,
        repo: &CacheRepo,
        plan: &FetchPlan,
        number: u64,
        auth: Option<&str>,
        protocols: &[&str],
    ) -> Result<Fetched, String> {
        let _one = self.fetching.lock().unwrap_or_else(|e| e.into_inner());
        let head_local = format!("refs/pr/{number}/head");
        let target_local = format!("refs/pr/{number}/target");
        let mut head_is_merge = plan.head_is_merge;
        let first = repo.fetch(
            &plan.url,
            &[
                (plan.head_ref.as_str(), head_local.as_str()),
                (plan.target_ref.as_str(), target_local.as_str()),
            ],
            auth,
            protocols,
        );
        if let Err(e) = first {
            let Some(fallback) = &plan.head_fallback else {
                return Err(e);
            };
            repo.fetch(
                &plan.url,
                &[
                    (fallback.as_str(), head_local.as_str()),
                    (plan.target_ref.as_str(), target_local.as_str()),
                ],
                auth,
                protocols,
            )?;
            head_is_merge = false;
        }
        let mut head = repo.rev(&head_local)?;
        if head_is_merge {
            head = repo.rev(&format!("{head}^2"))?;
        }
        let target = repo.rev(&target_local)?;
        let base = repo.merge_base(&head, &target)?;
        let mut notes = Vec::new();
        if git::is_commit_shaped(&plan.expected_head) && plan.expected_head != head {
            notes.push(format!(
                "The forge names {} as the head, the fetched head is {}: the pull request moved while it was read; open it again for its latest state.",
                short(&plan.expected_head),
                short(&head)
            ));
        }
        Ok(Fetched {
            head,
            target,
            base,
            notes,
        })
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(10)]
}

/// One cache repository.
pub struct CacheRepo {
    dir: PathBuf,
    global: PathBuf,
}

fn run(cmd: &mut Command) -> Result<Output, String> {
    cmd.stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git could not run: {e}"))
}

fn ok_bytes(cmd: &mut Command, what: &str) -> Result<Vec<u8>, String> {
    let out = run(cmd)?;
    if !out.status.success() {
        return Err(format!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn ok_text(cmd: &mut Command, what: &str) -> Result<String, String> {
    ok_bytes(cmd, what).map(|b| String::from_utf8_lossy(&b).trim().to_owned())
}

/// The scheme of a remote URL: `https://…` and `ssh://…` by their prefix,
/// `user@host:path` as ssh. Anything else (a path, `file://`, `ext::…`) is
/// named for the refusal.
pub fn remote_scheme(url: &str) -> Option<String> {
    if let Some((scheme, _)) = url.split_once("://") {
        if !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+')
        {
            return Some(scheme.to_ascii_lowercase());
        }
        return None;
    }
    if url.contains("::") {
        return None;
    }
    let scp = url
        .split_once(':')
        .is_some_and(|(h, _)| h.contains('@') && !h.contains('/') && !h.contains('\\'));
    scp.then(|| "ssh".to_owned())
}

/// The origin (`scheme://host[:port]`) of an http(s) URL.
fn http_origin(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    broker::http::origin_of(u.as_str())
}

impl CacheRepo {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Make the bare repository by hand, once.
    fn make(&self, root: &Path) -> Result<(), String> {
        if self.dir.join("HEAD").is_file() {
            return Ok(());
        }
        stack_core::owner_only::create_dir(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let made = (|| -> std::io::Result<()> {
            for d in [
                "objects/info",
                "objects/pack",
                "refs/heads",
                "refs/tags",
                "info",
            ] {
                fs::create_dir_all(self.dir.join(d))?;
            }
            fs::write(
                self.dir.join("config"),
                "[core]\n\trepositoryformatversion = 0\n\tbare = true\n\tlogallrefupdates = false\n",
            )?;
            fs::write(self.dir.join("info").join("attributes"), NO_FILTERS)?;
            // Last: a folder with HEAD is a finished repository.
            fs::write(self.dir.join("HEAD"), "ref: refs/heads/main\n")?;
            Ok(())
        })();
        made.map_err(|e| format!("{}: {e}", self.dir.display()))
    }

    /// git in this repository, with every override in the module comment.
    pub fn git(&self) -> Command {
        let mut cmd = git::command(git::PROGRAM, &self.dir);
        for name in INHERITED_GIT_ENV {
            cmd.env_remove(name);
        }
        let mut flag = std::ffi::OsString::from("--git-dir=");
        flag.push(&self.dir);
        cmd.arg(flag);
        for (k, v) in CACHE_CONFIG {
            cmd.arg("-c").arg(format!("{k}={v}"));
        }
        cmd.env("GIT_CONFIG_GLOBAL", &self.global)
            .env("GIT_ALLOW_PROTOCOL", PROTOCOLS.join(":"))
            .env("GIT_PROTOCOL_FROM_USER", "0");
        cmd
    }

    /// The fetch command for `url` and the `(remote ref, local ref)` pairs:
    /// checked, built, not run.
    pub fn fetch_command(
        &self,
        url: &str,
        refs: &[(&str, &str)],
        auth: Option<&str>,
        protocols: &[&str],
    ) -> Result<Command, String> {
        if let Some(why) = stack_core::push::url_refusal(url) {
            return Err(why.replacen("push refused:", "fetch refused:", 1));
        }
        // A plain path, `file://`, `ext::` and every other transport are
        // refused here, before git is asked (which refuses them too).
        if !remote_scheme(url).is_some_and(|s| protocols.contains(&s.as_str())) {
            return Err(format!(
                "fetch refused: `{url}` is not an {} remote",
                protocols.join(" or ")
            ));
        }
        let mut specs = Vec::new();
        for (remote, local) in refs {
            for r in [remote, local] {
                if !r.starts_with("refs/") || !stack_core::workspace::is_valid_branch(r) {
                    return Err(format!("fetch refused: `{r}` is not a ref this fetches"));
                }
            }
            specs.push(format!("+{remote}:{local}"));
        }
        let mut cmd = self.git();
        cmd.env("GIT_ALLOW_PROTOCOL", protocols.join(":"));
        match (auth, http_origin(url)) {
            (Some(header), Some(origin)) => {
                cmd.env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", format!("http.{origin}/.extraHeader"))
                    .env("GIT_CONFIG_VALUE_0", format!("Authorization: {header}"));
            }
            _ => {
                cmd.env("GIT_CONFIG_COUNT", "0");
            }
        }
        cmd.args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-gc",
            "--",
            url,
        ])
        .args(specs);
        Ok(cmd)
    }

    /// Fetch `refs` from `url`; the error has the header removed.
    pub fn fetch(
        &self,
        url: &str,
        refs: &[(&str, &str)],
        auth: Option<&str>,
        protocols: &[&str],
    ) -> Result<(), String> {
        let mut cmd = self.fetch_command(url, refs, auth, protocols)?;
        let out = run(&mut cmd)?;
        if out.status.success() {
            return Ok(());
        }
        let mut why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if let Some(h) = auth {
            why = broker::http::redact(&why, h);
            if let Some(enc) = h.split_whitespace().nth(1) {
                why = broker::http::redact(&why, enc);
            }
        }
        let why: String = why.chars().take(600).collect();
        Err(format!("fetching the pull request failed: {why}"))
    }

    /// The commit `name` (a ref of the cache, or an id with `^2`).
    pub fn rev(&self, name: &str) -> Result<String, String> {
        let id = ok_text(
            self.git()
                .args(["rev-parse", "--verify", "-q", "--end-of-options"])
                .arg(format!("{name}^{{commit}}")),
            "reading a commit",
        )
        .map_err(|_| format!("the cache has no commit for {name}"))?;
        if !git::is_commit_shaped(&id) {
            return Err(format!("the cache has no commit for {name}"));
        }
        Ok(id)
    }

    pub fn merge_base(&self, a: &str, b: &str) -> Result<String, String> {
        if !git::is_commit_shaped(a) || !git::is_commit_shaped(b) {
            return Err("not commit ids".to_owned());
        }
        let id = ok_text(
            self.git().args(["merge-base", a, b]),
            "finding the merge base",
        )
        .map_err(|_| "the pull request and its target branch share no history".to_owned())?;
        if !git::is_commit_shaped(&id) {
            return Err("the pull request and its target branch share no history".to_owned());
        }
        Ok(id)
    }

    /// The files changed from `base` to `head`, renames found.
    pub fn changes(&self, base: &str, head: &str) -> Result<Vec<ChangedFile>, String> {
        if !git::is_commit_shaped(base) || !git::is_commit_shaped(head) {
            return Err("not commit ids".to_owned());
        }
        let raw = ok_bytes(
            self.git()
                .args(["diff-tree", "-r", "-z", "-M", "--raw", "--no-abbrev"])
                .args(git::NO_DIFF_HELPERS)
                .args([base, head]),
            "listing the change",
        )?;
        let numstat = ok_bytes(
            self.git()
                .args(["diff-tree", "-r", "-z", "-M", "--numstat"])
                .args(git::NO_DIFF_HELPERS)
                .args([base, head]),
            "counting the change",
        )?;
        let files = parse_changes(&raw, &numstat);
        if files.len() > MAX_FILES {
            return Err(format!(
                "the pull request changes {} files, more than this shows ({MAX_FILES})",
                files.len()
            ));
        }
        Ok(files)
    }

    fn blob_size(&self, id: &str) -> Result<u64, String> {
        ok_text(
            self.git().args(["cat-file", "-s", id]),
            "reading a file's size",
        )?
        .parse()
        .map_err(|_| "a file's size did not read".to_owned())
    }

    fn blob(&self, id: &str) -> Result<Vec<u8>, String> {
        ok_bytes(self.git().args(["cat-file", "blob", id]), "reading a file")
    }

    /// One side of a file as text.
    fn side(&self, mode: Option<&str>, blob: Option<&str>) -> Result<Side, String> {
        let Some(id) = blob.filter(|b| git::is_commit_shaped(b) && b.bytes().any(|c| c != b'0'))
        else {
            return Ok(Side::Absent);
        };
        match mode.unwrap_or("100644") {
            "160000" => Ok(Side::Text(format!("Subproject commit {id}"))),
            "120000" => {
                let size = self.blob_size(id)?;
                if size > MAX_LINK {
                    return Ok(Side::Large(size));
                }
                let bytes = self.blob(id)?;
                Ok(Side::Text(String::from_utf8_lossy(&bytes).into_owned()))
            }
            _ => {
                let size = self.blob_size(id)?;
                if size > MAX_BLOB {
                    return Ok(Side::Large(size));
                }
                let bytes = self.blob(id)?;
                if bytes.iter().take(8000).any(|b| *b == 0) {
                    return Ok(Side::Binary);
                }
                match String::from_utf8(bytes) {
                    Ok(t) => Ok(Side::Text(t)),
                    Err(_) => Ok(Side::Binary),
                }
            }
        }
    }

    /// Every row of `f`'s diff, or why it is only named.
    pub fn file_view(&self, f: &ChangedFile) -> Result<FileView, String> {
        let old = self.side(f.old_mode.as_deref(), f.old_blob.as_deref())?;
        let new = self.side(f.new_mode.as_deref(), f.new_blob.as_deref())?;
        let is = |m: &str| f.old_mode.as_deref() == Some(m) || f.new_mode.as_deref() == Some(m);
        let mut kind = if is("160000") {
            "submodule"
        } else if is("120000") {
            "symlink"
        } else {
            "text"
        };
        let mut notes = Vec::new();
        for s in [&old, &new] {
            match s {
                Side::Large(n) => {
                    kind = "large";
                    notes.push(format!(
                        "This file is {:.1} MB; files over {} MB are named, not shown.",
                        *n as f64 / (1024.0 * 1024.0),
                        MAX_BLOB / (1024 * 1024)
                    ));
                }
                Side::Binary if kind != "large" => {
                    kind = "binary";
                }
                _ => {}
            }
        }
        if kind == "binary" {
            notes.push("A binary file: named, not shown.".to_owned());
        }
        if kind == "large" || kind == "binary" {
            notes.dedup();
            return Ok(FileView {
                kind: kind.into(),
                rows: Vec::new(),
                notes,
            });
        }
        let text = |s: &Side| match s {
            Side::Text(t) => t.clone(),
            _ => String::new(),
        };
        if kind == "symlink" {
            notes.push("A symbolic link: its target is shown, never followed.".to_owned());
        }
        if kind == "submodule" {
            notes.push(
                "A submodule: the commit it points at is shown; its content is not fetched."
                    .to_owned(),
            );
        }
        let lines = line_rows(&text(&old), &text(&new));
        let (rows, cut) = all_rows(&lines, MAX_ROWS);
        if cut > 0 {
            notes.push(format!(
                "{cut} more rows not shown: a file shows at most {MAX_ROWS} rows."
            ));
        }
        Ok(FileView {
            kind: kind.into(),
            rows,
            notes,
        })
    }
}

enum Side {
    Absent,
    Text(String),
    Binary,
    Large(u64),
}

/// Every line of both sides as rows, at most `max`; also how many were
/// cut. Context rows are all sent: the page folds long runs of them and
/// unfolds them on request, and its whole-file view shows the new side.
pub fn all_rows(lines: &[DiffLine], max: usize) -> (Vec<DiffRow>, usize) {
    let rows = lines
        .iter()
        .take(max)
        .map(|l| DiffRow {
            kind: match l.kind {
                LineKind::Context => "context",
                LineKind::Added => "added",
                LineKind::Removed => "removed",
            }
            .into(),
            old: l.old.map(|n| n as u64),
            new: l.new.map(|n| n as u64),
            text: l.text.clone(),
            cut: l.cut as u64,
        })
        .collect();
    (rows, lines.len().saturating_sub(max))
}

fn status_word(letter: u8) -> &'static str {
    match letter {
        b'A' => "added",
        b'D' => "deleted",
        b'R' => "renamed",
        b'C' => "copied",
        b'T' => "typeChanged",
        _ => "modified",
    }
}

fn entry_kind(mode: Option<&str>) -> EntryKind {
    match mode {
        Some("120000") => EntryKind::Symlink,
        Some("160000") => EntryKind::Submodule,
        _ => EntryKind::File,
    }
}

/// `diff-tree -z --raw` and `--numstat` output, read together.
pub fn parse_changes(raw: &[u8], numstat: &[u8]) -> Vec<ChangedFile> {
    // numstat: `a\td\tpath\0`, or for a rename `a\td\t\0old\0new\0`.
    let mut counts: HashMap<String, (Option<u64>, Option<u64>)> = HashMap::new();
    let mut fields = numstat.split(|b| *b == 0);
    while let Some(rec) = fields.next() {
        if rec.is_empty() {
            continue;
        }
        let rec = String::from_utf8_lossy(rec);
        let mut parts = rec.splitn(3, '\t');
        let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            let _old = fields.next();
            match fields.next() {
                Some(new) => String::from_utf8_lossy(new).into_owned(),
                None => break,
            }
        } else {
            path.to_owned()
        };
        counts.insert(path, (a.parse().ok(), d.parse().ok()));
    }
    // raw: `:old_mode new_mode old new S[score]\0path\0[new path\0]`.
    let mut out = Vec::new();
    let mut fields = raw.split(|b| *b == 0);
    while let Some(meta) = fields.next() {
        if meta.is_empty() {
            continue;
        }
        let meta = String::from_utf8_lossy(meta);
        let parts: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        if parts.len() < 5 {
            break;
        }
        let letter = parts[4].bytes().next().unwrap_or(b'M');
        let Some(first) = fields.next() else { break };
        let first = String::from_utf8_lossy(first).into_owned();
        let (old_path, path) = if letter == b'R' || letter == b'C' {
            let Some(second) = fields.next() else { break };
            (Some(first), String::from_utf8_lossy(second).into_owned())
        } else {
            (None, first)
        };
        let zero = |id: &str| id.bytes().all(|b| b == b'0');
        let mode = |m: &str| Some(m.to_owned()).filter(|m| m != "000000");
        let (old_mode, new_mode) = (mode(parts[0]), mode(parts[1]));
        let old_blob = Some(parts[2].to_owned()).filter(|i| !zero(i));
        let new_blob = Some(parts[3].to_owned()).filter(|i| !zero(i));
        let found = counts.get(&path).copied();
        let (additions, deletions) = found.unwrap_or((None, None));
        let kind = entry_kind(new_mode.as_deref().or(old_mode.as_deref()));
        out.push(ChangedFile {
            binary: matches!(found, Some((None, None))) && kind == EntryKind::File,
            status: status_word(letter).into(),
            path,
            old_path,
            additions,
            deletions,
            kind,
            old_blob,
            new_blob,
            old_mode,
            new_mode,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_and_numstat_read_together() {
        let raw = b":100644 100644 1111111111111111111111111111111111111111 2222222222222222222222222222222222222222 M\0a.txt\0:000000 120000 0000000000000000000000000000000000000000 3333333333333333333333333333333333333333 A\0link\0:100644 100644 4444444444444444444444444444444444444444 5555555555555555555555555555555555555555 R087\0old.txt\0new.txt\0:100644 100644 6666666666666666666666666666666666666666 7777777777777777777777777777777777777777 M\0logo.png\0";
        let num = b"1\t2\ta.txt\0" as &[u8];
        let num = [
            num,
            b"1\t0\tlink\0",
            b"3\t1\t\0old.txt\0new.txt\0",
            b"-\t-\tlogo.png\0",
        ]
        .concat();
        let files = parse_changes(raw, &num);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].additions, Some(1));
        assert_eq!(files[1].kind, EntryKind::Symlink);
        assert_eq!(files[1].old_blob, None);
        assert_eq!(files[1].status, "added");
        assert_eq!(files[2].old_path.as_deref(), Some("old.txt"));
        assert_eq!(files[2].path, "new.txt");
        assert_eq!(files[2].status, "renamed");
        assert_eq!(files[2].additions, Some(3));
        assert!(files[3].binary);
    }

    #[test]
    fn only_https_and_ssh_remotes_are_named_as_such() {
        assert_eq!(remote_scheme("https://h/o/r.git").as_deref(), Some("https"));
        assert_eq!(remote_scheme("ssh://git@h/o/r").as_deref(), Some("ssh"));
        assert_eq!(remote_scheme("git@h:o/r.git").as_deref(), Some("ssh"));
        assert_eq!(remote_scheme("file:///srv/r").as_deref(), Some("file"));
        assert_eq!(remote_scheme("/srv/r.git"), None);
        assert_eq!(remote_scheme("ext::sh -c x"), None);
        assert_eq!(remote_scheme(r"C:\r.git"), None);
    }

    #[test]
    fn every_line_is_a_row_with_its_numbers() {
        let lines = line_rows(
            "a
b
c
", "a
B
c
",
        );
        let (rows, cut) = all_rows(&lines, 1000);
        assert_eq!(cut, 0);
        assert_eq!(rows.len(), 4);
        let removed = rows.iter().find(|r| r.kind == "removed").unwrap();
        let added = rows.iter().find(|r| r.kind == "added").unwrap();
        assert_eq!(
            (removed.old, removed.new, removed.text.as_str()),
            (Some(2), None, "b")
        );
        assert_eq!(
            (added.old, added.new, added.text.as_str()),
            (None, Some(2), "B")
        );
        assert_eq!((rows[3].old, rows[3].new), (Some(3), Some(3)));
        let (rows, cut) = all_rows(&lines, 2);
        assert_eq!((rows.len(), cut), (2, 2));
    }
}
