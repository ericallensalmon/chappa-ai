//! The app's MCP server reaches an agent the app starts through the real
//! spawn path, on the first start and on a resume: the CLI is pointed at
//! the app's own config file, which holds no token, and the agent's token
//! is in its environment and nowhere else. Both switches and the tool's own
//! strict flag leave the command line alone.
//!
//! The "CLI" is a shell script that records its arguments and environment.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use app_lib::agent_tools::{AgentTool, AgentToolsState, SessionCapture, ToolType, Transport};
use app_lib::agents::{spawn_agent_headless, SpawnAgentRequest, SpawnContext};
use app_lib::coordination::Coordination;
use app_lib::projects::Projects;
use app_lib::records::{Records, StartDeps};
use app_lib::registry::Registry;
use app_lib::settings::SettingsState;
use app_lib::workspace::Workspace;
use chappa_ai_mcp::{Client, ToolError};
use project_model::projects::ProjectStore;
use project_model::records::{Session, SessionSource};
use project_model::workspace::WorkspaceStore;
use stack_core::test_support::write_executable;

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct Rig {
    dir: tempfile::TempDir,
    registry: Registry,
    tools: AgentToolsState,
    settings: SettingsState,
    projects: Projects,
    records: Records,
}

/// What start number `n` was given.
struct Seen {
    args: Vec<String>,
    env: Vec<(String, String)>,
}

impl Seen {
    fn var(&self, name: &str) -> Option<String> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    fn mcp_file(&self) -> Option<PathBuf> {
        self.args
            .iter()
            .find_map(|a| a.strip_prefix("--mcp-config="))
            .map(PathBuf::from)
    }
}

impl Rig {
    fn new(settings_json: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("seen");
        std::fs::create_dir_all(&out).unwrap();
        write_executable(
            &dir.path().join("fake-cli"),
            &format!(
                "#!/bin/sh\nn=1; while [ -e '{o}/args'$n ]; do n=$((n+1)); done\n\
                 printf '%s\\n' \"$@\" > '{o}/args'$n\nenv > '{o}/env'$n\n\
                 : > '{o}/done'$n\necho ready\nexec sh\n",
                o = out.display()
            ),
        );
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("settings.json"), settings_json).unwrap();
        let settings = SettingsState::default();
        settings.init(config);
        let mut store = ProjectStore::new(dir.path().join("projects.json"));
        store
            .add(dir.path().join("proj"), "proj".into(), None)
            .unwrap();
        let projects = Projects::with_store(store);
        let records = Records::new(
            projects.clone(),
            Workspace::with_store(WorkspaceStore::new(dir.path().join("workspace.json"))),
            Coordination::in_memory().unwrap(),
        );
        stack_core::gate_store::install_for_tests();
        let registry = Registry::default();
        registry.set_agent_scratch(dir.path().join("scratch"));
        registry.set_run_recorder(Arc::new(records.clone()));
        let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        tools.set_mcp_server(Some(dir.path().join("chappa-ai-mcp")), data);
        Self {
            dir,
            registry,
            tools,
            settings,
            projects,
            records,
        }
    }

    fn tool(&self, args: &[&str]) -> AgentTool {
        let mut tool = AgentTool::template(ToolType::Claude);
        tool.name = "worker".into();
        tool.program = self.dir.path().join("fake-cli").display().to_string();
        tool.args = args.iter().map(|a| (*a).to_owned()).collect();
        tool.env.clear();
        tool.transport = Transport::Tty;
        tool.resume_argv = vec!["--resume".into(), "{session_id}".into()];
        tool.session_capture = SessionCapture::Announced;
        tool
    }

    fn seen(&self, n: usize) -> Seen {
        let out = self.dir.path().join("seen");
        let done = out.join(format!("done{n}"));
        wait_for("the CLI's start", || done.exists().then_some(()));
        let read = |name: &str| std::fs::read_to_string(out.join(format!("{name}{n}"))).unwrap();
        Seen {
            args: read("args").lines().map(str::to_owned).collect(),
            env: read("env")
                .lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect(),
        }
    }

    /// Start `tool`: its process and record, and what the CLI saw.
    fn start(&self, tool: AgentTool, n: usize) -> (u32, String, Seen) {
        let tool = self.tools.upsert(tool).unwrap();
        let spawned = spawn_agent_headless(
            SpawnContext {
                registry: &self.registry,
                tools: &self.tools,
                settings: &self.settings,
                projects: &self.projects,
                records: &self.records,
                actor: None,
                caller: Default::default(),
            },
            SpawnAgentRequest {
                agent_tool_id: tool.id,
                ..SpawnAgentRequest::default()
            },
        )
        .expect("spawn");
        (
            spawned.process_id,
            spawned.record_id.clone().unwrap(),
            self.seen(n),
        )
    }
}

/// The file is the app's, owner-only, and has no value in it: the token is
/// in the agent's environment and never in the file or the arguments.
fn check(rig: &Rig, seen: &Seen) {
    let file = seen.mcp_file().expect("the option");
    assert_eq!(file, rig.dir.path().join("data/agent-mcp.json"));
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    let text = std::fs::read_to_string(&file).unwrap();
    let token = seen.var("CHAPPA_AI_CONTROL_TOKEN").expect("its own token");
    assert!(!token.is_empty());
    assert!(!text.contains(&token), "{text}");
    assert!(!seen.args.iter().any(|a| a.contains(&token)));

    // What the server makes of this agent's environment: that token, and
    // with it gone an error, not the person's.
    let own = Client::from_vars(true, &|name| seen.var(name).map(Into::into));
    assert_eq!(own.token(false).unwrap().0, token);
    for agent in [true, false] {
        let gone = Client::from_vars(agent, &|name| {
            seen.var(name)
                .filter(|_| name != "CHAPPA_AI_CONTROL_TOKEN")
                .map(Into::into)
        });
        assert!(matches!(gone.token(false), Err(ToolError::NoAgentToken)));
    }
}

#[test]
fn a_start_and_a_resume_both_hand_the_agent_the_server_with_its_own_token() {
    let rig = Rig::new("{}");
    let tool = rig.tool(&["--mcp-config", "mine.json"]);
    let (process, record, first) = rig.start(tool, 1);
    check(&rig, &first);
    assert_eq!(
        first.args[1..],
        ["--mcp-config", "mine.json"],
        "the tool's own servers stay"
    );

    // Whatever changed the file since, the next launch puts it right.
    let file = first.mcp_file().unwrap();
    std::fs::write(&file, "{\"mcpServers\":{}}").unwrap();
    rig.registry
        .record_session(
            process,
            Session::new("claude", "ses-1", SessionSource::Mcp, 5),
        )
        .unwrap();
    rig.registry.close(process);
    let resumed = wait_for("the resume", || {
        rig.records
            .resume(
                StartDeps {
                    registry: &rig.registry,
                    tools: &rig.tools,
                    settings: &rig.settings,
                    app: None,
                    caller: Default::default(),
                },
                &record,
                None,
                None,
            )
            .ok()
    });
    let second = rig.seen(2);
    check(&rig, &second);
    assert!(second.args.windows(2).any(|w| w == ["--resume", "ses-1"]));
    assert!(std::fs::read_to_string(&file)
        .unwrap()
        .contains("chappa-ai-mcp"));
    assert_ne!(
        first.var("CHAPPA_AI_CONTROL_TOKEN"),
        second.var("CHAPPA_AI_CONTROL_TOKEN"),
        "each run has a token of its own"
    );
    rig.registry.close(resumed.term_id);
}

#[test]
fn both_switches_and_a_strict_tool_leave_the_command_line_alone() {
    let rig = Rig::new("{}");
    let (_, _, strict) = rig.start(rig.tool(&["--strict-mcp-config"]), 1);
    assert_eq!(strict.args, ["--strict-mcp-config"]);
    let mut off = rig.tool(&["--verbose"]);
    off.mcp_off = true;
    assert_eq!(rig.start(off, 2).2.args, ["--verbose"]);
    let (_, _, on) = rig.start(rig.tool(&["--verbose"]), 3);
    assert!(on.mcp_file().is_some());

    let rig = Rig::new("{\"agentMcp\": false}");
    assert_eq!(rig.start(rig.tool(&["--verbose"]), 1).2.args, ["--verbose"]);
}
