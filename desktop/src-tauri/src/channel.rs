//! The test channel beside the installed app: what a test build (or a
//! development run) does differently, and the in-app "Start test from my
//! settings".
//!
//! A test build keeps all of its state in a folder of its own (see
//! [`chappa_ai_mcp::profile::Channel`]). It can take a copy of the
//! installed app's state into that folder when the person asks, with the
//! person's key: the copy carries the installed app's trust decisions, the
//! gate's records and the control token, so the test build asks for exactly
//! what the installed app asks for. Nothing ever flows back: the installed
//! app's folders are only read.

use std::path::{Path, PathBuf};

use chappa_ai_mcp::profile::{self, Channel, InstalledDirs};
use person_gate::grant::ActionKind;
use project_model::state_split::{self, Part, Report};
use serde::Serialize;

use crate::touch_gate::Action;

/// What the person reads in the waiting list and the key prompt.
const SPLIT_DESCRIPTION: &str =
    "Replace this test build's state with a copy of the installed app's settings, projects and trust decisions";

/// The parts a split copies: the installed app's config folder, and its
/// data folder where that is a separate one. A folder that does not exist
/// is left out (the data folder is created only when first used).
pub fn split_parts(installed: &InstalledDirs) -> Vec<Part<'static>> {
    let mut parts = vec![Part {
        source: installed.config.clone(),
        into: profile::CONFIG_SUBDIR,
        skip: state_split::NEVER_COPIED_CONFIG,
    }];
    if installed.data != installed.config && installed.data.is_dir() {
        parts.push(Part {
            source: installed.data.clone(),
            into: crate::profile::DATA_SUBDIR,
            skip: state_split::NEVER_COPIED_DATA,
        });
    }
    parts
}

/// The gated action a split asks the key for.
fn split_hash(parts: &[Part<'_>], root: &Path) -> String {
    let sources: Vec<&Path> = parts.iter().map(|p| p.source.as_path()).collect();
    crate::touch_gate::content_hash(&("split-test-state", sources, root))
}

/// Stage a copy of the installed app's state for the test channel. Refused
/// outside the test channel, for any folder but the test channel's own, and
/// until the person's key approves it; the installed app's folders are only
/// read. The copy takes the test state's place when the test build next
/// starts.
pub fn split(
    channel: Channel,
    root: Option<&Path>,
    test_root: &Path,
    installed: &InstalledDirs,
    require: &dyn Fn(&Action<'_>) -> Result<(), String>,
) -> Result<Report, String> {
    if channel != Channel::Test {
        return Err("only a test build takes a copy of the installed app's state".to_owned());
    }
    let Some(root) = root else {
        return Err("this run has no state folder of its own".to_owned());
    };
    if !profile::same_folder(root, test_root) {
        return Err(format!(
            "this run keeps its state in {}, not in the test channel's folder {}; a copy of the installed app's state goes only there",
            root.display(),
            test_root.display()
        ));
    }
    let forbidden = installed.all();
    if let Some(dir) = forbidden
        .iter()
        .find(|d| !d.as_os_str().is_empty() && profile::overlaps(root, d))
    {
        return Err(format!(
            "{} overlaps the installed app's folder {}",
            root.display(),
            dir.display()
        ));
    }
    if !installed.config.is_dir() {
        return Err(format!(
            "the installed app has no settings on this computer yet ({} does not exist)",
            installed.config.display()
        ));
    }
    let parts = split_parts(installed);
    if let Some(why) = state_split::refusal(&parts, root, &forbidden) {
        return Err(why);
    }
    let target = root.display().to_string();
    require(&Action {
        kind: ActionKind::SplitTestState,
        target: &target,
        content_hash: &split_hash(&parts, root),
        description: SPLIT_DESCRIPTION,
    })?;
    state_split::stage(&parts, root, &forbidden)
}

/// Before anything opens a file in the test channel's folder: a copy staged
/// by the last run takes its place. A failure leaves the copy waiting and
/// the current state in use.
pub fn apply_pending_split(profile: Option<&chappa_ai_mcp::profile::Profile>) {
    if Channel::current() != Channel::Test {
        return;
    }
    let Some(profile) = profile else { return };
    let retry = state_split::retrying(20, std::time::Duration::from_millis(250));
    match state_split::apply_pending(profile.root(), &retry) {
        Ok(state_split::Applied::Replaced) => eprintln!(
            "[channel] the copy of the installed app's state is now this test build's state ({}); the one it replaced is kept in {}",
            profile.root().display(),
            state_split::previous_for(profile.root()).display()
        ),
        Ok(state_split::Applied::Nothing) => {}
        Err(err) => eprintln!("[channel] the staged copy was not put in place: {err}"),
    }
}

/// The state folder's format, checked before any store reads it. A newer
/// format (or one nobody can read) stops the app with the reason; nothing
/// is written.
pub fn check_state_format(config_dir: &Path) {
    use project_model::state_format::{check_and_upgrade, Outcome};
    match check_and_upgrade(config_dir) {
        Ok(Outcome::Upgraded { from }) => log::info!(
            "[state] upgraded {} from state format {from} to {}",
            config_dir.display(),
            project_model::state_format::CURRENT
        ),
        Ok(_) => {}
        Err(refusal) => refuse_to_start(
            "This version cannot open its settings",
            &refusal.message(config_dir),
        ),
    }
}

/// Stop the app before it starts, telling the person why: on standard
/// error, and in a system message box where there is one.
pub fn refuse_to_start(title: &str, message: &str) -> ! {
    eprintln!("{title}: {message}");
    log::error!("{title}: {message}");
    show_message(title, message);
    std::process::exit(2)
}

#[cfg(windows)]
fn show_message(title: &str, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let (text, caption) = (wide(message), wide(title));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call;
    // no owner window.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(target_os = "macos")]
fn show_message(title: &str, message: &str) {
    use stack_core::child_env::no_window;
    // The words are arguments, never part of the script.
    let mut cmd = std::process::Command::new("osascript");
    let _ = no_window(&mut cmd)
        .args([
            "-e",
            "on run argv",
            "-e",
            "display alert (item 1 of argv) message (item 2 of argv) as critical",
            "-e",
            "end run",
            title,
            message,
        ])
        .status();
}

#[cfg(all(unix, not(target_os = "macos")))]
fn show_message(title: &str, message: &str) {
    use stack_core::child_env::no_window;
    let mut zenity = std::process::Command::new("zenity");
    let shown = no_window(&mut zenity)
        .args([
            "--error",
            "--no-markup",
            "--title",
            title,
            "--text",
            message,
        ])
        .status()
        .is_ok_and(|s| s.success());
    if !shown {
        let mut kdialog = std::process::Command::new("kdialog");
        let _ = no_window(&mut kdialog)
            .args(["--title", title, "--error", message])
            .status();
    }
}

#[cfg(not(any(windows, unix)))]
fn show_message(_title: &str, _message: &str) {}

/// A test build's window title carries the channel, so it is never taken
/// for the installed app.
pub fn titled(title: &str) -> String {
    if title.ends_with(" Test") {
        title.to_owned()
    } else {
        format!("{title} Test")
    }
}

// ---- Tauri commands ---------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelInfo {
    /// installed | test
    pub channel: &'static str,
    /// This run's own state folder, when it has one.
    pub state_folder: Option<String>,
    /// The installed app's settings folder (what a split copies).
    pub installed_folder: String,
    /// Whether this run can take a copy of the installed app's state (a
    /// test build in its own folder).
    pub can_split: bool,
    /// A copy is staged and takes effect at the next start.
    pub split_pending: bool,
}

fn info() -> ChannelInfo {
    let channel = Channel::current();
    let root = profile::current_profile().map(|p| p.root().to_path_buf());
    let test_root = profile::test_channel_root();
    let installed = profile::installed_dirs();
    ChannelInfo {
        channel: channel.as_str(),
        can_split: channel == Channel::Test
            && root
                .as_deref()
                .is_some_and(|r| profile::same_folder(r, &test_root)),
        split_pending: root.as_deref().is_some_and(|r| {
            state_split::incoming_for(r)
                .join(state_split::COMPLETE_FILE)
                .is_file()
        }),
        state_folder: root.map(|r| r.display().to_string()),
        installed_folder: installed.config.display().to_string(),
    }
}

#[tauri::command]
pub fn channel_info() -> ChannelInfo {
    info()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitDone {
    pub files: u64,
    pub skipped: Vec<String>,
    pub info: ChannelInfo,
}

/// "Start test from my settings": stage a copy of the installed app's
/// state, with the person's key (see [`split`]).
#[tauri::command]
pub async fn split_test_state(window: tauri::Window) -> Result<SplitDone, String> {
    crate::sources::main_window_only(&window)?;
    tauri::async_runtime::spawn_blocking(|| {
        let root: Option<PathBuf> = profile::current_profile().map(|p| p.root().to_path_buf());
        let report = split(
            Channel::current(),
            root.as_deref(),
            &profile::test_channel_root(),
            &profile::installed_dirs(),
            &crate::touch_gate::require,
        )?;
        Ok(SplitDone {
            files: report.files,
            skipped: report.skipped,
            info: info(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Fixture {
        _dir: tempfile::TempDir,
        installed: InstalledDirs,
        test_root: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let config = base.join("Roaming").join("installed");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("control_token"), "token").unwrap();
        std::fs::write(config.join("projects.json"), "[]").unwrap();
        let local = base.join("Local").join("installed");
        Fixture {
            installed: InstalledDirs {
                config: config.clone(),
                data: config,
                local_data: local.clone(),
                logs: local.join("logs"),
            },
            test_root: base.join("Local").join("installed.test"),
            _dir: dir,
        }
    }

    fn allow(_: &Action<'_>) -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn only_a_test_build_can_take_a_copy_of_the_installed_state() {
        let f = fixture();
        let asked = Cell::new(false);
        let err = split(
            Channel::Installed,
            Some(&f.test_root),
            &f.test_root,
            &f.installed,
            &|_| {
                asked.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(err.contains("only a test build"), "{err}");
        assert!(!asked.get());
        assert!(!state_split::incoming_for(&f.test_root).exists());
    }

    #[test]
    fn copying_the_installed_state_into_the_test_channel_needs_the_key() {
        let f = fixture();
        let seen = std::cell::RefCell::new(None);
        let err = split(
            Channel::Test,
            Some(&f.test_root),
            &f.test_root,
            &f.installed,
            &|a| {
                *seen.borrow_mut() = Some((a.kind, a.target.to_owned()));
                Err("touch-required: waiting".to_owned())
            },
        )
        .unwrap_err();
        assert!(err.starts_with("touch-required:"), "{err}");
        assert_eq!(
            *seen.borrow(),
            Some((
                ActionKind::SplitTestState,
                f.test_root.display().to_string()
            ))
        );
        assert!(ActionKind::SplitTestState.is_security_change());
        assert!(!crate::touch_gate::is_kept(ActionKind::SplitTestState));
        assert!(!state_split::incoming_for(&f.test_root).exists());
        // Approved: the copy is staged, the installed state untouched.
        let report = split(
            Channel::Test,
            Some(&f.test_root),
            &f.test_root,
            &f.installed,
            &allow,
        )
        .unwrap();
        assert_eq!(report.files, 2);
        let staged = state_split::incoming_for(&f.test_root);
        assert_eq!(
            std::fs::read_to_string(staged.join("config").join("control_token")).unwrap(),
            "token"
        );
        assert_eq!(std::fs::read_dir(&f.installed.config).unwrap().count(), 2);
    }

    #[test]
    fn a_copy_of_the_installed_state_goes_only_into_the_test_channels_own_folder() {
        let f = fixture();
        let asked = Cell::new(false);
        let ask = |_: &Action<'_>| {
            asked.set(true);
            Ok(())
        };
        let elsewhere = f.test_root.with_file_name("demo-profile");
        let inside = f.installed.config.join("nested");
        for root in [elsewhere.as_path(), inside.as_path()] {
            let err =
                split(Channel::Test, Some(root), &f.test_root, &f.installed, &ask).unwrap_err();
            assert!(!err.is_empty());
            assert!(!state_split::incoming_for(root).exists());
        }
        // The test channel's folder itself, named inside the installed app's
        // folder, is refused too.
        let err = split(Channel::Test, Some(&inside), &inside, &f.installed, &ask).unwrap_err();
        assert!(err.contains("overlaps"), "{err}");
        assert!(split(Channel::Test, None, &f.test_root, &f.installed, &ask).is_err());
        assert!(!asked.get());
    }

    #[test]
    fn a_test_builds_title_names_the_channel_once() {
        assert_eq!(titled("Chappa'Ai"), "Chappa'Ai Test");
        assert_eq!(titled("Chappa'Ai Test"), "Chappa'Ai Test");
    }
}
