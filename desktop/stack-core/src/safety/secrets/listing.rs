//! Which files a secret scan reads.
//!
//! The list is built here, not by the scanner, so every scanner reads the
//! same files and none of them can quietly skip what an agent would read.
//!
//! **In a git repository** the scan reads what can leak: every tracked
//! file and every untracked file git does not ignore (`git ls-files
//! --cached --others --exclude-standard`), which is what a commit or a push
//! carries. Ignored files are where build output and downloaded packages
//! live, often enough of them to stop a scan at its size limit, so they are
//! left out, except an ignored file whose name says it commonly holds a
//! credential ([`SENSITIVE_NAMES`]: `.env`, `*.pem`,
//! `appsettings.Local.json`, ...). That one is read even though it is
//! ignored: it is exactly what a history scan misses and what an agent
//! opens first. An untracked nested repository and a submodule are listed
//! by their own git the same way. A folder its repository ignores as a
//! whole is walked instead (git would list nothing in it), and so is a
//! folder git cannot list (no git, not a repository, a refused one): the
//! fallback always reads more, never less.
//!
//! **Build output** is left out by a narrow rule, in a walk and in a git
//! listing alike ([`is_build_output`]): `node_modules` anywhere, `target`
//! beside a `Cargo.toml`, and `bin` and `obj` beside a .NET project file
//! (`*.csproj`, `*.fsproj`, `*.vbproj`). It is rebuilt from the sources
//! the scan does read. A folder with one of those names anywhere else is
//! read like any other folder, and nothing else is left out for its name.
//!
//! Either way the directories in [`ALWAYS_SKIPPED`] (git's own folder and
//! the app's work folder) are skipped at any depth, the caller's excludes
//! are applied, symlinks are reported but never followed (a link can point
//! outside the root), and each file is size-checked. The result is sorted
//! by path, so two runs over the same tree list the same files in the same
//! order and a total-size cap always drops the same ones. When the total
//! cap is reached, [`largest_folders`] names the folders that made the scan
//! that large, so the person can see what to leave out.
//!
//! Every git question goes through [`crate::git::command`]: no hooks, no
//! fsmonitor, no machine-wide config, whatever the repository says.
//!
//! An image build context is listed differently ([`list_build_context`]):
//! what matters there is what the engine sends, so it is always a walk,
//! nothing is skipped for its directory, and only the engine's own ignore
//! files leave anything out. The one exception is a `.git` folder the
//! ignore files do not leave out: its packs are compressed and say nothing
//! to a scanner, so it is not read but named in [`FileList::git_dirs`] (the
//! repository's history goes into the image).

use super::pattern::PatternSet;
use crate::safety::SafetyError;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Largest single file scanned by default.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 1024 * 1024;
/// Most bytes one scan reads by default.
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Path segments never scanned: version-control internals, and the app's
/// own work directory (scan reports and staging live there).
pub const ALWAYS_SKIPPED: [&str; 2] = [".git", ".work"];

/// Downloaded packages, left out wherever they are: what is in them came
/// from a registry, not from the project.
pub const DEPENDENCY_DIRS: [&str; 1] = ["node_modules"];

/// The project files that make a `bin` or `obj` beside them .NET build
/// output, by extension.
pub const DOTNET_PROJECT_EXTENSIONS: [&str; 3] = ["csproj", "fsproj", "vbproj"];

/// What makes a folder build output: a file beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildFile {
    /// A file with exactly this name.
    Named(&'static str),
    /// Any file with one of these extensions (compared ignoring case).
    Extension(&'static [&'static str]),
}

/// Build output left out: a folder with this name that sits beside the
/// file that makes it build output. Narrow on purpose: a `target`, `bin` or
/// `obj` folder anywhere else is read like any other, and `dist`/`build`
/// are never left out.
pub const BUILD_OUTPUT_DIRS: [(&str, BuildFile); 3] = [
    ("target", BuildFile::Named("Cargo.toml")),
    ("bin", BuildFile::Extension(&DOTNET_PROJECT_EXTENSIONS)),
    ("obj", BuildFile::Extension(&DOTNET_PROJECT_EXTENSIONS)),
];

/// Names of files that commonly hold credentials, read even when git
/// ignores them (see the module docs). Compared ignoring case; a `*` stands
/// for any run of characters. Kept to names whose usual content is a
/// credential or a config that carries one: env files, private keys and
/// certificate bundles, SSH keys, .NET user secrets and per-environment
/// settings, publish profiles, package registry and netrc credentials,
/// cloud credential files, Terraform variable files. An ignored file inside
/// build output is not read (the build copied it from a source that is).
pub const SENSITIVE_NAMES: [&str; 23] = [
    ".env",
    ".env.*",
    ".envrc",
    "*.env",
    "*.pem",
    "*.key",
    "*.p12",
    "*.pfx",
    "id_rsa*",
    "id_dsa*",
    "id_ecdsa*",
    "id_ed25519*",
    "secrets.json",
    "*.secrets.json",
    "appsettings.json",
    "appsettings.*.json",
    "*.publishsettings",
    ".npmrc",
    ".pypirc",
    ".netrc",
    ".git-credentials",
    "credentials*",
    "*.tfvars",
];

/// How deep untracked nested repositories and submodules are followed
/// with their own git; deeper ones are walked.
const NESTED_DEPTH: usize = 8;

/// How many folders a scan that reached its size limit names.
pub const LARGEST_FOLDERS_SHOWN: usize = 3;

/// Size caps and how to find files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    /// The `git` program used for listing (and for checking a base commit).
    pub git: PathBuf,
    /// List through git when the root is in a repository. Off forces the
    /// directory walk.
    pub use_git: bool,
}

impl Default for ListLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            git: PathBuf::from(crate::git::PROGRAM),
            use_git: true,
        }
    }
}

/// One file to scan, relative to the root, `/`-separated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedFile {
    pub path: String,
    pub size: u64,
}

/// Why a file that would have been scanned was not. These are shown, not
/// hidden: an unscanned file is a gap the user should know about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
pub enum SkipReason {
    /// Over the per-file cap.
    TooLarge { size: u64 },
    /// Would have taken the scan past the total cap.
    OverTotal { size: u64 },
    /// A symbolic link; its target is not read.
    Symlink,
    /// A name git reported that is not valid UTF-8.
    NotUtf8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    #[serde(flatten)]
    pub reason: SkipReason,
}

/// Where the candidates came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ListSource {
    Git,
    #[default]
    Walk,
    /// The caller named the files (incremental rescan).
    Given,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileList {
    pub files: Vec<ListedFile>,
    pub skipped: Vec<SkippedFile>,
    pub total_bytes: u64,
    /// Given paths that were outside the root (incremental rescan only).
    pub outside_root: usize,
    pub source: ListSource,
    /// Build contexts: the `.git` folders the build sends, not read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_dirs: Vec<String>,
}

impl FileList {
    pub fn paths(&self) -> Vec<PathBuf> {
        self.files.iter().map(|f| PathBuf::from(&f.path)).collect()
    }

    /// Whether the total cap left readable files unread.
    pub fn reached_total(&self) -> bool {
        self.skipped
            .iter()
            .any(|s| matches!(s.reason, SkipReason::OverTotal { .. }))
    }
}

/// The files and bytes under one top-level folder of a listing's root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSize {
    /// The folder, relative to the root, `/`-separated, without a trailing
    /// `/`. Empty for the files directly in the root.
    pub folder: String,
    pub files: usize,
    pub bytes: u64,
}

/// The `n` top-level folders of the listing's root that hold the most
/// bytes among the files it would read (those it read and those the total
/// cap left out), largest first; the files directly in the root count as
/// one entry with an empty name. Ties go to more files, then by name, so
/// the same tree always names the same folders.
pub fn largest_folders(list: &FileList, n: usize) -> Vec<FolderSize> {
    let mut tally: std::collections::BTreeMap<&str, (usize, u64)> = Default::default();
    let over_total = list.skipped.iter().filter_map(|s| match s.reason {
        SkipReason::OverTotal { size } => Some((s.path.as_str(), size)),
        _ => None,
    });
    for (path, size) in list
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.size))
        .chain(over_total)
    {
        let top = path.split_once('/').map(|(t, _)| t).unwrap_or("");
        let e = tally.entry(top).or_default();
        e.0 += 1;
        e.1 += size;
    }
    let mut out: Vec<FolderSize> = tally
        .into_iter()
        .map(|(folder, (files, bytes))| FolderSize {
            folder: folder.to_string(),
            files,
            bytes,
        })
        .collect();
    out.sort_by(|a, b| {
        b.bytes
            .cmp(&a.bytes)
            .then(b.files.cmp(&a.files))
            .then(a.folder.cmp(&b.folder))
    });
    out.truncate(n);
    out
}

/// `folders` as one line for a message: `bin/ (1200 files, 80.0 MB), ...`,
/// each folder named under `prefix` (the scanned folder relative to where
/// the reader stands; empty for none).
pub fn describe_folders(folders: &[FolderSize], prefix: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    folders
        .iter()
        .map(|f| {
            let name = match (f.folder.is_empty(), prefix.is_empty()) {
                (true, true) => "the files at the top".to_string(),
                (true, false) => format!("the files directly in {prefix}/"),
                (false, true) => format!("{}/", f.folder),
                (false, false) => format!("{prefix}/{}/", f.folder),
            };
            format!(
                "{name} ({} file{}, {})",
                f.files,
                if f.files == 1 { "" } else { "s" },
                size_text(f.bytes)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn size_text(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{} KB", bytes / KB)
    } else {
        format!("{bytes} bytes")
    }
}

/// True when any segment of `rel` is one of [`ALWAYS_SKIPPED`].
pub fn always_skipped(rel: &str) -> bool {
    rel.split('/').any(|s| ALWAYS_SKIPPED.contains(&s))
}

/// Whether the folder `name` inside `parent` is left out as dependencies
/// or build output: `node_modules` anywhere, otherwise a
/// [`BUILD_OUTPUT_DIRS`] name with its build file beside it. The build file
/// must be a regular file, not a link.
pub fn is_build_output(parent: &Path, name: &str) -> bool {
    if DEPENDENCY_DIRS.contains(&name) {
        return true;
    }
    BUILD_OUTPUT_DIRS
        .iter()
        .any(|(dir, beside)| *dir == name && build_file_in(parent, *beside))
}

fn build_file_in(parent: &Path, beside: BuildFile) -> bool {
    match beside {
        BuildFile::Named(file) => {
            fs::symlink_metadata(parent.join(file)).is_ok_and(|m| m.file_type().is_file())
        }
        BuildFile::Extension(exts) => fs::read_dir(parent).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.file_type().is_ok_and(|t| t.is_file())
                    && Path::new(&e.file_name())
                        .extension()
                        .and_then(|x| x.to_str())
                        .is_some_and(|x| exts.iter().any(|w| x.eq_ignore_ascii_case(w)))
            })
        }),
    }
}

/// Whether `rel` (under `root`) lies inside build output: some folder on
/// its way down (and, with `is_dir`, `rel` itself) is one
/// [`is_build_output`] leaves out.
fn in_build_output(root: &Path, rel: &str, is_dir: bool) -> bool {
    let segments: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    let folders = if is_dir {
        segments.len()
    } else {
        segments.len().saturating_sub(1)
    };
    let mut parent = root.to_path_buf();
    for s in &segments[..folders] {
        if is_build_output(&parent, s) {
            return true;
        }
        parent.push(s);
    }
    false
}

/// Whether a file name is one of [`SENSITIVE_NAMES`].
pub fn is_sensitive_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SENSITIVE_NAMES.iter().any(|p| match p.split_once('*') {
        None => name == *p,
        Some((pre, post)) => {
            name.len() >= pre.len() + post.len() && name.starts_with(pre) && name.ends_with(post)
        }
    })
}

fn every_file(_: &str) -> bool {
    true
}

/// What a listing leaves out: a path is excluded when EVERY set in `sets`
/// excludes it (no sets: nothing is), with `skip_always` anything in an
/// [`ALWAYS_SKIPPED`] directory, and with `skip_build` anything in build
/// output ([`is_build_output`]).
struct Rules<'a> {
    sets: Vec<&'a PatternSet>,
    skip_always: bool,
    skip_build: bool,
    /// Build contexts: `.git` folders not left out, noted here and not
    /// walked.
    git_dirs: std::cell::RefCell<Vec<String>>,
}

impl Rules<'_> {
    fn excluded(&self, root: &Path, rel: &str) -> bool {
        (self.skip_always && always_skipped(rel))
            || (!self.sets.is_empty() && self.sets.iter().all(|s| s.is_excluded(rel)))
            || (self.skip_build && in_build_output(root, rel, false))
    }

    /// Whether the directory `name` in `parent` (`rel` from the root) can
    /// be left unwalked: excluded, and no set could re-include something
    /// below it.
    fn prunes(&self, parent: &Path, name: &str, rel: &str) -> bool {
        (self.skip_always && ALWAYS_SKIPPED.contains(&name))
            || (!self.sets.is_empty()
                && self
                    .sets
                    .iter()
                    .all(|s| !s.has_negations() && s.is_excluded(rel)))
            || (self.skip_build && is_build_output(parent, name))
    }
}

/// List every file under `root` that a scan should read.
pub fn list_files(
    root: &Path,
    excludes: &PatternSet,
    limits: &ListLimits,
) -> Result<FileList, SafetyError> {
    if !root.is_dir() {
        return Err(SafetyError::InvalidTarget(format!(
            "{} is not a directory",
            root.display()
        )));
    }
    let rules = Rules {
        sets: vec![excludes],
        skip_always: true,
        skip_build: true,
        git_dirs: Default::default(),
    };
    let listed = limits
        .use_git
        .then(|| git_candidates(root, "", &limits.git, &rules, 0))
        .flatten();
    let (candidates, not_utf8, source) = match listed {
        Some(l) => (l.names, l.not_utf8, ListSource::Git),
        None => {
            let mut out = Vec::new();
            walk(root, "", &rules, every_file, &mut out)?;
            (out, 0, ListSource::Walk)
        }
    };
    let mut list = finish(root, candidates, &rules, limits);
    list.source = source;
    for i in 0..not_utf8 {
        list.skipped.push(SkippedFile {
            path: format!("(name {} not valid UTF-8)", i + 1),
            reason: SkipReason::NotUtf8,
        });
    }
    Ok(list)
}

/// Every file an image build would send from the context `root`: a plain
/// walk (an engine does not ask git), with nothing skipped for its
/// directory (`.git`, `node_modules`, `target` are sent like anything
/// else). `ignores` are the ignore files the engine might read; a file is
/// left out only when every one of them leaves it out, so whichever one the
/// engine picks, nothing it sends goes unscanned.
pub fn list_build_context(
    root: &Path,
    ignores: &[PatternSet],
    limits: &ListLimits,
) -> Result<FileList, SafetyError> {
    if !root.is_dir() {
        return Err(SafetyError::InvalidTarget(format!(
            "{} is not a directory",
            root.display()
        )));
    }
    let rules = Rules {
        sets: ignores.iter().collect(),
        skip_always: false,
        skip_build: false,
        git_dirs: Default::default(),
    };
    let mut out = Vec::new();
    walk(root, "", &rules, every_file, &mut out)?;
    let mut list = finish(root, out, &rules, limits);
    list.source = ListSource::Walk;
    let mut git_dirs = rules.git_dirs.take();
    git_dirs.sort();
    list.git_dirs = git_dirs;
    Ok(list)
}

/// Turn caller-named paths (absolute, or relative to `root`) into a list,
/// with the same directory skips and caps as [`list_files`] (whether git
/// ignores a path is the caller's question: the paths normally come from a
/// listing). A path outside the root is dropped and counted; a path that no
/// longer exists is dropped silently (a deleted file holds nothing to find).
pub fn select_files(
    root: &Path,
    paths: &[PathBuf],
    excludes: &PatternSet,
    limits: &ListLimits,
) -> FileList {
    let root_norm = normalize(root);
    let mut outside = 0;
    let mut candidates = Vec::new();
    for p in paths {
        let abs = if p.is_absolute() {
            normalize(p)
        } else {
            normalize(&root.join(p))
        };
        match abs.strip_prefix(&root_norm).ok().and_then(rel_string) {
            Some(rel) if !rel.is_empty() => candidates.push(rel),
            _ => outside += 1,
        }
    }
    let rules = Rules {
        sets: vec![excludes],
        skip_always: true,
        skip_build: true,
        git_dirs: Default::default(),
    };
    let mut list = finish(root, candidates, &rules, limits);
    list.outside_root = outside;
    list.source = ListSource::Given;
    list
}

/// Lexical normalization: drops `.` and folds `..` without touching the
/// filesystem (the path may name a file that was just deleted).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A relative path as a `/`-separated string, or `None` if it leaves the
/// root or is not valid UTF-8.
fn rel_string(p: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// What git listed under one root: candidate paths (relative to the
/// listing's top root) and how many names were not UTF-8.
#[derive(Default)]
struct GitListed {
    names: Vec<String>,
    not_utf8: usize,
}

/// `git ls-files -z <args>` in `root`, or `None` when git cannot answer.
fn ls_files(root: &Path, git: &Path, args: &[String]) -> Option<Vec<u8>> {
    let out = crate::git::command(git, root)
        .arg("ls-files")
        .arg("-z")
        .args(args)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

/// Whether `root` is ignored by the repository it is in: `Some(true)` when
/// it is (git would list nothing in it), `None` when git cannot answer.
fn ignored_by_its_repository(root: &Path, git: &Path) -> Option<bool> {
    let out = crate::git::command(git, root)
        .args(["check-ignore", "-q", "--", "."])
        .output()
        .ok()?;
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// A folder that is a real directory (not a link) and has a git entry of
/// its own: a nested repository or a checked-out submodule.
fn has_own_git(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
        && fs::symlink_metadata(dir.join(".git")).is_ok()
}

/// The candidates git lists under `root` (named under `prefix`): tracked
/// and untracked-not-ignored files, untracked nested repositories and
/// submodules through their own git (walked when that cannot answer), and
/// the ignored files with a [`SENSITIVE_NAMES`] name outside build output.
/// `None` when `root` cannot be listed through git, or its repository
/// ignores it as a whole: the caller walks it instead.
fn git_candidates(
    root: &Path,
    prefix: &str,
    git: &Path,
    rules: &Rules<'_>,
    depth: usize,
) -> Option<GitListed> {
    if ignored_by_its_repository(root, git)? {
        return None;
    }
    // Prune the always-skipped directories and dependency trees from the
    // untracked walk; tracked files inside them are dropped later with
    // everything else.
    let mut args: Vec<String> = ["--cached", "--others", "--exclude-standard"]
        .map(String::from)
        .to_vec();
    for d in ALWAYS_SKIPPED.iter().chain(&DEPENDENCY_DIRS) {
        args.push(format!("--exclude={d}/"));
    }
    let listed = ls_files(root, git, &args)?;
    // The ignored ones, a wholly ignored folder as one `dir/` entry (so
    // git does not descend into it here).
    let ignored = ls_files(
        root,
        git,
        &["--others", "--ignored", "--exclude-standard", "--directory"].map(String::from),
    )?;
    let mut out = GitListed::default();
    for name in names(&listed, &mut out.not_utf8) {
        // An untracked nested repository is listed as one `dir/` entry, a
        // submodule as one entry for its folder: their files are just as
        // readable, so list them too.
        let dir = name.strip_suffix('/').unwrap_or(name);
        let path = root.join(dir);
        if name.ends_with('/') || has_own_git(&path) {
            if !always_skipped(dir) && !in_build_output(root, dir, true) {
                nested(
                    &path,
                    &format!("{prefix}{dir}"),
                    git,
                    rules,
                    depth,
                    &mut out,
                );
            }
        } else {
            out.names.push(format!("{prefix}{name}"));
        }
    }
    for name in names(&ignored, &mut out.not_utf8) {
        if let Some(dir) = name.strip_suffix('/') {
            if always_skipped(dir) || in_build_output(root, dir, true) {
                continue;
            }
            // Only the files whose name says they hold credentials.
            let _ = walk(
                &root.join(dir),
                &format!("{prefix}{dir}"),
                rules,
                is_sensitive_name,
                &mut out.names,
            );
        } else {
            let file = name.rsplit('/').next().unwrap_or(name);
            if is_sensitive_name(file)
                && !always_skipped(name)
                && !in_build_output(root, name, false)
            {
                out.names.push(format!("{prefix}{name}"));
            }
        }
    }
    Some(out)
}

/// A nested repository or submodule at `path` (`rel` from the top root):
/// listed by its own git, else walked.
fn nested(
    path: &Path,
    rel: &str,
    git: &Path,
    rules: &Rules<'_>,
    depth: usize,
    out: &mut GitListed,
) {
    if depth < NESTED_DEPTH {
        if let Some(inner) = git_candidates(path, &format!("{rel}/"), git, rules, depth + 1) {
            out.names.extend(inner.names);
            out.not_utf8 += inner.not_utf8;
            return;
        }
    }
    let _ = walk(path, rel, rules, every_file, &mut out.names);
}

/// The NUL-separated names in git's output; names that are not UTF-8 are
/// counted, not returned.
fn names<'a>(raw: &'a [u8], not_utf8: &mut usize) -> Vec<&'a str> {
    let mut out = Vec::new();
    for raw in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        match std::str::from_utf8(raw) {
            Ok(name) => out.push(name),
            Err(_) => *not_utf8 += 1,
        }
    }
    out
}

/// Walk `dir` (`rel` from the root), adding every file whose name `keep`
/// accepts. Links are listed as files (and reported, never followed, by
/// [`finish`]).
fn walk(
    dir: &Path,
    rel: &str,
    rules: &Rules<'_>,
    keep: fn(&str) -> bool,
    out: &mut Vec<String>,
) -> Result<(), SafetyError> {
    let entries = fs::read_dir(dir).map_err(|e| SafetyError::Io {
        path: dir.to_path_buf(),
        message: e.to_string(),
    })?;
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let child = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if rules.prunes(dir, &name, &child) {
                continue;
            }
            if name == ".git" {
                // Only reached for a build context (the other listings
                // always skip it).
                rules.git_dirs.borrow_mut().push(child);
                continue;
            }
            // A directory we cannot read is left out rather than failing
            // the whole listing.
            let _ = walk(&entry.path(), &child, rules, keep, out);
        } else if keep(&name) {
            out.push(child);
        }
    }
    Ok(())
}

fn finish(
    root: &Path,
    mut candidates: Vec<String>,
    rules: &Rules<'_>,
    limits: &ListLimits,
) -> FileList {
    for c in candidates.iter_mut() {
        if c.contains('\\') {
            *c = c.replace('\\', "/");
        }
    }
    candidates.sort();
    candidates.dedup();
    let mut list = FileList::default();
    for rel in candidates {
        if rules.excluded(root, &rel) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(root.join(&rel)) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            list.skipped.push(SkippedFile {
                path: rel,
                reason: SkipReason::Symlink,
            });
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        if size > limits.max_file_bytes {
            list.skipped.push(SkippedFile {
                path: rel,
                reason: SkipReason::TooLarge { size },
            });
        } else if list.total_bytes + size > limits.max_total_bytes {
            list.skipped.push(SkippedFile {
                path: rel,
                reason: SkipReason::OverTotal { size },
            });
        } else {
            list.total_bytes += size;
            list.files.push(ListedFile { path: rel, size });
        }
    }
    list
}

#[cfg(test)]
mod tests;
