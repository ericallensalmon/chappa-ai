//! A work item's own project: a folder named after the item's key, inside
//! the folder Settings names for work item projects, added as a project the
//! way any folder is.
//!
//! The key comes from a source (a tracker, a script), so it is text the app
//! does not control. It becomes a folder name only when it is one plain path
//! segment on every system the app runs on: a separator, `..`, a drive
//! colon or a name Windows keeps for a device would put the folder
//! somewhere else, or nowhere, while the person was told it is
//! `<folder>/<KEY>`. A key that is not such a segment is refused with the
//! reason; it is never rewritten into a different name, since the folder
//! would then belong to whichever item happens to map to it.
//!
//! Nothing is written into the folder and nothing runs: the project starts
//! empty, like any folder added without a `chappa.yml`.

use std::path::{Path, PathBuf};

use project_model::projects::{Project, ProjectStore};
use serde::Serialize;
use tauri::State;

use crate::projects::{ProjectInfoDto, Projects};
use crate::settings::SettingsState;

/// Longest key taken as a folder name, in UTF-8 bytes: well inside every
/// file system's limit for one name, with room left for the base folder
/// under Windows' classic path length.
pub const MAX_FOLDER_NAME_BYTES: usize = 100;

/// Characters no folder name may hold on Windows (besides the separators
/// and the colon, refused with their own reason): refusing them everywhere
/// keeps a project folder movable between systems.
const WINDOWS_FORBIDDEN: &[char] = &['<', '>', '"', '|', '?', '*'];

/// Names Windows keeps for devices, matched without case and before any
/// extension (`nul.txt` is the device too).
const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
/// Numbered device names: these followed by a digit 1-9 (or a superscript
/// one, two or three, which Windows treats the same).
const RESERVED_NUMBERED: &[&str] = &["COM", "LPT"];

/// `key` as a folder name: the same text, when it is one safe path segment;
/// otherwise the reason it is not.
pub fn folder_name_for_key(key: &str) -> Result<&str, String> {
    let shown = key.escape_debug();
    let refuse = |why: &str| {
        Err(format!(
            "the key \"{shown}\" cannot be a folder name: {why}"
        ))
    };
    if key.is_empty() {
        return Err("the item has no key to name a folder after".to_owned());
    }
    if key.len() > MAX_FOLDER_NAME_BYTES {
        return refuse(&format!("it is longer than {MAX_FOLDER_NAME_BYTES} bytes"));
    }
    if let Some(c) = key.chars().find(|c| matches!(c, '/' | '\\')) {
        return refuse(&format!("it holds the path separator \"{c}\""));
    }
    if key.contains(':') {
        return refuse("it holds \":\", which names a drive or a stream on Windows");
    }
    if key.chars().any(char::is_control) {
        return refuse("it holds a control character");
    }
    if let Some(c) = key.chars().find(|c| WINDOWS_FORBIDDEN.contains(c)) {
        return refuse(&format!(
            "it holds \"{c}\", which Windows does not allow in a name"
        ));
    }
    if key == "." || key == ".." {
        return refuse("it names a folder itself or its parent");
    }
    if key.starts_with(char::is_whitespace) || key.ends_with(char::is_whitespace) {
        return refuse("it starts or ends with a space, which Windows drops from a name");
    }
    if key.ends_with('.') {
        return refuse("it ends with a dot, which Windows drops from a name");
    }
    if is_reserved_device_name(key) {
        return refuse("Windows keeps that name for a device");
    }
    Ok(key)
}

/// Whether `name` is a Windows device name: the part before the first dot,
/// with trailing spaces dropped, compared without case.
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    if RESERVED.contains(&upper.as_str()) {
        return true;
    }
    RESERVED_NUMBERED.iter().any(|base| {
        upper.strip_prefix(base).is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('1'..='9' | '¹' | '²' | '³'), None)
            )
        })
    })
}

/// What the item's project entry does now.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ItemProjectDto {
    /// No folder for work item projects is set yet: ask for one first.
    Unset,
    /// The entry cannot work for this item; `reason` says why.
    #[serde(rename_all = "camelCase")]
    Refused { reason: String },
    /// A project already has the item's folder: switch to it.
    #[serde(rename_all = "camelCase")]
    Open {
        folder: String,
        project: ProjectInfoDto,
    },
    /// The folder exists and is no project: add it as one.
    #[serde(rename_all = "camelCase")]
    Add { folder: String },
    /// The folder does not exist: create it, then add it.
    #[serde(rename_all = "camelCase")]
    Create { folder: String },
}

/// `<base>/<KEY>`, once the base is a whole path to a folder that exists
/// and the key is one safe segment.
pub fn item_folder(base: &str, key: &str) -> Result<PathBuf, String> {
    let name = folder_name_for_key(key)?;
    let base_path = Path::new(base);
    if !base_path.is_absolute() {
        return Err(format!(
            "the folder for work item projects, \"{}\", is not a full path: choose it again in Settings ▸ Sources",
            base.escape_debug()
        ));
    }
    if !base_path.is_dir() {
        return Err(format!(
            "the folder for work item projects, {}, does not exist: create it, or choose another in Settings ▸ Sources",
            base_path.display()
        ));
    }
    Ok(base_path.join(name))
}

/// What the entry for `key` does, with `base` the setting's value.
pub fn plan(base: &str, key: &str, store: &ProjectStore) -> ItemProjectDto {
    if base.trim().is_empty() {
        return ItemProjectDto::Unset;
    }
    let folder = match item_folder(base.trim(), key) {
        Ok(folder) => folder,
        Err(reason) => return ItemProjectDto::Refused { reason },
    };
    let shown = folder.display().to_string();
    if let Some(project) = store.find_by_path(&folder) {
        return ItemProjectDto::Open {
            folder: shown,
            project: ProjectInfoDto::from(project),
        };
    }
    match std::fs::symlink_metadata(&folder) {
        Ok(meta) if meta.is_dir() => ItemProjectDto::Add { folder: shown },
        Ok(_) => ItemProjectDto::Refused {
            reason: format!("{shown} exists and is not a folder"),
        },
        Err(_) => ItemProjectDto::Create { folder: shown },
    }
}

/// The project for `key`: the one that already has its folder, else the
/// folder (created when missing, one level only) added through the same
/// path as any added folder. Answers the project and whether it is new.
pub fn create_or_open(
    store: &mut ProjectStore,
    base: &str,
    key: &str,
    workspace: Option<&Path>,
) -> Result<(Project, bool), String> {
    if base.trim().is_empty() {
        return Err(
            "no folder for work item projects is set: choose one in Settings ▸ Sources".to_owned(),
        );
    }
    let folder = item_folder(base.trim(), key)?;
    if let Some(project) = store.find_by_path(&folder) {
        return Ok((project.clone(), false));
    }
    match std::fs::symlink_metadata(&folder) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(format!("{} exists and is not a folder", folder.display())),
        // `create_dir`, not `create_dir_all`: only the item's own folder is
        // made; a missing base was refused above, and nothing above it is
        // ever created. Another process making it meanwhile is fine.
        Err(_) => match std::fs::create_dir(&folder) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && folder.is_dir() => {}
            Err(e) => return Err(format!("could not create {}: {e}", folder.display())),
        },
    }
    let path = folder.display().to_string();
    let project = crate::projects::add_to_store(store, &path, Some(key.to_owned()), workspace)?;
    Ok((project, true))
}

/// What the item's project entry would do (the menu shows Create or Open).
#[tauri::command]
pub fn work_item_project(
    projects: State<'_, Projects>,
    settings: State<'_, SettingsState>,
    key: String,
) -> Result<ItemProjectDto, String> {
    let base = settings.snapshot().work_item_folder;
    projects.store_access(|store| plan(&base, &key, store))
}

/// Create (or find) the item's project; the window then switches to it.
#[tauri::command]
pub fn create_work_item_project(
    projects: State<'_, Projects>,
    settings: State<'_, SettingsState>,
    key: String,
) -> Result<ProjectInfoDto, String> {
    let snapshot = settings.snapshot();
    let workspace = crate::workspace_file::linked_path(&snapshot.workspace_file);
    projects
        .store_access(|store| {
            create_or_open(
                store,
                &snapshot.work_item_folder,
                &key,
                workspace.as_deref(),
            )
        })?
        .map(|(project, _)| ProjectInfoDto::from(&project))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(key: &str) -> String {
        folder_name_for_key(key).expect_err(key)
    }

    #[test]
    fn a_plain_key_is_its_own_folder_name() {
        let longest = "x".repeat(MAX_FOLDER_NAME_BYTES);
        for key in [
            "ABC-123", "abc_12", "Ticket 7", "a.b", &longest, "über-1", "COM10", "COM0", "CONSOLE",
            "LPT",
        ] {
            assert_eq!(folder_name_for_key(key), Ok(key), "{key}");
        }
    }

    #[test]
    fn a_key_with_a_path_separator_is_refused_not_rewritten() {
        for key in ["a/b", "a\\b", "/abs", "..\\up", "x/"] {
            assert!(refused(key).contains("path separator"), "{key}");
        }
    }

    #[test]
    fn a_key_naming_a_drive_or_stream_is_refused() {
        for key in ["C:", "c:x", "a:b", "file::$DATA"] {
            assert!(refused(key).contains("\":\""), "{key}");
        }
    }

    #[test]
    fn a_dot_or_dot_dot_key_is_refused() {
        assert!(refused(".").contains("parent"));
        assert!(refused("..").contains("parent"));
    }

    #[test]
    fn a_windows_device_name_is_refused_in_any_case_and_with_an_extension() {
        for key in [
            "CON",
            "con",
            "Prn",
            "aux",
            "NUL",
            "nul.txt",
            "NUL.tar.gz",
            "COM1",
            "com9",
            "LPT3",
            "lpt1.log",
            "COM¹",
            "lpt²",
            "CON .x",
            "conin$",
            "CONOUT$",
        ] {
            assert!(refused(key).contains("device"), "{key}");
        }
    }

    #[test]
    fn a_trailing_dot_or_space_is_refused() {
        assert!(refused("ABC.").contains("dot"));
        assert!(refused("ABC ").contains("space"));
        assert!(refused(" ABC").contains("space"));
        assert!(refused("ABC\u{3000}").contains("space"));
    }

    #[test]
    fn a_control_character_is_refused_and_shown_escaped() {
        for key in ["a\u{0}b", "a\nb", "a\tb", "a\u{7f}", "a\u{85}b"] {
            let e = refused(key);
            assert!(e.contains("control character"), "{key}: {e}");
            assert!(
                !e.chars().any(char::is_control),
                "the reason shows no raw control: {e:?}"
            );
        }
    }

    #[test]
    fn a_character_windows_forbids_is_refused() {
        for key in ["a<b", "a>b", "a\"b", "a|b", "a?b", "a*b"] {
            assert!(refused(key).contains("Windows does not allow"), "{key}");
        }
    }

    #[test]
    fn an_overlong_or_empty_key_is_refused() {
        let long = "x".repeat(MAX_FOLDER_NAME_BYTES + 1);
        assert!(refused(&long).contains("longer than"));
        // The cap counts bytes: 51 two-byte letters are over it.
        assert!(refused(&"é".repeat(51)).contains("longer than"));
        assert!(refused("").contains("no key"));
    }

    fn store_in(dir: &Path) -> ProjectStore {
        ProjectStore::new(dir.join("projects.json"))
    }

    #[test]
    fn an_unset_base_asks_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path());
        assert_eq!(plan("", "ABC-1", &store), ItemProjectDto::Unset);
        assert_eq!(plan("   ", "ABC-1", &store), ItemProjectDto::Unset);
        let mut store = store;
        assert!(create_or_open(&mut store, "", "ABC-1", None).is_err());
    }

    #[test]
    fn a_missing_base_folder_is_refused_and_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = store_in(dir.path());
        let base = dir.path().join("items");
        let base_s = base.display().to_string();
        let e = create_or_open(&mut store, &base_s, "ABC-1", None).unwrap_err();
        assert!(e.contains("does not exist"), "{e}");
        assert!(!base.exists(), "the base folder is never created");
        assert!(matches!(
            plan(&base_s, "ABC-1", &store),
            ItemProjectDto::Refused { .. }
        ));
        assert!(store.list().is_empty());
    }

    #[test]
    fn a_relative_base_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = store_in(dir.path());
        let e = create_or_open(&mut store, "items", "ABC-1", None).unwrap_err();
        assert!(e.contains("not a full path"), "{e}");
    }

    #[test]
    fn a_refused_key_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("items");
        std::fs::create_dir(&base).unwrap();
        let mut store = store_in(dir.path());
        let base_s = base.display().to_string();
        for key in ["../escape", "..", "NUL", "a:b"] {
            assert!(
                create_or_open(&mut store, &base_s, key, None).is_err(),
                "{key}"
            );
            assert!(
                matches!(plan(&base_s, key, &store), ItemProjectDto::Refused { .. }),
                "{key}"
            );
        }
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
        assert!(!dir.path().join("escape").exists());
        assert!(store.list().is_empty());
    }

    #[test]
    fn a_new_item_gets_its_folder_and_a_project_named_after_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("items");
        std::fs::create_dir(&base).unwrap();
        let base_s = base.display().to_string();
        let mut store = store_in(dir.path());
        assert_eq!(
            plan(&base_s, "ABC-1", &store),
            ItemProjectDto::Create {
                folder: base.join("ABC-1").display().to_string()
            }
        );
        let (project, new) = create_or_open(&mut store, &base_s, "ABC-1", None).unwrap();
        assert!(new);
        assert_eq!(project.name, "ABC-1");
        assert_eq!(project.path, base.join("ABC-1"));
        assert!(base.join("ABC-1").is_dir());
        // Nothing is written into it.
        assert_eq!(std::fs::read_dir(base.join("ABC-1")).unwrap().count(), 0);
        assert!(matches!(
            plan(&base_s, "ABC-1", &store),
            ItemProjectDto::Open { project: ProjectInfoDto { id, .. }, .. } if id == project.id
        ));
    }

    #[test]
    fn an_existing_folder_is_added_not_refused() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("items");
        std::fs::create_dir_all(base.join("EMPTY-1")).unwrap();
        std::fs::create_dir_all(base.join("FULL-2")).unwrap();
        std::fs::write(base.join("FULL-2").join("notes.md"), "kept\n").unwrap();
        let base_s = base.display().to_string();
        let mut store = store_in(dir.path());
        for key in ["EMPTY-1", "FULL-2"] {
            assert!(
                matches!(plan(&base_s, key, &store), ItemProjectDto::Add { .. }),
                "{key}"
            );
            let (project, new) = create_or_open(&mut store, &base_s, key, None).unwrap();
            assert!(new);
            assert_eq!(project.name, key);
        }
        assert_eq!(
            std::fs::read_to_string(base.join("FULL-2").join("notes.md")).unwrap(),
            "kept\n"
        );
        assert_eq!(store.list().len(), 2);
    }

    #[test]
    fn a_file_where_the_folder_would_be_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("items");
        std::fs::create_dir(&base).unwrap();
        std::fs::write(base.join("ABC-1"), "a file").unwrap();
        let base_s = base.display().to_string();
        let mut store = store_in(dir.path());
        assert!(matches!(
            plan(&base_s, "ABC-1", &store),
            ItemProjectDto::Refused { .. }
        ));
        assert!(create_or_open(&mut store, &base_s, "ABC-1", None)
            .unwrap_err()
            .contains("not a folder"));
        assert!(store.list().is_empty());
    }

    #[test]
    fn a_folder_that_is_already_a_project_opens_it_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("items");
        std::fs::create_dir_all(base.join("ABC-1")).unwrap();
        let mut store = store_in(dir.path());
        // Added by hand earlier, under another name and spelled another way.
        let spelled = base.join(".").join("ABC-1");
        let earlier = store.add(spelled, "my notes".into(), None).unwrap();
        let base_s = base.display().to_string();
        assert!(matches!(
            plan(&base_s, "ABC-1", &store),
            ItemProjectDto::Open { project: ProjectInfoDto { id, .. }, .. } if id == earlier.id
        ));
        let (project, new) = create_or_open(&mut store, &base_s, "ABC-1", None).unwrap();
        assert!(!new);
        assert_eq!(project.id, earlier.id);
        assert_eq!(project.name, "my notes", "opening never renames");
        assert_eq!(store.list().len(), 1);
    }

    #[test]
    fn a_folder_whose_chappa_yml_is_the_workspace_file_is_refused_like_any_add() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("items");
        let folder = base.join("TEAM-1");
        std::fs::create_dir_all(&folder).unwrap();
        let yml = folder.join(project_model::yml::CHAPPA_YML_NAME);
        std::fs::write(&yml, "processes: {}\n").unwrap();
        let ws = project_model::workspace_file::LinkedFile::locate(
            &std::fs::canonicalize(&yml).unwrap(),
        )
        .unwrap();
        let mut store = store_in(dir.path());
        let e = create_or_open(
            &mut store,
            &base.display().to_string(),
            "TEAM-1",
            Some(&ws.path),
        )
        .unwrap_err();
        assert!(e.starts_with(crate::projects::WORKSPACE_FILE_CLASH), "{e}");
        assert!(store.list().is_empty());
    }

    #[test]
    fn the_wire_shape_names_the_state() {
        let v = serde_json::to_value(ItemProjectDto::Create {
            folder: "/x/A".into(),
        })
        .unwrap();
        assert_eq!(v, serde_json::json!({"state": "create", "folder": "/x/A"}));
        let v = serde_json::to_value(ItemProjectDto::Unset).unwrap();
        assert_eq!(v, serde_json::json!({"state": "unset"}));
    }
}
