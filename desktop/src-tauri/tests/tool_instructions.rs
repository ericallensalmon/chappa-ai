//! A tool's standing instructions reach its CLI through the real spawn
//! path, on the first start and on a resume: the file is owner-only, in the
//! app's own launch folder, holds exactly the text, and is gone once the
//! row is closed. The docker launch wrapper is run by a real shell.
//!
//! The "CLI" is a shell script that records its arguments and copies the
//! file it was pointed at.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use app_lib::agent_tools::{AgentTool, AgentToolsState, SessionCapture, ToolType, Transport};
use app_lib::agents::{
    spawn_agent_headless, wrapper_script_with_instructions, SpawnAgentRequest, SpawnContext,
};
use app_lib::coordination::Coordination;
use app_lib::launch_deny::LAUNCH_SUBDIR;
use app_lib::projects::Projects;
use app_lib::records::{Records, StartDeps};
use app_lib::registry::Registry;
use app_lib::settings::SettingsState;
use app_lib::workspace::Workspace;
use project_model::projects::ProjectStore;
use project_model::records::{Session, SessionSource};
use project_model::workspace::WorkspaceStore;
use stack_core::test_support::write_executable;

const TEXT: &str = "You review changes.\nSay \"no\" to 100% & <more> $HOME `x` \\ ^!\n";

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

/// The arguments and the file of start number `n`, once recorded.
fn seen(dir: &Path, n: usize) -> (Vec<String>, String) {
    let done = dir.join(format!("done{n}"));
    wait_for("the CLI's start", || done.exists().then_some(()));
    let read = |name: &str| std::fs::read_to_string(dir.join(format!("{name}{n}"))).unwrap();
    (
        read("args").lines().map(str::to_owned).collect(),
        read("copy"),
    )
}

#[test]
fn a_start_and_a_resume_both_pass_the_instructions_and_closing_removes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("seen");
    std::fs::create_dir_all(&out).unwrap();
    let program = dir.path().join("fake-cli");
    write_executable(
        &program,
        &format!(
            "#!/bin/sh\nn=1; while [ -e '{o}/args'$n ]; do n=$((n+1)); done\n\
             printf '%s\\n' \"$@\" > '{o}/args'$n\n\
             prev=; for a in \"$@\"; do\n\
             [ \"$prev\" = --append-system-prompt-file ] && cat \"$a\" > '{o}/copy'$n\n\
             prev=$a; done\n: > '{o}/done'$n\necho ready\nexec sh\n",
            o = out.display()
        ),
    );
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
    let launch_dir = dir.path().join("data").join(LAUNCH_SUBDIR);
    registry
        .launch_files()
        .configure(vec![dir.path().join("data")], launch_dir.clone());
    let settings = SettingsState::default();
    let tools = AgentToolsState::with_path(dir.path().join("agent_tools.json"));
    let mut tool = AgentTool::template(ToolType::Claude);
    tool.name = "reviewer".into();
    tool.program = program.display().to_string();
    tool.args = Vec::new();
    tool.env.clear();
    tool.transport = Transport::Tty;
    tool.resume_argv = vec!["--resume".into(), "{session_id}".into()];
    tool.session_capture = SessionCapture::Announced;
    tool.instructions = TEXT.into();
    let tool = tools.upsert(tool).unwrap();
    let folders = || -> Vec<PathBuf> {
        std::fs::read_dir(&launch_dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    };

    let spawned = spawn_agent_headless(
        SpawnContext {
            registry: &registry,
            tools: &tools,
            settings: &settings,
            projects: &projects,
            records: &records,
            actor: None,
            caller: Default::default(),
        },
        SpawnAgentRequest {
            agent_tool_id: tool.id,
            ..SpawnAgentRequest::default()
        },
    )
    .expect("spawn");
    let (args, copy) = seen(&out, 1);
    assert_eq!(copy, TEXT);
    let file = |args: &[String]| {
        let at = args
            .iter()
            .position(|a| a == "--append-system-prompt-file")
            .expect("the option");
        PathBuf::from(&args[at + 1])
    };
    let first = file(&args);
    assert!(first.starts_with(&launch_dir), "{}", first.display());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&first), 0o600);
    assert_eq!(mode(first.parent().unwrap()), 0o700);

    let record = spawned.record_id.clone().unwrap();
    registry
        .record_session(
            spawned.process_id,
            Session::new("claude", "ses-1", SessionSource::Mcp, 5),
        )
        .unwrap();
    registry.close(spawned.process_id);
    wait_for("the first file to go", || {
        folders().is_empty().then_some(())
    });

    // The record's next start continues the session, with the same words.
    let resumed = wait_for("the resume", || {
        records
            .resume(
                StartDeps {
                    registry: &registry,
                    tools: &tools,
                    settings: &settings,
                    app: None,
                    caller: Default::default(),
                },
                &record,
                None,
                None,
            )
            .ok()
    });
    let (args, copy) = seen(&out, 2);
    assert_eq!(copy, TEXT);
    assert!(
        args.windows(2).any(|w| w == ["--resume", "ses-1"]),
        "{args:?}"
    );
    assert_ne!(file(&args), first, "each launch has a file of its own");
    registry.close(resumed.term_id);
    wait_for("the second file to go", || {
        folders().is_empty().then_some(())
    });
}

/// The launch wrapper inside a container: the text arrives whole, readable
/// by its own user only, and the program does not see the variable.
#[test]
fn the_container_wrapper_writes_the_instructions_owner_only_and_drops_the_variable() {
    let uuid = format!("test-{}", std::process::id());
    let folder = PathBuf::from(app_lib::tool_instructions::docker_folder(&uuid));
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(wrapper_script_with_instructions(&uuid))
        .args(["sh", "-c", "echo \"[$CHAPPA_AI_INSTRUCTIONS]$1\"", "x"])
        .arg("two words")
        .env("CHAPPA_AI_INSTRUCTIONS", TEXT)
        .output()
        .unwrap();
    let file = folder.join("AGENTS.md");
    let text = std::fs::read_to_string(&file).unwrap();
    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    let _ = std::fs::remove_dir_all(&folder);
    let _ = std::fs::remove_file(folder.with_file_name(format!("{uuid}.pid")));
    assert_eq!(text, TEXT);
    assert_eq!(mode, 0o600);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "[]two words\n");
}
