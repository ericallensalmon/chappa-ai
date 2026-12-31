//! Agent instruction files shipped inside dependencies, moved out of the
//! worktree before an agent can read them.
//!
//! Packages have started shipping files for agent tools: rules, skills,
//! sub-agents, an `AGENTS.md` at the package's root. An agent that works
//! in (or reads through) an installed package's folder loads them as
//! instructions it follows, so whoever publishes any package in the tree
//! gets to talk to the agent. The folder's own instruction files are a
//! trust decision of the person ([`crate::agent_autorun`]); files that an
//! install puts inside dependency folders are not something anyone
//! reviewed, and packages do not need them to work. So [`sweep`] finds
//! them ([`find`]) and moves them to a quarantine folder outside the
//! worktree, recording each one's path, size and SHA-256.
//!
//! What counts:
//!
//! - **where**: inside a folder of [`DEPENDENCY_DIRS`] (installed packages,
//!   package caches and build output that tools fill in the worktree),
//!   found at any depth of the worktree. Everything under such a folder is
//!   looked at, nested dependency folders included;
//! - **what**: a path an agent or editor loads on its own
//!   ([`agent_autorun::is_agent_file_path`], the same list the folder's
//!   agent files trust reads: instruction files, agent settings and server
//!   files, and every file under the tools' folders such as
//!   `.claude/skills`);
//! - **and skills anywhere in them**: a [`DEPENDENCY_SKILL_FILES`] file
//!   (`SKILL.md`) at any depth of a dependency folder, and with it every
//!   file of the folder it sits in when that folder is the skill's own (below
//!   the package's root, not a package itself);
//! - **not** a file the repository tracks: a vendored package committed to
//!   the repository is the folder's own content, covered by its trust, and
//!   moving it would show up as a deletion in the agent's change.
//!
//! What is never touched: anything outside the worktree. Links are never
//! followed (a dependency folder that is a link to a package cache, as some
//! installers make, is left alone, and a link named like an instruction
//! file is removed as a link, its target untouched), nothing is ever
//! written through a path that leads out of the worktree, and the person's
//! global caches (`~/.npm`, `~/.cargo`, `~/.nuget`, a pnpm store) are not
//! looked at at all. A hard link into such a cache is a name in the
//! worktree: moving it leaves the cache's own copy as it was.
//!
//! [`find`] and [`package_changes`] are also what a dependency update's
//! listing uses: the instruction files of each package before and after the
//! update, compared per package.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::agent_autorun::{self, RecordedWorktree};

/// When a folder of a dependency folder's name is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// Wherever it is.
    Always,
    /// Beside one of these files: the build file whose tool fills it.
    Beside(&'static [&'static str]),
    /// When it holds one of these files directly: the marker its tool
    /// writes there.
    Holds(&'static [&'static str]),
    /// Inside a folder of this name.
    Under(&'static str),
    /// A folder directly under a `packages` folder that holds a `.nupkg`
    /// file: one package NuGet restored. A `packages` folder of anything
    /// else (a monorepo's own packages) is not a dependency folder.
    NugetPackage,
}

/// A folder that holds installed dependencies, a package cache or tool
/// output in a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DependencyDir {
    /// The folder's name, compared without case (`*` for
    /// [`When::NugetPackage`], whose package folders have any name).
    pub name: &'static str,
    pub when: When,
    /// What fills it.
    pub what: &'static str,
}

/// Every dependency folder [`find`] looks inside. A name alone is not
/// enough where projects commonly use it for their own code (`packages`,
/// `target`, `deps`, `venv`): those count only beside the build file or
/// with the marker their tool leaves.
pub const DEPENDENCY_DIRS: &[DependencyDir] = &[
    DependencyDir {
        name: "node_modules",
        when: When::Always,
        what: "npm, yarn, pnpm and bun packages",
    },
    DependencyDir {
        name: "bower_components",
        when: When::Always,
        what: "Bower packages",
    },
    DependencyDir {
        name: "jspm_packages",
        when: When::Always,
        what: "jspm packages",
    },
    DependencyDir {
        name: "cache",
        when: When::Under(".yarn"),
        what: "Yarn's package cache kept in the project",
    },
    DependencyDir {
        name: "unplugged",
        when: When::Under(".yarn"),
        what: "Yarn's unpacked packages",
    },
    DependencyDir {
        name: ".pnpm-store",
        when: When::Always,
        what: "a pnpm store kept in the project",
    },
    DependencyDir {
        name: ".npm",
        when: When::Always,
        what: "an npm cache kept in the project",
    },
    DependencyDir {
        name: "vendor",
        when: When::Always,
        what: "Go, Composer and Bundler vendored packages",
    },
    DependencyDir {
        name: "target",
        when: When::Beside(&["Cargo.toml", "pom.xml", "build.sbt"]),
        what: "Cargo, Maven and sbt build output",
    },
    DependencyDir {
        name: "target",
        when: When::Holds(&["CACHEDIR.TAG"]),
        what: "Cargo build output",
    },
    DependencyDir {
        name: "registry",
        when: When::Under(".cargo"),
        what: "Cargo's package cache kept in the project",
    },
    DependencyDir {
        name: "git",
        when: When::Under(".cargo"),
        what: "Cargo's git checkouts kept in the project",
    },
    DependencyDir {
        name: ".venv",
        when: When::Always,
        what: "a Python virtual environment",
    },
    DependencyDir {
        name: "venv",
        when: When::Holds(&["pyvenv.cfg"]),
        what: "a Python virtual environment",
    },
    DependencyDir {
        name: "__pypackages__",
        when: When::Always,
        what: "PEP 582 Python packages",
    },
    DependencyDir {
        name: ".tox",
        when: When::Always,
        what: "tox environments",
    },
    DependencyDir {
        name: ".nox",
        when: When::Always,
        what: "nox environments",
    },
    DependencyDir {
        name: "*",
        when: When::NugetPackage,
        what: "a package NuGet restored into packages/",
    },
    DependencyDir {
        name: ".nuget",
        when: When::Always,
        what: "a NuGet package folder kept in the project",
    },
    DependencyDir {
        name: ".gradle",
        when: When::Always,
        what: "Gradle's caches kept in the project",
    },
    DependencyDir {
        name: ".m2",
        when: When::Always,
        what: "a Maven repository kept in the project",
    },
    DependencyDir {
        name: "Pods",
        when: When::Beside(&["Podfile"]),
        what: "CocoaPods packages",
    },
    DependencyDir {
        name: "Carthage",
        when: When::Beside(&["Cartfile"]),
        what: "Carthage checkouts and builds",
    },
    DependencyDir {
        name: "deps",
        when: When::Beside(&["mix.exs", "rebar.config"]),
        what: "Mix and rebar packages",
    },
    DependencyDir {
        name: "_build",
        when: When::Beside(&["mix.exs", "rebar.config"]),
        what: "Mix and rebar build output",
    },
    DependencyDir {
        name: ".dart_tool",
        when: When::Always,
        what: "Dart and Flutter tool output",
    },
    DependencyDir {
        name: ".pub-cache",
        when: When::Always,
        what: "a Dart package cache kept in the project",
    },
    DependencyDir {
        name: "elm-stuff",
        when: When::Always,
        what: "Elm packages",
    },
    DependencyDir {
        name: ".stack-work",
        when: When::Always,
        what: "Haskell Stack output",
    },
    DependencyDir {
        name: "dist-newstyle",
        when: When::Always,
        what: "Cabal output",
    },
    DependencyDir {
        name: ".terraform",
        when: When::Always,
        what: "Terraform providers and modules",
    },
];

/// File names (any case) that make a skill inside a dependency folder,
/// wherever they sit in it, not only under a tool's own folder.
///
/// A package's skill does not have to sit under `.claude/skills` to be
/// offered to an agent or read by one: tools and plugins pick up a
/// `SKILL.md` from wherever a package ships it, and an agent browsing the
/// package reads it as instructions. Packages do not need them to work. This
/// list is for dependency folders only: it does not widen what the folder's
/// own agent files trust ([`agent_autorun`]) covers, since a `SKILL.md` in
/// the folder's own code is the person's to review.
pub const DEPENDENCY_SKILL_FILES: &[&str] = &["SKILL.md"];

/// Files that make a folder a package (or a package's root) of its own. A
/// folder holding a skill file and one of these is a package with a skill
/// in it, not a skill: only the skill file moves, the package's code stays.
pub const PACKAGE_MANIFESTS: &[&str] = &[
    "package.json",
    "Cargo.toml",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "go.mod",
    "composer.json",
    "Gemfile",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "mix.exs",
    "pubspec.yaml",
];

/// Whether `name` is a skill file of [`DEPENDENCY_SKILL_FILES`].
pub fn is_dependency_skill_file(name: &str) -> bool {
    DEPENDENCY_SKILL_FILES.iter().any(|f| eq(f, name))
}

/// How deep below the worktree [`find`] goes. Deeper folders are reported
/// as not looked at.
pub const MAX_DEPTH: usize = 64;

/// One instruction file found inside a dependency folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Relative to the worktree, with `/`.
    pub path: String,
    /// The package it came with: the dependency folder and the package's
    /// folder in it (`node_modules/@scope/name`, `vendor/github.com`), or
    /// the dependency folder alone for a file directly in it.
    pub package: String,
    /// Where the link points, when it is a link (never followed).
    pub link: Option<String>,
}

/// One file a sweep moved out (or, with keeping on, left and listed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quarantined {
    /// Relative to the worktree, with `/`.
    pub path: String,
    pub package: String,
    /// Its size in bytes (a link's: the length of where it points).
    pub size: u64,
    /// SHA-256 of its bytes as moved (a link's: of where it points).
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Where it is now; `None` when it was kept or a link was removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<String>,
    /// Left in place: the project keeps them.
    #[serde(default)]
    pub kept: bool,
}

/// What one sweep did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sweep {
    pub files: Vec<Quarantined>,
    /// What could not be looked at or moved. A sweep with problems may
    /// have left instruction files in the worktree.
    pub problems: Vec<String>,
}

impl Sweep {
    pub fn is_clean(&self) -> bool {
        self.problems.is_empty()
    }
}

fn eq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn holds_nupkg(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && e.file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .ends_with(".nupkg")
        })
    })
}

/// Whether folder `name` in `parent` (named `parent_name`) is a dependency
/// folder of [`DEPENDENCY_DIRS`].
pub fn is_dependency_dir(parent: &Path, parent_name: &str, name: &str) -> bool {
    let dir = parent.join(name);
    DEPENDENCY_DIRS.iter().any(|d| match d.when {
        When::NugetPackage => eq(parent_name, "packages") && holds_nupkg(&dir),
        _ if !eq(d.name, name) => false,
        When::Always => true,
        When::Beside(files) => files.iter().any(|f| exists(&parent.join(f))),
        When::Holds(files) => files.iter().any(|f| exists(&dir.join(f))),
        When::Under(p) => eq(parent_name, p),
    })
}

/// The package a file found under dependency folder `dep` (relative, `/`)
/// came with.
fn package_of(dep: &str, rel: &str) -> String {
    let rest = rel
        .strip_prefix(dep)
        .and_then(|r| r.strip_prefix('/'))
        .unwrap_or("");
    let parts: Vec<&str> = rest.split('/').collect();
    // A file directly in the dependency folder, or one NuGet's package
    // folder (itself the dependency folder) holds.
    if parts.len() < 2 || dep.rsplit('/').next().is_some_and(|n| !is_named_dir(n)) {
        return dep.to_owned();
    }
    if parts[0].starts_with('@') && parts.len() > 2 {
        return format!("{dep}/{}/{}", parts[0], parts[1]);
    }
    format!("{dep}/{}", parts[0])
}

/// Whether `name` is a dependency folder by its own name (not a NuGet
/// package folder, which is the package).
fn is_named_dir(name: &str) -> bool {
    DEPENDENCY_DIRS
        .iter()
        .any(|d| d.when != When::NugetPackage && eq(d.name, name))
}

struct Walk<'a> {
    found: Vec<Found>,
    problems: Vec<String>,
    tracked: &'a dyn Fn(&str) -> bool,
}

impl Walk<'_> {
    /// Whether a file or link at `child_rel` (named `child`) inside a
    /// dependency folder counts; in a skill's own folder everything does.
    fn counts(&self, child_rel: &str, child: &str, skill: bool) -> bool {
        (skill || agent_autorun::is_agent_file_path(child_rel) || is_dependency_skill_file(child))
            && !(self.tracked)(child_rel)
    }

    /// Walk `dir` (`rel` below the worktree, named `name`); `dep` is the
    /// innermost dependency folder it is in; `skill` when `dir` is (inside)
    /// a skill's own folder, where every file is the skill's.
    fn dir(
        &mut self,
        dir: &Path,
        rel: &str,
        name: &str,
        dep: Option<&str>,
        depth: usize,
        skill: bool,
    ) {
        if depth > MAX_DEPTH {
            self.problems.push(format!(
                "{rel}: deeper than {MAX_DEPTH} folders, not looked at"
            ));
            return;
        }
        let entries = match fs::read_dir(dir) {
            Ok(e) => e,
            Err(e) => {
                let at = if rel.is_empty() { "." } else { rel };
                self.problems.push(format!("{at}: cannot be listed: {e}"));
                return;
            }
        };
        let mut children: Vec<(String, fs::FileType)> = Vec::new();
        for entry in entries {
            match entry.and_then(|e| Ok((e.file_name(), e.file_type()?))) {
                Ok((n, t)) => match n.into_string() {
                    Ok(n) => children.push((n, t)),
                    Err(n) => self.problems.push(format!(
                        "{rel}/{}: a name that is not text, not looked at",
                        n.to_string_lossy()
                    )),
                },
                Err(e) => self.problems.push(format!("{rel}: {e}")),
            }
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        // A folder below a package's root that holds a skill file and is not
        // a package or dependency folder itself is the skill's own folder:
        // its other files (scripts, references) are the skill's too.
        let skill = skill
            || dep.is_some_and(|dep| {
                rel != dep
                    && children
                        .iter()
                        .any(|(n, t)| !t.is_dir() && is_dependency_skill_file(n))
                    && rel != package_of(dep, &format!("{rel}/x"))
                    && !children.iter().any(|(n, t)| {
                        (!t.is_dir() && PACKAGE_MANIFESTS.iter().any(|m| eq(m, n)))
                            || (t.is_dir() && is_dependency_dir(dir, name, n))
                    })
            });
        for (child, ty) in children {
            let child_rel = if rel.is_empty() {
                child.clone()
            } else {
                format!("{rel}/{child}")
            };
            // Git's own folder holds no installed package; the folder's
            // trust covers what is in it.
            if dep.is_none() && eq(&child, ".git") {
                continue;
            }
            let path = dir.join(&child);
            if ty.is_symlink() {
                // Never followed, whatever it points at. One named like an
                // instruction file inside a dependency folder is itself
                // what an agent would open.
                if let Some(dep) = dep {
                    if self.counts(&child_rel, &child, skill) {
                        let link = fs::read_link(&path)
                            .map(|t| t.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.found.push(Found {
                            package: package_of(dep, &child_rel),
                            path: child_rel,
                            link: Some(link),
                        });
                    }
                }
                continue;
            }
            if ty.is_dir() {
                let inner = if is_dependency_dir(dir, name, &child) {
                    Some(child_rel.clone())
                } else {
                    dep.map(str::to_owned)
                };
                self.dir(
                    &path,
                    &child_rel,
                    &child,
                    inner.as_deref(),
                    depth + 1,
                    skill,
                );
                continue;
            }
            if let Some(dep) = dep {
                if self.counts(&child_rel, &child, skill) {
                    self.found.push(Found {
                        package: package_of(dep, &child_rel),
                        path: child_rel,
                        link: None,
                    });
                }
            }
        }
    }
}

/// Every file named like an agent instruction file inside a dependency
/// folder of `worktree` that the repository does not track, and what could
/// not be looked at. Reads only: nothing is opened for writing, and no link
/// is followed.
pub fn find(worktree: &Path, recorded: &[RecordedWorktree]) -> (Vec<Found>, Vec<String>) {
    let index = agent_autorun::index_of(worktree, recorded);
    let tracked = |rel: &str| {
        index
            .as_deref()
            .and_then(|i| agent_autorun::index_has(i, rel))
            .unwrap_or(false)
    };
    let mut walk = Walk {
        found: Vec::new(),
        problems: Vec::new(),
        tracked: &tracked,
    };
    let name = worktree
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match fs::symlink_metadata(worktree) {
        Ok(m) if m.is_dir() => walk.dir(worktree, "", &name, None, 0, false),
        Ok(_) => walk
            .problems
            .push(format!("{} is not a folder", worktree.display())),
        Err(e) => walk.problems.push(format!("{}: {e}", worktree.display())),
    }
    (walk.found, walk.problems)
}

fn sha256_of(read: &mut dyn io::Read) -> io::Result<(u64, String)> {
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let n = read.read(&mut buf)?;
        if n == 0 {
            break;
        }
        len += n as u64;
        h.update(&buf[..n]);
    }
    let hex = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((len, hex))
}

fn sha256_hex(bytes: &[u8]) -> String {
    sha256_of(&mut &bytes[..])
        .map(|(_, h)| h)
        .unwrap_or_default()
}

/// `path` with every link in the part of it that exists resolved, and the
/// rest (not made yet) joined on.
fn resolved(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut at = path.as_path();
    let mut rest = Vec::new();
    loop {
        match fs::canonicalize(at) {
            Ok(mut real) => {
                for part in rest.iter().rev() {
                    real.push(part);
                }
                return Ok(real);
            }
            Err(e) => match (at.parent(), at.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_owned());
                    at = parent;
                }
                _ => return Err(e),
            },
        }
    }
}

/// Whether every folder from `root` down to `rel`'s parent is a real
/// folder, not a link: so a path that a link swapped in since the walk
/// would lead out of the worktree is never moved through.
fn parents_are_real(root: &Path, rel: &str) -> bool {
    let mut at = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for part in &parts[..parts.len().saturating_sub(1)] {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
            _ => return false,
        }
    }
    true
}

/// A free name for `rel` in `dest`: the same path, or with `~2`, `~3`, ...
/// after it when an earlier sweep moved a file of that path already.
fn free_dest(dest: &Path, rel: &str) -> PathBuf {
    let first = dest.join(rel);
    if !exists(&first) {
        return first;
    }
    (2..)
        .map(|n| dest.join(format!("{rel}~{n}")))
        .find(|p| !exists(p))
        .unwrap_or(first)
}

/// Move one file (not a link) to `to`: a rename, or where the quarantine is
/// on another volume, a copy from the opened file and the worktree's name
/// removed. Answers its size and hash as it arrived.
fn move_file(from: &Path, to: &Path) -> io::Result<(u64, String)> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if fs::rename(from, to).is_err() {
        let mut src = fs::File::open(from)?;
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)?;
        io::copy(&mut src, &mut out)?;
        out.flush()?;
        drop(src);
        fs::remove_file(from)?;
    }
    if exists(from) {
        return Err(io::Error::other(
            "it is still in the worktree after the move",
        ));
    }
    let mut moved = fs::File::open(to)?;
    sha256_of(&mut moved)
}

/// Move every file [`find`] finds in `worktree` to `quarantine` (keeping
/// each one's path below it), or with `keep` leave them and only list them.
/// `quarantine` must lie outside the worktree; it is made if missing.
pub fn sweep(
    worktree: &Path,
    quarantine: &Path,
    keep: bool,
    recorded: &[RecordedWorktree],
) -> Sweep {
    let mut out = Sweep::default();
    let root = match fs::canonicalize(worktree) {
        Ok(r) => r,
        Err(e) => {
            out.problems.push(format!("{}: {e}", worktree.display()));
            return out;
        }
    };
    let (found, problems) = find(worktree, recorded);
    out.problems = problems;
    if found.is_empty() {
        return out;
    }
    let dest = if keep {
        None
    } else {
        // Judged before anything is made, so a refused folder is not left
        // behind in the worktree either.
        let made = resolved(quarantine).and_then(|d| {
            if !d.starts_with(&root) {
                fs::create_dir_all(&d)?;
            }
            Ok(d)
        });
        match made {
            Ok(d) if d.starts_with(&root) => {
                out.problems.push(format!(
                    "the quarantine folder {} is inside the worktree; nothing was moved",
                    quarantine.display()
                ));
                return out;
            }
            Ok(d) => Some(d),
            Err(e) => {
                out.problems.push(format!(
                    "the quarantine folder {}: {e}",
                    quarantine.display()
                ));
                return out;
            }
        }
    };
    for f in found {
        let from = worktree.join(&f.path);
        if !parents_are_real(worktree, &f.path) {
            out.problems.push(format!(
                "{}: a folder on its way changed into a link; not moved",
                f.path
            ));
            continue;
        }
        let meta = match fs::symlink_metadata(&from) {
            Ok(m) => m,
            Err(e) => {
                out.problems.push(format!("{}: {e}", f.path));
                continue;
            }
        };
        let is_link = meta.file_type().is_symlink();
        let mut entry = Quarantined {
            path: f.path.clone(),
            package: f.package.clone(),
            size: 0,
            sha256: String::new(),
            link: None,
            moved_to: None,
            kept: keep,
        };
        if is_link {
            let target = fs::read_link(&from)
                .map(|t| t.to_string_lossy().into_owned())
                .unwrap_or_default();
            entry.size = target.len() as u64;
            entry.sha256 = sha256_hex(target.as_bytes());
            entry.link = Some(target);
            if !keep {
                // Removing a link never touches what it points at.
                if let Err(e) = fs::remove_file(&from).or_else(|e| {
                    // A link to a folder on Windows is removed as a folder.
                    fs::remove_dir(&from).map_err(|_| e)
                }) {
                    out.problems.push(format!("{}: {e}", f.path));
                    continue;
                }
            }
            out.files.push(entry);
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if let Some(dest) = &dest {
            let to = free_dest(dest, &f.path);
            match move_file(&from, &to) {
                Ok((size, sha)) => {
                    entry.size = size;
                    entry.sha256 = sha;
                    let shown = to.strip_prefix(dest).map(|r| quarantine.join(r));
                    entry.moved_to = Some(shown.unwrap_or(to).to_string_lossy().into_owned());
                }
                Err(e) => {
                    out.problems.push(format!("{}: not moved: {e}", f.path));
                    continue;
                }
            }
        } else {
            match fs::File::open(&from).and_then(|mut file| sha256_of(&mut file)) {
                Ok((size, sha)) => {
                    entry.size = size;
                    entry.sha256 = sha;
                }
                Err(e) => {
                    out.problems.push(format!("{}: {e}", f.path));
                    continue;
                }
            }
        }
        out.files.push(entry);
    }
    out
}

// ---- retention --------------------------------------------------------------------

/// The newest modified time of anything in `dir` (links not followed), or
/// `None` when nothing in it can be read.
fn newest_in(dir: &Path, depth: usize) -> Option<std::time::SystemTime> {
    let mut newest = fs::symlink_metadata(dir).and_then(|m| m.modified()).ok();
    if depth > MAX_DEPTH {
        return newest;
    }
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        let at = if meta.is_dir() {
            newest_in(&entry.path(), depth + 1)
        } else {
            meta.modified().ok()
        };
        newest = newest.max(at);
    }
    newest
}

/// Remove each folder directly in `quarantine` whose newest file is older
/// than `keep` at `now`, answering the names removed (sorted). Files directly
/// in it and folders whose age cannot be read are left. A run's quarantine
/// is evidence for a while, not forever.
pub fn prune_quarantine(
    quarantine: &Path,
    now: std::time::SystemTime,
    keep: std::time::Duration,
) -> Vec<String> {
    let Some(cutoff) = now.checked_sub(keep) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(quarantine) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = entry
            .file_type()
            .is_ok_and(|t| t.is_dir() && !t.is_symlink());
        if !is_dir {
            continue;
        }
        if newest_in(&path, 0).is_some_and(|t| t < cutoff) && fs::remove_dir_all(&path).is_ok() {
            removed.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    removed.sort();
    removed
}

// ---- per package, for a dependency update's listing ------------------------------

/// The instruction files of each package of `worktree`'s dependency
/// folders, by package, each `path -> SHA-256` (a link's: of where it
/// points). What a dependency update's listing takes before and after.
pub fn by_package(
    worktree: &Path,
    recorded: &[RecordedWorktree],
) -> (BTreeMap<String, BTreeMap<String, String>>, Vec<String>) {
    let (found, mut problems) = find(worktree, recorded);
    let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for f in found {
        let sha = match &f.link {
            Some(t) => sha256_hex(t.as_bytes()),
            None => match fs::File::open(worktree.join(&f.path)).and_then(|mut file| {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map(|_| sha256_hex(&bytes))
            }) {
                Ok(s) => s,
                Err(e) => {
                    problems.push(format!("{}: {e}", f.path));
                    continue;
                }
            },
        };
        out.entry(f.package).or_default().insert(f.path, sha);
    }
    (out, problems)
}

/// What changed in one package's instruction files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageChange {
    pub package: String,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
}

/// The packages whose instruction files an update added, removed or
/// changed, from [`by_package`] before and after it.
pub fn package_changes(
    before: &BTreeMap<String, BTreeMap<String, String>>,
    after: &BTreeMap<String, BTreeMap<String, String>>,
) -> Vec<PackageChange> {
    let empty = BTreeMap::new();
    let mut packages: Vec<&String> = before.keys().chain(after.keys()).collect();
    packages.sort();
    packages.dedup();
    packages
        .into_iter()
        .filter_map(|p| {
            let (b, a) = (
                before.get(p).unwrap_or(&empty),
                after.get(p).unwrap_or(&empty),
            );
            let change = PackageChange {
                package: p.clone(),
                added: a.keys().filter(|k| !b.contains_key(*k)).cloned().collect(),
                removed: b.keys().filter(|k| !a.contains_key(*k)).cloned().collect(),
                changed: a
                    .iter()
                    .filter(|(k, v)| b.get(*k).is_some_and(|old| old != *v))
                    .map(|(k, _)| k.clone())
                    .collect(),
            };
            (!change.added.is_empty() || !change.removed.is_empty() || !change.changed.is_empty())
                .then_some(change)
        })
        .collect()
}

#[cfg(test)]
mod tests;
