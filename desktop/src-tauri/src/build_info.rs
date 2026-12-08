//! Which build this is: the app's version and the commit it was built from,
//! shown in Settings ▸ About and logged at start, so two installed builds
//! can be told apart.

use serde::Serialize;

/// The commit stamp build.rs set: a short hash, with `-dirty` when the
/// checkout had changes, or `unknown` outside a git checkout.
pub const COMMIT: &str = env!("CHAPPA_BUILD_COMMIT");

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    pub version: String,
    pub commit: String,
}

/// The one-line form the log carries: `<version> (<commit>)`.
pub fn describe(version: &str, commit: &str) -> String {
    format!("{version} ({commit})")
}

/// The version and commit, for the About tab.
#[tauri::command]
pub fn build_info(app: tauri::AppHandle) -> BuildInfo {
    BuildInfo {
        version: app.package_info().version.to_string(),
        commit: COMMIT.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_build_carries_a_commit_stamp() {
        let commit = std::hint::black_box(COMMIT);
        let hash = commit.trim_end_matches("-dirty");
        assert!(
            commit == "unknown"
                || (!hash.is_empty() && hash.chars().all(|c| c.is_ascii_hexdigit())),
            "{commit}"
        );
        assert_eq!(describe("0.1.0", "0123456789ab"), "0.1.0 (0123456789ab)");
    }
}
