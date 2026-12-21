//! Registering the app's MCP server with a CLI the person starts outside
//! the app: only with their key, over exactly the commands the page showed,
//! run by the CLI itself. The "CLI" is a script that records its arguments
//! and changes a config in a temporary home, so no real one is touched.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use app_lib::mcp_outside::{apply, look, Act, OutsideDto, Place, Row, State};

struct Rig {
    dir: tempfile::TempDir,
}

/// A path as the fake CLI can write it into JSON unescaped.
fn plain(path: &Path) -> PathBuf {
    PathBuf::from(path.display().to_string().replace('\\', "/"))
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        // A folder with a space: one argument all the same.
        std::fs::create_dir_all(dir.path().join("my app")).unwrap();
        std::fs::write(dir.path().join("my app/chappa-ai-mcp"), "server").unwrap();
        let rig = Self { dir };
        rig.write_cli();
        rig
    }

    #[cfg(unix)]
    fn write_cli(&self) {
        stack_core::test_support::write_executable(
            &self.cli(),
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{d}/log'\nc='{d}/home/.claude.json'\n\
                 case \"$2\" in\n\
                 add) printf '{{\"mcpServers\":{{\"chappa-ai\":{{\"command\":\"%s\"}}}}}}' \"$7\" > \"$c\";;\n\
                 remove) echo '{{}}' > \"$c\";;\nesac\n",
                d = self.dir.path().display()
            ),
        );
    }

    /// An npm-style batch file, which cmd.exe runs.
    #[cfg(windows)]
    fn write_cli(&self) {
        std::fs::write(
            self.cli(),
            "@echo off\r\n\
             >>\"%~dp0log\" echo %*\r\n\
             if \"%~2\"==\"add\" >\"%~dp0home\\.claude.json\" echo {\"mcpServers\":{\"chappa-ai\":{\"command\":\"%~7\"}}}\r\n\
             if \"%~2\"==\"remove\" >\"%~dp0home\\.claude.json\" echo {}\r\n",
        )
        .unwrap();
    }

    fn cli(&self) -> PathBuf {
        self.dir.path().join(if cfg!(windows) {
            "claude.cmd"
        } else {
            "claude"
        })
    }

    fn server(&self) -> PathBuf {
        plain(&self.dir.path().join("my app/chappa-ai-mcp"))
    }

    fn place(&self) -> Place {
        let cli = self.cli();
        Place {
            home: self.dir.path().join("home"),
            server: Some(self.server()),
            profile: false,
            find: Box::new(move |name| (name == "claude").then(|| cli.clone())),
            var: Box::new(|_| None),
        }
    }

    fn config(&self, text: &str) {
        std::fs::write(self.dir.path().join("home/.claude.json"), text).unwrap();
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("log"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().replace('"', ""))
            .collect()
    }
}

fn only(dto: OutsideDto) -> Row {
    assert_eq!(dto.rows.len(), 1, "only the CLIs that are installed");
    dto.rows.into_iter().next().unwrap()
}

fn shown(row: &Row, act: Act) -> Vec<String> {
    row.offers
        .iter()
        .find(|o| o.act == act)
        .unwrap_or_else(|| panic!("{act:?} is not offered: {row:?}"))
        .commands
        .clone()
}

#[test]
fn registering_waits_for_the_persons_key_over_exactly_the_shown_command() {
    let rig = Rig::new();
    let at = rig.place();
    let row = only(look(&at));
    assert_eq!(row.state, State::None);
    let commands = shown(&row, Act::Register);
    let server = rig.server().display().to_string();
    assert_eq!(
        commands,
        [format!(
            "{} mcp add -s user chappa-ai -- \"{server}\"",
            rig.cli().display()
        )]
    );
    assert!(row.offers[0].key);

    // Without the key nothing runs.
    let no = apply(&at, "claude", Act::Register, &commands, &|_| {
        Err("no key".to_owned())
    });
    assert_eq!(no.unwrap_err(), "no key");
    assert!(rig.log().is_empty());

    // Another command than the one shown is not even asked about.
    let asked = RefCell::new(Vec::new());
    let approve = |a: &app_lib::touch_gate::Action<'_>| {
        asked
            .borrow_mut()
            .push((a.content_hash.to_owned(), a.description.to_owned()));
        Ok(())
    };
    let other = [commands[0].replace("my app", "other")];
    assert!(apply(&at, "claude", Act::Register, &other, &approve).is_err());
    assert!(asked.borrow().is_empty());
    assert!(rig.log().is_empty());

    let row = apply(&at, "claude", Act::Register, &commands, &approve).unwrap();
    assert_eq!(row.state, State::Current, "{row:?}");
    assert_eq!(
        rig.log(),
        [format!("mcp add -s user chappa-ai -- {server}")]
    );
    let asked = asked.into_inner();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].1.contains(&commands[0]), "{}", asked[0].1);
    assert!(asked[0].1.contains("acts as you"), "{}", asked[0].1);

    // Removing takes a way in away: no key.
    let commands = shown(&row, Act::Remove);
    let row = apply(&at, "claude", Act::Remove, &commands, &|_| {
        panic!("removing asks for no key")
    })
    .unwrap();
    assert_eq!(row.state, State::None);
    assert_eq!(rig.log().len(), 2);
}

#[test]
fn a_registration_that_is_not_this_apps_server_is_named_and_updated() {
    let rig = Rig::new();
    let at = rig.place();
    let other = plain(&rig.dir.path().join("elsewhere"));
    std::fs::write(&other, "x").unwrap();
    let entry = |v: &str| format!("{{\"mcpServers\":{{\"chappa-ai\":{{\"command\":\"{v}\"}}}}}}");
    for (config, say) in [
        (entry("/gone/chappa-ai-mcp"), "a path that is missing"),
        (entry(&other.display().to_string()), "not with this app's"),
        (
            "{\"mcpServers\":{\"chappa-ai\":{\"type\":\"http\",\"url\":\"http://x\"}}}".to_owned(),
            "not with this app's",
        ),
        (
            format!(
                "{{\"mcpServers\":{{\"chappa-ai\":{{\"command\":\"{}\",\"args\":[\"--agent\"]}}}}}}",
                rig.server().display()
            ),
            "arguments",
        ),
    ] {
        rig.config(&config);
        let row = only(look(&at));
        assert_eq!(row.state, State::Outdated, "{config}");
        assert!(row.say.contains(say), "{}", row.say);
    }
    // The same way in, so the same key.
    let commands = shown(&only(look(&at)), Act::Update);
    assert_eq!(commands.len(), 2, "the old one goes first");
    assert!(apply(&at, "claude", Act::Update, &commands, &|_| Err("no".into())).is_err());
    assert!(rig.log().is_empty());
    let row = apply(&at, "claude", Act::Update, &commands, &|_| Ok(())).unwrap();
    assert_eq!(row.state, State::Current);
    let log = rig.log();
    assert_eq!(log[0], "mcp remove -s user chappa-ai");
    assert!(log[1].starts_with("mcp add -s user chappa-ai"));

    // A config that cannot be read is left alone, and its text not quoted.
    rig.config("{ secret-value");
    let row = only(look(&at));
    assert_eq!(row.state, State::Unknown);
    assert!(row.offers.is_empty() && !row.say.contains("secret-value"));
}

#[test]
fn a_profile_registers_nothing() {
    let rig = Rig::new();
    let mut at = rig.place();
    let commands = shown(&only(look(&at)), Act::Register);
    at.profile = true;
    let dto = look(&at);
    assert!(dto.refusal.is_some() && dto.snippet.is_none());
    assert!(only(dto).offers.is_empty());
    for act in [Act::Register, Act::Update, Act::Remove] {
        assert!(apply(&at, "claude", act, &commands, &|_| Ok(())).is_err());
    }
    assert!(rig.log().is_empty());
}

#[test]
fn a_cli_without_a_command_of_its_own_gets_the_lines_to_paste() {
    let rig = Rig::new();
    let mut at = rig.place();
    at.find = Box::new(|name| {
        ["codex", "opencode", "amp"]
            .contains(&name)
            .then(|| PathBuf::from(format!("/bin/{name}")))
    });
    std::fs::create_dir_all(at.home.join(".codex")).unwrap();
    std::fs::write(
        at.home.join(".codex/config.toml"),
        format!(
            "[mcp_servers.chappa-ai]\ncommand = '{}'\n",
            rig.server().display()
        ),
    )
    .unwrap();
    let dto = look(&at);
    let row = |id: &str| dto.rows.iter().find(|r| r.id == id).unwrap();
    assert_eq!(row("codex").state, State::Current, "{:?}", row("codex"));
    for id in ["opencode", "amp"] {
        assert!(row(id).offers.is_empty());
        let lines: serde_json::Value =
            serde_json::from_str(row(id).snippet.as_deref().unwrap()).unwrap();
        assert!(lines.to_string().contains("my app"), "{lines}");
    }
    let commands = vec![String::new()];
    assert!(apply(&at, "amp", Act::Register, &commands, &|_| Ok(())).is_err());
}
