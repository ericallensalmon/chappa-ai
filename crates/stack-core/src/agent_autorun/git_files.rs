//! What git runs on its own in the folders an agent works in: the hooks of
//! each repository there and the commands its config names.
//!
//! The app hardens the git it runs itself ([`crate::git`]), but an agent
//! runs git as it is, and many agent tools run `git status` as they start.
//! A clone never brings hooks or config along, so whatever is in them was
//! written by a program on this machine, and it runs with the person's
//! credentials in the next agent session. So they are covered like the
//! agent's own settings, by their bytes:
//!
//! - every hook of the repository (all files of its hooks folder but git's
//!   `*.sample` ones, which git never runs), and those of the folder
//!   `core.hooksPath` names. A folder outside the repository is listed as
//!   not covered: only its path is;
//! - the repository's config and the worktree's own (`config.worktree`),
//!   with every key that runs a command shown as a finding
//!   ([`git_config::finding`]), and the files `include.path` and
//!   `includeIf.*.path` bring in, whatever the condition. A file outside
//!   the repository is a finding and listed as not covered;
//! - the files of the repository those hooks and commands name;
//! - `info/attributes`, and each `.gitattributes` of the tree that binds
//!   files to a filter, diff or merge driver.
//!
//! Which repositories: the one git finds from the start folder, those of
//! the folders above it, and every repository under the top (submodules,
//! nested clones and worktrees), a folder merely shaped like a git folder
//! included, since git takes one for the repository when it is run inside
//! it. The person's own global and system config is theirs and is not read
//! here.
//!
//! With the person's exception on ([`Options::exempt_plain_git_config`]) a
//! repository's config file is left out while every setting in it only
//! describes the repository ([`git_config::is_plain_config`]) and it is the
//! file git finds there without being led elsewhere. Nothing else is.
//!
//! Only files are read. git itself is never asked: it would act on the very
//! config being checked.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use super::git_config::{self, Entry};
use super::{
    key_from, read_file, rel_parts, sha256_hex, AutorunCommand, AutorunSet, ConfigFile,
    ConfigState, FileKind, Options, Read, DIR_DEPTH,
};
use crate::git::{check_worktree_link, linked_git_dir, plain};

/// How deep includes are followed (git's own limit).
pub const INCLUDE_DEPTH: usize = 10;

/// Whether a path is on another machine. Such a path named by a git file is
/// never opened: on Windows opening one signs in to that machine.
fn is_network(path: &str) -> bool {
    let p = path.replace('\\', "/");
    let on_a_drive = p
        .strip_prefix("//?/")
        .is_some_and(|rest| rest.as_bytes().get(1) == Some(&b':'));
    p.starts_with("//") && !on_a_drive
}

/// `path` with `.` and `..` folded and the links of the part that exists
/// resolved, so a path that names nothing yet can be placed too.
fn settle(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    let mut folded = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                folded.pop();
            }
            Component::CurDir => {}
            other => folded.push(other.as_os_str()),
        }
    }
    for above in folded.ancestors().skip(1) {
        if let (Ok(real), Ok(rest)) = (std::fs::canonicalize(above), folded.strip_prefix(above)) {
            return real.join(rest);
        }
    }
    folded
}

/// Whether the config file at `path` is there, is no link, and holds only
/// settings that describe the repository. One that cannot be read is not.
fn is_plain_file(path: &Path) -> bool {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    match read_file(path) {
        Ok(Read::Bytes(b)) => {
            !b.contains(&0) && std::str::from_utf8(&b).is_ok_and(git_config::is_plain_text)
        }
        _ => false,
    }
}

/// Whether `dir` has the shape of a git folder: a `HEAD`, and the `objects`
/// and `refs` folders or a `commondir` file naming where they are.
fn git_shaped(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join("HEAD")).is_ok()
        && ((dir.join("objects").is_dir() && dir.join("refs").is_dir())
            || dir.join("commondir").is_file())
}

/// Whether `git_dir` belongs to the work tree at `level`: a linked
/// worktree's names its `.git` file, a submodule's sets `core.worktree`.
fn names_back(git_dir: &Path, level: &Path) -> bool {
    let is_level = |p: &Path| std::fs::canonicalize(p).is_ok_and(|p| p == level);
    if let Ok(back) = std::fs::read_to_string(git_dir.join("gitdir")) {
        let back = back.trim();
        return !is_network(back) && git_dir.join(back).parent().is_some_and(is_level);
    }
    let Ok(text) = std::fs::read_to_string(git_dir.join("config")) else {
        return false;
    };
    git_config::parse(&text).0.iter().any(|e| {
        e.section == "core"
            && e.name == "worktree"
            && !is_network(e.value())
            && is_level(&git_dir.join(e.value()))
    })
}

/// The words of a command line or script line that may name a file.
fn file_words(line: &str) -> Vec<String> {
    line.split(|c: char| c.is_whitespace() || "\"'`;|&()<>=!{}".contains(c))
        .filter(|w| !w.is_empty() && !w.starts_with('-') && !w.contains(['$', '*', '?']))
        .filter(|w| *w != "/dev/null")
        .map(str::to_owned)
        .collect()
}

/// Whether a word reads as a script's path.
fn script_like(word: &str) -> bool {
    word.contains(['/', '\\'])
        || Path::new(word).extension().is_some_and(|e| {
            ["js", "mjs", "cjs", "ts", "py", "sh", "ps1", "rb", "pl"]
                .iter()
                .any(|x| e.eq_ignore_ascii_case(x))
        })
}

/// Where a path in a git file leads.
enum Place {
    /// Inside one of the repository's folders.
    Inside(PathBuf),
    /// Anywhere else, as shown.
    Outside(String),
}

/// One repository to cover.
struct Repo<'a> {
    /// The start folder keys are relative to.
    start: &'a Path,
    /// The folder whose files are "inside": the top of the set, or the
    /// folder itself for one above it.
    root: &'a Path,
    /// The folder git was found from.
    level: &'a Path,
    /// Whether `level` is the work tree (else the git folder itself).
    has_work_tree: bool,
    git_dir: PathBuf,
    common: PathBuf,
    /// The key of its git folder.
    base: String,
    /// Git is led to it, or to its config, in a way git itself does not set
    /// up: its config is never left out.
    redirected: bool,
}

impl Repo<'_> {
    /// Where git runs hooks and commands, and what `core.hooksPath` is
    /// relative to.
    fn cwd(&self) -> &Path {
        if self.has_work_tree {
            self.level
        } else {
            &self.git_dir
        }
    }

    fn place(&self, named: &str, base: &Path) -> Place {
        let named = named.strip_prefix(":(optional)").unwrap_or(named);
        if named.starts_with('~') || named.starts_with("%(prefix)") || is_network(named) {
            return Place::Outside(named.to_owned());
        }
        let path = settle(&base.join(named));
        let inside = [self.root, self.level, &self.git_dir, &self.common]
            .into_iter()
            .any(|r| path.starts_with(r));
        if inside {
            Place::Inside(path)
        } else {
            Place::Outside(plain(path).display().to_string())
        }
    }

    /// The key of a file inside the repository.
    fn key(&self, path: &Path) -> String {
        if let Some(key) = key_from(self.start, self.root, path) {
            return key;
        }
        for dir in [&self.common, &self.git_dir] {
            if let Some(rel) = rel_parts(dir, path).filter(|r| !r.is_empty()) {
                let rel = rel.join("/");
                return if self.base.is_empty() {
                    rel
                } else {
                    format!("{}/{rel}", self.base)
                };
            }
        }
        plain(path.to_path_buf()).display().to_string()
    }
}

/// One covered git file: its key, and its text when it is text.
type Covered = (String, Option<String>);

/// What the pass over the repositories has read.
#[derive(Default)]
struct Seen {
    /// The files covered, by their real path.
    files: BTreeMap<PathBuf, Covered>,
    /// The git folders covered, with the folder each was found from.
    repos: BTreeSet<(PathBuf, PathBuf)>,
    /// [`Options::exempt_plain_git_config`].
    exempt_plain: bool,
}

impl AutorunSet {
    /// Cover the git files of every repository an agent started in
    /// `folders` (the chain) can come across: the chain's, then those the
    /// walk found, and the `.gitattributes` files it found that name a
    /// driver.
    pub(super) fn add_git(
        &mut self,
        folders: &[PathBuf],
        start: &Path,
        top: &Path,
        opts: &Options<'_>,
    ) {
        let mut repos = std::mem::take(&mut self.git_repos);
        let mut attributes = std::mem::take(&mut self.git_attributes);
        attributes.sort();
        for path in attributes {
            if self.refusal.is_some() {
                return;
            }
            // What cannot be read for drivers counts as naming one.
            let binds = match read_file(&path) {
                Ok(Read::Bytes(b)) => git_config::names_driver(&String::from_utf8_lossy(&b)),
                _ => path.is_file(),
            };
            if !binds {
                continue;
            }
            if let Some(key) = key_from(start, top, &path) {
                self.add_file(top, top, &key, &path, FileKind::GitAttributes, true);
            }
        }
        // Folders with a `.git` first, so a submodule's git folder is read
        // as that submodule's rather than as one on its own.
        repos.sort();
        repos.sort_by_key(|r| std::fs::symlink_metadata(r.join(".git")).is_err());
        let mut seen = Seen {
            exempt_plain: opts.exempt_plain_git_config,
            ..Seen::default()
        };
        for folder in folders {
            let level = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.clone());
            let root = if level.starts_with(top) {
                top
            } else {
                level.as_path()
            };
            self.add_repos_at(&mut seen, start, root, &level, opts);
        }
        for level in repos {
            self.add_repos_at(&mut seen, start, top, &level, opts);
        }
    }

    /// The repository git finds at `level`: the one its `.git` names, and
    /// `level` itself when it is shaped like a git folder.
    fn add_repos_at(
        &mut self,
        seen: &mut Seen,
        start: &Path,
        root: &Path,
        level: &Path,
        opts: &Options<'_>,
    ) {
        if self.refusal.is_some() {
            return;
        }
        // `level` has a key of its own unless it is `root`: then it is the
        // start folder or one above it.
        let here = key_from(start, root, level).unwrap_or_else(|| {
            rel_parts(level, start)
                .map(|r| vec![".."; r.len()].join("/"))
                .unwrap_or_default()
        });
        if let Ok(meta) = std::fs::symlink_metadata(level.join(".git")) {
            let base = if here.is_empty() {
                ".git".to_owned()
            } else {
                format!("{here}/.git")
            };
            self.add_linked(seen, start, root, level, base, &meta, opts);
        }
        if git_shaped(level) && !seen.repos.iter().any(|(g, _)| g == level) {
            self.add_repo(
                seen,
                start,
                root,
                level,
                level.to_path_buf(),
                here,
                false,
                false,
            );
        }
    }

    /// The repository the `.git` at `level` (`meta`: what it is) names.
    #[allow(clippy::too_many_arguments)]
    fn add_linked(
        &mut self,
        seen: &mut Seen,
        start: &Path,
        root: &Path,
        level: &Path,
        base: String,
        meta: &std::fs::Metadata,
        opts: &Options<'_>,
    ) {
        // A worktree the app made for a contained agent: the agent can
        // write its `.git`, so only the recorded link is followed.
        let recorded = opts
            .recorded
            .iter()
            .find(|r| std::fs::canonicalize(&r.worktree).is_ok_and(|w| w == level));
        if let Some(r) = recorded {
            if check_worktree_link(level, std::slice::from_ref(&r.common)).is_err() {
                self.refuse(format!(
                    "{base} is no longer the link to the clone the app made this worktree from, so the git files an agent would use there cannot be trusted"
                ));
                return;
            }
        }
        let named = if meta.is_file() {
            linked_git_dir(level)
        } else {
            Some(level.join(".git"))
        };
        // Names no git folder: git does not start there.
        let Some(named) = named else {
            return;
        };
        if is_network(&named.to_string_lossy()) && !is_network(&level.to_string_lossy()) {
            self.refuse(format!(
                "{base} names a git folder on another machine, which is not read"
            ));
            return;
        }
        let Ok(git_dir) = std::fs::canonicalize(&named) else {
            return;
        };
        let shown = plain(git_dir.clone()).display().to_string();
        let what = if meta.file_type().is_symlink() {
            Some(format!("is a link to {shown}"))
        } else if meta.is_file() && !names_back(&git_dir, level) {
            Some(format!(
                "names the git folder {shown}, which does not name this folder back"
            ))
        } else {
            None
        };
        let redirected = what.is_some();
        if let Some(what) = what {
            self.add_redirect(&base, &level.join(".git"), &shown, what);
        }
        self.add_repo(seen, start, root, level, git_dir, base, true, redirected);
    }

    #[allow(clippy::too_many_arguments)]
    fn add_repo(
        &mut self,
        seen: &mut Seen,
        start: &Path,
        root: &Path,
        level: &Path,
        git_dir: PathBuf,
        base: String,
        has_work_tree: bool,
        mut redirected: bool,
    ) {
        if self.refusal.is_some() || !seen.repos.insert((git_dir.clone(), level.to_path_buf())) {
            return;
        }
        let common = match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(text) if is_network(text.trim()) => {
                self.refuse(format!(
                    "{base} names a git folder on another machine, which is not read"
                ));
                return;
            }
            Ok(text) => settle(&git_dir.join(text.trim())),
            Err(_) => git_dir.clone(),
        };
        // Git writes a `commondir` only for a linked worktree, whose git
        // folder lies in the common one.
        if common != git_dir && git_dir.parent() != Some(common.join("worktrees").as_path()) {
            let key = if base.is_empty() {
                "commondir".to_owned()
            } else {
                format!("{base}/commondir")
            };
            let shown = plain(common.clone()).display().to_string();
            let what = format!("takes the config and hooks from {shown}");
            self.add_redirect(&key, &git_dir.join("commondir"), &shown, what);
            redirected = true;
        }
        let repo = Repo {
            start,
            root,
            level,
            has_work_tree,
            git_dir,
            common,
            base,
            redirected,
        };
        let before = self.git_keys.clone();

        let mut entries: Vec<(String, Entry)> = Vec::new();
        self.add_config(seen, &repo, repo.common.join("config"), &mut entries);
        self.add_config(
            seen,
            &repo,
            repo.git_dir.join("config.worktree"),
            &mut entries,
        );
        self.add_hooks(seen, &repo, &repo.common.join("hooks"), true);
        for (file, e) in &entries {
            if e.value().is_empty() {
                continue;
            }
            match (e.section.as_str(), e.name.as_str()) {
                ("core", "hookspath") => self.add_hooks_path(seen, &repo, file, e),
                ("core", "attributesfile") => {
                    self.add_named(seen, &repo, file, e, &[e.value().to_owned()])
                }
                _ if git_config::finding(e).is_some_and(|f| f.command) => {
                    let mut words = file_words(e.value());
                    // A program whose path holds spaces.
                    let whole = e.value().trim();
                    if !is_network(whole) && repo.cwd().join(whole).is_file() {
                        words.push(whole.to_owned());
                    }
                    self.add_named(seen, &repo, file, e, &words);
                }
                _ => {}
            }
        }
        let attributes = repo.common.join("info").join("attributes");
        if let Some((_, text)) =
            self.add_git_file(seen, &repo, &attributes, FileKind::GitAttributes)
        {
            if text.as_deref().is_none_or(git_config::names_driver) {
                self.git_extra = true;
            }
        }
        // A nested repository's files are shown under it.
        if level != root && !start.starts_with(level) {
            if let Some(group) = key_from(start, root, level) {
                for key in self.git_keys.difference(&before) {
                    self.nested.insert(key.clone(), group.clone());
                }
            }
        }
    }

    /// Something that leads git to another folder (`target`): covered by
    /// where it leads, and a finding.
    fn add_redirect(&mut self, key: &str, path: &Path, target: &str, what: String) {
        self.finding(key, what);
        let text = format!("{target}\n");
        self.configs.insert(
            key.to_owned(),
            ConfigFile {
                kind: FileKind::GitConfig,
                state: ConfigState::Link {
                    target: target.to_owned(),
                    sha256: sha256_hex(text.as_bytes()),
                    bytes: text.len() as u64,
                },
                path: path.to_path_buf(),
                text: Some(text),
            },
        );
        self.git_keys.insert(key.to_owned());
    }

    /// Something the prompt warns about.
    fn finding(&mut self, at: &str, what: String) {
        self.git_extra = true;
        let line = format!("{at} {what}.");
        if !self.findings.contains(&line) {
            self.findings.push(line);
        }
    }

    fn git_not_covered(&mut self, at: String, why: String) {
        self.git_extra = true;
        self.not_covered.insert(at, why);
    }

    /// Cover one git file by its bytes. `None` when there is no such file
    /// or it cannot be covered.
    fn add_git_file(
        &mut self,
        seen: &mut Seen,
        repo: &Repo<'_>,
        path: &Path,
        kind: FileKind,
    ) -> Option<Covered> {
        let real = std::fs::canonicalize(path).ok()?;
        if !real.is_file() || self.refusal.is_some() {
            return None;
        }
        if let Some(covered) = seen.files.get(&real) {
            return Some(covered.clone());
        }
        let mut key = repo.key(path);
        // Another file already has this key: both are covered.
        while self
            .configs
            .get(&key)
            .is_some_and(|c| std::fs::canonicalize(&c.path).ok().as_ref() != Some(&real))
        {
            key.push('\'');
        }
        self.add_file(repo.root, repo.cwd(), &key, path, kind, true);
        let file = self.configs.get_mut(&key)?;
        let covered = (key.clone(), file.text.clone());
        if kind == FileKind::GitConfig {
            file.text = file.text.as_deref().map(git_config::masked);
        }
        self.git_keys.insert(key);
        seen.files.insert(real, covered.clone());
        Some(covered)
    }

    /// Cover a config file and what it includes, adding its entries to
    /// `entries` with the key of the file each is in.
    fn add_config(
        &mut self,
        seen: &mut Seen,
        repo: &Repo<'_>,
        file: PathBuf,
        entries: &mut Vec<(String, Entry)>,
    ) {
        let mut todo = vec![(file, 0usize)];
        let mut read: BTreeSet<PathBuf> = BTreeSet::new();
        while let Some((path, depth)) = todo.pop() {
            // Each file once: an include that comes back to a file already
            // read adds nothing.
            if !read.insert(settle(&path)) {
                continue;
            }
            if seen.exempt_plain && depth == 0 && !repo.redirected && is_plain_file(&path) {
                continue;
            }
            let Some((key, text)) = self.add_git_file(seen, repo, &path, FileKind::GitConfig)
            else {
                continue;
            };
            let Some(text) = text else {
                self.finding(&key, "cannot be read for what it runs".to_owned());
                continue;
            };
            let (found, stopped) = git_config::parse(&text);
            if !git_config::is_plain_config(&found) {
                self.git_extra = true;
            }
            if let Some(why) = stopped {
                self.finding(
                    &key,
                    format!("does not read as a git config ({why}), so check it for what it runs"),
                );
            }
            for e in found {
                if e.is_include() {
                    self.add_include(repo, &key, &path, depth, &e, &mut todo);
                } else if let Some(f) = git_config::finding(&e) {
                    self.finding(
                        &key,
                        format!("sets {} to `{}`: {}", e.key(), e.value(), f.why),
                    );
                    if f.command {
                        let command = AutorunCommand {
                            file: key.clone(),
                            at: e.key(),
                            what: format!("git config {}: {}", e.key(), f.why),
                            argv: None,
                            shell: Some(e.value().to_owned()),
                            env: Vec::new(),
                        };
                        if !self.commands.contains(&command) {
                            self.commands.push(command);
                        }
                    }
                }
                entries.push((key.clone(), e));
            }
        }
    }

    /// One include of the config file `path`: queued when it is inside the
    /// repository, else a finding and listed as not covered.
    fn add_include(
        &mut self,
        repo: &Repo<'_>,
        key: &str,
        path: &Path,
        depth: usize,
        e: &Entry,
        todo: &mut Vec<(PathBuf, usize)>,
    ) {
        self.git_extra = true;
        if e.value().is_empty() {
            return;
        }
        let at = format!("{key} {} = {}", e.key(), e.value());
        match repo.place(e.value(), path.parent().unwrap_or(&repo.git_dir)) {
            Place::Inside(_) if depth >= INCLUDE_DEPTH => {
                self.finding(
                    key,
                    format!("includes config files more than {INCLUDE_DEPTH} deep"),
                );
                self.git_not_covered(at, format!("more than {INCLUDE_DEPTH} includes deep"));
            }
            Place::Inside(file) => todo.push((file, depth + 1)),
            Place::Outside(file) => {
                self.finding(
                    key,
                    format!(
                        "includes the config file {file}, outside the repository: it can make git run commands"
                    ),
                );
                self.git_not_covered(at, format!("{file}, outside the repository"));
            }
        }
    }

    /// Cover the hooks folder a `core.hooksPath` entry names.
    fn add_hooks_path(&mut self, seen: &mut Seen, repo: &Repo<'_>, file: &str, e: &Entry) {
        let dir = match repo.place(e.value(), repo.cwd()) {
            Place::Inside(dir) => dir,
            Place::Outside(path) => {
                self.git_not_covered(
                    format!("{file} core.hooksPath"),
                    format!(
                        "the hooks folder {path}, outside the repository: only its path is covered"
                    ),
                );
                return;
            }
        };
        // The folders below it too, unless it holds the work tree: then its
        // hooks are only its own files.
        let deep = !repo.cwd().starts_with(&dir) && !repo.root.starts_with(&dir);
        self.add_hooks(seen, repo, &dir, deep);
        // A hook manager's folder of stubs (`<dir>/_`): each runs the
        // script of its name one folder up.
        if dir.file_name().is_some_and(|n| n == "_") {
            if let Some(up) = dir.parent() {
                self.add_hooks(seen, repo, up, false);
            }
        }
    }

    /// Cover the hooks in `dir`: every file but the `*.sample` ones git
    /// ships and never runs, in the folders below it too when `deep`.
    fn add_hooks(&mut self, seen: &mut Seen, repo: &Repo<'_>, dir: &Path, deep: bool) {
        if !dir.is_dir() || self.refusal.is_some() {
            return;
        }
        let mut todo = vec![(dir.to_path_buf(), 0usize)];
        while let Some((folder, depth)) = todo.pop() {
            let listed = std::fs::read_dir(&folder).and_then(|rd| {
                rd.map(|e| e.map(|e| e.path()))
                    .collect::<Result<Vec<PathBuf>, _>>()
            });
            let mut paths = match listed {
                Ok(paths) => paths,
                Err(e) => {
                    self.refuse(format!(
                        "the git hooks folder {} cannot be read: {e}",
                        repo.key(&folder)
                    ));
                    return;
                }
            };
            paths.sort();
            for path in paths {
                if self.refusal.is_some() {
                    return;
                }
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if path.is_dir() {
                    if !deep {
                        continue;
                    }
                    let link =
                        std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink());
                    if link || depth >= DIR_DEPTH {
                        self.refuse(format!(
                            "{} is a folder of git hooks that is a link or too deep to read, so what it holds cannot be covered",
                            repo.key(&path)
                        ));
                        return;
                    }
                    todo.push((path, depth + 1));
                } else if !name.to_ascii_lowercase().ends_with(".sample") {
                    self.add_hook(seen, repo, &path, &name, depth == 0);
                }
            }
        }
    }

    /// Cover one file of a hooks folder and the scripts it names in the
    /// repository. `direct`: it lies in the hooks folder itself, where git
    /// runs a file by its bare name (the rest is what hooks bring along).
    fn add_hook(
        &mut self,
        seen: &mut Seen,
        repo: &Repo<'_>,
        path: &Path,
        name: &str,
        direct: bool,
    ) {
        let Some((key, text)) = self.add_git_file(seen, repo, path, FileKind::GitHook) else {
            return;
        };
        self.git_extra = true;
        let hook = name.strip_suffix(".exe").unwrap_or(name);
        if direct && !hook.contains('.') {
            let command = AutorunCommand {
                file: key.clone(),
                at: name.to_owned(),
                what: format!("git hook {hook}, run by git"),
                argv: Some(vec![key]),
                shell: None,
                env: Vec::new(),
            };
            if !self.commands.contains(&command) {
                self.commands.push(command);
            }
        }
        let text = text.unwrap_or_default();
        let words = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .flat_map(file_words)
            .filter(|w| script_like(w));
        for word in words {
            if let Place::Inside(file) = repo.place(&word, repo.cwd()) {
                self.add_git_file(seen, repo, &file, FileKind::GitHook);
            }
        }
    }

    /// Cover the files a config entry names (`words`): by their bytes
    /// inside the repository, listed as not covered outside it.
    fn add_named(
        &mut self,
        seen: &mut Seen,
        repo: &Repo<'_>,
        file: &str,
        e: &Entry,
        words: &[String],
    ) {
        for word in words {
            match repo.place(word, repo.cwd()) {
                Place::Inside(path) => {
                    self.add_git_file(seen, repo, &path, FileKind::GitHook);
                }
                Place::Outside(path) if script_like(word) => self.git_not_covered(
                    format!("{file} {} names {word}", e.key()),
                    format!("{path}, outside the repository"),
                ),
                Place::Outside(_) => {}
            }
        }
    }

    /// What the git files of the folder make git run or bring in, one line
    /// each, for the prompt to warn about.
    pub fn findings(&self) -> &[String] {
        &self.findings
    }

    /// Whether `key` is a file of a repository's git folder, or one its
    /// hooks or config name.
    pub fn is_git_file(&self, key: &str) -> bool {
        self.git_keys.contains(key)
    }

    /// This set with the git files of `disk` added, when those hold nothing
    /// but settings that describe the repository: no hook, no command, no
    /// include and nothing this check does not know. `None` otherwise: they
    /// need the person's own look at the prompt.
    pub fn with_plain_git_of(mut self, disk: &AutorunSet) -> Option<AutorunSet> {
        if disk.git_extra || disk.refusal.is_some() {
            return None;
        }
        for key in &disk.git_keys {
            self.configs
                .insert(key.clone(), disk.configs.get(key)?.clone());
            self.git_keys.insert(key.clone());
        }
        Some(self)
    }
}

#[cfg(test)]
mod tests;
