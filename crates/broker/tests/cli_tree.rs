//! A CLI call that runs past its timeout ends with everything it started,
//! not only the program itself.
//!
//! The program is this test binary run again: `tree_parent` starts
//! `tree_beat` (which appends to a file in the call's profile folder every
//! 50 ms) and then sleeps far past the call's timeout. After the timeout no
//! beat may land any more. The two helpers do nothing unless the broker's
//! profile variable is set, so a plain `--ignored` run passes them by.

use std::path::{Path, PathBuf};
use std::time::Duration;

use broker::policy::CliDef;

/// The variable the service names in `profile_env`: the broker points it at
/// the call's profile folder.
const PROFILE_VAR: &str = "BROKER_TREE_PROFILE";

fn beat_file(profile: &Path) -> PathBuf {
    profile.join("beat")
}

fn helper_args(name: &str) -> Vec<String> {
    vec![
        name.to_owned(),
        "--exact".to_owned(),
        "--ignored".to_owned(),
        "--test-threads=1".to_owned(),
    ]
}

#[test]
#[ignore = "a helper the tree test runs as the call's program"]
// The started process is left running on purpose: the timeout must end it.
#[allow(clippy::zombie_processes)]
fn tree_parent() {
    if std::env::var_os(PROFILE_VAR).is_none() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let _child = std::process::Command::new(exe)
        .args(helper_args("tree_beat"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

#[test]
#[ignore = "a helper the tree test's program starts and leaves running"]
fn tree_beat() {
    let Some(profile) = std::env::var_os(PROFILE_VAR) else {
        return;
    };
    use std::io::Write as _;
    let path = beat_file(Path::new(&profile));
    // Bounded, so a leak in a broken build still ends by itself.
    for _ in 0..600 {
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = f.write_all(b".");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// The timeout ends the program's whole tree: a process it started keeps
/// beating if only the program itself is killed (Unix: its process group;
/// Windows: the job object it runs in).
#[test]
fn a_timed_out_cli_call_ends_everything_it_started() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    let def = CliDef {
        program: std::env::current_exe().unwrap().display().to_string(),
        login: vec![],
        profile_env: vec![PROFILE_VAR.to_owned()],
        timeout: Some(3),
        output_cap: None,
    };
    let reply = broker::cli::run(&def, &helper_args("tree_parent"), &profile).unwrap();
    assert!(reply.timed_out, "{reply:?}");
    let beat = beat_file(&profile);
    // The started process was running before the timeout; otherwise this
    // test would prove nothing.
    assert!(len(&beat) > 0, "the started process never beat: {reply:?}");
    std::thread::sleep(Duration::from_millis(400));
    let before = len(&beat);
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        len(&beat),
        before,
        "a process the timed-out call started is still running"
    );
}
