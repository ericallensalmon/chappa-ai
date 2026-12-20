//! The folder an agent starts in, when it is not inside a project.
//!
//! An agent reads (and, with many tools, is asked to trust) the folder it
//! starts in. Started in the home folder, or at the root of a drive or the
//! filesystem, that is the person's whole profile: keys, browser profiles,
//! the app's own data. So:
//!
//! - **A workspace agent** (one the person starts with no project) starts
//!   in the folder the person chose for it, or, when none was named, in a
//!   scratch folder of its own ([`ensure_scratch`]), never in home by
//!   default. From the app's own window the person may name any existing
//!   folder for it outside the app's own folders ([`person_folder`]); a
//!   caller of the control surface, person token included, keeps the rule
//!   that a named folder lies inside an open project (the token is readable
//!   by anything running as the person).
//! - **Any agent** whose folder would be the home folder, a root, or a
//!   folder holding the home folder or one of the app's own folders (the
//!   users folder, say) is refused ([`exposed_refusal`]) unless the person
//!   confirmed exactly that in the app's own dialog. The control surface and agents cannot
//!   confirm: a spawn there that would start in home or a root is refused
//!   with the reason, and is free to name a narrower folder.
//!
//! Container agents are exempt: their folder is the container's, and the
//! host folder only says where the client runs.

use std::path::{Component, Path, PathBuf};

use crate::roots::{display, resolve_best_effort, same_or_inside, CASE_INSENSITIVE};

/// Where every home-folder or root refusal starts, so the app can offer
/// its dialog (Choose folder / Start anyway / Cancel) for exactly these.
pub const EXPOSED_LEAD: &str = "refused: this agent would start in ";

/// What makes a folder too wide to start an agent in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exposed {
    /// The person's home folder itself.
    Home,
    /// The root of a drive, a share or the filesystem.
    Root,
    /// A folder that holds the home folder (the users folder, say).
    AboveHome,
    /// A folder that is or holds one of the app's own folders (its
    /// settings, token and stores).
    HoldsPrivate,
}

/// The person's home folder, from the environment the app was started with.
pub fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Whether `dir` is the home folder, a root, a folder holding the home
/// folder, or one that is or holds one of the app's `private` folders: an
/// agent started there reaches all of it. Compared as both resolve (a
/// symlinked or differently spelled home is still home); a folder inside
/// home is not exposed.
pub fn exposed(dir: &Path, home: Option<&Path>, private: &[PathBuf]) -> Option<Exposed> {
    let resolved = resolve_best_effort(dir);
    if resolved.parent().is_none() && resolved.has_root() {
        return Some(Exposed::Root);
    }
    if let Some(home) = home.map(resolve_best_effort) {
        if same_or_inside(&resolved, &home, CASE_INSENSITIVE) {
            return Some(if same_or_inside(&home, &resolved, CASE_INSENSITIVE) {
                Exposed::Home
            } else {
                Exposed::AboveHome
            });
        }
    }
    private
        .iter()
        .any(|p| same_or_inside(&resolved, &resolve_best_effort(p), CASE_INSENSITIVE))
        .then_some(Exposed::HoldsPrivate)
}

/// Whether `a` and `b` name the same folder, as both resolve.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    let (a, b) = (resolve_best_effort(a), resolve_best_effort(b));
    same_or_inside(&a, &b, CASE_INSENSITIVE) && same_or_inside(&b, &a, CASE_INSENSITIVE)
}

/// The refusal for an agent about to start in `dir`, `None` when `dir` is
/// narrower than home, not a root and holds none of the app's `private`
/// folders.
pub fn exposed_refusal(dir: &Path, home: Option<&Path>, private: &[PathBuf]) -> Option<String> {
    let shown = display(dir);
    let what = match exposed(dir, home, private)? {
        Exposed::Home => format!("your home folder ({shown})"),
        Exposed::Root => format!("the root of {shown}"),
        Exposed::AboveHome => format!("{shown}, which holds your home folder"),
        Exposed::HoldsPrivate => format!("{shown}, which holds the app's own data"),
    };
    Some(format!(
        "{EXPOSED_LEAD}{what} and could reach everything in it; choose a narrower folder for it, \
         or start it from the app and confirm"
    ))
}

/// Whether an agent about to start in `folder` is refused: a host agent in
/// the home folder, at a root, or in a folder holding home or one of the
/// app's `private` folders, unless the person `confirmed` exactly that in
/// the app. A container agent reads the container's folder, not this
/// one; no folder at all is the pty's own default, which the spawn path
/// replaces with the scratch folder wherever the app set one.
pub fn start_refusal(
    folder: Option<&Path>,
    host: bool,
    confirmed: bool,
    home: Option<&Path>,
    private: &[PathBuf],
) -> Option<String> {
    if !host || confirmed {
        return None;
    }
    exposed_refusal(folder?, home, private)
}

/// A folder the person named for a workspace agent: absolute, without
/// `..`, an existing folder, and not inside one of the app's own folders
/// (`private`: its settings, token and stores). Returned resolved, in the
/// form the app shows (no Windows verbatim prefix, which a shell started
/// there would not take as its folder).
pub fn person_folder(text: &str, private: &[PathBuf]) -> Result<PathBuf, String> {
    let text = text.trim();
    let given = Path::new(text);
    if !given.is_absolute() {
        return Err(format!(
            "`{text}` is a relative path; the working directory must be an absolute folder"
        ));
    }
    if given.components().any(|c| c == Component::ParentDir) {
        return Err(format!("`{text}` climbs out of its folder with `..`"));
    }
    if !given.is_dir() {
        return Err(format!("`{text}` does not exist or is not a folder"));
    }
    let resolved = resolve_best_effort(given);
    if private
        .iter()
        .any(|p| same_or_inside(&resolve_best_effort(p), &resolved, CASE_INSENSITIVE))
    {
        return Err(format!(
            "refused: `{text}` is inside the app's own folders; choose another folder for the agent"
        ));
    }
    Ok(PathBuf::from(display(&resolved)))
}

/// `<folder>-agents`, beside `folder`; `None` for a root.
fn scratch_beside(folder: &Path) -> Option<PathBuf> {
    let name = folder.file_name()?.to_string_lossy().into_owned();
    Some(folder.with_file_name(format!("{name}-agents")))
}

/// The workspace agents' scratch folder: beside the app's data folder, or
/// beside the widest private folder holding it (a profile keeps everything
/// in one private folder). Beside rather than inside, because the app's
/// private folders are ones an agent CLI is told to refuse, and an agent
/// must be able to read the folder it starts in. `None` when no such folder
/// can be named outside every private folder.
pub fn scratch_for(data: &Path, private: &[PathBuf]) -> Option<PathBuf> {
    let widest = private
        .iter()
        .filter(|p| same_or_inside(p, data, CASE_INSENSITIVE))
        .min_by_key(|p| p.components().count())
        .map(PathBuf::as_path)
        .unwrap_or(data);
    let scratch = scratch_beside(widest)?;
    let inside_private = private
        .iter()
        .any(|p| same_or_inside(p, &scratch, CASE_INSENSITIVE));
    (!inside_private).then_some(scratch)
}

/// The folder a workspace agent starts in when no folder is named, for the
/// launch dialog to show. Not created here: the spawn creates it.
#[tauri::command]
pub fn agent_start_folder(registry: tauri::State<'_, crate::registry::Registry>) -> Option<String> {
    registry.agent_scratch().map(|p| display(&p))
}

/// Create the scratch folder when it is missing, owner-only.
pub fn ensure_scratch(dir: &Path) -> Result<(), String> {
    project_model::atomic::ensure_private_dir(dir)
        .map_err(|e| format!("cannot create the agents' folder {}: {e}", display(dir)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Home itself and any root are refused with the lead the app's dialog
    /// keys on; a folder inside home, or beside it, is not.
    #[test]
    fn an_agent_in_the_home_folder_or_a_root_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let inside = home.path().join("code");
        std::fs::create_dir(&inside).unwrap();
        let why = exposed_refusal(home.path(), Some(home.path()), &[]).expect("home is refused");
        assert!(why.starts_with(EXPOSED_LEAD), "{why}");
        assert!(why.contains("your home folder"), "{why}");
        assert_eq!(
            exposed(home.path(), Some(home.path()), &[]),
            Some(Exposed::Home)
        );
        // Spelled with a trailing separator or a `.`: still home.
        let dotted = home.path().join(".");
        assert_eq!(
            exposed(&dotted, Some(home.path()), &[]),
            Some(Exposed::Home)
        );
        assert_eq!(exposed(&inside, Some(home.path()), &[]), None);
        assert_eq!(exposed_refusal(&inside, Some(home.path()), &[]), None);

        let root = if cfg!(windows) {
            PathBuf::from(r"C:\")
        } else {
            PathBuf::from("/")
        };
        assert_eq!(exposed(&root, None, &[]), Some(Exposed::Root));
        let why = exposed_refusal(&root, Some(home.path()), &[]).expect("a root is refused");
        assert!(why.starts_with(EXPOSED_LEAD), "{why}");
        assert!(why.contains("the root of"), "{why}");
    }

    /// A folder that holds the home folder (the users folder, say) or one of
    /// the app's own folders reaches all of it: refused with the lead the
    /// app's dialog keys on, as home is. A folder beside them is not.
    #[test]
    fn an_agent_in_a_folder_holding_home_or_the_apps_folders_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let users = base.path().join("users");
        let home = users.join("person");
        let data = base.path().join("app").join("data");
        let beside = base.path().join("work");
        for d in [&home, &data, &beside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let private = vec![data.clone()];
        let h = Some(home.as_path());
        assert_eq!(exposed(&users, h, &private), Some(Exposed::AboveHome));
        assert_eq!(exposed(base.path(), h, &private), Some(Exposed::AboveHome));
        assert_eq!(
            exposed(&base.path().join("app"), h, &private),
            Some(Exposed::HoldsPrivate)
        );
        assert_eq!(exposed(&data, h, &private), Some(Exposed::HoldsPrivate));
        assert_eq!(exposed(&beside, h, &private), None);
        assert_eq!(exposed(&home.join("code"), h, &private), None);
        for dir in [&users, &base.path().join("app")] {
            let why =
                start_refusal(Some(dir.as_path()), true, false, h, &private).expect("refused");
            assert!(why.starts_with(EXPOSED_LEAD), "{why}");
            assert_eq!(
                start_refusal(Some(dir.as_path()), true, true, h, &private),
                None
            );
        }
    }

    /// Only the person's confirmation in the app lets a host agent start in
    /// home; a container agent's host folder is not what it reads.
    #[test]
    fn only_the_persons_confirmation_starts_an_agent_in_home() {
        let home = tempfile::tempdir().unwrap();
        let h = Some(home.path());
        let refused = start_refusal(Some(home.path()), true, false, h, &[]).expect("refused");
        assert!(refused.starts_with(EXPOSED_LEAD), "{refused}");
        assert_eq!(start_refusal(Some(home.path()), true, true, h, &[]), None);
        assert_eq!(start_refusal(Some(home.path()), false, false, h, &[]), None);
        assert_eq!(start_refusal(None, true, false, h, &[]), None);
    }

    /// A workspace agent's folder may be anything that exists, except a
    /// relative path, a climb out, or one of the app's own folders.
    #[test]
    fn a_workspace_agent_folder_must_exist_and_stay_out_of_the_apps_folders() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("app-data");
        let token_dir = data.join("config");
        std::fs::create_dir_all(&token_dir).unwrap();
        let work = base.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let private = vec![data.clone()];

        let ok = person_folder(&work.display().to_string(), &private).unwrap();
        assert_eq!(ok, PathBuf::from(display(&resolve_best_effort(&work))));
        for bad in [
            data.display().to_string(),
            token_dir.display().to_string(),
            "relative/dir".to_owned(),
            work.join("..").join("work").display().to_string(),
            base.path().join("missing").display().to_string(),
        ] {
            assert!(person_folder(&bad, &private).is_err(), "{bad}");
        }
    }

    /// The scratch folder sits beside the data folder (beside the whole
    /// profile under one), so it is never inside a folder agent CLIs are
    /// told to refuse, and it is created owner-only.
    #[test]
    fn the_scratch_folder_is_outside_the_apps_folders_and_owner_only() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("com.example.app");
        let config = base.path().join("config").join("com.example.app");
        let scratch = scratch_for(&data, &[config, data.clone()]).unwrap();
        assert_eq!(scratch, base.path().join("com.example.app-agents"));
        let profile = base.path().join("profile");
        assert_eq!(
            scratch_for(&profile.join("data"), std::slice::from_ref(&profile)),
            Some(base.path().join("profile-agents"))
        );
        // A private folder that would hold it: no scratch folder at all.
        let taken = base.path().join("com.example.app-agents");
        assert_eq!(scratch_for(&data, &[data.clone(), taken]), None);
        assert_eq!(scratch_for(Path::new("/"), &[]), None);
        ensure_scratch(&scratch).unwrap();
        assert!(scratch.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&scratch).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        assert_eq!(scratch_beside(Path::new("/")), None);
    }
}
