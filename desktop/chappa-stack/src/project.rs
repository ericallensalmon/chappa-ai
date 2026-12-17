//! The project a source serves: its folder, which stack and slot, and the
//! definition read fresh from disk.
//!
//! The definition is re-read on every request and by every job, so an edit
//! to `chappa.yml` (or `chappa.stack.yml`) shows up on the next poll with
//! no restart. Which file holds it is stack-core's rule: `stacks:` in
//! `chappa.yml`, or a `chappa.stack.yml` beside it, never both.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use indexmap::IndexMap;
use stack_core::definition::{
    validate, Diagnostic, Severity, StackDef, StacksDocument, ValidationContext,
};
use stack_core::gate_store::GateProject;
use stack_core::git::KnownRepos;
use stack_core::intent::{instance_id, ActiveRecord};
use stack_core::provenance::{GitError, GitFacts};
use stack_core::runner::{SharedCheckoutGuard, StackRunner, Tools};
use stack_core::workspace::{load_allow_file, ItemRecord, ALLOW_FILE};

use crate::commands::ProjectCommands;
use crate::world::{Shared, World};

/// What the server was started for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConfig {
    pub dir: PathBuf,
    /// The stack to serve; `None` = the project's only (or first) stack.
    pub stack: Option<String>,
    pub slot: u32,
    /// The prebuilt channel an `up` resolves `{channel}` with when the
    /// instance has none recorded yet.
    pub channel: String,
}

/// The channel used when nothing else names one.
pub const DEFAULT_CHANNEL: &str = "main";

impl ProjectConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            stack: None,
            slot: 0,
            channel: DEFAULT_CHANNEL.to_string(),
        }
    }
}

/// The definition as loaded now.
pub struct Loaded {
    pub dir: PathBuf,
    pub stack_name: String,
    pub stack: StackDef,
    /// The file the definition came from.
    pub file: PathBuf,
    /// Validation findings, warnings included.
    pub diagnostics: Vec<Diagnostic>,
    pub commands: ProjectCommands,
    pub slot: u32,
    /// The work item bound to this slot and its worktrees.
    pub binding: Binding,
    /// [`stack_core::trust::DefinitionTrust::hash`] of what was read (the
    /// definition and the bytes of the files it runs on its own): what
    /// the source compares with the hash the person trusted before it runs
    /// anything. `None` when it could not be computed.
    pub definition_hash: Option<String>,
    /// The runners' git facts, checked (see [`CheckedGit`]); made on first
    /// use from the world the first runner is made with.
    checked_git: OnceLock<CheckedGit>,
}

/// [`GitFacts`] that ask git only about folders whose git folder is the
/// project's, a clone's, or a worktree's of a clone
/// ([`KnownRepos::pin`]), with git pinned to the git folder the check
/// found. A runner asks about the bound item's
/// worktrees, whose `.git` files anything working in them can rewrite.
pub struct CheckedGit {
    inner: Shared<dyn GitFacts + Send + Sync>,
    known: KnownRepos,
}

impl CheckedGit {
    /// The facts for `repo`, pinned to the git folder the check found
    /// there, so git does not look for another one after the check.
    fn at<T>(
        &self,
        repo: &Path,
        ask: impl FnOnce(&dyn GitFacts) -> Result<T, GitError>,
    ) -> Result<T, GitError> {
        let pin = self.known.pin(repo).map_err(GitError::Refused)?;
        match self.inner.pinned(&pin) {
            Some(pinned) => ask(&*pinned),
            None => ask(&*self.inner),
        }
    }
}

impl GitFacts for CheckedGit {
    fn head_commit(&self, repo: &Path) -> Result<String, GitError> {
        self.at(repo, |g| g.head_commit(repo))
    }
    fn current_branch(&self, repo: &Path) -> Result<Option<String>, GitError> {
        self.at(repo, |g| g.current_branch(repo))
    }
    fn count_between(&self, repo: &Path, from: &str, to: &str) -> Result<u32, GitError> {
        self.at(repo, |g| g.count_between(repo, from, to))
    }
    fn dirty_hash(&self, repo: &Path) -> Result<Option<String>, GitError> {
        self.at(repo, |g| g.dirty_hash(repo))
    }
    fn commit_exists(&self, repo: &Path, sha: &str) -> Result<bool, GitError> {
        self.at(repo, |g| g.commit_exists(repo, sha))
    }
}

/// The item a slot is bound to (the active-item record) and its worktree
/// per clone: what every runner of the slot builds and runs from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Binding {
    /// The item's folder name.
    pub item: Option<String>,
    pub worktrees: IndexMap<String, PathBuf>,
    /// The branch the item's record names per clone (what scripts get as
    /// `{branch:<repo>}`).
    pub branches: IndexMap<String, String>,
    /// The binding was read from the work-folder file an older version
    /// kept, which anything working in the project can write: it is shown
    /// as such, and the safety blocks cover the whole project rather than
    /// only the folders it names.
    pub from_work_folder: bool,
    /// Who recorded the binding without an up from it (`bind`), until an
    /// activation or an up runs: what runs may still be built from what
    /// the slot ran before.
    pub without_up_by: Option<String>,
}

impl Binding {
    /// The binding of `item` (a folder under the work folder): its record's
    /// repos. A missing or unreadable record binds the item with no
    /// worktrees, so nothing builds from a shared clone in its name. A
    /// review workspace (`review:<name>`) binds its one worktree.
    pub fn of_item(work_dir: &Path, item: &str) -> Binding {
        if crate::reviews::is_review_binding(item) {
            return Binding {
                item: Some(item.to_string()),
                worktrees: crate::reviews::worktrees_of(work_dir, item),
                branches: IndexMap::new(),
                from_work_folder: false,
                without_up_by: None,
            };
        }
        let dir = ItemRecord::dir(work_dir, item);
        let (worktrees, branches) = match ItemRecord::load(&dir) {
            Ok(Some(rec)) => (
                rec.repos
                    .keys()
                    .filter_map(|r| rec.worktree(&dir, r).map(|w| (r.clone(), w)))
                    .collect(),
                rec.repos
                    .iter()
                    .map(|(r, repo)| (r.clone(), repo.branch.clone()))
                    .collect(),
            ),
            _ => (IndexMap::new(), IndexMap::new()),
        };
        Binding {
            item: Some(item.to_string()),
            worktrees,
            branches,
            from_work_folder: false,
            without_up_by: None,
        }
    }
}

impl Loaded {
    pub fn load(dir: &Path, stack: Option<&str>, slot: u32) -> Result<Loaded, String> {
        let (file, mut doc) = StacksDocument::load_from_project(dir)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                format!(
                    "{} defines no stack (`stacks:` in chappa.yml or chappa.stack.yml)",
                    dir.display()
                )
            })?;
        let gitignore = std::fs::read_to_string(dir.join(".gitignore")).ok();
        let all = validate(
            &doc,
            &ValidationContext {
                gitignore: gitignore.as_deref(),
            },
        );
        let name = match stack {
            Some(s) => s.to_string(),
            None => doc
                .stacks
                .keys()
                .next()
                .cloned()
                .ok_or_else(|| format!("{} has an empty `stacks:`", file.display()))?,
        };
        let def = doc
            .stacks
            .shift_remove(&name)
            .ok_or_else(|| format!("no stack `{name}` in {}", file.display()))?;
        let prefix = format!("stacks.{name}");
        let diagnostics = all
            .into_iter()
            .filter(|d| d.path == prefix || d.path.starts_with(&format!("{prefix}.")))
            .collect();
        if slot >= def.slots.count.max(1) {
            return Err(format!(
                "stack `{name}` has {} slot(s); slot {slot} does not exist",
                def.slots.count.max(1)
            ));
        }
        let commands = ProjectCommands::load(dir)?;
        let definition_hash = stack_core::trust::definition_trust(dir)
            .ok()
            .flatten()
            .map(|t| t.hash);
        let mut loaded = Loaded {
            dir: dir.to_path_buf(),
            stack_name: name,
            stack: def,
            file,
            diagnostics,
            commands,
            slot,
            binding: Binding::default(),
            definition_hash,
            checked_git: OnceLock::new(),
        };
        // The work folder holds workspaces, logs and other build material:
        // it is made git-ignored whenever the definition is read.
        let _ = stack_core::workdir::ensure(&loaded.work_dir());
        let (active, legacy) = loaded
            .gate()
            .and_then(|g| {
                ActiveRecord::load_or_legacy(&g, &loaded.work_dir()).map_err(|e| e.to_string())
            })
            .map(|(a, legacy)| (a.get(slot).cloned(), legacy))
            .unwrap_or((None, false));
        loaded.bind_item(active.as_ref().map(|s| s.item.as_str()));
        loaded.binding.from_work_folder = legacy && active.is_some();
        // A work-folder file of an older version is not believed about who
        // bound it either.
        if !legacy {
            loaded.binding.without_up_by = active.and_then(|s| s.without_up_by);
        }
        Ok(loaded)
    }

    /// The project's gate records (see [`stack_core::gate_store`]).
    pub fn gate(&self) -> Result<GateProject, String> {
        stack_core::gate_store::for_dir(&self.dir).map_err(|e| e.to_string())
    }

    /// Bind (or unbind) this slot's runners to `item`, whatever the
    /// active-item record says: an activation job builds from the item it
    /// is activating before the record says so.
    pub fn bind_item(&mut self, item: Option<&str>) {
        self.binding = match item {
            Some(i) => Binding::of_item(&self.work_dir(), i),
            None => Binding::default(),
        };
    }

    /// The shared-checkout guard: the allow file in the stack project.
    pub fn guard(&self) -> SharedCheckoutGuard {
        SharedCheckoutGuard {
            allowed: load_allow_file(&self.dir),
            file: self.dir.join(ALLOW_FILE),
        }
    }

    pub fn runner<'a>(&'a self, world: &'a World, now_utc: &str) -> StackRunner<'a> {
        self.plain_runner(world, now_utc)
            .with_binding(self.binding.worktrees.clone(), Some(self.guard()))
            .with_item(self.binding.item.clone(), self.binding.branches.clone())
    }

    /// Where git may run for this stack: the project, its clones, and
    /// worktrees of those clones.
    pub fn known_repos(&self) -> KnownRepos {
        let clones: Vec<PathBuf> = self
            .stack
            .repos()
            .values()
            .map(|r| self.stack.repo_dir(&self.dir, &r.path))
            .collect();
        KnownRepos::new(&self.dir, &clones)
    }

    /// The runners' git facts: `world`'s, asked only about known folders.
    pub fn checked_git(&self, world: &World) -> &CheckedGit {
        self.checked_git.get_or_init(|| CheckedGit {
            inner: world.git.clone(),
            known: self.known_repos(),
        })
    }

    /// A runner with no binding and no guard.
    pub fn plain_runner<'a>(&'a self, world: &'a World, now_utc: &str) -> StackRunner<'a> {
        StackRunner::new(
            &self.stack_name,
            &self.stack,
            &self.dir,
            Tools {
                cli: &*world.cli,
                git: self.checked_git(world),
                commands: &self.commands,
                gateways: &*world.gateways,
            },
            now_utc,
        )
    }

    pub fn work_dir(&self) -> PathBuf {
        if self.stack.work_dir.is_absolute() {
            self.stack.work_dir.clone()
        } else {
            self.dir.join(&self.stack.work_dir)
        }
    }

    pub fn instance_id(&self) -> String {
        instance_id(&self.stack_name, self.slot)
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
    }
}
