//! The app's log file.
//!
//! Every build writes one, in the app's own log folder (a private folder
//! launched agents are told to refuse): an internal error answers its
//! caller with a reference only, and the log is where the detail behind it
//! lives. The file is size-capped and rotated, so it cannot grow without
//! bound. Development builds also echo the log to stdout.

use std::path::PathBuf;

use tauri::State;

/// One log file's size before it is rotated.
pub const MAX_FILE_BYTES: u128 = 1024 * 1024;
/// How many rotated files are kept beside the live one.
pub const KEEP_ROTATED: usize = 4;

/// What the log plugin is set up with: kept apart from the plugin so the
/// choice can be checked without a running app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogPlan {
    pub level: log::LevelFilter,
    /// Also to stdout.
    pub stdout: bool,
    /// The folder the file goes in.
    pub folder: PathBuf,
    pub max_file_bytes: u128,
    pub keep_rotated: usize,
}

/// The plan for this build: `debug` = a development build.
pub fn plan(folder: PathBuf, debug: bool) -> LogPlan {
    LogPlan {
        level: log::LevelFilter::Info,
        stdout: debug,
        folder,
        max_file_bytes: MAX_FILE_BYTES,
        keep_rotated: KEEP_ROTATED,
    }
}

/// The log plugin for `plan`.
pub fn plugin<R: tauri::Runtime>(plan: &LogPlan) -> tauri::plugin::TauriPlugin<R> {
    use tauri_plugin_log::{Builder, RotationStrategy, Target, TargetKind};
    let mut targets = vec![Target::new(TargetKind::Folder {
        path: plan.folder.clone(),
        file_name: None,
    })];
    if plan.stdout {
        targets.push(Target::new(TargetKind::Stdout));
    }
    Builder::default()
        .level(plan.level)
        // The plugin's default file target is the platform log folder;
        // name the resolved one instead.
        .clear_targets()
        .targets(targets)
        .max_file_size(plan.max_file_bytes)
        .rotation_strategy(RotationStrategy::KeepSome(plan.keep_rotated))
        .build()
}

/// The log folder, for the settings action that opens it.
pub struct LogDir(pub PathBuf);

/// Open the log folder in the system file manager.
#[tauri::command]
pub fn open_log_folder(dir: State<'_, LogDir>) -> Result<(), String> {
    project_model::atomic::ensure_private_dir(&dir.0)?;
    tauri_plugin_opener::open_path(&dir.0, None::<&str>)
        .map_err(|e| format!("cannot open the log folder: {e}"))
}

/// The detail behind an internal error's reference, for the app's "Copy
/// details": `None` when it is no longer remembered (it is still in the
/// log file).
#[tauri::command]
pub fn error_detail(reference: String) -> Option<String> {
    crate::error_ref::lookup(reference.trim()).map(|e| {
        format!(
            "ref {} (answered {}, unix ms {}): {}",
            e.reference, e.status, e.at_ms, e.detail
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A release build writes the log file too, capped and rotated, at a
    /// level that keeps every warning and error; only development builds
    /// add stdout.
    #[test]
    fn every_build_writes_a_capped_log_file() {
        let folder = PathBuf::from("logs");
        let release = plan(folder.clone(), false);
        assert_eq!(release.folder, folder);
        assert!(!release.stdout);
        assert!(release.level >= log::LevelFilter::Warn);
        assert!(release.max_file_bytes > 0 && release.max_file_bytes <= 8 * 1024 * 1024);
        assert!(release.keep_rotated >= 1 && release.keep_rotated <= 8);
        let debug = plan(folder.clone(), true);
        assert!(debug.stdout);
        assert_eq!(debug.folder, folder);
    }
}
