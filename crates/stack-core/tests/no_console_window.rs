//! The app runs without a console, so every console program it starts in
//! the background (git, docker, icacls, a scanner, a probe) must be started
//! through [`stack_core::child_env::no_window`] or it flashes a console
//! window. This reads the sources of the code that runs inside the app and
//! fails on a program started without it.
//!
//! It covers the crates' `src/`, which is what the app runs. Build scripts
//! and their helpers under a crate's `build/` folder are out of scope: they
//! run at build time, on the builder's own checkout, not in the app.

use std::path::{Path, PathBuf};

/// The crates whose code runs in the app's own process.
const IN_APP: [&str; 5] = [
    "desktop/src-tauri/src",
    "crates/stack-core/src",
    "crates/project-model/src",
    "crates/person-gate/src",
    "crates/forge/src",
];

/// Files whose programs never start on Windows, or only in tests.
const EXEMPT: [(&str, &str); 3] = [
    ("desktop/src-tauri/src/run_as.rs", "Unix accounts only"),
    (
        "desktop/src-tauri/src/login_path.rs",
        "the Unix login shell only",
    ),
    ("crates/stack-core/src/test_support.rs", "tests only"),
];

/// How many lines after `Command::new(` the helper may come.
const WITHIN: usize = 30;

/// The helper, or a runner that applies it to the command it is handed
/// (stack-core's scanner `process::run`, the scanner's own `run` around it,
/// the desktop's `run_bounded`).
const GUARDS: [&str; 4] = [
    "no_window",
    "process::run(",
    "self.run(cmd",
    "run_bounded(cmd",
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The `Command::new(` lines of `text` outside test code that are not
/// followed by the no-window helper.
fn unguarded(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.lines().collect();
    // Test modules sit at the end of a file.
    let end = lines
        .iter()
        .position(|l| l.trim() == "#[cfg(test)]")
        .unwrap_or(lines.len());
    let mut out = Vec::new();
    for i in 0..end {
        let line = lines[i];
        if !line.contains("Command::new(") || line.trim_start().starts_with("//") {
            continue;
        }
        let test_only = lines[i.saturating_sub(4)..i]
            .iter()
            .any(|l| l.contains("cfg(all(test") || l.contains("cfg(test)"));
        if test_only {
            continue;
        }
        // A runner may wrap the command where it is made (`run(Command::new(..))`).
        let guarded = lines[i.saturating_sub(2)..(i + WITHIN).min(lines.len())]
            .iter()
            .any(|l| GUARDS.iter().any(|g| l.contains(g)));
        if !guarded {
            out.push((i + 1, line.trim().to_string()));
        }
    }
    out
}

#[test]
fn every_program_the_app_starts_in_the_background_has_no_console_window() {
    // The repository root, two levels above this crate.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap();
    let mut files = Vec::new();
    for dir in IN_APP {
        rust_files(&root.join(dir), &mut files);
    }
    assert!(files.len() > 20, "the sources were not found");
    let mut missing = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if EXEMPT.iter().any(|(f, _)| *f == rel) {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (line, code) in unguarded(&text) {
            missing.push(format!("{rel}:{line}: {code}"));
        }
    }
    assert!(
        missing.is_empty(),
        "started without stack_core::child_env::no_window:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_check_finds_a_program_started_without_the_helper() {
    let plain = "fn f() {\n    let out = Command::new(\"git\").output();\n}\n";
    assert_eq!(unguarded(plain).len(), 1);
    let guarded =
        "fn f() {\n    let mut cmd = Command::new(\"git\");\n    no_window(&mut cmd);\n}\n";
    assert!(unguarded(guarded).is_empty());
    let in_tests = "#[cfg(test)]\nmod tests {\n    fn f() { Command::new(\"git\"); }\n}\n";
    assert!(unguarded(in_tests).is_empty());
}
