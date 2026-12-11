//! Opening file paths named in terminal output.
//!
//! The webview detects a path under the cursor and resolves it against the
//! base directory of the entry that printed it (`ui/src/term/paths.ts`, pure,
//! no IPC while hovering). A ctrl/cmd+click then comes here twice:
//!
//! 1. [`resolve_path`] checks the target on disk (`{path, exists, kind}`), so
//!    a missing file is reported instead of handed to an editor that would
//!    create it, and a directory goes to the file manager instead.
//! 2. [`open_in_editor`] opens it: the `editorCommand` setting's template, or,
//!    when the template is empty, the OS default handler for a passive file
//!    type (a document or an image), on Windows the type's Edit action for
//!    anything else that has one, and the file manager, with the file
//!    selected, for the rest.
//!
//! Container agents print container paths; [`parse_mounts`] reads the bind
//! mounts off `docker inspect` so the webview can map those paths back to the
//! host.

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use tauri::{Manager, State};

use crate::agent_tools::shell_words;
use crate::settings::SettingsState;

/// What a path names on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PathKind {
    File,
    Dir,
}

/// The click-time answer for one path. `kind` is `None` when nothing exists
/// there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedPath {
    pub path: String,
    pub exists: bool,
    pub kind: Option<PathKind>,
}

/// `text` as an absolute path: `~` expands to `home`, a relative path joins
/// `base`, and `.`/`..` collapse lexically (no symlink resolution, and no
/// `\\?\` prefix the way `canonicalize` would add on Windows). `None` when
/// the path is relative with no base to join, or `~` with no home: the app's
/// own working directory says nothing about where the output came from.
pub fn absolute_path(base: Option<&Path>, text: &str, home: Option<&Path>) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let joined = if let Some(rest) = tilde_rest(text) {
        home?.join(rest)
    } else {
        let path = Path::new(text);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            base.filter(|b| b.is_absolute())?.join(path)
        }
    };
    Some(normalize(&joined))
}

/// The part after `~` for `~`, `~/x` and `~\x`; `None` for anything else
/// (`~user` is not expanded).
fn tilde_rest(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('~')?;
    if rest.is_empty() {
        return Some("");
    }
    rest.strip_prefix(['/', '\\'])
}

/// Collapse `.` and `..` without touching the filesystem. A `..` at the root
/// stays at the root, as the OS treats it.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve and stat. A path that cannot be made absolute is reported as
/// missing under its text as given.
pub fn resolve(base: Option<&Path>, text: &str, home: Option<&Path>) -> ResolvedPath {
    let Some(path) = absolute_path(base, text, home) else {
        return ResolvedPath {
            path: text.trim().to_owned(),
            exists: false,
            kind: None,
        };
    };
    let kind = std::fs::metadata(&path).ok().map(|m| {
        if m.is_dir() {
            PathKind::Dir
        } else {
            PathKind::File
        }
    });
    ResolvedPath {
        path: path.to_string_lossy().into_owned(),
        exists: kind.is_some(),
        kind,
    }
}

fn home(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path().home_dir().ok()
}

/// The user's home directory, so the webview can expand `~/` and give
/// shells with no spawn directory a base. `None` when the OS reports none.
#[tauri::command]
pub fn home_dir(app: tauri::AppHandle) -> Option<String> {
    home(&app).map(|p| p.to_string_lossy().into_owned())
}

/// Click-time existence check for a detected path. `base` is the directory
/// a relative `text` is relative to; the webview usually sends an absolute
/// path already.
#[tauri::command]
pub fn resolve_path(app: tauri::AppHandle, base: Option<String>, text: String) -> ResolvedPath {
    resolve(base.as_deref().map(Path::new), &text, home(&app).as_deref())
}

/// Open `path` at `line`/`col` (both default to 1). A directory opens in the
/// file manager. A file opens with the `editorCommand` template; when the
/// template is empty, a passive file type opens with the OS default handler,
/// on Windows any other type opens with its Edit action when it has one, and
/// everything else is shown selected in its folder (see
/// [`default_open_refusal`] and [`open_with_shell`]). The editor is started
/// detached and never waited on; the error text names what went wrong
/// (missing file, a program that would not start, a refused default open).
/// `Ok(Some(note))` is a fallback the person should hear about: the file was
/// shown in its folder instead of opened.
#[tauri::command]
pub fn open_in_editor(
    settings: State<'_, SettingsState>,
    path: String,
    line: Option<u32>,
    col: Option<u32>,
) -> Result<Option<String>, String> {
    let target = Path::new(&path);
    let meta = std::fs::metadata(target).map_err(|_| format!("not found: {path}"))?;
    if meta.is_dir() {
        return open_with_shell(&SystemShell, target, PathKind::Dir, EDIT_VERB_FALLBACK);
    }
    let template = settings.snapshot().editor_command;
    if template.trim().is_empty() {
        return open_with_shell(&SystemShell, target, PathKind::File, EDIT_VERB_FALLBACK);
    }
    let argv = editor_argv(&template, &path, line.unwrap_or(1), col.unwrap_or(1));
    spawn_detached(&argv).map(|()| None)
}

// --- the editor template ------------------------------------------------------

/// The argv for one open. The template is split with [`shell_words`] FIRST,
/// then each word has `{path}`, `{line}` and `{col}` substituted in one
/// left-to-right pass. The path therefore always lands inside a single argv
/// entry: a path with spaces stays one argument, and a path containing quotes
/// or placeholder text can neither add arguments nor be substituted again.
/// A template that never mentions `{path}` gets the path as its last
/// argument (`notepad` alone still opens the file).
pub fn editor_argv(template: &str, path: &str, line: u32, col: u32) -> Vec<String> {
    let line = line.max(1).to_string();
    let col = col.max(1).to_string();
    let mut saw_path = false;
    let mut argv: Vec<String> = shell_words(template)
        .into_iter()
        .map(|word| {
            let mut out = String::with_capacity(word.len());
            let mut rest = word.as_str();
            while let Some(at) = rest.find('{') {
                out.push_str(&rest[..at]);
                let tail = &rest[at..];
                let (value, len) = if tail.starts_with("{path}") {
                    saw_path = true;
                    (path, "{path}".len())
                } else if tail.starts_with("{line}") {
                    (line.as_str(), "{line}".len())
                } else if tail.starts_with("{col}") {
                    (col.as_str(), "{col}".len())
                } else {
                    ("{", 1)
                };
                out.push_str(value);
                rest = &tail[len..];
            }
            out.push_str(rest);
            out
        })
        .collect();
    if !saw_path {
        argv.push(path.to_owned());
    }
    argv
}

/// Start the editor without a shell and without waiting for it. Output goes
/// nowhere (the app has no place to show it) and a background thread reaps
/// the child so it never lingers as a zombie on Unix.
fn spawn_detached(argv: &[String]) -> Result<(), String> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| "the editor command is empty".to_owned())?;
    let resolved = resolve_program(program);
    let mut command = Command::new(&resolved);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A launcher shim like `code.cmd` is a console program and would
    // otherwise flash a console window.
    stack_core::child_env::no_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("cannot start {program}: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The program to start for a template's first word. Only Windows needs
/// help: editors install their command-line launcher as a `.cmd` shim
/// (`code.cmd`, `cursor.cmd`) beside an extensionless sh script of the bare
/// name, and the process spawner only ever appends `.exe`, so `code` would
/// not be found (or, found as the sh script, fails with "not a valid Win32
/// application"). A bare name without an extension is therefore looked up
/// on PATH with each PATHEXT extension, the way a shell would. Everything
/// else is used as written.
fn resolve_program(program: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let path = std::env::var_os("PATH");
        let pathext = std::env::var_os("PATHEXT");
        if let Some(found) = find_with_pathext(program, path.as_deref(), pathext.as_deref()) {
            return found;
        }
    }
    PathBuf::from(program)
}

/// [`resolve_program`]'s search, with the environment injected for tests.
#[cfg(windows)]
fn find_with_pathext(
    program: &str,
    path: Option<&std::ffi::OsStr>,
    pathext: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let bare = Path::new(program);
    if program.contains(['/', '\\', ':']) || bare.extension().is_some() {
        return None;
    }
    let pathext = pathext
        .and_then(|e| e.to_str())
        .unwrap_or(".COM;.EXE;.BAT;.CMD");
    for dir in std::env::split_paths(path?) {
        for ext in pathext.split(';').filter(|e| e.starts_with('.')) {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

// --- the OS default handler -------------------------------------------------------

/// The only file types handed to the OS default handler when no editor is
/// configured: documents and images whose usual handlers view them. Any
/// other file is revealed in the file manager instead of opened.
///
/// Terminal output is untrusted text and a repository can ship any file, so
/// a click on a printed path must never be what runs it. A block list of
/// "runnable" extensions cannot be complete (script hosts, installers,
/// remote-desktop and help files, disk images, and whatever else the
/// machine associates with a program), so the rule is inverted: a short
/// list of passive types opens, everything else is shown selected in its
/// folder, which runs nothing and still takes the person to the file.
/// Source files are deliberately not on the list: several (`.py`, `.js`,
/// `.ps1`, `.sh` with Git for Windows) are associated with an interpreter.
/// HTML and SVG are left off too: their handler is a browser that runs
/// the page's scripts.
const PASSIVE_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "log", "csv", "tsv", "png", "jpg", "jpeg", "gif", "bmp", "webp", "pdf",
];

/// Why the default handler must not OPEN `path` (it is revealed in its
/// folder instead), or `None` when it may: a file on the passive list
/// above, or a directory, which opens in the file manager. On every
/// platform a name ending in a dot or a space is refused (Windows drops
/// those when it resolves the name, so `a.exe.` IS `a.exe`). On Unix an
/// executable file is refused whatever its name, and on macOS an `.app`
/// bundle (a directory that the handler would launch).
fn default_open_refusal(path: &Path, kind: PathKind) -> Option<String> {
    let refused = || {
        Some(format!(
            "not opening {}: choose an editor in Settings to open it",
            path.display()
        ))
    };
    if has_trailing_dot_or_space(path) {
        return refused();
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match kind {
        PathKind::Dir => {
            if cfg!(target_os = "macos") && ext == "app" {
                return refused();
            }
            None
        }
        PathKind::File => {
            if !PASSIVE_EXTENSIONS.contains(&ext.as_str()) {
                return refused();
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0) {
                    return refused();
                }
            }
            None
        }
    }
}

/// Whether the last component of `path` ends in `.` or a space.
fn has_trailing_dot_or_space(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with('.') || n.ends_with(' '))
}

/// The one shell verb a file link may invoke on a type outside the passive
/// list: the action behind right-click ▸ Edit, which opens an editor on the
/// file and never runs it. A constant, never text read from the file, the
/// output or the file type's registration, so nothing can swap in `open`
/// (or any other verb a type registers) and have the click run the file.
pub const EDIT_VERB: &str = "edit";

/// Whether this build tries [`EDIT_VERB`] before revealing: Windows only.
/// macOS and Linux have no per-type Edit action, so there the file is
/// revealed as before.
const EDIT_VERB_FALLBACK: bool = cfg!(windows);

/// Types that never get a verb at all, Edit included: shortcuts and the
/// like, which the shell follows to their target before acting (so the
/// verb would land on whatever the shortcut points at), and installers and
/// programs, whose registrations are the ones most worth not trusting.
const NO_VERB_EXTENSIONS: &[&str] = &[
    "lnk",
    "url",
    "pif",
    "scf",
    "website",
    "appref-ms",
    "library-ms",
    "search-ms",
    "searchconnector-ms",
    "exe",
    "com",
    "scr",
    "cpl",
    "msi",
    "msp",
    "appx",
    "msix",
    "appinstaller",
];

/// How a type without an Edit action is pointed to a real editor.
pub const NO_EDIT_NOTE: &str =
    "has no Edit action, so it is shown in its folder; choose an editor in Settings ▸ Terminal ▸ Editor to open files like it";

/// Why invoking a verb failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerbError {
    /// The type registers no such verb (or no program for it).
    NoAssociation,
    Other(String),
}

/// What the open path asks of the OS. The real one is [`SystemShell`];
/// tests record the calls.
pub trait Shell {
    /// Open with the type's default handler.
    fn open(&self, path: &Path) -> Result<(), String>;
    /// Show the file selected in its folder.
    fn reveal(&self, path: &Path) -> Result<(), String>;
    /// Invoke `verb` on the file. `'static` on purpose: only a constant
    /// written in this file can be passed.
    fn invoke_verb(&self, verb: &'static str, path: &Path) -> Result<(), VerbError>;
}

/// The OS: the opener plugin for open and reveal, `ShellExecuteExW` for a
/// verb on Windows.
pub struct SystemShell;

impl Shell for SystemShell {
    fn open(&self, path: &Path) -> Result<(), String> {
        tauri_plugin_opener::open_path(path, None::<&str>)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        tauri_plugin_opener::reveal_item_in_dir(path)
            .map_err(|e| format!("cannot show {} in its folder: {e}", path.display()))
    }

    fn invoke_verb(&self, verb: &'static str, path: &Path) -> Result<(), VerbError> {
        shell_execute_verb(verb, path)
    }
}

/// `ShellExecuteExW` with exactly `verb`. No UI on failure (an "open with"
/// chooser would let a click pick a program that runs the file), and a
/// missing verb is reported as [`VerbError::NoAssociation`] rather than
/// falling back to the type's default action.
#[cfg(windows)]
fn shell_execute_verb(verb: &'static str, path: &Path) -> Result<(), VerbError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NO_ASSOCIATION};
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SE_ERR_NOASSOC, SHELLEXECUTEINFOW,
    };
    const SW_SHOWNORMAL: i32 = 1;
    let wide = |s: &std::ffi::OsStr| -> Vec<u16> { s.encode_wide().chain([0]).collect() };
    let verb_w = wide(std::ffi::OsStr::new(verb));
    let file_w = wide(path.as_os_str());
    // SAFETY: an all-zero SHELLEXECUTEINFOW is its documented empty state;
    // the strings it points at outlive the call.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC;
    info.lpVerb = verb_w.as_ptr();
    info.lpFile = file_w.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    // SAFETY: `info` is initialised above and lives across the call.
    if unsafe { ShellExecuteExW(&mut info) } != 0 {
        return Ok(());
    }
    // SAFETY: reads the calling thread's last error, set by the call above.
    let err = unsafe { GetLastError() };
    if err == ERROR_NO_ASSOCIATION || info.hInstApp as usize == SE_ERR_NOASSOC as usize {
        return Err(VerbError::NoAssociation);
    }
    Err(VerbError::Other(
        std::io::Error::from_raw_os_error(err as i32).to_string(),
    ))
}

/// No per-type verbs here: [`EDIT_VERB_FALLBACK`] is off, so this is never
/// reached, and reads as "no Edit action" if it were.
#[cfg(not(windows))]
fn shell_execute_verb(_verb: &'static str, _path: &Path) -> Result<(), VerbError> {
    Err(VerbError::NoAssociation)
}

/// Whether a file of this name may get [`EDIT_VERB`]: not a shortcut or a
/// program, and no `:` in the name (an NTFS alternate stream names data
/// whose type is not what the name reads as).
fn edit_verb_allowed(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.contains(':') {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    !NO_VERB_EXTENSIONS.contains(&ext.as_str())
}

/// Show `dir` in the OS file manager.
pub fn open_folder(dir: &Path) -> Result<(), String> {
    open_with_shell(&SystemShell, dir, PathKind::Dir, false).map(|_| ())
}

/// With no editor configured: hand `path` to the OS default handler when it
/// is passive (a directory opens in the file manager). Anything else, when
/// `edit_verb` is on (Windows), gets the type's Edit action, and a type
/// without one is shown selected in its folder with [`NO_EDIT_NOTE`];
/// without `edit_verb` it is shown in its folder as is (Explorer's select,
/// Finder's reveal, the file manager on the parent directory elsewhere). A
/// name ending in a dot or a space is refused outright: what it names is
/// not what it reads as. Never opens a file outside the passive list.
pub fn open_with_shell(
    shell: &dyn Shell,
    path: &Path,
    kind: PathKind,
    edit_verb: bool,
) -> Result<Option<String>, String> {
    if has_trailing_dot_or_space(path) {
        return Err(format!(
            "not opening {}: the name ends in a dot or a space",
            path.display()
        ));
    }
    if default_open_refusal(path, kind).is_none() {
        return shell.open(path).map(|()| None);
    }
    if edit_verb && kind == PathKind::File && edit_verb_allowed(path) {
        match shell.invoke_verb(EDIT_VERB, path) {
            Ok(()) => return Ok(None),
            Err(VerbError::NoAssociation) => {
                shell.reveal(path)?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                return Ok(Some(format!("{name} {NO_EDIT_NOTE}")));
            }
            Err(VerbError::Other(e)) => return Err(format!("cannot edit {}: {e}", path.display())),
        }
    }
    shell.reveal(path).map(|()| None)
}

// --- container mounts ---------------------------------------------------------------

/// One container mount: `destination` inside the container is backed by
/// `source` on the host. `source` is empty for a mount the host cannot open
/// (a named volume or tmpfs lives inside the container runtime, not in the
/// host's filesystem), so a path under it is reported as container-only
/// rather than mapped to a host path that does not exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub source: String,
    pub destination: String,
}

/// The fields of one `docker inspect` `.Mounts` entry this app reads.
#[derive(Deserialize)]
struct InspectMount {
    #[serde(rename = "Type", default)]
    kind: String,
    #[serde(rename = "Source", default)]
    source: String,
    #[serde(rename = "Destination", default)]
    destination: String,
}

/// `{{json .Mounts}}` as mounts. Anything unparseable is no mounts: the
/// probe must never fail over this field, and no mounts only means container
/// paths are not mapped to the host.
pub fn parse_mounts(json: &str) -> Vec<Mount> {
    serde_json::from_str::<Vec<InspectMount>>(json.trim())
        .unwrap_or_default()
        .into_iter()
        .filter(|m| !m.destination.is_empty())
        .map(|m| Mount {
            source: if m.kind == "bind" {
                m.source
            } else {
                String::new()
            },
            destination: m.destination,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_reports_file_dir_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src").join("main.rs"), "fn main() {}").unwrap();
        let base = dir.path();

        let file = resolve(Some(base), "src/main.rs", None);
        assert!(file.exists);
        assert_eq!(file.kind, Some(PathKind::File));
        assert_eq!(PathBuf::from(&file.path), base.join("src").join("main.rs"));

        let folder = resolve(Some(base), "./src", None);
        assert_eq!(folder.kind, Some(PathKind::Dir));
        assert!(folder.exists);

        let missing = resolve(Some(base), "src/gone.rs", None);
        assert!(!missing.exists);
        assert_eq!(missing.kind, None);
        assert_eq!(
            PathBuf::from(&missing.path),
            base.join("src").join("gone.rs")
        );
    }

    #[test]
    fn resolve_collapses_dot_segments_and_keeps_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("x.txt"), "").unwrap();
        let base = dir.path().join("a");
        let up = resolve(Some(&base), "../x.txt", None);
        assert!(up.exists);
        assert_eq!(PathBuf::from(&up.path), dir.path().join("x.txt"));

        let absolute = dir.path().join("x.txt");
        let other_base = dir.path().join("unrelated");
        let abs = resolve(Some(&other_base), &absolute.to_string_lossy(), None);
        assert!(abs.exists, "an absolute path ignores the base");
    }

    #[test]
    fn resolve_expands_home_and_refuses_a_relative_path_without_a_base() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("notes.md"), "").unwrap();
        let hit = resolve(None, "~/notes.md", Some(home.path()));
        assert!(hit.exists);
        assert_eq!(PathBuf::from(&hit.path), home.path().join("notes.md"));
        let backslash = resolve(None, r"~\notes.md", Some(home.path()));
        assert!(backslash.exists);

        let no_home = resolve(None, "~/notes.md", None);
        assert!(!no_home.exists);
        assert_eq!(no_home.path, "~/notes.md");

        let no_base = resolve(None, "src/main.rs", None);
        assert!(!no_base.exists, "the app's own cwd is not the output's");
        assert_eq!(no_base.path, "src/main.rs");
        assert!(!resolve(None, "   ", None).exists);
    }

    #[test]
    fn parent_segments_stop_at_the_root() {
        let root = if cfg!(windows) { r"C:\" } else { "/" };
        let deep = Path::new(root).join("a").join("..").join("..").join("b");
        assert_eq!(normalize(&deep), Path::new(root).join("b"));
    }

    #[test]
    fn template_keeps_a_spaced_path_as_one_argument() {
        let argv = editor_argv(
            "code --goto {path}:{line}:{col}",
            r"C:\code\my proj\src\app.ts",
            12,
            5,
        );
        assert_eq!(
            argv,
            vec!["code", "--goto", r"C:\code\my proj\src\app.ts:12:5"]
        );
    }

    #[test]
    fn template_never_resplits_or_resubstitutes_the_path() {
        // A hostile file name: quotes, a fake flag and placeholder text. It
        // must arrive as exactly one argument, verbatim.
        let path = r#"/home/dev/x" --new-window "{line} {col}.rs"#;
        let argv = editor_argv("subl {path}:{line}:{col}", path, 3, 4);
        assert_eq!(argv.len(), 2, "{argv:?}");
        assert_eq!(argv[1], format!("{path}:3:4"));
    }

    #[test]
    fn template_location_defaults_and_quoted_program() {
        // No location in the output: the caller passes 1, and 0 clamps to 1.
        assert_eq!(
            editor_argv("zed {path}:{line}:{col}", "/w/a.rs", 0, 0),
            vec!["zed", "/w/a.rs:1:1"]
        );
        // A quoted program path with spaces is one word; a lone brace is text.
        assert_eq!(
            editor_argv(
                r#""C:\Program Files\Ed\ed.exe" -l {line} {path} {x}"#,
                r"C:\w\a.rs",
                7,
                1
            ),
            vec![
                r"C:\Program Files\Ed\ed.exe",
                "-l",
                "7",
                r"C:\w\a.rs",
                "{x}"
            ]
        );
    }

    #[test]
    fn template_without_a_path_placeholder_appends_the_path() {
        assert_eq!(
            editor_argv("notepad", r"C:\w\a b.txt", 1, 1),
            vec!["notepad", r"C:\w\a b.txt"]
        );
    }

    #[cfg(windows)]
    #[test]
    fn bare_program_resolves_to_its_cmd_shim_not_the_sh_script() {
        let dir = tempfile::tempdir().unwrap();
        // The launcher layout editors install: an extensionless sh script
        // beside the `.cmd` shim.
        std::fs::write(dir.path().join("code"), "#!/bin/sh").unwrap();
        std::fs::write(dir.path().join("code.cmd"), "@echo off").unwrap();
        let path = std::env::join_paths([dir.path()]).unwrap();
        let pathext = std::ffi::OsStr::new(".COM;.EXE;.BAT;.CMD");
        assert_eq!(
            find_with_pathext("code", Some(&path), Some(pathext)),
            Some(dir.path().join("code.CMD"))
        );
        // Named with an extension, or as a path: used as written.
        assert_eq!(
            find_with_pathext("code.cmd", Some(&path), Some(pathext)),
            None
        );
        assert_eq!(
            find_with_pathext(r"C:\x\code", Some(&path), Some(pathext)),
            None
        );
        assert_eq!(
            find_with_pathext("nothing-here", Some(&path), Some(pathext)),
            None
        );
    }

    /// With no editor configured only passive types reach the OS handler;
    /// scripts, help files, remote-desktop files and a name that Windows
    /// would read without its trailing dot are revealed (or refused), never
    /// opened.
    #[test]
    fn default_handler_opens_only_passive_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let p = dir.path().join(name);
            if !name.ends_with('.') && !name.ends_with(' ') {
                std::fs::write(&p, "").unwrap();
            }
            p
        };
        for name in [
            "x.sh",
            "x.py",
            "x.chm",
            "x.rdp",
            "a.exe.",
            "a.md ",
            "setup.exe",
            "run.CMD",
            "x.ps1",
            "s.vbs",
            "link.lnk",
            "a.js",
            "x.jnlp",
            "x.library-ms",
            "x.iso",
            "x.appinstaller",
            "page.html",
            "pic.svg",
            "main.rs",
            "README",
        ] {
            assert!(
                default_open_refusal(&file(name), PathKind::File).is_some(),
                "{name}"
            );
        }
        for name in ["x.md", "x.png", "notes.TXT", "build.log", "spec.pdf"] {
            assert!(
                default_open_refusal(&file(name), PathKind::File).is_none(),
                "{name}"
            );
        }
        assert!(default_open_refusal(&dir.path().join("tools.exe"), PathKind::Dir).is_none());
        assert!(default_open_refusal(&dir.path().join("dots."), PathKind::Dir).is_some());
        assert!(has_trailing_dot_or_space(Path::new("C:/w/a.exe.")));
        assert!(has_trailing_dot_or_space(Path::new("/w/a.md ")));
        assert!(!has_trailing_dot_or_space(Path::new("/w/a.md")));
    }

    /// What the open path asked of the OS, in order.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Call {
        Open(PathBuf),
        Reveal(PathBuf),
        Verb(&'static str, PathBuf),
    }

    /// A recording shell; `verb` is what an Edit invocation answers.
    struct FakeShell {
        calls: std::cell::RefCell<Vec<Call>>,
        verb: Result<(), VerbError>,
    }

    impl FakeShell {
        fn answering(verb: Result<(), VerbError>) -> Self {
            Self {
                calls: Default::default(),
                verb,
            }
        }
        fn calls(&self) -> Vec<Call> {
            self.calls.borrow().clone()
        }
    }

    impl Shell for FakeShell {
        fn open(&self, path: &Path) -> Result<(), String> {
            self.calls.borrow_mut().push(Call::Open(path.to_path_buf()));
            Ok(())
        }
        fn reveal(&self, path: &Path) -> Result<(), String> {
            self.calls
                .borrow_mut()
                .push(Call::Reveal(path.to_path_buf()));
            Ok(())
        }
        fn invoke_verb(&self, verb: &'static str, path: &Path) -> Result<(), VerbError> {
            self.calls
                .borrow_mut()
                .push(Call::Verb(verb, path.to_path_buf()));
            self.verb.clone()
        }
    }

    /// With the Edit fallback on (Windows), a file outside the passive list
    /// gets exactly the `edit` verb and nothing that would run it: never the
    /// default open, never another verb.
    #[test]
    fn a_file_link_outside_the_safe_types_gets_only_the_edit_verb() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(EDIT_VERB, "edit");
        for name in [
            "build.py", "run.ps1", "app.js", "go.CMD", "s.vbs", "main.rs",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, "").unwrap();
            let shell = FakeShell::answering(Ok(()));
            assert_eq!(
                open_with_shell(&shell, &path, PathKind::File, true),
                Ok(None),
                "{name}"
            );
            assert_eq!(
                shell.calls(),
                vec![Call::Verb("edit", path.clone())],
                "{name}"
            );
        }
    }

    /// A type without an Edit action is shown in its folder with a note
    /// that points to the Editor setting; a failed verb never falls through
    /// to the default open, and shortcuts, programs and stream names never
    /// get a verb at all.
    #[test]
    fn a_type_without_an_edit_action_is_revealed_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("tool.hta");
        std::fs::write(&script, "").unwrap();
        let shell = FakeShell::answering(Err(VerbError::NoAssociation));
        let note = open_with_shell(&shell, &script, PathKind::File, true)
            .unwrap()
            .expect("a note");
        assert!(note.starts_with("tool.hta "), "{note}");
        assert!(note.contains("Settings ▸ Terminal ▸ Editor"), "{note}");
        assert_eq!(
            shell.calls(),
            vec![
                Call::Verb("edit", script.clone()),
                Call::Reveal(script.clone())
            ]
        );

        let failing = FakeShell::answering(Err(VerbError::Other("denied".into())));
        assert!(open_with_shell(&failing, &script, PathKind::File, true).is_err());
        assert_eq!(failing.calls(), vec![Call::Verb("edit", script.clone())]);

        for name in [
            "x.lnk",
            "x.URL",
            "setup.exe",
            "pkg.msi",
            "a.scr",
            "w.appref-ms",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, "").unwrap();
            let shell = FakeShell::answering(Ok(()));
            assert_eq!(
                open_with_shell(&shell, &path, PathKind::File, true),
                Ok(None)
            );
            assert_eq!(shell.calls(), vec![Call::Reveal(path)], "{name}");
        }
        assert!(!edit_verb_allowed(Path::new("C:/w/notes.txt:hidden.js")));
    }

    /// Passive types still open with their default app, a trailing dot is
    /// refused before anything is asked of the OS, and without the Edit
    /// fallback (macOS, Linux) everything else is revealed as before.
    #[test]
    fn passive_types_open_and_other_platforms_reveal() {
        let dir = tempfile::tempdir().unwrap();
        let doc = dir.path().join("notes.md");
        std::fs::write(&doc, "").unwrap();
        let shell = FakeShell::answering(Ok(()));
        assert_eq!(
            open_with_shell(&shell, &doc, PathKind::File, true),
            Ok(None)
        );
        assert_eq!(shell.calls(), vec![Call::Open(doc)]);

        let dotted = dir.path().join("a.exe.");
        let shell = FakeShell::answering(Ok(()));
        assert!(open_with_shell(&shell, &dotted, PathKind::File, true).is_err());
        assert!(shell.calls().is_empty());

        let script = dir.path().join("build.py");
        std::fs::write(&script, "").unwrap();
        let shell = FakeShell::answering(Ok(()));
        assert_eq!(
            open_with_shell(&shell, &script, PathKind::File, false),
            Ok(None)
        );
        assert_eq!(shell.calls(), vec![Call::Reveal(script)]);
    }

    /// The real shell call: a type nothing registers has no Edit action,
    /// and asking for one reports that (no chooser, no default action)
    /// instead of opening anything.
    #[cfg(windows)]
    #[test]
    fn an_unregistered_type_reports_no_edit_action() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.unregistered-type-for-a-test");
        std::fs::write(&path, "").unwrap();
        assert_eq!(
            shell_execute_verb(EDIT_VERB, &path),
            Err(VerbError::NoAssociation)
        );
    }

    #[cfg(unix)]
    #[test]
    fn default_handler_refuses_executables_and_launchers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("notes.md");
        std::fs::write(&script, "#!/bin/sh").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            default_open_refusal(&script, PathKind::File).is_some(),
            "an executable file is never opened, whatever its name"
        );
        let text = dir.path().join("plain.md");
        std::fs::write(&text, "").unwrap();
        assert!(default_open_refusal(&text, PathKind::File).is_none());
        if cfg!(target_os = "macos") {
            assert!(
                default_open_refusal(Path::new("/Applications/X.app"), PathKind::Dir).is_some()
            );
        }
    }

    /// Captured `docker inspect -f '{{json .Mounts}}'` shape (Docker Desktop
    /// on Windows): a drive bind, a bind reported through the VM's view of
    /// the drive, a named volume and a tmpfs.
    const INSPECT_MOUNTS: &str = r#"[
        {"Type":"bind","Source":"C:\\code\\app","Destination":"/workspace/app","Mode":"","RW":true,"Propagation":"rprivate"},
        {"Type":"bind","Source":"/run/desktop/mnt/host/c/code/wt","Destination":"/workspace/wt","Mode":"","RW":true,"Propagation":"rprivate"},
        {"Type":"volume","Name":"deps","Source":"/var/lib/docker/volumes/deps/_data","Destination":"/workspace/app/node_modules","Driver":"local","Mode":"z","RW":true,"Propagation":""},
        {"Type":"tmpfs","Source":"","Destination":"/scratch","Mode":"","RW":true,"Propagation":""}
    ]"#;

    #[test]
    fn mounts_parse_from_docker_inspect() {
        let mounts = parse_mounts(INSPECT_MOUNTS);
        let pairs: Vec<(&str, &str)> = mounts
            .iter()
            .map(|m| (m.source.as_str(), m.destination.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (r"C:\code\app", "/workspace/app"),
                ("/run/desktop/mnt/host/c/code/wt", "/workspace/wt"),
                ("", "/workspace/app/node_modules"),
                ("", "/scratch"),
            ]
        );
    }

    #[test]
    fn mounts_tolerate_garbage() {
        assert!(parse_mounts("").is_empty());
        assert!(parse_mounts("null").is_empty());
        assert!(parse_mounts("[]").is_empty());
        assert!(parse_mounts("not json").is_empty());
    }
}
