use super::super::test_support::{git, git_available, write};
use super::*;

fn paths(list: &FileList) -> Vec<&str> {
    list.files.iter().map(|f| f.path.as_str()).collect()
}

fn walk_only() -> ListLimits {
    ListLimits {
        use_git: false,
        ..ListLimits::default()
    }
}

/// A .NET and Rust project in one repository: tracked sources, an
/// untracked note, ignored build output (some of it holding a credential
/// file the build copied), ignored files that hold credentials, an ignored
/// log folder and the always-skipped folders.
fn project_tree(root: &Path) {
    write(
        root,
        ".gitignore",
        ".env\nbin/\nobj/\nout/\nlogs/\nnode_modules/\ntarget/\nconfig/*.pem\nappsettings.Local.json\n",
    );
    write(root, "Api.csproj", "<Project />\n");
    write(root, "Program.cs", "class P {}\n");
    write(root, "Cargo.toml", "[package]\n");
    write(root, "src/main.rs", "fn main() {}\n");
    write(root, "notes.txt", "untracked\n");
    write(root, ".env", "A=1\n");
    write(root, "appsettings.Local.json", "{}\n");
    write(root, "config/server.pem", "k\n");
    write(root, "out/build.txt", "generated\n");
    write(root, "out/deploy/.env.production", "B=2\n");
    write(root, "logs/today.log", "log\n");
    write(root, "bin/Debug/app.dll", "x\n");
    write(root, "bin/Debug/appsettings.Local.json", "{}\n");
    write(root, "obj/project.assets.json", "x\n");
    write(root, "target/debug/out", "x\n");
    write(root, "target/debug/.env", "copied\n");
    write(root, "node_modules/pkg/index.js", "x\n");
    write(root, "node_modules/pkg/.env", "fixture\n");
    write(root, ".work/report.json", "x\n");
}

fn project_repo(dir: &Path) -> PathBuf {
    let root = dir.join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    project_tree(&root);
    git(
        &root,
        &[
            "add",
            ".gitignore",
            "Api.csproj",
            "Program.cs",
            "Cargo.toml",
            "src/main.rs",
        ],
    );
    git(&root, &["commit", "-q", "-m", "init"]);
    root
}

/// In a repository the scan reads the tracked and the untracked files git
/// does not ignore, plus ignored files whose name says they hold
/// credentials, and nothing else that git ignores: build output, logs and
/// downloaded packages stay out, even a credential file a build copied
/// into its output.
#[test]
fn a_git_listing_reads_what_can_leak_and_ignored_credential_files_but_not_ignored_build_output() {
    if !git_available() {
        eprintln!("git not on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = project_repo(dir.path());
    let list = list_files(&root, &PatternSet::default(), &ListLimits::default()).unwrap();
    assert_eq!(list.source, ListSource::Git);
    assert_eq!(
        paths(&list),
        [
            ".env",
            ".gitignore",
            "Api.csproj",
            "Cargo.toml",
            "Program.cs",
            "appsettings.Local.json",
            "config/server.pem",
            "notes.txt",
            "out/deploy/.env.production",
            "src/main.rs",
        ]
    );
    assert!(list.skipped.is_empty(), "{:?}", list.skipped);
}

/// Negative control for the listing above: without git's file set, the
/// same tree's ignored output that is not build output by the narrow rule
/// is read (the log folder, `out/`), while build output beside its build
/// file and `node_modules` stay out.
#[test]
fn without_the_git_file_set_ignored_output_is_read_and_only_build_output_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("plain");
    project_tree(&root);
    let walked = list_files(&root, &PatternSet::default(), &walk_only()).unwrap();
    assert_eq!(walked.source, ListSource::Walk);
    assert_eq!(
        paths(&walked),
        [
            ".env",
            ".gitignore",
            "Api.csproj",
            "Cargo.toml",
            "Program.cs",
            "appsettings.Local.json",
            "config/server.pem",
            "logs/today.log",
            "notes.txt",
            "out/build.txt",
            "out/deploy/.env.production",
            "src/main.rs",
        ]
    );
}

/// With a total cap that ignored output would overflow: through git the
/// scan finishes; walking the same tree reads `out/` (it is not build
/// output by the narrow rule) and reaches the cap.
#[test]
fn ignored_output_caps_a_walk_but_not_the_git_listing() {
    if !git_available() {
        eprintln!("git not on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = project_repo(dir.path());
    write(&root, "out/big.bin", &"x".repeat(4096));
    let capped = |use_git| ListLimits {
        max_total_bytes: 1024,
        use_git,
        ..ListLimits::default()
    };
    let through_git = list_files(&root, &PatternSet::default(), &capped(true)).unwrap();
    assert!(!through_git.reached_total(), "{:?}", through_git.skipped);
    let walked = list_files(&root, &PatternSet::default(), &capped(false)).unwrap();
    assert!(walked.reached_total(), "{:?}", walked.skipped);
}

/// Outside git only build output beside its build file and `node_modules`
/// are left out: a `target`, `bin` or `obj` folder without its build file
/// beside it is read, and so are `dist` and `build`.
#[test]
fn a_walk_skips_only_build_output_beside_its_build_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "rust/Cargo.toml", "[package]\n");
    write(root, "rust/target/debug/app", "x\n");
    write(root, "docs/target/notes.md", "x\n");
    write(root, "web/App.FSPROJ", "<Project />\n");
    write(root, "web/bin/Release/web.dll", "x\n");
    write(root, "web/obj/cache", "x\n");
    write(root, "lib/App.vbproj", "<Project />\n");
    write(root, "lib/obj/cache", "x\n");
    write(root, "tools/bin/run.sh", "x\n");
    write(root, "tools/obj/a", "x\n");
    write(root, "ui/node_modules/a/b/node_modules/c.js", "x\n");
    write(root, "ui/dist/app.js", "x\n");
    write(root, "ui/build/app.js", "x\n");
    write(root, "ui/target.txt", "x\n");
    // A project file name alone (no stem) or a folder named like one is
    // not a project file.
    write(root, "odd/.csproj/x", "x\n");
    write(root, "odd/bin/kept", "x\n");
    let list = list_files(root, &PatternSet::default(), &walk_only()).unwrap();
    assert_eq!(
        paths(&list),
        [
            "docs/target/notes.md",
            "lib/App.vbproj",
            "odd/.csproj/x",
            "odd/bin/kept",
            "rust/Cargo.toml",
            "tools/bin/run.sh",
            "tools/obj/a",
            "ui/build/app.js",
            "ui/dist/app.js",
            "ui/target.txt",
            "web/App.FSPROJ",
        ]
    );
}

#[cfg(unix)]
#[test]
fn a_linked_build_file_does_not_make_a_folder_build_output() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    write(dir.path(), "elsewhere/Cargo.toml", "[package]\n");
    write(&root, "target/secret.txt", "x\n");
    std::os::unix::fs::symlink(
        dir.path().join("elsewhere/Cargo.toml"),
        root.join("Cargo.toml"),
    )
    .unwrap();
    let list = list_files(&root, &PatternSet::default(), &walk_only()).unwrap();
    assert_eq!(paths(&list), ["target/secret.txt"]);
}

/// A folder its repository ignores as a whole is walked: git would list
/// nothing in it, and an agent started there reads all of it.
#[test]
fn a_folder_its_repository_ignores_is_walked() {
    if !git_available() {
        eprintln!("git not on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = project_repo(dir.path());
    write(&root, "out/sub/settings.txt", "x\n");
    for (cwd, want) in [
        (
            "out",
            vec!["build.txt", "deploy/.env.production", "sub/settings.txt"],
        ),
        ("out/sub", vec!["settings.txt"]),
    ] {
        let list = list_files(
            &root.join(cwd),
            &PatternSet::default(),
            &ListLimits::default(),
        )
        .unwrap();
        assert_eq!(list.source, ListSource::Walk, "{cwd}");
        assert_eq!(paths(&list), want, "{cwd}");
    }
    // A subfolder that is not ignored is still listed through git.
    let src = list_files(
        &root.join("src"),
        &PatternSet::default(),
        &ListLimits::default(),
    )
    .unwrap();
    assert_eq!(src.source, ListSource::Git);
    assert_eq!(paths(&src), ["main.rs"]);
}

/// An untracked nested repository is listed by its own git, with its own
/// ignore rules: its ignored output is left out, its ignored `.env` read.
#[test]
fn a_nested_repository_is_listed_by_its_own_git() {
    if !git_available() {
        eprintln!("git not on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    write(&root, "a.txt", "a\n");
    let nested = root.join("vendor/lib");
    fs::create_dir_all(&nested).unwrap();
    git(&nested, &["init", "-q"]);
    write(&nested, ".gitignore", "build/\n.env\n");
    write(&nested, "config/key.pem", "k\n");
    write(&nested, "build/out.bin", "x\n");
    write(&nested, ".env", "A=1\n");
    let list = list_files(&root, &PatternSet::default(), &ListLimits::default()).unwrap();
    assert_eq!(
        paths(&list),
        [
            "a.txt",
            "vendor/lib/.env",
            "vendor/lib/.gitignore",
            "vendor/lib/config/key.pem"
        ]
    );
}

/// A submodule's folder is one entry in its parent's index; its files are
/// read through its own git.
#[test]
fn a_submodules_files_are_listed() {
    if !git_available() {
        eprintln!("git not on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    write(&root, "a.txt", "a\n");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-q"]);
    write(&sub, "conf.txt", "c\n");
    git(&sub, &["add", "conf.txt"]);
    git(&sub, &["commit", "-q", "-m", "sub"]);
    // Adding the nested repository records a gitlink for its folder.
    git(&root, &["add", "a.txt", "sub"]);
    let staged = git(&root, &["ls-files", "-s", "sub"]);
    assert!(staged.starts_with("160000"), "{staged}");
    let list = list_files(&root, &PatternSet::default(), &ListLimits::default()).unwrap();
    assert_eq!(paths(&list), ["a.txt", "sub/conf.txt"]);
}

#[test]
fn walk_outside_a_repository_with_excludes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    project_tree(root);
    let list = list_files(
        root,
        &PatternSet::excludes(&["*.log", "src", "out", "*.cs*", "Cargo.toml"]),
        &walk_only(),
    )
    .unwrap();
    assert_eq!(
        paths(&list),
        [
            ".env",
            ".gitignore",
            "appsettings.Local.json",
            "config/server.pem",
            "notes.txt"
        ]
    );
}

#[test]
fn size_caps_at_the_edges() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "a_exact.bin", &"x".repeat(10));
    write(root, "b_over.bin", &"x".repeat(11));
    write(root, "c_fits.bin", &"x".repeat(5));
    write(root, "d_total.bin", &"x".repeat(6));
    write(root, "e_small.bin", "x");
    let limits = ListLimits {
        max_file_bytes: 10,
        max_total_bytes: 16,
        use_git: false,
        ..ListLimits::default()
    };
    let list = list_files(root, &PatternSet::default(), &limits).unwrap();
    // 10 + 5 = 15; 6 more would be 21 > 16; 1 more is exactly 16
    assert_eq!(paths(&list), ["a_exact.bin", "c_fits.bin", "e_small.bin"]);
    assert_eq!(list.total_bytes, 16);
    assert_eq!(
        list.skipped,
        [
            SkippedFile {
                path: "b_over.bin".into(),
                reason: SkipReason::TooLarge { size: 11 }
            },
            SkippedFile {
                path: "d_total.bin".into(),
                reason: SkipReason::OverTotal { size: 6 }
            },
        ]
    );
    assert!(list.reached_total());
}

/// When the total cap is reached, the folders holding the most bytes
/// (read, or left out by the cap) are named, largest first, at most three.
#[test]
fn the_largest_folders_are_named_when_the_size_limit_is_reached() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "readme.md", &"x".repeat(10));
    write(root, "data/a.csv", &"x".repeat(3000));
    write(root, "data/b.csv", &"x".repeat(3000));
    write(root, "assets/logo.svg", &"x".repeat(2000));
    write(root, "src/main.rs", &"x".repeat(500));
    write(root, "docs/x.md", &"x".repeat(100));
    let limits = ListLimits {
        max_total_bytes: 4000,
        use_git: false,
        ..ListLimits::default()
    };
    let list = list_files(root, &PatternSet::default(), &limits).unwrap();
    assert!(list.reached_total());
    let big = largest_folders(&list, LARGEST_FOLDERS_SHOWN);
    assert_eq!(
        big,
        [
            FolderSize {
                folder: "data".into(),
                files: 2,
                bytes: 6000
            },
            FolderSize {
                folder: "assets".into(),
                files: 1,
                bytes: 2000
            },
            FolderSize {
                folder: "src".into(),
                files: 1,
                bytes: 500
            },
        ]
    );
    assert_eq!(
        describe_folders(&big, ""),
        "data/ (2 files, 5 KB), assets/ (1 file, 1 KB), src/ (1 file, 500 bytes)"
    );
    assert_eq!(
        describe_folders(&big[..1], ".work/ABC-1/src/api"),
        ".work/ABC-1/src/api/data/ (2 files, 5 KB)"
    );
    let top = [FolderSize {
        folder: String::new(),
        files: 3,
        bytes: 3 * 1024 * 1024,
    }];
    assert_eq!(
        describe_folders(&top, ""),
        "the files at the top (3 files, 3.0 MB)"
    );
    assert_eq!(
        describe_folders(&top, "sub/"),
        "the files directly in sub/ (3 files, 3.0 MB)"
    );
}

#[test]
fn sensitive_names_follow_the_documented_list() {
    for yes in [
        ".env",
        ".ENV",
        ".env.local",
        ".env.production",
        ".envrc",
        "prod.env",
        "server.pem",
        "tls.KEY",
        "cert.p12",
        "cert.pfx",
        "id_rsa",
        "id_rsa.pub",
        "id_ed25519",
        "id_ecdsa",
        "id_dsa",
        "secrets.json",
        "app.secrets.json",
        "appsettings.json",
        "appsettings.Development.json",
        "appsettings.Local.json",
        "site.PublishSettings",
        ".npmrc",
        ".pypirc",
        ".netrc",
        ".git-credentials",
        "credentials",
        "credentials.json",
        "prod.tfvars",
    ] {
        assert!(is_sensitive_name(yes), "{yes} should be read when ignored");
    }
    for no in [
        "env",
        "environment.ts",
        "main.rs",
        "app.dll",
        "keys.txt",
        "appsettings.yaml",
        "secrets.yaml",
        "my_credentials",
        "project.assets.json",
        "pem",
    ] {
        assert!(
            !is_sensitive_name(no),
            "{no} should not be read when ignored"
        );
    }
}

#[test]
fn selected_files_drop_outside_excluded_build_output_and_missing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    project_tree(&root);
    write(dir.path(), "elsewhere.txt", "x\n");
    write(&root, "docs/target/kept.md", "x\n");
    let given = vec![
        root.join("src/main.rs"),
        PathBuf::from(".env"),
        PathBuf::from("src/../notes.txt"),
        PathBuf::from("../elsewhere.txt"),
        dir.path().join("elsewhere.txt"),
        PathBuf::from("node_modules/pkg/index.js"),
        PathBuf::from("bin/Debug/app.dll"),
        PathBuf::from("target/debug/out"),
        PathBuf::from("docs/target/kept.md"),
        PathBuf::from(".work/report.json"),
        PathBuf::from("logs/today.log"),
        PathBuf::from("deleted.txt"),
        root.join("src/main.rs"),
    ];
    let list = select_files(
        &root,
        &given,
        &PatternSet::excludes(&["logs"]),
        &ListLimits::default(),
    );
    assert_eq!(list.source, ListSource::Given);
    assert_eq!(
        paths(&list),
        [".env", "docs/target/kept.md", "notes.txt", "src/main.rs"]
    );
    assert_eq!(list.outside_root, 2);
}

#[test]
fn missing_root_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let err = list_files(
        &dir.path().join("nope"),
        &PatternSet::default(),
        &ListLimits::default(),
    )
    .unwrap_err();
    assert!(matches!(err, SafetyError::InvalidTarget(_)), "{err}");
}

#[cfg(unix)]
#[test]
fn symlinks_are_reported_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    write(&root, "a.txt", "a\n");
    write(dir.path(), "outside/secret.txt", "s\n");
    std::os::unix::fs::symlink(dir.path().join("outside"), root.join("linkdir")).unwrap();
    std::os::unix::fs::symlink(dir.path().join("outside/secret.txt"), root.join("link.txt"))
        .unwrap();
    let list = list_files(&root, &PatternSet::default(), &walk_only()).unwrap();
    assert_eq!(paths(&list), ["a.txt"]);
    let skipped: Vec<_> = list.skipped.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(skipped, ["link.txt", "linkdir"]);
}

/// Through git too, a link out of the root is reported and never followed:
/// an untracked link, an ignored link with a credential file's name, and a
/// link inside an ignored folder that is searched for credential files.
#[cfg(unix)]
#[test]
fn a_git_listing_never_follows_a_link_out_of_the_root() {
    if !git_available() {
        eprintln!("git not on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    write(&root, ".gitignore", ".env\nprivate/\n");
    write(&root, "a.txt", "a\n");
    write(dir.path(), "outside/.env", "s\n");
    write(dir.path(), "outside/deep/id_rsa", "s\n");
    let out = dir.path().join("outside");
    std::os::unix::fs::symlink(&out, root.join("linkdir")).unwrap();
    std::os::unix::fs::symlink(out.join(".env"), root.join(".env")).unwrap();
    fs::create_dir(root.join("private")).unwrap();
    std::os::unix::fs::symlink(&out, root.join("private/keys")).unwrap();
    std::os::unix::fs::symlink(out.join("deep/id_rsa"), root.join("private/id_rsa")).unwrap();
    let list = list_files(&root, &PatternSet::default(), &ListLimits::default()).unwrap();
    assert_eq!(list.source, ListSource::Git);
    assert_eq!(paths(&list), [".gitignore", "a.txt"]);
    let skipped: Vec<_> = list.skipped.iter().map(|s| s.path.as_str()).collect();
    assert_eq!(skipped, [".env", "linkdir", "private/id_rsa"]);
}

#[test]
fn listing_through_git_never_runs_the_repository_fsmonitor() {
    if !git_available() {
        eprintln!("git not on PATH; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    write(&root, "a.txt", "a\n");
    git(&root, &["add", "a.txt"]);
    let marker = dir.path().join("marker");
    crate::git::tests::fsmonitor_trap(&root, &marker);
    let list = list_files(&root, &PatternSet::default(), &ListLimits::default()).unwrap();
    assert_eq!(list.source, ListSource::Git);
    assert_eq!(paths(&list), ["a.txt"]);
    assert!(!marker.exists(), "listing ran the repository's fsmonitor");
}

#[test]
fn a_build_context_skips_no_directory_and_keeps_what_any_ignore_file_keeps() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "Dockerfile", "FROM scratch\n");
    write(root, "secret.env", "x\n");
    write(root, "node_modules/pkg/index.js", "x\n");
    write(root, ".git/config", "x\n");
    write(root, "Cargo.toml", "x\n");
    write(root, "target/out", "x\n");
    write(root, ".work/report.json", "x\n");
    write(root, "logs/a.log", "x\n");
    let all = PatternSet::dockerignore("*\n");
    let logs = PatternSet::dockerignore("logs/\n");
    let limits = walk_only();
    let none = list_build_context(root, &[], &limits).unwrap();
    assert_eq!(
        paths(&none),
        [
            ".work/report.json",
            "Cargo.toml",
            "Dockerfile",
            "logs/a.log",
            "node_modules/pkg/index.js",
            "secret.env",
            "target/out"
        ]
    );
    // `.git` is sent but not read: its packs say nothing to a scanner.
    assert_eq!(none.git_dirs, [".git"]);
    let ignored = list_build_context(root, std::slice::from_ref(&all), &limits).unwrap();
    assert!(ignored.files.is_empty());
    assert!(ignored.git_dirs.is_empty(), "an ignored .git is not noted");
    let git_only = PatternSet::dockerignore(".git\n");
    let no_git = list_build_context(root, std::slice::from_ref(&git_only), &limits).unwrap();
    assert!(no_git.git_dirs.is_empty());
    assert_eq!(paths(&no_git), paths(&none));
    // `*` in one ignore file and nothing in another: the engine may read
    // the other one, so everything is scanned.
    let either = list_build_context(root, &[all.clone(), PatternSet::default()], &limits);
    assert_eq!(paths(&either.unwrap()), paths(&none));
    // Left out only where every ignore file agrees.
    let both = list_build_context(root, &[all, logs], &limits).unwrap();
    assert_eq!(paths(&both).len(), paths(&none).len() - 1);
    assert!(!paths(&both).contains(&"logs/a.log"));
}
