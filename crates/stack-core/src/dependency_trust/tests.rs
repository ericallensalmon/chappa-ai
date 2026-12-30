use super::*;

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn write(dir: &Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn set_for(root: &Path, cwd: &Path, line: &str) -> ContentSet {
    let mut set = ContentSet::new();
    add_dependency_files(&mut set, root, cwd, &words(line));
    set
}

fn keys(set: &ContentSet) -> Vec<(String, bool)> {
    set.entries()
        .map(|(k, s)| (k.to_owned(), matches!(s, FileState::File { .. })))
        .collect()
}

fn npm_lock(packages: &str) -> String {
    format!(
        r#"{{
  "name": "app",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {{
    "": {{ "name": "app", "dependencies": {{ "left": "^1.0.0" }} }}{packages}
  }}
}}
"#
    )
}

const LEFT: &str = r#",
    "node_modules/left": { "version": "1.0.0", "resolved": "https://registry.npmjs.org/left/-/left-1.0.0.tgz", "integrity": "sha512-aaa" }"#;

fn warns(now: &str, before: Option<&str>) -> Vec<String> {
    let now = parse(Format::NpmLock, now, None);
    let before = before.map(|b| parse(Format::NpmLock, b, None));
    findings(&now, before.as_ref()).warn
}

#[test]
fn a_package_manager_is_found_at_a_command_position_only() {
    let found = |line: &str| ecosystems_in_command(&words(line));
    for line in [
        "npm run dev",
        "npx tauri dev",
        "C:\\tools\\node\\npm.cmd install",
        "cmd /c pnpm.exe install",
        "sh -c \"yarn install\"",
        "NODE_ENV=dev bun run dev",
        "cd ui && npm ci",
    ] {
        assert_eq!(found(line), BTreeSet::from([Ecosystem::Node]), "{line}");
    }
    assert_eq!(
        found("cargo run -p app"),
        BTreeSet::from([Ecosystem::Cargo])
    );
    for line in [
        "pip3.12 install -r requirements.txt",
        "python -m pip install x",
        "uv sync",
        "poetry install",
    ] {
        assert_eq!(found(line), BTreeSet::from([Ecosystem::Python]), "{line}");
    }
    for line in ["echo npm", "node scripts/serve.mjs", "git pull", "make dev"] {
        assert!(found(line).is_empty(), "{line}");
    }
    assert!(ecosystems_in_script("#!/bin/sh\nset -e\nnpm install\n").contains(&Ecosystem::Node));
}

/// A command that runs a package manager covers the manifest, lockfile and
/// settings in its folder and in the workspace folders above it up to the
/// repository's top; the lockfiles that are not there are recorded as
/// missing; a script the command runs counts when it calls one.
#[test]
fn the_files_of_a_package_manager_command_join_its_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let top = tmp.path();
    std::fs::create_dir_all(top.join(".git")).unwrap();
    write(top, "package.json", "{\"workspaces\": [\"app\"]}\n");
    write(top, "package-lock.json", &npm_lock(LEFT));
    write(top, "app/package.json", "{\"name\": \"app\"}\n");
    write(top, "app/.npmrc", "registry=https://registry.npmjs.org/\n");
    write(top, "app/dev.sh", "#!/bin/sh\nexec npm run dev\n");
    write(top, "app/serve.mjs", "console.log(1)\n");
    let root = top.join("app");
    let set = set_for(&root, &root, "npm run dev");
    let got = keys(&set);
    for (key, file) in [
        ("package.json", true),
        (".npmrc", true),
        ("package-lock.json", false),
        ("yarn.lock", false),
        ("../package.json", true),
        ("../package-lock.json", true),
    ] {
        assert!(got.contains(&(key.to_owned(), file)), "{key} in {got:?}");
        assert!(set.is_dependency_file(key));
    }
    assert!(!got.iter().any(|(k, _)| k == "../yarn.lock"), "{got:?}");
    // Through a script the command runs.
    assert_eq!(keys(&set_for(&root, &root, "sh ./dev.sh")), got);
    // A command that runs no package manager is not touched.
    assert!(set_for(&root, &root, "node serve.mjs").is_empty());
    assert!(set_for(&root, &root, "echo npm").is_empty());
}

#[test]
fn a_cargo_command_covers_the_manifest_lockfile_and_cargo_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(root, "Cargo.toml", "[package]\nname = \"x\"\n");
    write(root, "Cargo.lock", "version = 3\n");
    write(
        root,
        ".cargo/config.toml",
        "[registry]\ntoken = \"cio_secret\"\n",
    );
    let got = keys(&set_for(root, root, "cargo run"));
    assert_eq!(
        got,
        [
            (".cargo/config".to_owned(), false),
            (".cargo/config.toml".to_owned(), true),
            ("Cargo.lock".to_owned(), true),
            ("Cargo.toml".to_owned(), true),
        ]
    );
}

#[test]
fn a_new_install_script_package_is_flagged() {
    let with = |extra: &str| npm_lock(&format!("{LEFT}{extra}"));
    let esbuild = r#",
    "node_modules/esbuild": { "version": "0.21.5", "resolved": "https://registry.npmjs.org/esbuild/-/esbuild-0.21.5.tgz", "integrity": "sha512-b", "hasInstallScript": true }"#;
    let before = with("");
    let now = with(esbuild);
    let w = warns(&now, Some(&before));
    assert!(
        w.iter()
            .any(|l| l == "runs an install script: esbuild@0.21.5"),
        "{w:?}"
    );
    // Trusted with it already: nothing new to say.
    assert!(warns(&now, Some(&now)).is_empty());
    // A package that gains one is flagged as gaining it.
    let quiet = with(&esbuild.replace(", \"hasInstallScript\": true", ""));
    let gained = warns(&now, Some(&quiet));
    assert!(
        gained
            .iter()
            .any(|l| l == "now runs an install script: esbuild@0.21.5"),
        "{gained:?}"
    );
    // A Cargo manifest that starts building with a build script.
    let cargo = |extra: &str| {
        parse(
            Format::CargoToml,
            &format!("[package]\nname = \"x\"\n{extra}"),
            None,
        )
    };
    let f = findings(
        &cargo("build = \"gen.rs\"\n[build-dependencies]\ncc = \"1\"\n"),
        Some(&cargo("")),
    );
    assert!(f.warn.iter().any(|l| l.contains("build script")), "{f:?}");
    assert!(
        f.warn.iter().any(|l| l.contains("build dependency `cc`")),
        "{f:?}"
    );
    // A lifecycle script in a manifest.
    let pj = |scripts: &str| {
        parse(
            Format::PackageJson,
            &format!("{{\"scripts\": {{{scripts}}}}}"),
            None,
        )
    };
    let f = findings(
        &pj("\"postinstall\": \"node x.js\", \"dev\": \"vite\""),
        Some(&pj("\"dev\": \"vite\"")),
    );
    assert_eq!(
        f.warn,
        ["new install-time script `postinstall`: node x.js"],
        "{f:?}"
    );
}

#[test]
fn a_git_or_tarball_source_is_flagged() {
    let lock = npm_lock(&format!(
        r#"{LEFT},
    "node_modules/fromgit": {{ "version": "1.0.0", "resolved": "git+ssh://git@github.com/someone/fromgit.git#abc" }},
    "node_modules/tarball": {{ "version": "2.0.0", "resolved": "https://files.example.net/tarball-2.0.0.tgz", "integrity": "sha512-c" }},
    "node_modules/plain": {{ "version": "3.0.0", "resolved": "http://mirror.example.net/plain-3.0.0.tgz" }},
    "node_modules/local": {{ "version": "4.0.0", "resolved": "file:../vendor/local-4.0.0.tgz" }}"#
    ));
    let w = warns(&lock, None);
    let has = |needle: &str| w.iter().any(|l| l.contains(needle));
    assert!(has("fromgit@1.0.0 comes from git: git+ssh://"), "{w:?}");
    assert!(
        has("tarball@2.0.0 comes from files.example.net, not the default registry"),
        "{w:?}"
    );
    assert!(has("plain@3.0.0 comes from plain http:"), "{w:?}");
    assert!(has("plain@3.0.0 has no integrity hash"), "{w:?}");
    assert!(has("local@4.0.0 comes from a local path: file:"), "{w:?}");
    assert!(!has("left@"), "the default registry is not flagged: {w:?}");
    // Cargo: a git source and a registry crate without a checksum; a path
    // crate is named, not warned about.
    let cargo = parse(
        Format::CargoLock,
        "version = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"serde\", \"evil\", \"nosum\"]\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"abc\"\n\n[[package]]\nname = \"evil\"\nversion = \"0.1.0\"\nsource = \"git+https://example.net/evil.git#deadbeef\"\n\n[[package]]\nname = \"nosum\"\nversion = \"0.2.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        None,
    );
    let f = findings(&cargo, None);
    assert!(
        f.warn
            .iter()
            .any(|l| l.starts_with("evil@0.1.0 comes from git: git+https://example.net/evil.git")),
        "{f:?}"
    );
    assert!(
        f.warn
            .iter()
            .any(|l| l.starts_with("nosum@0.2.0 has no integrity hash")),
        "{f:?}"
    );
    assert!(
        !f.warn
            .iter()
            .any(|l| l.contains("app@") || l.contains("serde@")),
        "{f:?}"
    );
    assert!(
        f.info.iter().any(|l| l == "+ added serde@1.0.0 (direct)"),
        "{f:?}"
    );
    assert!(
        f.info
            .iter()
            .any(|l| l.starts_with("+ added app@0.1.0 (a local path")),
        "{f:?}"
    );
    // Many packages from one other registry make one warning.
    let many: String = (0..12)
        .map(|i| format!(",\n    \"node_modules/p{i}\": {{ \"version\": \"1.0.{i}\", \"resolved\": \"https://npm.corp.example/p{i}.tgz\", \"integrity\": \"sha512-x\" }}"))
        .collect();
    let w = warns(&npm_lock(&many), None);
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(
        w[0].starts_with("12 packages come from npm.corp.example, not the default registry:"),
        "{w:?}"
    );
    assert!(w[0].ends_with("… and 2 more"), "{w:?}");
}

#[test]
fn an_unparseable_lockfile_is_not_understood_never_clean() {
    for (format, text) in [
        (Format::NpmLock, "{ this is not json"),
        (
            Format::NpmLock,
            "{\"lockfileVersion\": 1, \"dependencies\": {}}",
        ),
        (Format::CargoLock, "[[package]\nname = "),
        (Format::PnpmLock, "lockfileVersion: x\n  - : :\n\t["),
        (Format::YarnLock, "  version \"1.0.0\"\n"),
        (Format::BunLock, "{ \"packages\": [ }"),
        (Format::BunLockb, ""),
        (Format::PackageJson, "not json"),
    ] {
        let idx = parse(format, text, None);
        assert!(idx.not_understood.is_some(), "{format:?}: {text}");
        let f = findings(&idx, Some(&idx));
        assert!(
            f.warn.iter().any(|l| l.starts_with("not understood")),
            "{format:?}: {f:?}"
        );
    }
}

#[test]
fn token_values_in_package_manager_settings_are_masked() {
    let npm_token = ["npm_", "Q7xk2Lr9", "Vb3Nw8Zp4Ty6"].concat();
    let auth = ["dXNlcjpw", "YXNzd29yZA=="].concat();
    let pass = ["hunter", "2hunter2"].concat();
    let cargo = ["cio", "Zx81Kq0Lw5Pt"].concat();
    let yarn = ["yrn", "Bp4Lq8Rt2Vw6"].concat();
    let npmrc = format!(
        "registry=https://npm.corp.example/\n//npm.corp.example/:_authToken={npm_token}\n_auth = {auth}\n//npm.corp.example/:_password=\"{pass}\"\nalways-auth=true\n@corp:registry=https://user:{pass}@npm.corp.example/\n"
    );
    let yarnrc = format!(
        "npmRegistryServer: \"https://npm.corp.example\"\nnpmScopes:\n  corp:\n    npmAuthToken: {yarn}\n    npmAuthIdent: |\n      {pass}\n      {auth}\n    npmAlwaysAuth: true\n"
    );
    let cargo_config = format!(
        "[registries.corp]\nindex = \"sparse+https://cargo.corp.example/\"\ntoken = \"{cargo}\"\n"
    );
    for text in [&npmrc, &yarnrc, &cargo_config] {
        let masked = mask_dependency_text(text, true);
        for secret in [&npm_token, &auth, &pass, &cargo, &yarn] {
            assert!(!masked.contains(secret.as_str()), "{secret} in {masked}");
        }
        assert!(masked.contains(MASK), "{masked}");
        let idx = parse(Format::Settings, text, None);
        let facts = format!("{:?}", idx.facts);
        for secret in [&npm_token, &auth, &pass, &cargo, &yarn] {
            assert!(!facts.contains(secret.as_str()), "{secret} in {facts}");
        }
    }
    // What is not a credential stays readable.
    let masked = mask_dependency_text(&npmrc, true);
    assert!(
        masked.contains("registry=https://npm.corp.example/"),
        "{masked}"
    );
    assert!(masked.contains("always-auth=true"), "{masked}");
    assert!(
        masked.contains("//npm.corp.example/:_authToken=••••"),
        "{masked}"
    );
    let idx = parse(Format::Settings, &npmrc, None);
    assert_eq!(
        idx.facts.get("registry").map(|f| f.value.as_str()),
        Some("https://npm.corp.example/")
    );
    // A lockfile keeps a package that only looks like one readable, and
    // still loses a password in a URL.
    let lock = format!(
        "\"node_modules/js-tokens\": {{\n  \"resolved\": \"https://user:{pass}@npm.corp.example/js-tokens.tgz\"\n}}\n"
    );
    let masked = mask_dependency_text(&lock, false);
    assert!(masked.contains("\"node_modules/js-tokens\": {"), "{masked}");
    assert!(!masked.contains(&pass), "{masked}");
}

#[test]
fn a_dependency_file_over_the_cap_refuses_the_set() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("package-lock.json");
    std::fs::write(&path, "x".repeat(11)).unwrap();
    let mut within = ContentSet::new();
    within.add_dependency_file("package-lock.json", &path, 11);
    assert_eq!(within.refusal(), None);
    let mut over = ContentSet::new();
    over.add_dependency_file("package-lock.json", &path, 10);
    let why = over
        .refusal()
        .expect("over the cap is refused, never left out");
    assert!(
        why.starts_with("package-lock.json is 1 KB, over the 1 KB cap"),
        "{why}"
    );
    assert_ne!(over.digest(), within.digest());
}

#[test]
fn the_other_lockfile_formats_are_read() {
    let pnpm = parse(
        Format::PnpmLock,
        "lockfileVersion: '6.0'\nimporters:\n  .:\n    dependencies:\n      left:\n        specifier: ^1.0.0\n        version: 1.0.0\npackages:\n  /left@1.0.0:\n    resolution: {integrity: sha512-a}\n  /@scope/built@2.0.0(react@18.0.0):\n    resolution: {integrity: sha512-b}\n    requiresBuild: true\n  /fromgit@1.0.0:\n    resolution: {type: git, repo: https://example.net/x.git, commit: abc}\n",
        None,
    );
    assert_eq!(pnpm.not_understood, None);
    let f = findings(&pnpm, None);
    assert!(
        f.warn
            .iter()
            .any(|l| l == "runs an install script: @scope/built@2.0.0"),
        "{f:?}"
    );
    assert!(
        f.warn
            .iter()
            .any(|l| l.starts_with("fromgit@1.0.0 comes from git:")),
        "{f:?}"
    );
    assert!(
        f.info.iter().any(|l| l == "+ added left@1.0.0 (direct)"),
        "{f:?}"
    );

    let classic = parse(
        Format::YarnLock,
        "# yarn lockfile v1\n\n\"left@^1.0.0\", left@^1.0.1:\n  version \"1.0.1\"\n  resolved \"https://registry.yarnpkg.com/left/-/left-1.0.1.tgz#abc\"\n  integrity sha512-a\n\n\"@scope/x@^2\":\n  version \"2.0.0\"\n  resolved \"https://evil.example/x-2.0.0.tgz\"\n",
        None,
    );
    let f = findings(&classic, None);
    assert!(f.info.iter().any(|l| l == "+ added left@1.0.1"), "{f:?}");
    assert!(
        f.warn
            .iter()
            .any(|l| l == "@scope/x@2.0.0 comes from evil.example, not the default registry"),
        "{f:?}"
    );
    assert!(
        f.warn
            .iter()
            .any(|l| l.starts_with("@scope/x@2.0.0 has no integrity hash")),
        "{f:?}"
    );

    let berry = parse(
        Format::YarnLock,
        "__metadata:\n  version: 8\n\n\"app@workspace:.\":\n  version: 0.0.0-use.local\n  resolution: \"app@workspace:.\"\n  dependencies:\n    left: ^1.0.0\n\n\"left@npm:^1.0.0\":\n  version: 1.0.0\n  resolution: \"left@npm:1.0.0\"\n  checksum: abc\n\n\"x@https://example.net/x.tgz\":\n  version: 1.0.0\n  resolution: \"x@https://example.net/x.tgz\"\n",
        None,
    );
    let f = findings(&berry, None);
    assert!(
        f.info.iter().any(|l| l == "+ added left@1.0.0 (direct)"),
        "{f:?}"
    );
    assert!(
        f.warn
            .iter()
            .any(|l| l.starts_with("x@1.0.0 comes from example.net")),
        "{f:?}"
    );

    let bun = parse(
        Format::BunLock,
        "{\n  \"lockfileVersion\": 1,\n  \"workspaces\": { \"\": { \"dependencies\": { \"left\": \"^1.0.0\", }, }, },\n  \"packages\": {\n    \"left\": [\"left@1.0.0\", \"\", {}, \"sha512-a\"],\n    \"gh\": [\"gh@github:someone/gh#abc\", {}],\n  },\n}\n",
        None,
    );
    assert_eq!(bun.not_understood, None);
    let f = findings(&bun, None);
    assert!(
        f.info.iter().any(|l| l == "+ added left@1.0.0 (direct)"),
        "{f:?}"
    );
    assert!(
        f.warn
            .iter()
            .any(|l| l.starts_with("gh@github:someone/gh#abc comes from git:")),
        "{f:?}"
    );

    let reqs = parse(
        Format::Requirements,
        "# pinned\nrequests==2.31.0 --hash=sha256:abc\n--extra-index-url https://user:pw@pypi.corp.example/simple\ngit+https://example.net/x.git#egg=x\n",
        None,
    );
    let f = findings(&reqs, None);
    assert!(
        f.info
            .iter()
            .any(|l| l == "+ added requests@==2.31.0 (direct)"),
        "{f:?}"
    );
    assert!(
        f.warn
            .iter()
            .any(|l| l
                .starts_with("new pip option `--extra-index-url`: https://••••@pypi.corp.example")),
        "{f:?}"
    );
    assert!(
        f.warn.iter().any(|l| l.starts_with("x comes from git:")),
        "{f:?}"
    );
}

#[test]
fn findings_compare_with_the_copy_last_trusted() {
    let before = npm_lock(LEFT);
    let now = npm_lock(&format!(
        "{},\n    \"node_modules/right\": {{ \"version\": \"2.0.0\", \"resolved\": \"https://registry.npmjs.org/right/-/right-2.0.0.tgz\", \"integrity\": \"sha512-r\" }}",
        LEFT.replace("1.0.0", "1.1.0")
    ));
    let f = findings(
        &parse(Format::NpmLock, &now, None),
        Some(&parse(Format::NpmLock, &before, None)),
    );
    assert_eq!((f.added, f.changed, f.removed), (1, 1, 0));
    assert_eq!(
        f.info,
        ["~ changed left: 1.0.0 → 1.1.0", "+ added right@2.0.0"]
    );
    assert!(f.warn.is_empty(), "{f:?}");
}

/// The prompt entry compares with the baseline kept at the last trust only
/// when the baseline is of the bytes that trust covered.
#[test]
fn a_report_uses_the_baseline_only_for_the_trusted_bytes() {
    crate::gate_store::install_for_tests();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
        root,
        "package.json",
        "{\"dependencies\": {\"left\": \"^1.0.0\"}}\n",
    );
    write(root, "package-lock.json", &npm_lock(LEFT));
    let trusted = set_for(root, root, "npm run dev");
    let manifest = trusted.manifest();
    keep_baseline(root, "r", &baseline_of(&trusted)).unwrap();
    let baseline = kept_baseline(root, "r").unwrap();
    assert_eq!(baseline.files.len(), 2);

    let first = reports(&trusted, None, None);
    let lock = first.iter().find(|r| r.key == "package-lock.json").unwrap();
    assert!(lock.lockfile);
    assert!(
        lock.lines[0].contains("not trusted before"),
        "{:?}",
        lock.lines
    );
    assert!(lock.before.is_none());

    let same = reports(&trusted, Some(&manifest), Some(&baseline));
    let lock = same.iter().find(|r| r.key == "package-lock.json").unwrap();
    assert!(
        lock.lines[0].contains("unchanged since it was last trusted"),
        "{:?}",
        lock.lines
    );
    assert_eq!(lock.lines.len(), 1, "{:?}", lock.lines);

    let esbuild = ",\n    \"node_modules/esbuild\": { \"version\": \"0.21.5\", \"resolved\": \"https://registry.npmjs.org/esbuild/-/esbuild-0.21.5.tgz\", \"integrity\": \"sha512-b\", \"hasInstallScript\": true }";
    write(
        root,
        "package-lock.json",
        &npm_lock(&format!("{LEFT}{esbuild}")),
    );
    let now = set_for(root, root, "npm run dev");
    let changed = reports(&now, Some(&manifest), Some(&baseline));
    let lock = changed
        .iter()
        .find(|r| r.key == "package-lock.json")
        .unwrap();
    assert!(lock.warn);
    assert_eq!(
        lock.lines,
        [
            "package-lock.json — npm lockfile (changed since it was last trusted)",
            "    1 added, 0 changed, 0 removed",
            "    ⚠ runs an install script: esbuild@0.21.5",
            "    + added esbuild@0.21.5",
        ]
    );
    let before = lock.before.as_ref().unwrap();
    assert!(before
        .text
        .as_deref()
        .is_some_and(|t| t.contains("left-1.0.0.tgz")));
    // A baseline of other bytes than the trusted ones is no baseline.
    let mut stale = baseline.clone();
    stale.files.get_mut("package-lock.json").unwrap().sha256 = "0".repeat(64);
    let r = reports(&now, Some(&manifest), Some(&stale));
    let lock = r.iter().find(|r| r.key == "package-lock.json").unwrap();
    assert!(lock.before.is_none());
    assert!(lock.lines[0].contains("not on record"), "{:?}", lock.lines);
}

/// A package manager behind a wrapper with options of its own (`nice -n
/// 10`, `env -u X`, `timeout 30s`, `time -p`, `command`), or on a line of
/// its own after another command, is still at a command position.
#[test]
fn a_package_manager_behind_a_wrapper_or_on_its_own_line_is_found() {
    let found =
        |w: &[&str]| ecosystems_in_command(&w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    for line in [
        "nice -n 10 npm install",
        "nice -10 npm install",
        "nice --adjustment=5 npm install",
        "env -i npm install",
        "env -u HOME npm install",
        "env -C ui npm install",
        "time -p npm install",
        "nohup npm install",
        "command npm install",
        "timeout 30s npm install",
        "timeout -k 5 30 npm install",
        "sudo -u builder npm install",
        "bash -lc npm install",
        "nice -n 5 env -u X time -p npm ci",
    ] {
        assert_eq!(
            found(&line.split(' ').collect::<Vec<_>>()),
            BTreeSet::from([Ecosystem::Node]),
            "{line}"
        );
    }
    for line in [
        "echo hi\nnpm install",
        "echo hi\r\nnpm install",
        "echo hi; npm install",
        "echo hi && npm install",
        "true\n\nnpm install",
    ] {
        assert_eq!(
            found(&["sh", "-c", line]),
            BTreeSet::from([Ecosystem::Node]),
            "{line:?}"
        );
    }
    // Still only at a command position.
    for line in [
        "nice -n 10 echo npm",
        "env -u npm echo hi",
        "timeout 30 make npm",
    ] {
        assert!(
            found(&line.split(' ').collect::<Vec<_>>()).is_empty(),
            "{line}"
        );
    }
}

/// The index the app keeps as the next prompt's baseline holds no
/// credential a spec, a version or a source carried: they are masked as
/// the prompt shows them.
#[test]
fn credentials_in_dependency_specs_are_masked_in_the_kept_index() {
    let token = "s3cr3tTokenValue42";
    let manifest = format!(
        r#"{{"dependencies":{{"left":"git+https://user:{token}@git.example/o/left.git#v1","right":"https://{token}@git.example/o/right.tgz"}}}}"#
    );
    let lock = npm_lock(&format!(
        r#",
    "node_modules/left": {{ "version": "git+https://user:{token}@git.example/o/left.git#abc", "resolved": "git+https://user:{token}@git.example/o/left.git#abc" }}"#
    ));
    let requirements =
        format!("left @ git+https://user:{token}@git.example/o/left.git\nright==1.0\n");
    for (format, text) in [
        (Format::PackageJson, manifest.as_str()),
        (Format::NpmLock, lock.as_str()),
        (Format::Requirements, requirements.as_str()),
    ] {
        let idx = parse(format, text, None);
        let kept = serde_json::to_string(&idx).unwrap();
        assert!(!idx.packages.is_empty(), "{format:?}: {kept}");
        assert!(!kept.contains(token), "{format:?}: {kept}");
        assert!(kept.contains("git.example"), "{format:?}: {kept}");
    }
}
