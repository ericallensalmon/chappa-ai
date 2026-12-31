//! The crate stays pure: no store, file, network, process, thread, clock
//! or randomness, in its own code or in what it depends on. Its decisions
//! are replayed by every engine, so anything they read must come in as a
//! value.

use std::path::Path;

/// What the crate may depend on. `stack-core` is read for its YAML reader
/// and one branch-name rule only (see [`STACK_CORE_USES`]).
const DEPENDENCIES: [&str; 3] = ["serde_json", "sha2", "stack-core"];

/// The parts of `stack-core` the crate may name: pure functions.
const STACK_CORE_USES: [&str; 2] = ["stack_core::yaml", "stack_core::workspace::is_valid_branch"];

/// Paths and names that reach outside a pure computation.
const FORBIDDEN: [&str; 17] = [
    "std::fs",
    "std::net",
    "std::process",
    "std::thread",
    "std::time",
    "std::env",
    "std::io",
    "std::os",
    "std::{",
    "SystemTime",
    "Instant",
    "rusqlite",
    "getrandom",
    "rand::",
    "tokio",
    "extern crate",
    "include_bytes!(\"/",
];

/// Everything in `source` (a file named `name`) that breaks the rules.
fn source_findings(name: &str, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (i, line) in source.lines().enumerate() {
        for f in FORBIDDEN {
            if line.contains(f) {
                out.push(format!("{name}:{}: `{f}` in `{}`", i + 1, line.trim()));
            }
        }
        let mut rest = line;
        while let Some(at) = rest.find("stack_core::") {
            let tail = &rest[at..];
            if !STACK_CORE_USES.iter().any(|u| tail.starts_with(u)) {
                out.push(format!("{name}:{}: `{}`", i + 1, line.trim()));
            }
            rest = &tail["stack_core::".len()..];
        }
    }
    out
}

/// Everything in a `Cargo.toml` that breaks the rules: a dependency not
/// listed, any build script or target-specific dependency.
fn manifest_findings(manifest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut section = String::new();
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(|c| c == '[' || c == ']').to_owned();
            if section.starts_with("target.") || section == "build-dependencies" {
                out.push(format!("section [{section}]"));
            }
            continue;
        }
        if section == "package" && line.starts_with("build") {
            out.push(format!("a build script: {line}"));
        }
        if section == "dependencies" {
            let name = line.split(['=', '.']).next().unwrap_or("").trim();
            if !DEPENDENCIES.contains(&name) {
                out.push(format!("the dependency `{name}`"));
            }
        }
        if section.starts_with("dependencies.") {
            out.push(format!("section [{section}]"));
        }
    }
    out
}

fn sources(dir: &Path, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            out.push((path.display().to_string(), text));
        }
    }
}

#[test]
fn the_automation_crate_stays_pure() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut findings =
        manifest_findings(&std::fs::read_to_string(root.join("Cargo.toml")).unwrap());
    assert!(
        !root.join("build.rs").exists(),
        "the crate has a build script"
    );
    let mut files = Vec::new();
    sources(&root.join("src"), &mut files);
    assert!(
        files.iter().any(|(n, _)| n.ends_with("decide.rs")),
        "the decisions were not read: {files:?}",
        files = files.iter().map(|(n, _)| n).collect::<Vec<_>>()
    );
    for (name, text) in &files {
        findings.extend(source_findings(name, text));
    }
    assert!(
        findings.is_empty(),
        "the crate is not pure:\n{}",
        findings.join("\n")
    );
}

/// The check itself sees what it must: each kind of breach it looks for.
#[test]
fn the_purity_check_finds_each_kind_of_breach() {
    for bad in [
        "use std::fs::read;",
        "let t = std::time::Instant::now();",
        "use std::{fs, io};",
        "std::thread::spawn(|| ());",
        "let c = rusqlite::Connection::open_in_memory();",
        "stack_core::process::spawn();",
    ] {
        assert!(!source_findings("x.rs", bad).is_empty(), "{bad}");
    }
    assert!(source_findings("x.rs", "use stack_core::yaml::Value;").is_empty());
    assert!(source_findings("x.rs", "use std::collections::BTreeMap;").is_empty());
    let manifest =
        "[package]\nname = \"x\"\n[dependencies]\nserde_json = \"1\"\nrusqlite = \"0.3\"\n";
    assert_eq!(
        manifest_findings(manifest),
        vec!["the dependency `rusqlite`"]
    );
    assert!(!manifest_findings("[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n").is_empty());
}
