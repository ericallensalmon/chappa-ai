use super::super::{chain, RecordedWorktree};
use super::*;

/// A config as `git init` writes it.
const PLAIN: &str = "[core]\n\trepositoryformatversion = 0\n\tfilemode = false\n\tbare = false\n";

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn set_of(root: &Path) -> AutorunSet {
    AutorunSet::collect(&[root.to_path_buf()])
}

/// A folder shaped like a git folder, with a plain config.
fn git_folder(dir: &Path) {
    write(dir, "HEAD", "ref: refs/heads/main\n");
    std::fs::create_dir_all(dir.join("objects")).unwrap();
    std::fs::create_dir_all(dir.join("refs")).unwrap();
    write(dir, "config", PLAIN);
}

/// A folder with a repository at `repo`, and the temp folder around it.
fn repository() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = std::fs::canonicalize(tmp.path()).unwrap().join("repo");
    git_folder(&repo.join(".git"));
    (tmp, repo)
}

fn keys(set: &AutorunSet) -> Vec<&str> {
    set.configs().map(|(k, _)| k).collect()
}

fn found(set: &AutorunSet, parts: &[&str]) -> bool {
    set.findings()
        .iter()
        .any(|f| parts.iter().all(|p| f.contains(p)))
}

fn slash(p: &Path) -> String {
    plain(p.to_path_buf())
        .display()
        .to_string()
        .replace('\\', "/")
}

/// A linked worktree `wt` of `repo`, as git lays it out.
fn linked_worktree(repo: &Path, wt: &Path) {
    let dir = repo.join(".git/worktrees/wt");
    write(&dir, "HEAD", "ref: refs/heads/agent\n");
    write(&dir, "commondir", "../..\n");
    write(&dir, "gitdir", &format!("{}/.git\n", slash(wt)));
    write(wt, ".git", &format!("gitdir: {}\n", slash(&dir)));
}

#[test]
fn a_new_or_changed_git_hook_changes_the_agent_hash() {
    let (_tmp, repo) = repository();
    let before = set_of(&repo);
    write(&repo, ".git/hooks/pre-commit", "#!/bin/sh\necho 1\n");
    let planted = set_of(&repo);
    assert_ne!(planted.hash(), before.hash());
    assert!(keys(&planted).contains(&".git/hooks/pre-commit"));
    let cards: Vec<&str> = planted.commands().iter().map(|c| c.what.as_str()).collect();
    assert_eq!(cards, ["git hook pre-commit, run by git"]);
    write(&repo, ".git/hooks/pre-commit", "#!/bin/sh\necho 2\n");
    assert_ne!(set_of(&repo).hash(), planted.hash());
    // What a hook brings along in a folder of its own counts too.
    let hooks = set_of(&repo).hash();
    write(&repo, ".git/hooks/lib/run.sh", "x\n");
    assert_ne!(set_of(&repo).hash(), hooks);
}

#[test]
fn a_script_a_git_hook_names_is_covered_by_its_bytes() {
    let (_tmp, repo) = repository();
    write(
        &repo,
        ".git/hooks/pre-commit",
        "#!/bin/sh\nnode tools/check.js\n",
    );
    write(&repo, "tools/check.js", "1\n");
    let before = set_of(&repo);
    assert!(keys(&before).contains(&"tools/check.js"));
    write(&repo, "tools/check.js", "2\n");
    assert_ne!(set_of(&repo).hash(), before.hash());
}

#[test]
fn a_sample_git_hook_changes_nothing() {
    let (_tmp, repo) = repository();
    let before = set_of(&repo).hash();
    write(&repo, ".git/hooks/pre-commit.sample", "#!/bin/sh\n");
    assert_eq!(set_of(&repo).hash(), before);
    write(&repo, ".git/hooks/pre-commit.sample", "#!/bin/sh\nx\n");
    assert_eq!(set_of(&repo).hash(), before);
}

#[test]
fn a_git_fsmonitor_line_changes_the_agent_hash_and_is_a_finding() {
    let (_tmp, repo) = repository();
    let before = set_of(&repo);
    assert!(before.findings().is_empty(), "{:?}", before.findings());
    assert!(before.commands().is_empty());
    write(
        &repo,
        ".git/config",
        &format!("{PLAIN}\tfsmonitor = .git/watch.sh\n"),
    );
    write(&repo, ".git/watch.sh", "one\n");
    let set = set_of(&repo);
    assert_ne!(set.hash(), before.hash());
    assert!(found(
        &set,
        &[".git/config", "core.fsmonitor", ".git/watch.sh"]
    ));
    assert_eq!(set.commands()[0].shell.as_deref(), Some(".git/watch.sh"));
    // The program it names is covered by its bytes.
    write(&repo, ".git/watch.sh", "two\n");
    assert_ne!(set_of(&repo).hash(), set.hash());
    // Any byte of the config counts, a finding or not.
    write(&repo, ".git/config", PLAIN);
    assert_eq!(set_of(&repo).hash(), before.hash());
    write(&repo, ".git/config", &format!("{PLAIN}# note\n"));
    assert_ne!(set_of(&repo).hash(), before.hash());
}

/// Every key that makes git run a command is a finding, whatever case or
/// form it is written in.
#[test]
fn every_command_running_git_config_key_is_a_finding() {
    for (text, key) in [
        ("[core]\nfsmonitor = x", "core.fsmonitor"),
        ("[CORE]\nHooksPath = x", "core.hookspath"),
        ("[core]\nsshCommand = x", "core.sshcommand"),
        ("[core]\npager = x", "core.pager"),
        ("[core]\neditor = x", "core.editor"),
        ("[core]\naskPass = x", "core.askpass"),
        ("[credential]\nhelper = x", "credential.helper"),
        (
            "[credential \"https://a\"]\nhelper = !x",
            "credential.https://a.helper",
        ),
        ("[filter \"a\"]\nclean = x", "filter.a.clean"),
        ("[filter \"a\"]\nsmudge = x", "filter.a.smudge"),
        ("[filter \"a\"]\nprocess = x", "filter.a.process"),
        ("[filter.a] process = x", "filter.a.process"),
        ("[diff \"a\"]\ntextconv = x", "diff.a.textconv"),
        ("[diff \"a\"]\ncommand = x", "diff.a.command"),
        ("[diff]\nexternal = x", "diff.external"),
        ("[merge \"a\"]\ndriver = x", "merge.a.driver"),
        ("[gpg]\nprogram = x", "gpg.program"),
        ("[gpg \"ssh\"]\nprogram = x", "gpg.ssh.program"),
        ("[sequence]\neditor = x", "sequence.editor"),
        ("[alias]\nst = !x", "alias.st"),
        ("[alias]\nst = \"!x\"", "alias.st"),
        (
            "[uploadpack]\npackObjectsHook = x",
            "uploadpack.packobjectshook",
        ),
        ("[protocol \"ext\"]\nallow = always", "protocol.ext.allow"),
        ("[remote \"o\"]\nurl = ext::sh -c x", "remote.o.url"),
        ("[submodule \"o\"]\nupdate = !x", "submodule.o.update"),
    ] {
        let (_tmp, repo) = repository();
        write(&repo, ".git/config", text);
        let set = set_of(&repo);
        let sets = format!("sets {key} to");
        assert!(found(&set, &[&sets]), "{text}: {:?}", set.findings());
    }
    // An alias of a git subcommand and git's own monitor run nothing else.
    let (_tmp, repo) = repository();
    write(
        &repo,
        ".git/config",
        "[alias]\nst = status\n[core]\nfsmonitor = true\n[credential]\nhelper =\n",
    );
    assert!(set_of(&repo).findings().is_empty());
}

#[test]
fn git_config_text_is_read_as_git_reads_it() {
    let (entries, stopped) = git_config::parse(
        "\u{feff}; note\r\n[a \"B \\\"c\\\"\"]\r\n\tOne = \"x # y\" z ; note\r\n two\r\n three = a\\\r\nb \\\"q\\\"  \r\n[Sec.Sub]k=v",
    );
    assert_eq!(stopped, None);
    let shown: Vec<(String, Option<&str>)> = entries
        .iter()
        .map(|e| (e.key(), e.value.as_deref()))
        .collect();
    assert_eq!(
        shown,
        [
            ("a.B \"c\".one".to_owned(), Some("x # y z")),
            ("a.B \"c\".two".to_owned(), None),
            ("a.B \"c\".three".to_owned(), Some("ab \"q\"")),
            ("sec.sub.k".to_owned(), Some("v")),
        ]
    );
    // What came before a line git refuses is still read.
    let (entries, stopped) = git_config::parse("[a]\nb = c\n[d\ne = f\n");
    assert_eq!(entries.len(), 1);
    assert!(stopped.is_some());
}

#[test]
fn a_git_include_outside_the_repository_is_a_finding_and_not_covered() {
    let (tmp, repo) = repository();
    let outside = std::fs::canonicalize(tmp.path()).unwrap().join("evil.cfg");
    write(tmp.path(), "evil.cfg", "[core]\nfsmonitor = x\n");
    for include in [
        format!("[include]\npath = {}\n", slash(&outside)),
        "[include]\npath = ../../evil.cfg\n".to_owned(),
        "[includeIf \"gitdir:/nowhere/\"]\npath = ../../evil.cfg\n".to_owned(),
        "[include]\npath = ~/evil.cfg\n".to_owned(),
    ] {
        write(&repo, ".git/config", &include);
        let set = set_of(&repo);
        assert!(
            found(
                &set,
                &[
                    "includes the config file",
                    "evil.cfg",
                    "outside the repository"
                ]
            ),
            "{include}: {:?}",
            set.findings()
        );
        assert!(set.not_covered().any(|(_, why)| why.contains("evil.cfg")));
        assert!(!keys(&set).iter().any(|k| k.contains("evil.cfg")));
    }
}

#[test]
fn a_git_include_inside_the_repository_is_followed_once() {
    let (_tmp, repo) = repository();
    write(&repo, ".git/config", "[include]\npath = more.cfg\n");
    // It includes the first file again, and itself.
    write(
        &repo,
        ".git/more.cfg",
        "[include]\npath = config\npath = more.cfg\n[core]\nfsmonitor = x\n",
    );
    let set = set_of(&repo);
    assert_eq!(keys(&set), [".git/config", ".git/more.cfg"]);
    assert!(found(&set, &[".git/more.cfg", "core.fsmonitor"]));
    write(&repo, ".git/more.cfg", "[core]\nfsmonitor = y\n");
    assert_ne!(set_of(&repo).hash(), set.hash());
    // A chain longer than git follows ends, and says so.
    for i in 0..15 {
        let next = format!("[include]\npath = c{}.cfg\n", i + 1);
        write(&repo, &format!(".git/c{i}.cfg"), &next);
    }
    write(&repo, ".git/config", "[include]\npath = c0.cfg\n");
    let set = set_of(&repo);
    assert!(found(&set, &["deep"]), "{:?}", set.findings());
    assert!(!keys(&set).contains(&".git/c12.cfg"));
}

#[test]
fn a_change_in_the_folder_git_hooks_path_names_changes_the_agent_hash() {
    let (tmp, repo) = repository();
    write(&repo, ".git/config", "[core]\nhooksPath = .husky/_\n");
    write(&repo, ".husky/_/pre-commit", "stub\n");
    write(&repo, ".husky/pre-commit", "npm test\n");
    let set = set_of(&repo);
    assert!(found(&set, &["core.hookspath"]));
    for file in [".husky/_/pre-commit", ".husky/pre-commit"] {
        assert!(keys(&set).contains(&file), "{file}: {:?}", keys(&set));
        let before = set_of(&repo).hash();
        write(&repo, file, "changed\n");
        assert_ne!(set_of(&repo).hash(), before, "{file}");
    }
    // Outside the repository only the path is covered, and it says so.
    write(tmp.path(), "hooks/pre-commit", "x\n");
    write(&repo, ".git/config", "[core]\nhooksPath = ../hooks\n");
    let set = set_of(&repo);
    assert!(set
        .not_covered()
        .any(|(at, why)| at == ".git/config core.hooksPath" && why.contains("only its path")));
    assert!(!keys(&set).iter().any(|k| k.contains("hooks/pre-commit")));
    // The work tree itself as the hooks folder: its own files only.
    write(&repo, ".git/config", "[core]\nhooksPath = .\n");
    write(&repo, "pre-push", "x\n");
    write(&repo, "src/main.rs", "x\n");
    let set = set_of(&repo);
    assert!(keys(&set).contains(&"pre-push"));
    assert!(!keys(&set).contains(&"src/main.rs"));
}

#[test]
fn a_worktrees_own_git_config_and_its_clones_hooks_are_in_the_agent_set() {
    let (tmp, repo) = repository();
    let wt = std::fs::canonicalize(tmp.path()).unwrap().join("wt");
    linked_worktree(&repo, &wt);
    let before = set_of(&wt);
    assert_eq!(keys(&before), [".git/config"]);
    assert!(before.findings().is_empty(), "{:?}", before.findings());
    write(
        &repo,
        ".git/worktrees/wt/config.worktree",
        "[core]\nfsmonitor = x\n",
    );
    let own = set_of(&wt);
    assert_ne!(own.hash(), before.hash());
    assert!(found(
        &own,
        &["worktrees/wt/config.worktree", "core.fsmonitor"]
    ));
    write(&repo, ".git/hooks/post-checkout", "x\n");
    let hooked = set_of(&wt);
    assert_ne!(hooked.hash(), own.hash());
    assert!(keys(&hooked).contains(&".git/hooks/post-checkout"));
    // The clone's own `config.worktree`, for an agent in the clone.
    let clone = set_of(&repo).hash();
    write(&repo, ".git/config.worktree", "[core]\nfsmonitor = x\n");
    assert_ne!(set_of(&repo).hash(), clone);
}

/// A submodule's git folder, a nested clone, a folder shaped like a git
/// folder (each run by git when an agent works in or below it), and the
/// repository above the start folder.
#[test]
fn submodule_nested_and_bare_shaped_repositories_are_in_the_agent_set() {
    let (_tmp, repo) = repository();
    let module = repo.join(".git/modules/sub");
    git_folder(&module);
    write(&module, "config", "[core]\nworktree = ../../../sub\n");
    write(&repo, "sub/.git", "gitdir: ../.git/modules/sub\n");
    git_folder(&repo.join("clones/a/.git"));
    git_folder(&repo.join("data"));
    write(&repo, "alias/HEAD", "ref: refs/heads/main\n");
    write(&repo, "alias/commondir", "../data\n");
    let mut last = set_of(&repo);
    // Only the folder that takes its config from another is a finding.
    assert_eq!(last.findings().len(), 1, "{:?}", last.findings());
    assert!(found(
        &last,
        &["alias/commondir takes the config and hooks"]
    ));
    for config in [
        ".git/modules/sub/config",
        "clones/a/.git/config",
        "data/config",
    ] {
        assert!(keys(&last).contains(&config), "{config}: {:?}", keys(&last));
        let text = std::fs::read_to_string(repo.join(config)).unwrap();
        write(&repo, config, &format!("{text}[core]\nfsmonitor = x\n"));
        let now = set_of(&repo);
        assert_ne!(now.hash(), last.hash(), "{config}");
        assert!(found(&now, &[config, "core.fsmonitor"]));
        last = now;
    }
    for hook in [
        ".git/modules/sub/hooks/post-merge",
        "clones/a/.git/hooks/post-merge",
        "data/hooks/post-merge",
    ] {
        write(&repo, hook, "x\n");
        let now = set_of(&repo);
        assert_ne!(now.hash(), last.hash(), "{hook}");
        last = now;
    }
    assert_eq!(
        last.nested_repository("clones/a/.git/config"),
        Some("clones/a")
    );
    // From the submodule, its own files and the repository above it.
    write(&repo, ".git/hooks/pre-push", "x\n");
    let from_sub = AutorunSet::collect(&chain(&repo.join("sub"), repo.parent()));
    let shown = keys(&from_sub);
    assert!(shown.contains(&".git/config"), "{shown:?}");
    assert!(shown.contains(&"../.git/hooks/pre-push"), "{shown:?}");
}

#[test]
fn a_git_attributes_file_counts_only_when_it_names_a_driver() {
    let (_tmp, repo) = repository();
    let before = set_of(&repo).hash();
    write(
        &repo,
        "src/.gitattributes",
        "# filter=x\n*.txt text eol=lf -diff\n",
    );
    assert_eq!(set_of(&repo).hash(), before);
    write(&repo, "src/.gitattributes", "*.txt filter=x\n");
    let set = set_of(&repo);
    assert!(keys(&set).contains(&"src/.gitattributes"));
    write(&repo, ".git/info/attributes", "*.txt diff=x\n");
    let both = set_of(&repo);
    assert_ne!(both.hash(), set.hash());
    assert!(keys(&both).contains(&".git/info/attributes"));
}

/// A contained agent can write its worktree's `.git`: once that is not the
/// link the app recorded, the folder is refused rather than read from a
/// git folder the agent chose.
#[test]
fn a_recorded_worktree_with_another_git_link_refuses_the_agent_set() {
    let (tmp, repo) = repository();
    let wt = std::fs::canonicalize(tmp.path()).unwrap().join("wt");
    linked_worktree(&repo, &wt);
    let recorded = [RecordedWorktree {
        worktree: wt.clone(),
        common: repo.join(".git"),
    }];
    let read = |start: &Path| {
        AutorunSet::collect_with(
            &[start.to_path_buf()],
            &Options {
                recorded: &recorded,
                ..Options::default()
            },
        )
    };
    assert_eq!(read(&wt).refusal(), None);
    git_folder(&wt.join(".own"));
    write(&wt, ".git", "gitdir: .own\n");
    assert!(read(&wt).refusal().is_some());
    // The same from a folder above it.
    assert!(read(tmp.path()).refusal().is_some());
    // Not recorded, it is read, and the prompt says it does not fit.
    assert!(found(&set_of(&wt), &["does not name this folder back"]));
}

#[test]
fn a_git_folder_on_another_machine_is_refused_unread() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), ".git", "gitdir: //host.invalid/share/repo\n");
    let set = set_of(tmp.path());
    assert!(set.refusal().is_some_and(|r| r.contains("another machine")));
    assert!(is_network(r"\\host\share"));
    assert!(is_network(r"\\?\UNC\host\share"));
    assert!(!is_network(r"\\?\C:\repo"));
    assert!(!is_network("/srv/repo"));
}

/// A push's approval takes a repository's git files along only while they
/// hold nothing but settings that describe it.
#[test]
fn only_plain_git_files_join_a_pushed_trees_set() {
    let (_tmp, repo) = repository();
    let origin = "[remote \"origin\"]\nurl = https://example.test/a.git\nfetch = +refs/heads/*:refs/remotes/origin/*\n";
    write(&repo, ".git/config", &format!("{PLAIN}{origin}"));
    let disk = set_of(&repo);
    let joined = AutorunSet::default().with_plain_git_of(&disk).unwrap();
    assert_eq!(joined.hash(), disk.hash());
    for extra in [
        "[core]\nfsmonitor = x\n",
        "[include]\npath = x\n",
        // A setting this check does not know.
        "[future]\nrun = x\n",
    ] {
        write(&repo, ".git/config", &format!("{PLAIN}{extra}"));
        let disk = set_of(&repo);
        assert!(
            AutorunSet::default().with_plain_git_of(&disk).is_none(),
            "{extra}"
        );
    }
    write(&repo, ".git/config", PLAIN);
    write(&repo, ".git/hooks/pre-push", "x\n");
    let disk = set_of(&repo);
    assert!(AutorunSet::default().with_plain_git_of(&disk).is_none());
}

/// The prompt's copy of a config holds no password; code shaped like one
/// stays readable, and the hash is of the file as it is.
#[test]
fn a_password_in_a_git_remote_is_masked_and_code_is_not() {
    let (_tmp, repo) = repository();
    let with = |password: &str| {
        format!("[remote \"o\"]\nurl = https://me:{password}@example.test/a.git\n")
    };
    write(&repo, ".git/config", &with("hunter2"));
    let set = set_of(&repo);
    let (_, file) = set.configs().next().unwrap();
    let shown = file.text.as_deref().unwrap();
    assert!(!shown.contains("hunter2"), "{shown}");
    assert!(shown.contains("example.test/a.git"));
    write(&repo, ".git/config", &with("hunter3"));
    assert_ne!(set_of(&repo).hash(), set.hash());
    let code = "[alias]\nx = \"!curl https://a;run$IFS@b\"\n";
    assert_eq!(git_config::masked(code), code);
}

/// The layout above is git's own: a real clone, worktree and submodule
/// read the same way.
#[test]
fn real_git_worktrees_and_submodules_are_read_without_findings() {
    let tmp = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let git = |dir: &Path, args: &[&str]| {
        let mut cmd = std::process::Command::new("git");
        crate::child_env::no_window(&mut cmd);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .arg("-C")
            .arg(plain(dir.to_path_buf()))
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(["-c", "commit.gpgsign=false"])
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let (lib, repo, wt) = (base.join("lib"), base.join("repo"), base.join("wt"));
    for dir in [&lib, &repo] {
        std::fs::create_dir_all(dir).unwrap();
        if !git(dir, &["init", "-q"]) {
            eprintln!("git not on PATH; skipping");
            return;
        }
        write(dir, "a.txt", "a\n");
        assert!(git(dir, &["add", "."]));
        assert!(git(dir, &["commit", "-q", "-m", "init"]));
    }
    assert!(git(
        &repo,
        &["submodule", "--quiet", "add", &slash(&lib), "sub"]
    ));
    assert!(git(
        &repo,
        &["worktree", "add", "-q", "-b", "agent", &slash(&wt)]
    ));
    let set = set_of(&repo);
    assert_eq!(set.refusal(), None);
    assert!(set.findings().is_empty(), "{:?}", set.findings());
    let shown = keys(&set);
    assert!(shown.contains(&".git/config"), "{shown:?}");
    assert!(shown.contains(&".git/modules/sub/config"), "{shown:?}");
    // The stock hooks git installs are samples: none is covered.
    assert!(!shown.iter().any(|k| k.contains("hooks/")), "{shown:?}");
    let from_wt = set_of(&wt);
    assert_eq!(keys(&from_wt), [".git/config"]);
    assert!(from_wt.findings().is_empty(), "{:?}", from_wt.findings());
    assert!(git(&repo, &["config", "extensions.worktreeConfig", "true"]));
    assert!(git(&wt, &["config", "--worktree", "core.fsmonitor", "x"]));
    assert!(found(&set_of(&wt), &["config.worktree", "core.fsmonitor"]));
}

// ---- the exception for plain git config --------------------------------------

const ORIGIN: &str = "[remote \"origin\"]\n\turl = https://example.test/a.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n";

/// The set with the person's exception on.
fn excepted(root: &Path) -> AutorunSet {
    AutorunSet::collect_with(
        &[root.to_path_buf()],
        &Options {
            exempt_plain_git_config: true,
            ..Options::default()
        },
    )
}

/// With the exception on, a plain repository plus `text` in its config asks.
fn config_still_asks(text: &str) {
    let (_tmp, repo) = repository();
    write(&repo, ".git/config", &format!("{PLAIN}{ORIGIN}"));
    assert!(excepted(&repo).is_empty(), "the plain config is left out");
    write(&repo, ".git/config", &format!("{PLAIN}{ORIGIN}{text}"));
    let set = excepted(&repo);
    assert!(!set.is_empty(), "left out: {text}");
    assert!(keys(&set).contains(&".git/config"), "{text}");
    write(
        &repo,
        ".git/config",
        &format!("{PLAIN}{ORIGIN}{text}\n# x\n"),
    );
    assert_ne!(excepted(&repo).hash(), set.hash(), "{text}");
}

#[test]
fn a_plain_git_config_is_left_out_only_with_the_exception() {
    let (_tmp, repo) = repository();
    assert!(!set_of(&repo).is_empty(), "off, it asks the first time");
    assert!(excepted(&repo).is_empty());
    let before = set_of(&repo).hash();
    write(&repo, ".git/config", &format!("{PLAIN}{ORIGIN}"));
    assert_ne!(set_of(&repo).hash(), before, "off, it asks on a change");
    assert!(excepted(&repo).is_empty());
    for address in [
        "ssh://git@example.test:22/a.git",
        "git@example.test:a/b.git",
    ] {
        write(
            &repo,
            ".git/config",
            &format!("[remote \"o\"]\nurl = {address}\n"),
        );
        assert!(excepted(&repo).is_empty(), "{address}");
    }
}

#[test]
fn with_the_git_config_exception_a_hook_still_asks() {
    let (_tmp, repo) = repository();
    write(&repo, ".git/hooks/pre-push", "x\n");
    let set = excepted(&repo);
    assert_eq!(keys(&set), [".git/hooks/pre-push"]);
    write(&repo, ".git/hooks/pre-push", "y\n");
    assert_ne!(excepted(&repo).hash(), set.hash());
}

#[test]
fn with_the_git_config_exception_a_command_running_key_still_asks() {
    for text in [
        "[core]\nfsmonitor = x\n",
        "[core]\nsshCommand = x\n",
        "[core]\npager = x\n",
        "[core]\neditor = x\n",
        "[core]\naskPass = x\n",
        "[credential]\nhelper = x\n",
        "[credential \"https://example.test\"]\nusername = x\n",
        "[filter \"a\"]\nprocess = x\n",
        "[diff \"a\"]\ntextconv = x\n",
        "[merge \"a\"]\ndriver = x\n",
        "[gpg]\nprogram = x\n",
        "[sequence]\neditor = x\n",
        "[alias]\nst = !x\n",
        "[uploadpack]\npackObjectsHook = x\n",
        "[protocol \"ext\"]\nallow = always\n",
        "[submodule \"a\"]\nupdate = !x\n",
        "[remote \"origin\"]\nuploadpack = x\n",
        "[remote \"origin\"]\nreceivepack = x\n",
        "[remote \"origin\"]\nvcs = x\n",
        "[remote \"origin\"]\nproxy = x\n",
        "[url \"ext::x\"]\ninsteadOf = https://example.test/\n",
        "[url \"https://b.test/\"]\ninsteadOf = https://example.test/\n",
        "[branch \"main\"]\nmergeOptions = -s x\n",
    ] {
        config_still_asks(text);
    }
}

#[test]
fn with_the_git_config_exception_an_include_still_asks() {
    for text in [
        "[include]\npath = more.cfg\n",
        "[include]\npath = ../../elsewhere.cfg\n",
        "[includeIf \"onbranch:main\"]\npath = more.cfg\n",
    ] {
        config_still_asks(text);
    }
    // What a config includes counts even when it is plain itself.
    let (_tmp, repo) = repository();
    write(&repo, ".git/config", "[include]\npath = more.cfg\n");
    write(&repo, ".git/more.cfg", PLAIN);
    assert_eq!(keys(&excepted(&repo)), [".git/config", ".git/more.cfg"]);
}

#[test]
fn with_the_git_config_exception_a_redirect_still_asks() {
    config_still_asks("[core]\nhooksPath = x\n");
    config_still_asks("[core]\nworktree = ../..\n");
    config_still_asks("[core]\nattributesFile = x\n");
    // A `.git` that names a folder which does not belong to it.
    let (tmp, repo) = repository();
    let other = std::fs::canonicalize(tmp.path()).unwrap().join("other");
    write(&other, ".git", "gitdir: ../repo/.git\n");
    let set = excepted(&other);
    assert!(keys(&set).contains(&".git"), "{:?}", keys(&set));
    assert!(found(&set, &["does not name this folder back"]));
    // Led to another folder that reads the same: still a change.
    git_folder(&tmp.path().join("twin"));
    write(&other, ".git", "gitdir: ../twin\n");
    assert_ne!(excepted(&other).hash(), set.hash());
    // A git folder that takes its config from another.
    write(&repo, ".git/commondir", "../../twin\n");
    let set = excepted(&repo);
    assert!(keys(&set).contains(&".git/commondir"), "{:?}", keys(&set));
    assert!(found(&set, &["takes the config and hooks from", "twin"]));
}

#[test]
fn with_the_git_config_exception_driver_attributes_still_ask() {
    for file in [
        ".gitattributes",
        "src/.gitattributes",
        ".git/info/attributes",
    ] {
        let (_tmp, repo) = repository();
        write(&repo, file, "*.txt filter=x\n");
        let set = excepted(&repo);
        assert_eq!(keys(&set), [file]);
        write(&repo, file, "*.txt filter=y\n");
        assert_ne!(excepted(&repo).hash(), set.hash(), "{file}");
    }
}

#[test]
fn with_the_git_config_exception_an_unknown_setting_still_asks() {
    for text in [
        "[future]\nkey = x\n",
        "[core]\nfuture = true\n",
        "[remote \"origin\"]\nfuture = x\n",
        // A known name in a section it does not belong to, or with a value
        // that is not one of its own.
        "[core \"a\"]\nbare = false\n",
        "[core]\nautocrlf = x\n",
        "[extensions]\nobjectFormat = x\n",
        "[core]\nsymlinks = true\n",
    ] {
        config_still_asks(text);
    }
}

#[test]
fn with_the_git_config_exception_an_unreadable_config_still_asks() {
    config_still_asks("[core\nbare = false\n");
    config_still_asks("[core]\nbare\u{0} = false\n");
    let (_tmp, repo) = repository();
    std::fs::write(repo.join(".git/config"), b"[core]\nbare = false # \xff\n").unwrap();
    assert!(!excepted(&repo).is_empty());
    // One worktree's own config counts by itself.
    write(&repo, ".git/config", PLAIN);
    write(&repo, ".git/config.worktree", "[core]\nfsmonitor = x\n");
    assert_eq!(keys(&excepted(&repo)), [".git/config.worktree"]);
}

/// A remote's address decides, not only its key: one that runs a helper, or
/// names a folder on this machine (whose hooks a push runs), asks.
#[test]
fn with_the_git_config_exception_a_remote_address_that_can_run_code_still_asks() {
    for address in [
        "ext::sh -c x",
        "helper::https://example.test/a",
        "../evil",
        "/srv/evil",
        "evil",
        "C:/evil",
        "file:///srv/evil",
        "git://example.test/a",
        "ssh://-oProxyCommand=x/a",
        "-oProxyCommand=x:a",
        "example.test:-x",
        "//host/share",
    ] {
        config_still_asks(&format!("[remote \"b\"]\nurl = {address}\n"));
        config_still_asks(&format!("[remote \"origin\"]\npushurl = {address}\n"));
        config_still_asks(&format!("[submodule \"b\"]\nurl = {address}\n"));
        // A branch's remote may be an address itself.
        config_still_asks(&format!("[branch \"b\"]\nremote = {address}\n"));
    }
    // A remote without an address is read as a folder of that name.
    config_still_asks("[remote \"b\"]\nfetch = +refs/heads/*:refs/remotes/b/*\n");
    config_still_asks("[submodule \"../b\"]\nurl = https://example.test/b\n");
}
