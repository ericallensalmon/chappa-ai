//! The agent setup card is built from what the app already holds: the
//! tool, the folder's settings as its trust read them, and values read from
//! the app's own state. Building it touches nothing else, and a setup whose
//! posture changes between two starts warns once.

use app_lib::agent_tools::{AgentTool, Runtime, ToolType, WorktreeAccess};
use app_lib::posture::{self, Gathered};
use stack_core::agent_autorun::AutorunSet;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn write(dir: &std::path::Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn tool(id: u32, args: &[&str]) -> AgentTool {
    AgentTool {
        id,
        name: format!("tool {id}"),
        tool_type: ToolType::Claude,
        program: "claude".into(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        enabled: true,
        ..AgentTool::default()
    }
}

/// Building the card of a tool that has started in a folder reads no file,
/// looks no path up, starts no program and opens no socket: the kernel
/// traps any such call on the building thread, so code that ignores the
/// call's error is caught as well.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn the_app_card_reads_no_file_and_starts_no_program() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        ".claude/settings.json",
        r#"{"permissions":{"allow":["Bash(make:*)"]},"mcpServers":{"s":{"command":"npx","args":["s"]}}}"#,
    );
    let set = AutorunSet::collect(&[dir.path().to_path_buf()]);
    posture::folder_read(dir.path(), false, &set);
    let t = tool(71, &["--allowedTools", "Bash(git:*)"]);
    let g = Gathered {
        agent_words_granted: true,
        models: Vec::new(),
        broker: Some(vec!["github".into()]),
    };
    assert_eq!(posture::record_start(&t, dir.path(), None, false, &g), None);
    let (card, calls) = stack_core::test_support::no_io::without_io(move || posture::card(&t, &g));
    assert!(
        calls.is_empty(),
        "building the card made these calls: {calls:?}"
    );
    let because = card
        .posture
        .commands
        .value()
        .map(|c| c.because.clone())
        .unwrap_or_default();
    assert_eq!(because.len(), 2, "{because:?}");
    assert_eq!(card.posture.tools.value().map(Vec::len), Some(1));
    assert!(card.folder.is_some());
    assert!(!card.unsafe_reasons.is_empty());
}

/// A setup whose containment is lost between two starts warns once, at the
/// start that sees it, and the warning stays until it is dismissed.
#[test]
fn a_setup_that_loses_containment_warns_once_at_its_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let set = AutorunSet::collect(&[dir.path().to_path_buf()]);
    posture::folder_read(dir.path(), true, &set);
    posture::folder_read(dir.path(), false, &set);
    let mut t = tool(72, &[]);
    t.runtime = Runtime::Contained {
        image: "agent-image".into(),
        egress: vec!["api.example.com".into()],
        stack_host: None,
        tls_root: None,
        tty: true,
        worktree: WorktreeAccess::Writable,
    };
    let g = Gathered::default();
    assert_eq!(posture::record_start(&t, dir.path(), None, true, &g), None);
    assert_eq!(posture::record_start(&t, dir.path(), None, true, &g), None);
    let card = posture::card(&t, &g);
    assert!(card.unsafe_reasons.is_empty(), "{:?}", card.unsafe_reasons);

    t.runtime = Runtime::Host;
    let w = posture::record_start(&t, dir.path(), None, false, &g).expect("a warning");
    assert!(
        w.changes
            .iter()
            .any(|c| c == "Runs as: was contained, now as you"),
        "{:?}",
        w.changes
    );
    assert!(posture::warnings().iter().any(|x| x.id == w.id));
    assert_eq!(posture::record_start(&t, dir.path(), None, false, &g), None);
    posture::dismiss(&w.id);
    assert!(!posture::warnings().iter().any(|x| x.id == w.id));
}
