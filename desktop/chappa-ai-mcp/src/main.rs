//! `chappa-ai-mcp` — stdio MCP server for the chappa-ai desktop app.
//! The app gives it to the agents it starts itself (`--agent`: the agent's
//! own token or an error, never the person's). A session outside the app
//! registers it by its full path, since its folder is usually not on `PATH`:
//! `claude mcp add chappa-ai -- "/full/path/to/chappa-ai-mcp"`; `--help`
//! prints that line with this binary's own path.
//! Environment: CHAPPA_AI_CONTROL_URL (a loopback `http://` address only,
//! since the token is sent in clear; default: the address in the app's
//! `control_endpoint` file, or CHAPPA_AI_CONTROL_ENDPOINT_FILE),
//! CHAPPA_AI_CONTROL_TOKEN or CHAPPA_AI_CONTROL_TOKEN_FILE (default: the
//! app-config `control_token`). CHAPPA_PROFILE_DIR moves the app-config
//! folder into a separate profile, the same way it does for the app. All
//! logic lives in the library; this is the loop.
//!
//! `chappa-ai-mcp session-hook` is the other entry point: a Claude Code
//! `SessionStart` and `UserPromptSubmit` hook that reports the session id of
//! the app-spawned agent it runs under, and each prompt that agent accepts
//! (see `session_hook`). It always exits 0.
//!
//! `chappa-ai-mcp broker ...` is the `broker` command for scripts: a call
//! through the app's credential broker (see `broker_cli`).

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(chappa_ai_mcp::session_hook::SUBCOMMAND) {
        chappa_ai_mcp::session_hook::main();
        return;
    }
    if args.first().map(String::as_str) == Some("broker") {
        let client = chappa_ai_mcp::Client::from_env().with_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(660),
        );
        std::process::exit(chappa_ai_mcp::broker_cli::run(&client, &args[1..]));
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        // This binary's own path, so the registration line works as printed.
        let me = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "chappa-ai-mcp".to_owned());
        eprintln!(
            "chappa-ai-mcp {} — stdio MCP server proxying to the chappa-ai control surface.\n\
             Agents started from the app get this server by themselves. For a session outside the app:\n\
             Usage: claude mcp add chappa-ai -- \"{me}\"\n\
             \x20      Such a session acts as you: it may do everything your token may.\n\
             \x20      chappa-ai-mcp --agent       (started for an agent: its own CHAPPA_AI_CONTROL_TOKEN or an error, never your token)\n\
             \x20      chappa-ai-mcp session-hook  (Claude Code SessionStart and UserPromptSubmit hook; JSON on stdin)\n\
             \x20      chappa-ai-mcp broker ...    (a call through the app's credential broker; `broker --help`)\n\
             Env: CHAPPA_AI_CONTROL_URL, CHAPPA_AI_CONTROL_ENDPOINT_FILE,\n\
             CHAPPA_AI_CONTROL_TOKEN, CHAPPA_AI_CONTROL_TOKEN_FILE, CHAPPA_PROFILE_DIR\n\
             Default token file: {}\n\
             Default endpoint file: {}",
            chappa_ai_mcp::SERVER_VERSION,
            chappa_ai_mcp::default_token_path().display(),
            chappa_ai_mcp::default_config_dir()
                .join(chappa_ai_mcp::ENDPOINT_FILE)
                .display()
        );
        return;
    }
    let client = if args.iter().any(|a| a == chappa_ai_mcp::AGENT_FLAG) {
        chappa_ai_mcp::Client::for_agent()
    } else {
        chappa_ai_mcp::Client::from_env()
    };
    chappa_ai_mcp::serve_stdio(&client.as_mcp_server());
}
