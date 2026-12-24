//! Integration tests: where an agent with no project starts, and the
//! refusal of an agent start in the home folder or a root, through the real
//! spawn path. Real ptys: `cmd` on Windows, `sh` elsewhere.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use app_lib::agent_tools::{AgentTool, AgentToolsState, Runtime, ToolType};
use app_lib::agents::{spawn_agent_headless, FakeDocker, SpawnAgentRequest, SpawnContext};
use app_lib::caller::{AgentGrant, Caller};
use app_lib::projects::Projects;
use app_lib::records::Records;
use app_lib::registry::Registry;
use app_lib::settings::SettingsState;
use app_lib::start_folder::EXPOSED_LEAD;

/// A child that prints the folder it started in, then stays alive.
#[cfg(windows)]
fn pwd_tool() -> (String, Vec<String>) {
    ("cmd".into(), vec!["/K".into(), "cd".into()])
}

#[cfg(not(windows))]
fn pwd_tool() -> (String, Vec<String>) {
    ("sh".into(), vec!["-c".into(), "pwd; exec sh".into()])
}

fn host_tool(tools: &AgentToolsState) -> AgentTool {
    let (program, args) = pwd_tool();
    tools
        .upsert(AgentTool {
            id: 0,
            name: "where am i".into(),
            tool_type: ToolType::Custom,
            program,
            args,
            model: None,
            runtime: Runtime::Host,
            env: Default::default(),
            enabled: true,
            max_busy: None,
            transport: Default::default(),
            resume_argv: Vec::new(),
            prompt_argv: Vec::new(),
            session_capture: Default::default(),
            hooks_opt_out: false,
            mcp_off: false,
            agent_args_allowed: Vec::new(),
            agent_args_any: false,
            instructions: String::new(),
            run_as: None,
        })
        .unwrap()
}

struct World {
    _dir: tempfile::TempDir,
    base: PathBuf,
    tools: AgentToolsState,
    tool: AgentTool,
    registry: Registry,
    settings: SettingsState,
    projects: Projects,
    records: Records,
}

impl World {
    fn new() -> Self {
        // The app installs its gate storage at startup; these tests share one.
        stack_core::gate_store::install_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        let tools = AgentToolsState::with_path(base.join("agent_tools.json"));
        let tool = host_tool(&tools);
        Self {
            _dir: dir,
            base,
            tools,
            tool,
            registry: Registry::with_docker(FakeDocker::new()),
            settings: SettingsState::default(),
            projects: Projects::default(),
            records: Records::default(),
        }
    }

    fn spawn(&self, caller: Caller, req: SpawnAgentRequest) -> Result<u32, String> {
        spawn_agent_headless(
            SpawnContext {
                registry: &self.registry,
                tools: &self.tools,
                settings: &self.settings,
                projects: &self.projects,
                records: &self.records,
                actor: None,
                caller,
            },
            SpawnAgentRequest {
                agent_tool_id: self.tool.id,
                // Wide enough that a long temp path prints on one row.
                cols: Some(400),
                ..req
            },
        )
        .map(|r| r.process_id)
    }

    fn screen_shows(&self, id: u32, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let shown = self
                .registry
                .handle(id)
                .map(|h| h.dump_text(50).iter().any(|r| r.contains(needle)))
                .unwrap_or(false);
            if shown {
                return;
            }
            assert!(Instant::now() < deadline, "never showed {needle}");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

fn root() -> &'static Path {
    if cfg!(windows) {
        Path::new(r"C:\")
    } else {
        Path::new("/")
    }
}

fn agent_caller() -> Caller {
    Caller::Agent(AgentGrant {
        process_id: 999,
        project_id: None,
        parent_process_id: None,
        tool: None,
        created_ms: 0,
        boundary: Default::default(),
    })
}

/// A workspace agent the person starts without naming a folder starts in
/// the app's scratch folder for agents, created on demand, not in home.
#[test]
fn a_workspace_agent_with_no_folder_starts_in_its_scratch_folder() {
    let w = World::new();
    let scratch = w.base.join("scratch-for-agents");
    w.registry.set_agent_scratch(scratch.clone());
    let id = w
        .spawn(Caller::Person, SpawnAgentRequest::default())
        .expect("spawn");
    assert!(scratch.is_dir(), "created on demand");
    w.screen_shows(id, "scratch-for-agents");
    let _ = w.registry.shutdown_all();
}

/// From the app's window the person may start a workspace agent in any
/// folder they chose, but not inside the app's own folders; an agent token
/// still may not name a folder outside its project.
#[test]
fn a_workspace_agent_starts_where_the_person_chose_but_never_in_the_apps_folders() {
    let w = World::new();
    let chosen = w.base.join("chosen-folder");
    std::fs::create_dir(&chosen).unwrap();
    let private = w.base.join("app-data");
    let inside = private.join("config");
    std::fs::create_dir_all(&inside).unwrap();
    w.registry
        .launch_files()
        .configure(vec![private.clone()], private.join("agent-launch"));

    let id = w
        .spawn(
            Caller::Person,
            SpawnAgentRequest {
                working_dir: Some(chosen.display().to_string()),
                from_window: true,
                ..SpawnAgentRequest::default()
            },
        )
        .expect("the person's folder");
    w.screen_shows(id, "chosen-folder");

    let err = w
        .spawn(
            Caller::Person,
            SpawnAgentRequest {
                working_dir: Some(inside.display().to_string()),
                from_window: true,
                ..SpawnAgentRequest::default()
            },
        )
        .unwrap_err();
    assert!(err.contains("inside the app's own folders"), "{err}");

    let err = w
        .spawn(
            agent_caller(),
            SpawnAgentRequest {
                working_dir: Some(chosen.display().to_string()),
                ..SpawnAgentRequest::default()
            },
        )
        .unwrap_err();
    assert!(err.starts_with("refused"), "{err}");
    let _ = w.registry.shutdown_all();
}

/// An agent about to start at a root is refused before anything runs,
/// whoever asked; the confirmation that lets the person past it never
/// comes off the wire.
#[test]
fn an_agent_at_a_root_is_refused_and_the_confirmation_is_not_on_the_wire() {
    let w = World::new();
    for caller in [Caller::Person, agent_caller()] {
        let err = w
            .spawn(
                caller,
                SpawnAgentRequest {
                    working_dir: Some(root().display().to_string()),
                    ..SpawnAgentRequest::default()
                },
            )
            .unwrap_err();
        assert!(err.starts_with(EXPOSED_LEAD), "{err}");
    }
    assert!(w.registry.list().is_empty(), "nothing started");

    let req: SpawnAgentRequest = serde_json::from_value(serde_json::json!({
        "agent_tool_id": w.tool.id,
        "working_dir": root().display().to_string(),
        "start_in_home": true,
    }))
    .unwrap();
    assert!(!req.start_in_home);
}

/// The control surface, person token included, cannot start a workspace
/// agent in a folder outside every project: the token is readable by
/// anything running as the person. The same request from the app's window
/// starts there, and the window flag never comes off the wire.
#[test]
fn a_control_surface_spawn_cannot_name_a_folder_outside_the_projects() {
    let w = World::new();
    let outside = w.base.join("outside-folder");
    std::fs::create_dir(&outside).unwrap();
    let body = serde_json::json!({
        "agent_tool_id": w.tool.id,
        "working_dir": outside.display().to_string(),
        "from_window": true,
    });
    let req: SpawnAgentRequest = serde_json::from_value(body).unwrap();
    assert!(!req.from_window);
    let err = w.spawn(Caller::Person, req.clone()).unwrap_err();
    assert!(err.contains("outside-folder"), "{err}");
    assert!(w.registry.list().is_empty(), "nothing started");

    let id = w
        .spawn(
            Caller::Person,
            SpawnAgentRequest {
                from_window: true,
                ..req
            },
        )
        .expect("the window's spawn");
    w.screen_shows(id, "outside-folder");
    let _ = w.registry.shutdown_all();
}
