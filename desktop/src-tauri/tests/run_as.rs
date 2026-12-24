//! An agent tool set to run as another account starts only when that
//! account is a separate limited user: the person's own account, or an
//! administrator, is refused before anything is spawned.

use app_lib::agent_tools::{AgentTool, AgentToolsState, Runtime, ToolType};
use app_lib::agents::{FakeDocker, SpawnAgentRequest, SpawnContext};
use app_lib::projects::Projects;
use app_lib::registry::Registry;
use app_lib::run_as::REFUSAL_LEAD;
use app_lib::settings::SettingsState;

/// The account the tests run as.
fn me() -> String {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("id")
            .arg("-un")
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    #[cfg(windows)]
    {
        std::env::var("USERNAME").unwrap()
    }
}

fn tool(run_as: Option<&str>) -> AgentTool {
    AgentTool {
        id: 0,
        name: "separate".into(),
        tool_type: ToolType::Custom,
        program: if cfg!(windows) { "cmd.exe" } else { "sh" }.into(),
        args: Vec::new(),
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
        run_as: run_as.map(str::to_owned),
    }
}

/// Spawn the tool through the one agent spawn path; the error, if refused.
fn spawn_as(account: &str) -> (Result<u32, String>, Registry) {
    let dir = tempfile::tempdir().unwrap();
    let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
    let stored = tools.upsert(tool(Some(account))).expect("the tool saves");
    let registry = Registry::with_docker(FakeDocker::new());
    // Where an agent with no project and no folder starts.
    registry.set_agent_scratch(test_scratch());
    let settings = SettingsState::default();
    let projects = Projects::default();
    let records = app_lib::records::Records::default();
    let ctx = SpawnContext {
        registry: &registry,
        tools: &tools,
        settings: &settings,
        projects: &projects,
        records: &records,
        actor: None,
        caller: Default::default(),
    };
    let out = app_lib::agents::spawn_agent_headless(
        ctx,
        SpawnAgentRequest {
            agent_tool_id: stored.id,
            ..SpawnAgentRequest::default()
        },
    )
    .map(|r| r.process_id);
    (out, registry)
}

#[test]
fn an_agent_tool_set_to_run_as_the_person_is_refused_and_nothing_starts() {
    let (out, registry) = spawn_as(&me());
    let err = out.expect_err("running as the person is refused");
    assert!(err.starts_with(REFUSAL_LEAD), "{err}");
    assert!(err.contains("your own account"), "{err}");
    assert!(registry.list_rows().is_empty(), "no row was created");
}

#[cfg(unix)]
#[test]
fn an_agent_tool_set_to_run_as_root_is_refused_and_nothing_starts() {
    let (out, registry) = spawn_as("root");
    let err = out.expect_err("running as root is refused");
    assert!(err.starts_with(REFUSAL_LEAD), "{err}");
    assert!(err.contains("the account is root"), "{err}");
    assert!(registry.list_rows().is_empty(), "no row was created");
}

#[test]
fn a_run_as_name_that_could_become_an_option_or_a_container_tool_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
    for bad in ["-u", "--preserve-env=PATH", "a:b"] {
        let err = tools.upsert(tool(Some(bad))).expect_err(bad);
        assert!(err.contains("cannot be an account name"), "{bad}: {err}");
    }
    let mut docker = tool(Some("agent1"));
    docker.runtime = Runtime::DockerExec {
        container: "c".into(),
        user: None,
        workdir: None,
        tty: true,
        max_busy_in_container: None,
    };
    assert!(tools.upsert(docker).is_err());
    // A blank name means the person.
    let saved = tools.upsert(tool(Some("  "))).unwrap();
    assert_eq!(saved.run_as, None);
}

/// The agents' scratch folder for this test binary: the app always sets
/// one, and an agent with no project and no folder is not started without.
/// The launch checks run there as in the app, which keeps its secret-scan
/// baseline in the app-private storage installed at startup.
fn test_scratch() -> std::path::PathBuf {
    stack_core::gate_store::install_for_tests();
    std::env::temp_dir().join(format!("chappa-test-agents-{}", std::process::id()))
}
