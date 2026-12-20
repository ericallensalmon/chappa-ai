//! Where the app keeps its state: the platform's per-user folders, or one
//! folder named by [`PROFILE_DIR_ENV`].
//!
//! The variable gives a run a profile of its own (a demo, a test, a second
//! setup beside the everyday one): its settings, projects, records, logs,
//! crash dumps, control token and endpoint and the webview's storage all live
//! under that folder, and nothing outside it is read or written. The app and
//! this crate resolve the folders here so they cannot disagree about where
//! the control endpoint file is.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Names the folder that holds a separate profile. Unset or empty: the
/// platform folders.
pub const PROFILE_DIR_ENV: &str = "CHAPPA_PROFILE_DIR";

/// Inside a profile folder: settings, projects, records, the coordination
/// database, the control token and endpoint.
pub const CONFIG_SUBDIR: &str = "config";
/// Inside a profile folder: logs, crash reports and dumps.
pub const LOGS_SUBDIR: &str = "logs";
/// Inside a profile folder: the webview's own storage.
pub const WEBVIEW_SUBDIR: &str = "webview";

/// A profile folder's layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    root: PathBuf,
}

impl Profile {
    /// The profile a [`PROFILE_DIR_ENV`] value names, or `None` for an unset
    /// or empty one. A relative value is taken from `cwd`, so the app and
    /// every process it starts (which may run elsewhere) agree on the folder.
    pub fn from_value(value: Option<&OsStr>, cwd: &Path) -> Option<Profile> {
        let value = value.filter(|v| !v.is_empty())?;
        let path = Path::new(value);
        let root = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        Some(Profile { root })
    }

    /// The profile this process's environment names, if any.
    pub fn from_env() -> Option<Profile> {
        let value = std::env::var_os(PROFILE_DIR_ENV)?;
        let cwd = std::env::current_dir().unwrap_or_default();
        Profile::from_value(Some(&value), &cwd)
    }

    /// The folder itself.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Stands in for the platform app-config folder.
    pub fn config_dir(&self) -> PathBuf {
        self.root.join(CONFIG_SUBDIR)
    }

    /// Stands in for the platform app-log folder.
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join(LOGS_SUBDIR)
    }

    /// Stands in for the webview's platform data folder.
    pub fn webview_dir(&self) -> PathBuf {
        self.root.join(WEBVIEW_SUBDIR)
    }
}

/// The platform app-config folder for [`crate::APP_IDENTIFIER`], the one
/// Tauri v2's `app_config_dir` names: `%APPDATA%\<id>` on Windows,
/// `~/Library/Application Support/<id>` on macOS,
/// `$XDG_CONFIG_HOME/<id>` (or `~/.config/<id>`) elsewhere. Ignores
/// [`PROFILE_DIR_ENV`]; see [`config_dir`].
pub fn platform_config_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.unwrap_or_default().join(crate::APP_IDENTIFIER)
}

/// The app-config folder this process should use: the profile's when
/// [`PROFILE_DIR_ENV`] is set, the test channel's own folder in a test or
/// development build, else the platform one.
pub fn config_dir() -> PathBuf {
    config_dir_for(current_profile().as_ref(), platform_config_dir)
}

/// The profile this process uses: the one [`PROFILE_DIR_ENV`] names, else
/// the test channel's own folder when this build belongs to the test
/// channel, else none (the installed app's platform folders).
pub fn current_profile() -> Option<Profile> {
    channel_profile(Profile::from_env(), Channel::current(), test_channel_root)
}

/// [`current_profile`] with its inputs passed in.
pub fn channel_profile(
    named: Option<Profile>,
    channel: Channel,
    test_root: impl FnOnce() -> PathBuf,
) -> Option<Profile> {
    named.or_else(|| match channel {
        Channel::Installed => None,
        Channel::Test => {
            let root = test_root();
            let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
            Profile::from_value(Some(root.as_os_str()), &cwd)
        }
    })
}

/// Build-time: which channel a build belongs to, `installed` or `test`.
/// Read when the build is compiled, never from the running app's
/// environment, so an installed build cannot be talked into the test
/// channel's state or the other way round.
pub const CHANNEL_ENV: &str = "CHAPPA_CHANNEL";

/// At run time, development builds only: `installed` lets a development run
/// use the installed app's state instead of the test channel's.
pub const DEV_STATE_ENV: &str = "CHAPPA_DEV_STATE";

/// The test channel's app identifier: its own start-menu entry, install
/// folder and state folder beside the installed app's.
pub const TEST_IDENTIFIER: &str = "com.chappa-ai.desktop.test";

/// Which app a build is: the installed one, or a test build that runs beside
/// it with state of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Installed,
    Test,
}

impl Channel {
    /// The channel for a build: `built` is [`CHANNEL_ENV`] as the build saw
    /// it, `debug` whether it is a development build, `dev_state` the
    /// running process's [`DEV_STATE_ENV`]. A value the build does not know
    /// is the test channel: a typo never reaches the installed app's state.
    /// A development build is the test channel unless the build named a
    /// channel or the run asks for the installed state.
    pub fn resolve(built: Option<&str>, debug: bool, dev_state: Option<&OsStr>) -> Channel {
        match built.filter(|v| !v.is_empty()) {
            Some("installed") => Channel::Installed,
            Some(_) => Channel::Test,
            None if !debug => Channel::Installed,
            None => match dev_state {
                Some(v) if v == "installed" => Channel::Installed,
                _ => Channel::Test,
            },
        }
    }

    /// This build's channel.
    pub fn current() -> Channel {
        Channel::resolve(
            option_env!("CHAPPA_CHANNEL"),
            cfg!(debug_assertions),
            std::env::var_os(DEV_STATE_ENV).as_deref(),
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Installed => "installed",
            Channel::Test => "test",
        }
    }
}

/// Which platform's folder rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Windows,
    Macos,
    /// Linux and the other freedesktop systems.
    Other,
}

impl Os {
    pub const THIS: Os = if cfg!(windows) {
        Os::Windows
    } else if cfg!(target_os = "macos") {
        Os::Macos
    } else {
        Os::Other
    };
}

/// The installed app's platform folders, as Tauri v2 names them for
/// [`crate::APP_IDENTIFIER`]. Some coincide on some platforms (config and
/// data on Windows and macOS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledDirs {
    pub config: PathBuf,
    pub data: PathBuf,
    pub local_data: PathBuf,
    pub logs: PathBuf,
}

impl InstalledDirs {
    /// Every distinct folder, in a fixed order.
    pub fn all(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for dir in [&self.config, &self.data, &self.local_data, &self.logs] {
            if !out.contains(dir) {
                out.push(dir.clone());
            }
        }
        out
    }
}

/// The per-user base folders for `os`, from `var` (an environment lookup).
struct Bases {
    config: PathBuf,
    data: PathBuf,
    local_data: PathBuf,
    logs: PathBuf,
}

fn bases(os: Os, var: &dyn Fn(&str) -> Option<PathBuf>) -> Bases {
    let home = || var("HOME").unwrap_or_default();
    match os {
        Os::Windows => {
            let roaming = var("APPDATA").unwrap_or_default();
            let local = var("LOCALAPPDATA").unwrap_or_default();
            Bases {
                config: roaming.clone(),
                data: roaming,
                local_data: local.clone(),
                logs: local,
            }
        }
        Os::Macos => {
            let support = home().join("Library").join("Application Support");
            Bases {
                config: support.clone(),
                data: support.clone(),
                local_data: support,
                logs: home().join("Library").join("Logs"),
            }
        }
        Os::Other => {
            let config = var("XDG_CONFIG_HOME").unwrap_or_else(|| home().join(".config"));
            let data = var("XDG_DATA_HOME").unwrap_or_else(|| home().join(".local").join("share"));
            Bases {
                config,
                data: data.clone(),
                local_data: data.clone(),
                logs: data,
            }
        }
    }
}

/// [`installed_dirs`] for `os`, its environment read through `var`.
pub fn installed_dirs_for(os: Os, var: &dyn Fn(&str) -> Option<PathBuf>) -> InstalledDirs {
    let b = bases(os, var);
    let id = crate::APP_IDENTIFIER;
    InstalledDirs {
        config: b.config.join(id),
        data: b.data.join(id),
        local_data: b.local_data.join(id),
        // Tauri v2: `<local data>/<id>/logs` on Windows and Linux,
        // `~/Library/Logs/<id>` on macOS.
        logs: match os {
            Os::Macos => b.logs.join(id),
            _ => b.logs.join(id).join("logs"),
        },
    }
}

/// The installed app's platform folders on this machine.
pub fn installed_dirs() -> InstalledDirs {
    installed_dirs_for(Os::THIS, &env_path)
}

/// [`test_channel_root`] for `os`, its environment read through `var`: the
/// per-machine data folder (it holds the webview's storage too, which has
/// no business roaming), under [`TEST_IDENTIFIER`].
pub fn test_channel_root_for(os: Os, var: &dyn Fn(&str) -> Option<PathBuf>) -> PathBuf {
    bases(os, var).local_data.join(TEST_IDENTIFIER)
}

/// The test channel's state folder on this machine: a profile root, so its
/// settings, projects, records, logs, token, endpoint and webview storage
/// all live under it.
pub fn test_channel_root() -> PathBuf {
    test_channel_root_for(Os::THIS, &env_path)
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Whether one of the two folders holds the other (or they are the same),
/// judged on the paths as written with `.` and `..` worked out, and without
/// regard to case on Windows, where the file system ignores it.
pub fn overlaps(a: &Path, b: &Path) -> bool {
    let (a, b) = (comparable(a), comparable(b));
    if a.as_os_str().is_empty() || b.as_os_str().is_empty() {
        return false;
    }
    a.starts_with(&b) || b.starts_with(&a)
}

/// Whether the two paths name the same folder, judged as [`overlaps`] does.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    !a.as_os_str().is_empty() && comparable(a) == comparable(b)
}

fn comparable(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    if cfg!(windows) {
        PathBuf::from(out.to_string_lossy().to_lowercase())
    } else {
        out
    }
}

/// Why `profile` may not be used by a build of `channel`: a test build (or a
/// development run) whose state folder would lie inside one of the
/// installed app's folders, or hold one, would read and write the installed
/// app's state. `None`: it may.
pub fn channel_refusal(
    channel: Channel,
    profile: Option<&Profile>,
    installed: &InstalledDirs,
) -> Option<String> {
    if channel != Channel::Test {
        return None;
    }
    let Some(profile) = profile else {
        return Some("a test build has no state folder of its own".to_owned());
    };
    installed
        .all()
        .into_iter()
        .filter(|dir| !dir.as_os_str().is_empty())
        .find(|dir| overlaps(profile.root(), dir))
        .map(|dir| {
            format!(
                "this test build's state folder {} overlaps the installed app's folder {}; a test build never uses the installed app's state",
                profile.root().display(),
                dir.display()
            )
        })
}

/// [`config_dir`] with its inputs passed in.
pub fn config_dir_for(profile: Option<&Profile>, platform: impl FnOnce() -> PathBuf) -> PathBuf {
    match profile {
        Some(profile) => profile.config_dir(),
        None => platform(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn cwd() -> PathBuf {
        std::env::temp_dir().join("profile-cwd")
    }

    #[test]
    fn unset_or_empty_value_means_no_profile() {
        assert_eq!(Profile::from_value(None, &cwd()), None);
        assert_eq!(Profile::from_value(Some(OsStr::new("")), &cwd()), None);
    }

    #[test]
    fn absolute_value_is_the_root() {
        let root = std::env::temp_dir().join("demo-profile");
        let profile = Profile::from_value(Some(root.as_os_str()), &cwd()).unwrap();
        assert_eq!(profile.root(), root);
        assert_eq!(profile.config_dir(), root.join("config"));
        assert_eq!(profile.logs_dir(), root.join("logs"));
        assert_eq!(profile.webview_dir(), root.join("webview"));
    }

    #[test]
    fn relative_value_is_taken_from_the_working_folder() {
        let value = OsString::from("demo/profile");
        let profile = Profile::from_value(Some(&value), &cwd()).unwrap();
        assert_eq!(profile.root(), cwd().join("demo").join("profile"));
        assert!(profile.root().is_absolute());
    }

    #[test]
    fn config_dir_uses_the_profile_and_never_asks_the_platform() {
        let root = std::env::temp_dir().join("demo-profile");
        let profile = Profile::from_value(Some(root.as_os_str()), &cwd()).unwrap();
        let dir = config_dir_for(Some(&profile), || panic!("platform folder resolved"));
        assert_eq!(dir, root.join("config"));
    }

    #[test]
    fn config_dir_without_a_profile_is_the_platform_folder() {
        let platform = PathBuf::from("platform-config");
        assert_eq!(config_dir_for(None, || platform.clone()), platform);
    }

    #[test]
    fn platform_folder_is_named_after_the_app() {
        assert!(platform_config_dir().ends_with(crate::APP_IDENTIFIER));
    }

    fn fake_env(name: &str) -> Option<PathBuf> {
        let base = std::env::temp_dir().join("channel-env");
        match name {
            "APPDATA" => Some(base.join("Roaming")),
            "LOCALAPPDATA" => Some(base.join("Local")),
            "HOME" => Some(base.join("home")),
            _ => None,
        }
    }

    #[test]
    fn a_build_names_its_channel_and_an_unknown_name_is_the_test_channel() {
        let r = Channel::resolve;
        assert_eq!(r(Some("installed"), false, None), Channel::Installed);
        assert_eq!(r(Some("installed"), true, None), Channel::Installed);
        assert_eq!(r(Some("test"), false, None), Channel::Test);
        assert_eq!(r(Some("tset"), false, None), Channel::Test);
        // A release build that names nothing is the installed app.
        assert_eq!(r(None, false, None), Channel::Installed);
        assert_eq!(r(Some(""), false, None), Channel::Installed);
        // The run's own variable never moves a release build.
        let installed = OsStr::new("installed");
        assert_eq!(r(Some("test"), false, Some(installed)), Channel::Test);
    }

    #[test]
    fn a_development_run_uses_the_test_channel_unless_told_otherwise() {
        let r = Channel::resolve;
        assert_eq!(r(None, true, None), Channel::Test);
        assert_eq!(r(None, true, Some(OsStr::new("other"))), Channel::Test);
        assert_eq!(
            r(None, true, Some(OsStr::new("installed"))),
            Channel::Installed
        );
    }

    #[test]
    fn the_test_channel_is_a_profile_and_a_named_profile_still_wins() {
        let root = std::env::temp_dir().join("test-channel-root");
        let p = channel_profile(None, Channel::Test, || root.clone()).unwrap();
        assert_eq!(p.root(), root);
        assert_eq!(
            channel_profile(None, Channel::Installed, || panic!("asked")),
            None
        );
        let named = Profile::from_value(Some(OsStr::new("named")), &cwd());
        assert_eq!(
            channel_profile(named.clone(), Channel::Test, || panic!("asked")),
            named
        );
    }

    #[test]
    fn a_test_channel_folder_lies_outside_every_installed_folder() {
        for os in [Os::Windows, Os::Macos, Os::Other] {
            let installed = installed_dirs_for(os, &fake_env);
            let root = test_channel_root_for(os, &fake_env);
            let profile = Profile::from_value(Some(root.as_os_str()), &cwd()).unwrap();
            for dir in installed.all() {
                assert!(!overlaps(&root, &dir), "{os:?}: {}", dir.display());
                for sub in [
                    profile.config_dir(),
                    profile.logs_dir(),
                    profile.webview_dir(),
                ] {
                    assert!(!sub.starts_with(&dir), "{os:?}: {}", sub.display());
                }
            }
            assert_eq!(
                channel_refusal(Channel::Test, Some(&profile), &installed),
                None
            );
        }
    }

    #[test]
    fn a_test_build_refuses_a_state_folder_inside_the_installed_apps() {
        let installed = installed_dirs_for(Os::THIS, &fake_env);
        let inside = installed.config.join("sub");
        let dotted = installed.config.join("x").join("..").join(".");
        let holding = installed.config.parent().unwrap().to_path_buf();
        for root in [installed.config.clone(), inside, dotted, holding] {
            let profile = Profile::from_value(Some(root.as_os_str()), &cwd()).unwrap();
            assert!(
                channel_refusal(Channel::Test, Some(&profile), &installed).is_some(),
                "{}",
                root.display()
            );
            // The installed app may use its own folders.
            assert_eq!(
                channel_refusal(Channel::Installed, Some(&profile), &installed),
                None
            );
        }
        if cfg!(windows) {
            let upper = PathBuf::from(installed.config.to_string_lossy().to_uppercase());
            let profile = Profile::from_value(Some(upper.as_os_str()), &cwd()).unwrap();
            assert!(channel_refusal(Channel::Test, Some(&profile), &installed).is_some());
        }
    }

    #[test]
    fn installed_folders_follow_the_platform_rules() {
        let w = installed_dirs_for(Os::Windows, &fake_env);
        let base = std::env::temp_dir().join("channel-env");
        assert_eq!(w.config, base.join("Roaming").join(crate::APP_IDENTIFIER));
        assert_eq!(w.config, w.data);
        assert_eq!(w.local_data, base.join("Local").join(crate::APP_IDENTIFIER));
        assert_eq!(w.logs, w.local_data.join("logs"));
        let l = installed_dirs_for(Os::Other, &fake_env);
        assert_eq!(
            l.config,
            base.join("home")
                .join(".config")
                .join(crate::APP_IDENTIFIER)
        );
        assert_eq!(
            l.data,
            base.join("home")
                .join(".local")
                .join("share")
                .join(crate::APP_IDENTIFIER)
        );
        let m = installed_dirs_for(Os::Macos, &fake_env);
        assert_eq!(
            m.logs,
            base.join("home")
                .join("Library")
                .join("Logs")
                .join(crate::APP_IDENTIFIER)
        );
        assert_eq!(m.all().len(), 2);
    }
}
