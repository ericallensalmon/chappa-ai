use super::*;
use std::path::Path;

fn recipe(tool_type: &str, args: &[&str], runtime: Runtime) -> Recipe {
    Recipe {
        tool_type: tool_type.to_owned(),
        program: tool_type.to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        agent_words: AgentWords::Nothing,
        env_names: vec!["B_TOKEN".into(), "A_URL".into()],
        runtime,
    }
}

fn host() -> Runtime {
    Runtime::Host { account: None }
}

fn contained() -> Runtime {
    Runtime::Contained {
        egress: vec!["api.example.com".into(), "*.registry.example".into()],
        models: vec!["local-model".into()],
        stack_host: None,
        read_only: false,
    }
}

/// A folder read with nothing in it.
fn empty_folder() -> FolderFacts {
    FolderFacts {
        folder: "/srv/app".into(),
        ..FolderFacts::default()
    }
}

fn held(folder: Option<FolderFacts>) -> Held {
    Held {
        folder,
        broker: Some(vec!["github".into()]),
    }
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn rec(
    tool: u32,
    folder: &str,
    posture: Posture,
    facts: Option<FolderFacts>,
    at_ms: u64,
) -> Recorded {
    Recorded {
        tool,
        folder: folder.to_owned(),
        project: None,
        posture,
        folder_facts: facts,
        at_ms,
    }
}

fn facts_of(dir: &Path) -> FolderFacts {
    let set = AutorunSet::collect(&[dir.to_path_buf()]);
    FolderFacts::of("/srv/app", &set)
}

/// Uncontained on this computer: it runs as the person, reaches anywhere,
/// writes anywhere the account can and gets the whole environment; that is
/// unsafe whatever else holds.
#[test]
fn a_host_tool_runs_as_you_and_reaches_anywhere() {
    let p = build(&recipe("claude", &[], host()), &held(Some(empty_folder())));
    assert_eq!(p.runs_as, RunsAs::You);
    assert_eq!(p.network, Fact::known(Network::Anywhere));
    assert_eq!(p.writes, Fact::known(Writes::Anywhere));
    assert!(p.credentials.whole_environment);
    assert_eq!(p.credentials.env, ["A_URL", "B_TOKEN"]);
    assert_eq!(p.credentials.broker, Fact::known(vec!["github".to_owned()]));
    assert_eq!(
        p.commands,
        Fact::known(Commands {
            without_asking: false,
            because: vec![]
        })
    );
    assert_eq!(
        p.unsafe_reasons(),
        [Unsafe::RunsAsYou, Unsafe::NetworkAnywhere]
    );
    assert!(matches!(p.account_settings, Fact::Unknown { .. }));
}

/// Contained: its worktree, the containment's host list, the names passed;
/// with commands that ask, not unsafe. Read-only writes nothing.
#[test]
fn a_contained_tool_reaches_only_its_list_and_writes_only_its_worktree() {
    let p = build(
        &recipe("claude", &[], contained()),
        &held(Some(empty_folder())),
    );
    assert_eq!(p.runs_as, RunsAs::Contained { read_only: false });
    assert_eq!(
        p.network,
        Fact::known(Network::Only {
            hosts: vec![
                "api.example.com".into(),
                "*.registry.example".into(),
                "local-model.chappa".into()
            ]
        })
    );
    assert_eq!(p.writes, Fact::known(Writes::Worktree));
    assert!(!p.credentials.whole_environment);
    assert!(!p.is_unsafe(), "{:?}", p.unsafe_reasons());
    let mut ro = contained();
    if let Runtime::Contained { read_only, .. } = &mut ro {
        *read_only = true;
    }
    let p = build(&recipe("claude", &[], ro), &held(Some(empty_folder())));
    assert_eq!(p.writes, Fact::known(Writes::Nothing));
}

/// What the app does not know is shown as not known and counts as the
/// unsafe answer: a container it does not manage reaches who knows where, a
/// folder never read may allow anything, a tool type whose default is not
/// known may not ask, agents allowed any words may add a bypass, and a
/// stopped broker attaches who knows what.
#[test]
fn an_unknown_fact_counts_as_unsafe() {
    let docker = Runtime::DockerExec {
        container: "dev".into(),
    };
    let p = build(&recipe("claude", &[], docker), &held(Some(empty_folder())));
    assert!(matches!(p.network, Fact::Unknown { .. }));
    assert!(matches!(p.writes, Fact::Unknown { .. }));
    assert_eq!(p.unsafe_reasons(), [Unsafe::NetworkAnywhere]);

    let p = build(&recipe("claude", &[], contained()), &Held::default());
    assert!(
        matches!(p.commands, Fact::Unknown { .. }),
        "{:?}",
        p.commands
    );
    assert!(matches!(p.tools, Fact::Unknown { .. }));
    assert!(matches!(p.credentials.broker, Fact::Unknown { .. }));
    assert_eq!(p.unsafe_reasons(), [Unsafe::CommandsWithoutAsking]);

    let p = build(
        &recipe("opencode", &[], contained()),
        &held(Some(empty_folder())),
    );
    assert!(matches!(p.commands, Fact::Unknown { .. }));
    assert_eq!(p.unsafe_reasons(), [Unsafe::CommandsWithoutAsking]);

    let mut any = recipe("claude", &[], contained());
    any.agent_words = AgentWords::Any;
    let p = build(&any, &held(Some(empty_folder())));
    assert!(matches!(p.commands, Fact::Unknown { .. }));
    assert!(p.is_unsafe());

    let refused = FolderFacts {
        refused: Some("the check ran out of time".into()),
        ..empty_folder()
    };
    let p = build(&recipe("claude", &[], contained()), &held(Some(refused)));
    assert!(matches!(p.commands, Fact::Unknown { .. }));
    assert!(matches!(p.tools, Fact::Unknown { .. }));
    assert!(p.is_unsafe());
}

/// The launch words of each tool type that run commands without asking.
#[test]
fn launch_words_that_skip_asking_are_named() {
    let cases: &[(&str, &[&str])] = &[
        ("claude", &["--dangerously-skip-permissions"]),
        ("claude", &["--permission-mode", "bypassPermissions"]),
        ("claude", &["--permission-mode=bypassPermissions"]),
        ("claude", &["--allowedTools", "Read", "Bash(git log:*)"]),
        ("codex", &["-a", "never"]),
        ("codex", &["--full-auto"]),
        ("codex", &["-c", "approval_policy=\"never\""]),
        ("gemini", &["--approval-mode=yolo"]),
        ("gemini", &["-y"]),
        ("copilot", &["--allow-tool", "shell(git)"]),
        ("amp", &["--dangerously-allow-all"]),
        ("custom", &["--yolo"]),
    ];
    for (t, args) in cases {
        let p = build(&recipe(t, args, contained()), &held(Some(empty_folder())));
        let c = p
            .commands
            .value()
            .unwrap_or_else(|| panic!("{t} {args:?}: {:?}", p.commands));
        assert!(c.without_asking, "{t} {args:?}");
        assert!(
            c.because[0].starts_with("its launch command has `"),
            "{:?}",
            c.because
        );
    }
    for (t, args) in [
        ("claude", &["--permission-mode", "acceptEdits"][..]),
        ("claude", &["--allowedTools", "Read", "Edit"][..]),
        ("codex", &["-a", "on-request"][..]),
        ("gemini", &["--approval-mode", "auto_edit"][..]),
    ] {
        let p = build(&recipe(t, args, contained()), &held(Some(empty_folder())));
        assert_eq!(
            p.commands,
            Fact::known(Commands {
                without_asking: false,
                because: vec![]
            }),
            "{t} {args:?}"
        );
    }
    let mut listed = recipe("claude", &[], contained());
    listed.agent_words = AgentWords::Listed {
        words: vec!["--dangerously-skip-permissions".into()],
    };
    let p = build(&listed, &held(Some(empty_folder())));
    assert_eq!(
        p.commands.value().map(|c| c.because.clone()),
        Some(vec![
            "agents that start it may add `--dangerously-skip-permissions`".to_owned()
        ])
    );
}

/// The folder's own settings, as its trust reads them: permission modes
/// and lists for the tool that reads each file, servers with whether they
/// are pinned, plugins, and what runs on its own.
#[test]
fn the_folders_settings_are_read_from_its_trust_set() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        ".claude/settings.json",
        r#"{"permissions":{"allow":["Read","Bash(npm run:*)"],"defaultMode":"bypassPermissions"},
            "enabledPlugins":{"helper@market":true,"off@market":false},
            "hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
    );
    write(
        dir.path(),
        ".mcp.json",
        r#"{"mcpServers":{
            "loose":{"command":"npx","args":["-y","some-server"]},
            "exact":{"command":"npx","args":["-y","@scope/some-server@1.4.2"]},
            "remote":{"type":"http","url":"https://mcp.example.com"},
            "py":{"command":"uvx","args":["tool==2.0.1"]},
            "local":{"command":"node","args":["server.js"]}}}"#,
    );
    write(
        dir.path(),
        ".codex/config.toml",
        "approval_policy = \"never\"\n",
    );
    let f = facts_of(dir.path());
    assert_eq!(f.refused, None);

    let claude = build(&recipe("claude", &[], contained()), &held(Some(f.clone())));
    let c = claude.commands.value().expect("known");
    assert!(c.without_asking);
    assert_eq!(
        c.because,
        [
            ".claude/settings.json starts it in the mode that asks about nothing",
            ".claude/settings.json allows Bash(npm run:*) without asking",
        ]
    );
    let codex = build(&recipe("codex", &[], contained()), &held(Some(f.clone())));
    assert_eq!(
        codex.commands.value().map(|c| c.because.clone()),
        Some(vec![
            ".codex/config.toml sets approval_policy = \"never\"".to_owned()
        ])
    );
    // Gemini reads neither file: it asks, as by default.
    let gemini = build(&recipe("gemini", &[], contained()), &held(Some(f.clone())));
    assert_eq!(
        gemini.commands.value().map(|c| c.without_asking),
        Some(false)
    );

    let tools = claude.tools.value().expect("known");
    let pin = |name: &str| {
        tools
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.pinned.clone())
    };
    assert_eq!(pin("loose"), Some(Fact::known(false)));
    assert_eq!(pin("exact"), Some(Fact::known(true)));
    assert_eq!(pin("remote"), Some(Fact::known(false)));
    assert_eq!(pin("py"), Some(Fact::known(true)));
    assert!(matches!(pin("local"), Some(Fact::Unknown { .. })));
    assert!(tools.iter().all(|s| !s.watched));
    let plugins: Vec<&str> = tools
        .iter()
        .filter(|s| s.kind == ServerKind::Plugin)
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(plugins, ["helper@market"]);
    let on_its_own = claude.on_its_own.value().expect("known");
    assert!(
        on_its_own
            .iter()
            .any(|l| l.contains(".claude/settings.json")),
        "{on_its_own:?}"
    );
}

/// A settings file that does not parse may allow anything: the tool that
/// reads it gets "not known", which is unsafe.
#[test]
fn a_settings_file_that_does_not_parse_is_not_known() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        ".claude/settings.json",
        "{\"permissions\": {\"allow\": [",
    );
    let f = facts_of(dir.path());
    let p = build(&recipe("claude", &[], contained()), &held(Some(f)));
    assert!(
        matches!(p.commands, Fact::Unknown { .. }),
        "{:?}",
        p.commands
    );
    assert!(p.unsafe_reasons().contains(&Unsafe::CommandsWithoutAsking));
}

/// The predicate: each of the three reasons on its own makes a setup
/// unsafe, and a setup with none of them is not.
#[test]
fn the_unsafe_predicate_names_each_reason() {
    let safe = build(
        &recipe("claude", &[], contained()),
        &held(Some(empty_folder())),
    );
    assert!(!safe.is_unsafe());
    let mut p = safe.clone();
    p.runs_as = RunsAs::You;
    assert_eq!(p.unsafe_reasons(), [Unsafe::RunsAsYou]);
    let mut p = safe.clone();
    p.network = Fact::known(Network::Anywhere);
    assert_eq!(p.unsafe_reasons(), [Unsafe::NetworkAnywhere]);
    let mut p = safe.clone();
    p.commands = Fact::known(Commands {
        without_asking: true,
        because: vec!["x".into()],
    });
    assert_eq!(p.unsafe_reasons(), [Unsafe::CommandsWithoutAsking]);
    let mut p = safe;
    p.runs_as = RunsAs::Account {
        name: "agent".into(),
    };
    p.network = Fact::known(Network::Anywhere);
    assert_eq!(p.unsafe_reasons(), [Unsafe::NetworkAnywhere]);
}

/// A changed fact between two starts of one setup raises one warning, at
/// the start that sees it; the starts after it with nothing new raise none,
/// and the first start of a setup has nothing to compare with.
#[test]
fn a_changed_fact_raises_the_warning_once() {
    let mut t = Tracker::default();
    let safe = build(
        &recipe("claude", &[], contained()),
        &held(Some(empty_folder())),
    );
    assert_eq!(
        t.start(rec(3, "/srv/app", safe.clone(), None, 1), "reviewer"),
        None
    );
    assert_eq!(
        t.start(rec(3, "/srv/app", safe.clone(), None, 2), "reviewer"),
        None
    );
    let loose = build(
        &recipe("claude", &["--dangerously-skip-permissions"], host()),
        &held(Some(empty_folder())),
    );
    let w = t
        .start(rec(3, "/srv/app", loose.clone(), None, 3), "reviewer")
        .expect("a warning");
    assert_eq!(w.tool_name, "reviewer");
    assert!(
        w.changes
            .iter()
            .any(|c| c == "Runs as: was contained, now as you"),
        "{:?}",
        w.changes
    );
    assert!(
        w.changes
            .iter()
            .any(|c| c.starts_with("Network: was only ")),
        "{:?}",
        w.changes
    );
    assert!(
        w.changes
            .iter()
            .any(|c| c.starts_with("Runs commands without asking: was no, now yes")),
        "{:?}",
        w.changes
    );
    assert_eq!(t.warnings.len(), 1);
    assert_eq!(
        t.start(rec(3, "/srv/app", loose.clone(), None, 4), "reviewer"),
        None
    );
    assert_eq!(t.warnings.len(), 1, "the same posture again is not news");
    // Another folder is another setup: its first start compares with nothing.
    assert_eq!(
        t.start(rec(3, "/srv/other", safe.clone(), None, 5), "reviewer"),
        None
    );
    // A second change before the first was dismissed replaces it.
    let w2 = t
        .start(rec(3, "/srv/app", safe, None, 6), "reviewer")
        .expect("changed back");
    assert_eq!(t.warnings.len(), 1);
    assert_eq!(t.warnings[0].id, w2.id);
    assert!(t.dismiss(&w2.id));
    assert!(t.warnings.is_empty());
    assert!(!t.dismiss(&w2.id));
    assert_eq!(t.latest_for(3).map(|r| r.at_ms), Some(6));
    t.forget_tool(3);
    assert!(t.latest_for(3).is_none());
}

/// The tracker keeps through a save and a load.
#[test]
fn the_tracker_round_trips_as_json() {
    let mut t = Tracker::default();
    let p = build(
        &recipe("codex", &["-a", "never"], host()),
        &held(Some(empty_folder())),
    );
    t.start(rec(1, "/srv/app", p, Some(empty_folder()), 1), "x");
    let later = build(&recipe("codex", &[], host()), &held(None));
    assert!(t.start(rec(1, "/srv/app", later, None, 2), "x").is_some());
    let back: Tracker = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
    assert_eq!(back, t);
}

#[test]
fn pinned_versions_are_exact() {
    let argv = |w: &[&str]| -> Vec<String> { w.iter().map(|s| (*s).to_owned()).collect() };
    assert_eq!(
        pinned(&argv(&["npx", "-y", "pkg@1.2.3"])),
        Fact::known(true)
    );
    assert_eq!(
        pinned(&argv(&["npx.cmd", "pkg@latest"])),
        Fact::known(false)
    );
    assert_eq!(pinned(&argv(&["npx", "pkg@^1.2.0"])), Fact::known(false));
    assert_eq!(pinned(&argv(&["npx", "@scope/pkg"])), Fact::known(false));
    assert_eq!(
        pinned(&argv(&["pnpm", "dlx", "pkg@1.0.0-beta.1"])),
        Fact::known(true)
    );
    assert_eq!(
        pinned(&argv(&["uvx", "--from", "tool==1.0.0", "tool"])),
        Fact::known(true)
    );
    assert_eq!(pinned(&argv(&["uvx", "tool"])), Fact::known(false));
    assert_eq!(
        pinned(&argv(&["docker", "run", "-i", "img:1"])),
        Fact::known(false)
    );
    assert_eq!(
        pinned(&argv(&["docker", "run", "-i", "img@sha256:abc"])),
        Fact::known(true)
    );
    assert!(matches!(
        pinned(&argv(&["python", "server.py"])),
        Fact::Unknown { .. }
    ));
    assert!(matches!(pinned(&[]), Fact::Unknown { .. }));
}

/// Building the card reads no file, looks no path up and starts no
/// program: the folder's facts come from the set its trust already read,
/// and everything else from values passed in. The kernel traps any such
/// call on the building thread, so code that ignores the error is caught
/// too.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn building_the_card_reads_no_file_and_starts_no_program() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        ".claude/settings.json",
        r#"{"permissions":{"allow":["Bash(make:*)"]},"mcpServers":{"s":{"command":"npx","args":["s"]}}}"#,
    );
    write(
        dir.path(),
        ".mcp.json",
        r#"{"mcpServers":{"t":{"url":"https://x.example"}}}"#,
    );
    let set = AutorunSet::collect(&[dir.path().to_path_buf()]);
    let r = recipe("claude", &["--allowedTools", "Bash(git:*)"], contained());
    let (posture, calls) = crate::test_support::no_io::without_io(move || {
        let facts = FolderFacts::of("/srv/app", &set);
        let posture = build(&r, &held(Some(facts)));
        let _ = posture.changes_since(&posture);
        posture
    });
    assert!(
        calls.is_empty(),
        "building the card made these calls: {calls:?}"
    );
    assert_eq!(posture.commands.value().map(|c| c.because.len()), Some(2));
    assert_eq!(posture.tools.value().map(Vec::len), Some(2));
}
