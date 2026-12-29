//! The shared workspace definition file.
//!
//! One file per app profile, chosen in Settings ▸ Workspace, holding the
//! commands (and stacks) that belong to no project: they start at launch,
//! feed views as sources, and can sit in a repository so a team shares
//! them. The file has the same shape as a project's `chappa.yml`, limited
//! to `name`, `processes`, `secretScan` and `stacks`; any other top-level
//! key is refused so nobody reads a key here as doing what it does in a
//! project. `secretScan.config` names the gitleaks config the stack runner
//! this file starts scans with (trusted with the file, as a project's is).
//!
//! This module is the file half, pure and testable on its own: where the
//! file is (its canonical path and folder), what it says, the containment
//! rule for the paths it names, and the write-back that drafts every save
//! from the file as it is on disk. The runtime (trust, starts, sources)
//! lives in the app.
//!
//! ## Paths
//! A relative `working_dir` resolves against the file's own folder under
//! the rule project commands follow ([`crate::yml::resolve_contained`]):
//! it must stay inside that folder, also through links. An absolute
//! `working_dir`, or a `restart_when_changed` pattern that is absolute or
//! climbs out with `..`, is refused: the file is shared between machines,
//! and a path outside its folder is a path on someone else's disk.
//!
//! ## Name and stacks
//! The workspace file's own name is [`WORKSPACE_FILE_NAME`]
//! (`chappa.workspace.yml`), which leaves the folder's `chappa.yml` free
//! for a project. The stack runner serves a folder and reads its stacks
//! from that folder's `chappa.stack.yml` (or the `stacks:` of its
//! `chappa.yml`), so a workspace file of any name keeps its stacks in a
//! `chappa.stack.yml` beside it. A `stacks:` key inside the workspace file
//! is read only while the file is still named `chappa.yml`, as it had to be
//! before; any other name with a `stacks:` key is refused with that reason
//! rather than silently serving nothing. Such a file can be moved to its
//! own name ([`LinkedFile::move_to_own_name`]) at the person's request.

use std::path::{Component, Path, PathBuf};

use indexmap::IndexMap;

use crate::yml::{ProcessDef, ProjectYml, CHAPPA_YML_NAME, MAX_YML_BYTES};

pub use stack_core::definition::{STACK_FILE_NAME, WORKSPACE_FILE_NAME};

/// The trust key prefix: a workspace file is trusted as
/// `workspace:<canonical file path>`, never as a project folder.
pub const TRUST_PREFIX: &str = "workspace:";

/// The top-level keys a workspace file may hold.
pub const ALLOWED_KEYS: [&str; 4] = ["name", "processes", "secretScan", "stacks"];

/// The concurrent-change refusal of a save, verbatim what the UI shows.
pub const CHANGED_ON_DISK: &str = "the workspace file changed on disk — re-apply your edit";

/// The backup suffix: the first in-app write keeps a copy of the file as
/// it was, beside it.
pub const BACKUP_SUFFIX: &str = ".chappa-bak";

/// Where a linked workspace file is: its canonical path and the folder its
/// relative paths resolve against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedFile {
    pub path: PathBuf,
    pub folder: PathBuf,
}

impl LinkedFile {
    /// Locate the file the setting names. It must be an absolute path to an
    /// existing regular file; the canonical path (links resolved) is what
    /// the trust is keyed by, so a link pointing somewhere new is a new file.
    pub fn locate(path: &Path) -> Result<LinkedFile, String> {
        if !path.is_absolute() {
            return Err(format!(
                "the workspace file must be named by its full path, got `{}`",
                path.display()
            ));
        }
        let canonical = std::fs::canonicalize(path)
            .map(strip_verbatim)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let meta = std::fs::metadata(&canonical).map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a file", canonical.display()));
        }
        let folder = canonical
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| format!("{} has no folder", canonical.display()))?;
        Ok(LinkedFile {
            path: canonical,
            folder,
        })
    }

    /// The trust key of this file.
    pub fn trust_target(&self) -> String {
        trust_target(&self.path)
    }

    /// The file's name, for messages.
    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// Read and check the file: its definitions and the content hash of the
    /// exact bytes parsed (one read serves both, so they never disagree).
    pub fn load(&self) -> Result<(ProjectYml, String), String> {
        self.load_hashes().map(|(yml, hash, _)| (yml, hash))
    }

    /// [`load`](Self::load) plus the trust hash of the same bytes
    /// ([`crate::yml::trust_file_hash`]): the content hash pins a write,
    /// the trust hash is what trusting the file records.
    pub fn load_hashes(&self) -> Result<(ProjectYml, String, String), String> {
        self.load_with_bytes().map(|(yml, bytes)| {
            (
                yml,
                crate::hash::content_hash(&bytes),
                crate::yml::trust_file_hash(&bytes),
            )
        })
    }

    /// Read and check the file: its definitions and the exact bytes parsed,
    /// for a caller that hashes them and keeps or shows those same bytes.
    pub fn load_with_bytes(&self) -> Result<(ProjectYml, Vec<u8>), String> {
        let meta =
            std::fs::metadata(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        if meta.len() as usize > MAX_YML_BYTES {
            return Err(format!(
                "{} exceeds {MAX_YML_BYTES} bytes",
                self.path.display()
            ));
        }
        let bytes =
            std::fs::read(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|e| format!("{}: {e}", self.path.display()))?;
        let yml = parse(text, &self.file_name())?;
        Ok((yml, bytes))
    }

    /// Whether the file defines stacks (a `stacks:` key).
    pub fn defines_stacks(yml: &ProjectYml) -> bool {
        yml.unknown.contains_key("stacks")
    }

    /// Whether the file still has a project's name (`chappa.yml`) and can
    /// be moved to its own ([`move_to_own_name`](Self::move_to_own_name)).
    pub fn has_project_name(&self) -> bool {
        self.file_name() == CHAPPA_YML_NAME
    }

    /// Move a workspace file named `chappa.yml` to its own name, freeing
    /// `chappa.yml` for a project: its commands (and `name`, `secretScan`)
    /// go to `chappa.workspace.yml` beside it, its `stacks:` to
    /// `chappa.stack.yml`, `point` moves the setting to the new file, and
    /// the old file is removed. Answers the new file.
    ///
    /// Refused, writing nothing, when `chappa.workspace.yml` exists, when
    /// the file has stacks and `chappa.stack.yml` already exists (it would
    /// be overwritten or define stacks twice), when the file does not load,
    /// or when it changed on disk while this ran. The rewrite is the same as
    /// any in-app save of the file (comments are not kept; the one-time
    /// backup beside it keeps the file as it was before the app first wrote
    /// it). Each file is written atomically, the old one is removed only
    /// after the new ones are written, and a failure at any step undoes the
    /// steps before it: the folder is left as it was.
    pub fn move_to_own_name(
        &self,
        point: impl FnOnce(&LinkedFile) -> Result<(), String>,
    ) -> Result<LinkedFile, String> {
        if !self.has_project_name() {
            return Err(format!(
                "{} already has its own name; only a workspace file named {CHAPPA_YML_NAME} is renamed",
                self.path.display()
            ));
        }
        let bytes =
            std::fs::read(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        let (mut yml, loaded_hash) = self.load().map_err(|e| {
            format!("refusing to rename the workspace file while it fails to load: {e}")
        })?;
        if crate::hash::content_hash(&bytes) != loaded_hash {
            return Err(CHANGED_ON_DISK.to_owned());
        }
        let new_path = self.folder.join(WORKSPACE_FILE_NAME);
        if std::fs::symlink_metadata(&new_path).is_ok() {
            return Err(format!(
                "{} already exists; move or remove it first",
                new_path.display()
            ));
        }
        let stack_path = self.folder.join(STACK_FILE_NAME);
        let stacks = yml.unknown.shift_remove("stacks");
        if stacks.is_some() && std::fs::symlink_metadata(&stack_path).is_ok() {
            let defines = std::fs::read_to_string(&stack_path)
                .ok()
                .and_then(|t| stack_core::yaml::from_str::<stack_core::yaml::Value>(&t).ok())
                .is_some_and(|v| v.get("stacks").is_some());
            return Err(if defines {
                format!(
                    "{} already defines stacks; merge the workspace file's `stacks:` into it by hand, then rename",
                    stack_path.display()
                )
            } else {
                format!(
                    "{} already exists; move or remove it first",
                    stack_path.display()
                )
            });
        }
        let ws_text = yml.to_yaml_string().map_err(|e| e.to_string())?;
        let stack_text = match &stacks {
            Some(value) => {
                let mut doc = stack_core::yaml::Mapping::new();
                doc.insert("stacks".into(), value.clone());
                Some(stack_core::yaml::to_string(&doc).map_err(|e| e.to_string())?)
            }
            None => None,
        };
        // What is written must load as what it is about to be.
        parse(&ws_text, WORKSPACE_FILE_NAME)?;
        self.ensure_backup()?;
        if crate::hash::file_content_hash(&self.path).as_deref() != Some(loaded_hash.as_str()) {
            return Err(CHANGED_ON_DISK.to_owned());
        }
        let undo = |written: &[&Path]| {
            for p in written {
                let _ = std::fs::remove_file(p);
            }
        };
        crate::atomic::write_text_atomic(&new_path, &ws_text, "chappa-tmp")
            .map_err(|e| format!("cannot write {}: {e}", new_path.display()))?;
        let mut written: Vec<&Path> = vec![&new_path];
        if let Some(text) = &stack_text {
            if let Err(e) = crate::atomic::write_text_atomic(&stack_path, text, "chappa-tmp") {
                undo(&written);
                return Err(format!("cannot write {}: {e}", stack_path.display()));
            }
            written.push(&stack_path);
        }
        let moved = match LinkedFile::locate(&new_path) {
            Ok(f) => f,
            Err(e) => {
                undo(&written);
                return Err(e);
            }
        };
        if let Err(e) = std::fs::remove_file(&self.path) {
            undo(&written);
            return Err(format!("cannot remove {}: {e}", self.path.display()));
        }
        if let Err(e) = point(&moved) {
            // Put the old file back as it was, byte for byte, before the
            // new ones go: the setting still names it.
            if let Err(restore) = crate::atomic::write_text_atomic(
                &self.path,
                &String::from_utf8_lossy(&bytes),
                "chappa-tmp",
            ) {
                return Err(format!(
                    "{e}; the old file could not be put back ({restore}); the new files are kept"
                ));
            }
            undo(&written);
            return Err(e);
        }
        Ok(moved)
    }

    /// The working folder of `def`: its contained `working_dir`, or the
    /// file's folder. Re-checked at every spawn, so a hand-edited file
    /// cannot slip a path through.
    pub fn working_dir(&self, def: &ProcessDef) -> Result<PathBuf, String> {
        validate_def(&self.folder, def)?;
        Ok(match &def.working_dir {
            Some(dir) => crate::yml::resolve_contained(&self.folder, dir)?,
            None => self.folder.clone(),
        })
    }

    /// Run one mutation against the file's command definitions.
    ///
    /// The draft is the file as it is on disk right now, never a copy the
    /// app keeps: a command added to the file outside the app stays, and an
    /// edit of another command never writes an older set back over it.
    /// `base` pins the content the caller judged (its trust covers exactly
    /// that content hash): when the file is no longer that content the save
    /// refuses with [`CHANGED_ON_DISK`] and writes nothing. Every
    /// definition is validated, a one-time backup is kept beside the file,
    /// and the file is re-hashed immediately before the atomic write.
    ///
    /// Answers the definitions as written and the trust hash of the bytes
    /// written ([`crate::yml::trust_file_hash`]).
    pub fn mutate(
        &self,
        base: Option<&str>,
        edit: impl FnOnce(&mut IndexMap<String, ProcessDef>) -> Result<(), String>,
    ) -> Result<(IndexMap<String, ProcessDef>, String), String> {
        let (mut yml, loaded_hash) = self.load().map_err(|e| {
            format!("refusing to write the workspace file while it fails to load: {e}")
        })?;
        if base.is_some_and(|b| b != loaded_hash) {
            return Err(CHANGED_ON_DISK.to_owned());
        }
        edit(&mut yml.processes)?;
        for (name, def) in &yml.processes {
            validate_def(&self.folder, def).map_err(|e| format!("`{name}`: {e}"))?;
        }
        let text = yml.to_yaml_string().map_err(|e| e.to_string())?;
        self.ensure_backup()?;
        if crate::hash::file_content_hash(&self.path).as_deref() != Some(loaded_hash.as_str()) {
            return Err(CHANGED_ON_DISK.to_owned());
        }
        crate::atomic::write_text_atomic(&self.path, &text, "chappa-tmp")
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))?;
        Ok((yml.processes, crate::yml::trust_file_hash(text.as_bytes())))
    }

    /// Copy the file to `<file>.chappa-bak` unless that copy exists (it is
    /// never overwritten: it keeps the file as it was before the app first
    /// wrote it).
    fn ensure_backup(&self) -> Result<(), String> {
        let mut name = self.path.as_os_str().to_os_string();
        name.push(BACKUP_SUFFIX);
        let backup = PathBuf::from(name);
        let bytes =
            std::fs::read(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(mut f) => {
                use std::io::Write as _;
                f.write_all(&bytes)
                    .map_err(|e| format!("cannot write {}: {e}", backup.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(e) => Err(format!("cannot write {}: {e}", backup.display())),
        }
    }
}

/// The trust key of the workspace file at canonical `path`.
pub fn trust_target(path: &Path) -> String {
    format!("{TRUST_PREFIX}{}", path.display())
}

/// Parse a workspace file's text (`file_name` names it in messages and
/// decides whether it may define stacks).
pub fn parse(text: &str, file_name: &str) -> Result<ProjectYml, String> {
    let yml = ProjectYml::parse(text).map_err(|e| e.replacen(CHAPPA_YML_NAME, file_name, 1))?;
    if let Some(key) = refused_key(&yml) {
        return Err(format!(
            "{file_name}: a workspace file holds only {}; `{key}` is not allowed here",
            ALLOWED_KEYS.join(", ")
        ));
    }
    if LinkedFile::defines_stacks(&yml) && file_name != CHAPPA_YML_NAME {
        return Err(format!(
            "{file_name} defines `stacks:`, but a workspace file keeps its stacks in {STACK_FILE_NAME} beside it; move the `stacks:` key into {STACK_FILE_NAME}"
        ));
    }
    Ok(yml)
}

/// The first top-level key of `yml` a workspace file may not hold, if any:
/// the project-only keys the parser models, then any key it does not know.
pub fn refused_key(yml: &ProjectYml) -> Option<String> {
    if yml.icon.is_some() {
        return Some("icon".into());
    }
    if yml.icon_initials.is_some() {
        return Some("icon_initials".into());
    }
    yml.unknown
        .keys()
        .find(|k| !ALLOWED_KEYS.contains(&k.as_str()))
        .cloned()
}

/// Validate one workspace-file command against the file's folder: a
/// non-blank command, non-blank env names, a relative `working_dir` that
/// stays inside the folder (absolute refused), and `restart_when_changed`
/// patterns that stay inside it too.
pub fn validate_def(folder: &Path, def: &ProcessDef) -> Result<(), String> {
    if def.command.is_blank() {
        return Err("command must not be blank".to_owned());
    }
    if let Some(key) = def.env.keys().find(|k| k.trim().is_empty()) {
        return Err(format!(
            "env variable name must not be blank (value `{}`)",
            def.env[key]
        ));
    }
    crate::yml::check_stop_grace(None, def.stop_grace)?;
    if let Some(dir) = &def.working_dir {
        if is_absolute_anywhere(dir) {
            return Err(format!(
                "working_dir `{}` is absolute; a workspace file names folders relative to its own folder",
                dir.display()
            ));
        }
        crate::yml::resolve_contained(folder, dir).map_err(|_| {
            format!(
                "working_dir `{}` resolves outside the workspace file's folder `{}`",
                dir.display(),
                folder.display()
            )
        })?;
    }
    for pattern in &def.restart_when_changed {
        let p = Path::new(pattern);
        if is_absolute_anywhere(p) || p.components().any(|c| c == Component::ParentDir) {
            return Err(format!(
                "restart_when_changed pattern `{pattern}` leaves the workspace file's folder"
            ));
        }
    }
    Ok(())
}

/// Absolute on this machine or written as an absolute path of another
/// platform (`/x` read on Windows, `C:\x` or `\\host\x` read elsewhere): a
/// shared file must not name either.
fn is_absolute_anywhere(path: &Path) -> bool {
    if path.is_absolute() || path.has_root() {
        return true;
    }
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    text.starts_with('/')
        || text.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// `canonicalize` on Windows answers a `\\?\` path; strip it so the path
/// compares and displays like the ones the rest of the app uses.
#[allow(unused_mut)]
fn strip_verbatim(mut path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.as_os_str().to_string_lossy().into_owned();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            path = PathBuf::from(format!(r"\\{rest}"));
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            path = PathBuf::from(rest.to_owned());
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linked(dir: &Path, name: &str, text: &str) -> LinkedFile {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        LinkedFile::locate(&path).unwrap()
    }

    fn def(command: &str, dir: Option<&str>) -> ProcessDef {
        ProcessDef {
            command: command.into(),
            working_dir: dir.map(PathBuf::from),
            ..Default::default()
        }
    }

    #[test]
    fn a_workspace_file_holds_only_name_processes_secret_scan_and_stacks() {
        assert!(parse(
            "name: team\nprocesses:\n  a:\n    command: echo a\n",
            "team.yml"
        )
        .is_ok());
        for (bad, key) in [
            ("icon: x.png\n", "icon"),
            ("extra: 1\n", "extra"),
            ("icon_initials: AB\n", "icon_initials"),
        ] {
            let e = parse(bad, "team.yml").unwrap_err();
            assert!(e.contains("not allowed"), "{bad}: {e}");
            assert!(e.contains(&format!("`{key}`")), "{bad}: {e}");
        }
        // The scan config of the stack runner the file starts is the
        // workspace's own to name.
        let yml = parse("secretScan:\n  config: tools/gitleaks.toml\n", "team.yml").unwrap();
        assert_eq!(
            yml.secret_scan.and_then(|s| s.config).as_deref(),
            Some("tools/gitleaks.toml")
        );
    }

    #[test]
    fn stacks_inside_a_workspace_file_are_read_only_while_it_is_named_chappa_yml() {
        let text = "stacks:\n  app:\n    components: {}\n";
        for name in ["team.yml", WORKSPACE_FILE_NAME] {
            let e = parse(text, name).unwrap_err();
            assert!(e.contains(STACK_FILE_NAME), "{e}");
        }
        assert!(parse(text, CHAPPA_YML_NAME).is_ok());
        // Without the key, any name loads (its stacks live beside it).
        assert!(parse("processes: {}\n", WORKSPACE_FILE_NAME).is_ok());
    }

    const OLD: &str = "name: team\nprocesses:\n  stack:\n    command: chappa-stack serve\n    source: {}\nsecretScan:\n  config: tools/gitleaks.toml\nstacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, up.js]\n";

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.ends_with(BACKUP_SUFFIX))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_workspace_file_named_chappa_yml_moves_to_its_own_name_and_its_stacks_beside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let file = linked(tmp.path(), CHAPPA_YML_NAME, OLD);
        assert!(file.has_project_name());
        let mut pointed = None;
        let moved = file
            .move_to_own_name(|f| {
                pointed = Some(f.path.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(pointed.as_ref(), Some(&moved.path));
        assert_eq!(moved.file_name(), WORKSPACE_FILE_NAME);
        assert!(!moved.has_project_name());
        assert_eq!(
            names_in(&file.folder),
            [STACK_FILE_NAME, WORKSPACE_FILE_NAME]
        );
        // The new file loads under its own name with everything but stacks.
        let (yml, _) = moved.load().unwrap();
        assert_eq!(yml.name.as_deref(), Some("team"));
        assert!(yml.processes.contains_key("stack"));
        assert!(!LinkedFile::defines_stacks(&yml));
        assert_eq!(
            yml.secret_scan.and_then(|s| s.config).as_deref(),
            Some("tools/gitleaks.toml")
        );
        // The stacks are the stack file's, as the runner reads them.
        let (at, doc) = stack_core::definition::StacksDocument::load_from_project(&file.folder)
            .unwrap()
            .unwrap();
        assert!(at.ends_with(STACK_FILE_NAME));
        assert_eq!(
            doc.stacks["app"].components.keys().collect::<Vec<_>>(),
            ["web"]
        );
        // The old content is kept in the backup.
        let backup = file
            .folder
            .join(format!("{CHAPPA_YML_NAME}{BACKUP_SUFFIX}"));
        assert_eq!(std::fs::read_to_string(backup).unwrap(), OLD);
        // A file already under its own name is not renamed again.
        assert!(moved.move_to_own_name(|_| Ok(())).is_err());
    }

    #[test]
    fn the_rename_refuses_when_the_stack_file_defines_stacks_or_the_new_file_exists() {
        for (existing, text, needle) in [
            (
                STACK_FILE_NAME,
                "stacks:\n  other: {}\n",
                "already defines stacks",
            ),
            (STACK_FILE_NAME, "# empty\n", "already exists"),
            (WORKSPACE_FILE_NAME, "processes: {}\n", "already exists"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let file = linked(tmp.path(), CHAPPA_YML_NAME, OLD);
            std::fs::write(file.folder.join(existing), text).unwrap();
            let before = names_in(&file.folder);
            let mut pointed = false;
            let e = file
                .move_to_own_name(|_| {
                    pointed = true;
                    Ok(())
                })
                .unwrap_err();
            assert!(e.contains(needle), "{existing}: {e}");
            assert!(!pointed);
            assert_eq!(names_in(&file.folder), before, "{existing}");
            assert_eq!(std::fs::read_to_string(&file.path).unwrap(), OLD);
            assert_eq!(
                std::fs::read_to_string(file.folder.join(existing)).unwrap(),
                text
            );
        }
        // A workspace file without stacks renames beside an existing stack
        // file, which it leaves alone.
        let tmp = tempfile::tempdir().unwrap();
        let file = linked(tmp.path(), CHAPPA_YML_NAME, "processes: {}\n");
        std::fs::write(file.folder.join(STACK_FILE_NAME), "stacks: {}\n").unwrap();
        file.move_to_own_name(|_| Ok(())).unwrap();
        assert_eq!(
            std::fs::read_to_string(file.folder.join(STACK_FILE_NAME)).unwrap(),
            "stacks: {}\n"
        );
    }

    #[test]
    fn a_rename_whose_setting_cannot_move_leaves_the_folder_as_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        let file = linked(tmp.path(), CHAPPA_YML_NAME, OLD);
        let e = file
            .move_to_own_name(|_| Err("settings are read-only".into()))
            .unwrap_err();
        assert!(e.contains("read-only"), "{e}");
        assert_eq!(names_in(&file.folder), [CHAPPA_YML_NAME]);
        assert_eq!(std::fs::read_to_string(&file.path).unwrap(), OLD);
    }

    #[test]
    fn workspace_file_paths_must_stay_inside_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("ws");
        std::fs::create_dir_all(folder.join("tools")).unwrap();
        let folder = std::fs::canonicalize(&folder).map(strip_verbatim).unwrap();
        assert!(validate_def(&folder, &def("echo", None)).is_ok());
        assert!(validate_def(&folder, &def("echo", Some("tools"))).is_ok());
        assert!(validate_def(&folder, &def("echo", Some("not-yet/made"))).is_ok());
        // Absolute, on this platform and written for another one.
        let abs = folder.join("tools").display().to_string();
        assert!(validate_def(&folder, &def("echo", Some(&abs))).is_err());
        assert!(validate_def(&folder, &def("echo", Some("/opt/x"))).is_err());
        assert!(validate_def(&folder, &def("echo", Some("C:\\x"))).is_err());
        // Escapes.
        let e = validate_def(&folder, &def("echo", Some("../elsewhere"))).unwrap_err();
        assert!(e.contains("outside"), "{e}");
        assert!(validate_def(&folder, &def("echo", Some("tools/../../x"))).is_err());
        // Watch patterns too.
        let mut watch = def("echo", None);
        watch.restart_when_changed = vec!["src/**".into()];
        assert!(validate_def(&folder, &watch).is_ok());
        watch.restart_when_changed = vec!["../other/**".into()];
        assert!(validate_def(&folder, &watch).is_err());
        watch.restart_when_changed = vec!["/etc/*".into()];
        assert!(validate_def(&folder, &watch).is_err());
        // The spawn-time resolution refuses what validation refuses.
        let file = linked(&folder, "team.yml", "processes: {}\n");
        assert!(file.working_dir(&def("echo", Some("../x"))).is_err());
        assert_eq!(file.working_dir(&def("echo", None)).unwrap(), folder);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_file_paths_through_a_link_out_of_the_folder_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("ws");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, folder.join("out")).unwrap();
        let folder = std::fs::canonicalize(&folder).unwrap();
        let e = validate_def(&folder, &def("echo", Some("out"))).unwrap_err();
        assert!(e.contains("outside"), "{e}");
        assert!(validate_def(&folder, &def("echo", Some("out/deeper"))).is_err());
    }

    #[test]
    fn the_trust_target_is_the_canonical_file_path() {
        let tmp = tempfile::tempdir().unwrap();
        let file = linked(tmp.path(), "team.yml", "processes: {}\n");
        let again = LinkedFile::locate(&tmp.path().join(".").join("team.yml")).unwrap();
        assert_eq!(file, again);
        assert!(file.trust_target().starts_with(TRUST_PREFIX));
        assert!(LinkedFile::locate(Path::new("relative/team.yml")).is_err());
        assert!(
            LinkedFile::locate(tmp.path()).is_err(),
            "a folder is not a file"
        );
    }

    #[test]
    fn an_in_app_edit_of_a_workspace_file_command_never_drops_an_external_edit() {
        let tmp = tempfile::tempdir().unwrap();
        let file = linked(
            tmp.path(),
            "team.yml",
            "name: team\nprocesses:\n  a:\n    command: echo a\n",
        );
        let (_, judged) = file.load().unwrap();
        // Someone edits the file outside the app.
        std::fs::write(
            &file.path,
            "name: team\nprocesses:\n  a:\n    command: echo a\n  b:\n    command: echo b\n",
        )
        .unwrap();
        // A save pinned to the content judged before refuses and writes
        // nothing.
        let e = file
            .mutate(Some(&judged), |defs| {
                crate::native::edit_process(defs, "a", "a", def("echo A", None))
            })
            .unwrap_err();
        assert_eq!(e, CHANGED_ON_DISK);
        assert!(std::fs::read_to_string(&file.path)
            .unwrap()
            .contains("echo b"));
        // An unpinned save drafts from the disk: the external command stays.
        let (defs, written) = file
            .mutate(None, |defs| {
                crate::native::edit_process(defs, "a", "a", def("echo A", None))
            })
            .unwrap();
        assert_eq!(defs.keys().collect::<Vec<_>>(), ["a", "b"]);
        let (yml, now) = file.load().unwrap();
        assert_eq!(now, written);
        assert_eq!(yml.processes["a"].command, "echo A");
        assert_eq!(yml.name.as_deref(), Some("team"));
        // The first write kept the file as it was.
        let backup = tmp.path().join(format!("team.yml{BACKUP_SUFFIX}"));
        assert!(std::fs::read_to_string(backup).unwrap().contains("echo b"));
    }

    #[test]
    fn a_save_that_would_store_an_escaping_path_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let file = linked(
            tmp.path(),
            "team.yml",
            "processes:\n  a:\n    command: echo a\n",
        );
        let before = std::fs::read_to_string(&file.path).unwrap();
        assert!(file
            .mutate(None, |defs| crate::native::add_process(
                defs,
                "b",
                def("echo b", Some("../x"))
            ))
            .is_err());
        assert_eq!(std::fs::read_to_string(&file.path).unwrap(), before);
    }

    #[test]
    fn stacks_and_name_survive_a_save() {
        let tmp = tempfile::tempdir().unwrap();
        let text = "name: team\nprocesses:\n  a:\n    command: echo a\nsecretScan:\n  config: tools/gitleaks.toml\nstacks:\n  app:\n    components: {}\n";
        let file = linked(tmp.path(), CHAPPA_YML_NAME, text);
        file.mutate(None, |defs| crate::native::remove_process(defs, "a"))
            .unwrap();
        let (yml, _) = file.load().unwrap();
        assert!(LinkedFile::defines_stacks(&yml));
        assert!(yml.processes.is_empty());
        assert_eq!(
            yml.secret_scan.and_then(|s| s.config).as_deref(),
            Some("tools/gitleaks.toml")
        );
    }
}
