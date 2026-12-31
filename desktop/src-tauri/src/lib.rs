use tauri::{Manager, RunEvent};

pub mod add_source;
pub mod agent_delivery;
pub mod agent_files;
pub mod agent_jobs;
pub mod agent_json;
pub mod agent_mcp;
pub mod agent_sessions;
pub mod agent_settings;
pub mod agent_tools;
pub mod agents;
pub mod app_log;
pub mod app_menu;
pub mod appearance;
pub mod automation_approval;
pub mod automation_autopost;
pub mod automation_engine;
pub mod automation_limits;
pub mod automation_project;
pub mod automation_publish;
pub mod automation_review;
pub mod automation_runs;
pub mod automation_templates;
pub mod boundary;
#[cfg(test)]
mod branding_build;
pub mod broker_app;
pub mod broker_network;
// Build-time code, run only by build.rs (so it lives outside `src/`, which
// is what the app runs); here only for its tests, which leave the git
// runner unused.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../build/commit.rs"]
mod build_commit;
pub mod build_info;
pub mod caller;
pub mod change_reviewer;
mod commands;
pub mod contained;
pub mod control_http;
pub mod coordination;
pub mod coordination_http;
pub mod crash;
pub mod data_safety;
pub mod delivery_hold;
pub mod dependency_quarantine;
pub mod draft_reply;
pub mod error_ref;
pub mod event_ring;
pub mod forges;
pub mod hook_reports;
pub mod item_project;
pub mod keep_awake;
pub mod lan_links;
pub mod launch_deny;
pub mod login_path;
pub mod mcp_outside;
pub mod mcp_page;
pub mod model_endpoints;
pub mod open_path;
pub mod person_draft;
pub mod profile;
pub mod project_environments;
pub mod projects;
pub mod push_review;
pub mod quit_guard;
pub mod records;
pub mod registry;
pub mod roots;
pub mod row_title;
pub mod run_as;
pub mod scan_config;
pub mod secret_scan;
pub mod settings;
pub mod source_actions;
pub mod sources;
pub mod spawn_gate;
pub mod stack_actions;
pub mod stack_bind;
pub mod stack_jobs;
pub mod stack_trust;
pub mod start_folder;
pub mod startup_questions;
pub mod stats;
pub mod stop_plans;
pub mod submission;
pub mod timers;
pub mod timers_http;
pub mod tool_instructions;
pub mod tool_proposals;
pub mod touch_gate;
pub mod trust_prompt;
pub mod typed_text;
pub mod workspace;
pub mod workspace_file;

// A mimalloc global allocator was tried here to keep the app's allocations
// off the OS process heap that injected hooks corrupt. It surfaced a
// use-after-free in the Tauri/WebView2 FFI stack (an Rc cloned after free —
// mimalloc reuses freed memory faster than the system allocator, which had
// been masking a dangling pointer that crosses the Rust/C++ boundary), so it
// was removed. The antivirus-hook corruption it was meant to blunt is handled
// by an AV exception instead; crash.rs still records the evidence if it recurs.

use agent_tools::AgentToolsState;
use coordination::Coordination;
use projects::Projects;
use records::Records;
use registry::{AppClosedBroadcast, Registry};
use settings::SettingsState;
use sources::Sources;
use workspace::Workspace;

#[tauri::command]
fn is_debug() -> bool {
    cfg!(debug_assertions)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Before any thread starts: a source's address and token (and gitleaks'
    // config overrides) never sit in the app's own environment, which every
    // pane, job and agent it starts would inherit.
    stack_core::child_env::scrub_process_env();
    // Also before any thread: a Finder or Dock launch on macOS inherits a
    // PATH without Homebrew or the login shell's additions.
    login_path::adopt_login_shell_path();
    // Also before any thread: a separate profile is made absolute and put
    // back into the environment, so every child resolves the same folder.
    let profile = profile::adopt_from_env();
    let mut context = tauri::generate_context!();
    // Under a profile the windows are built in `setup` instead, where their
    // webview storage can be pointed into the profile; the config can only
    // name a folder relative to the platform data folder.
    let profile_windows: Vec<tauri::utils::config::WindowConfig> = match profile {
        Some(_) => context
            .config_mut()
            .app
            .windows
            .iter_mut()
            .filter(|w| w.create)
            .map(|w| {
                w.create = false;
                w.clone()
            })
            .collect(),
        None => Vec::new(),
    };
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        // The native folder picker. Rust-side only — `pick_directory`
        // is the sole surface the webview sees (no npm @tauri-apps/plugin-dialog).
        .plugin(tauri_plugin_dialog::init())
        .manage(Registry::default())
        .manage(Projects::default())
        .manage(SettingsState::default())
        .manage(appearance::AppearanceState::default())
        .manage(AgentToolsState::default())
        .manage(Coordination::default())
        .manage(Workspace::default())
        .manage(Records::default())
        .manage(Sources::default())
        .manage(automation_engine::Engine::default())
        .manage(quit_guard::QuitGate::default())
        // Closing the main window while a job runs in one of its panes
        // asks first (see quit_guard).
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == sources::MAIN_WINDOW_LABEL
                    && quit_guard::hold_quit(window.app_handle())
                {
                    api.prevent_close();
                }
            }
        })
        .setup(move |app| {
            let dirs = profile::AppDirs::resolve(profile.as_ref(), app.handle());
            if let Some(profile) = &profile {
                eprintln!(
                    "[profile] keeping all state under {}",
                    profile.root().display()
                );
            }
            if let Some(webview_dir) = &dirs.webview {
                for window in &profile_windows {
                    let builder = tauri::WebviewWindowBuilder::from_config(app.handle(), window)?
                        .data_directory(webview_dir.clone());
                    // WKWebView cannot be given a folder: keep its storage in
                    // memory rather than in the everyday profile's store.
                    #[cfg(target_os = "macos")]
                    let builder = builder.incognito(true);
                    builder.build()?;
                }
            }
            let config_dir = dirs.config.clone();
            // The config dir holds secrets (agent tool env, the control
            // token, the coordination db): owner-only before anything is
            // written into it. Non-fatal; the stores report their own errors.
            if let Err(err) = project_model::atomic::ensure_private_dir(&config_dir) {
                log::error!("[config] cannot secure {}: {err}", config_dir.display());
            }
            // The records that open gates (acknowledged findings, verdicts,
            // job plans, workflow state, the active item) live in the app's
            // own owner-only storage, never in a project's work folder; the
            // stack runner finds the same folder from the same config dir.
            if let Err(err) =
                stack_core::gate_store::install(stack_core::gate_store::root_in(&config_dir))
            {
                log::error!("[gate] {err}");
            }
            // The physical-confirmation gate: its signed state and grants
            // live in the same app-private storage. Installed before any
            // store loads, so no trust decision is read without it.
            {
                let gate = std::sync::Arc::new(touch_gate::TouchGate::new(
                    touch_gate::platform_authenticator(app.handle()),
                    person_gate::roots::Roots::for_this_platform(),
                    stack_core::gate_store::GateStore::new(stack_core::gate_store::root_in(
                        &config_dir,
                    ))
                    .app(),
                ));
                let handle = app.handle().clone();
                gate.set_listener(Box::new(move |pending| {
                    use tauri::Emitter;
                    let _ = handle.emit("gate://changed", ());
                    if let Some(p) = pending {
                        use tauri_plugin_notification::NotificationExt;
                        let _ = handle
                            .notification()
                            .builder()
                            .title("Approval waiting")
                            .body(format!("{} asks: {}", p.requester, p.description))
                            .show();
                    }
                }));
                // The records that open gates (acknowledged findings) are
                // judged by the same gate: while it is on, only with the
                // person's signed approval.
                if let Err(err) = stack_core::approvals::install(std::sync::Arc::new(
                    touch_gate::AppApprovals(gate.clone()),
                )) {
                    log::error!("[gate] {err}");
                }
                if let Err(err) = touch_gate::install(gate) {
                    log::error!("[gate] {err}");
                }
            }
            // Crash evidence first, before anything that could fail:
            // module inventory now, minidump + report on a native crash,
            // a report on a panic. All in the log directory.
            let log_dir = dirs.logs.clone();
            crash::install(log_dir.clone());
            // Agent CLIs that can enforce deny rules are told, at each
            // launch, to refuse every folder with the app's state.
            app.state::<Registry>().launch_files().configure(
                dirs.private.clone(),
                dirs.data.join(launch_deny::LAUNCH_SUBDIR),
            );
            // Where a workspace agent starts when the person names no
            // folder: its own scratch folder, never the home folder.
            match start_folder::scratch_for(&dirs.data, &dirs.private) {
                Some(dir) => app.state::<Registry>().set_agent_scratch(dir),
                None => log::error!(
                    "[agents] no scratch folder for workspace agents beside {}",
                    dirs.data.display()
                ),
            }
            // Load `<app-config>/settings.json` BEFORE the projects
            // store: project spawns read the execution profile out of it.
            let settings = app.state::<SettingsState>();
            settings.init(config_dir.clone());
            // `<app-config>/themes/`, watched for edits.
            app.state::<appearance::AppearanceState>()
                .init(app.handle(), &config_dir);
            // A branded build shows its own name in the title bar.
            if let Some(name) = appearance::branding::NAME {
                for window in app.webview_windows().values() {
                    let _ = window.set_title(name);
                }
            }
            // Point the `term://closed` broadcast at the real app
            // handle, so EVERY close (frontend ×, MCP/control close_terminal,
            // project stop, close_on_exit) reaches the open webview.
            app.state::<Registry>()
                .set_closed_broadcast(std::sync::Arc::new(AppClosedBroadcast(
                    app.handle().clone(),
                )));
            // `<app-config>/agent_tools.json`.
            app.state::<AgentToolsState>().init(config_dir.clone());
            // `<app-config>/coordination.db` (scratchpads + todos).
            app.state::<Coordination>().init(&config_dir);
            // The workspace command store + runtime, initialized
            // AFTER settings load (auto_start commands start at launch, and a
            // spawn resolves the execution profile out of settings).
            let coordination = app.state::<Coordination>().inner().clone();
            app.state::<Workspace>().init(
                app.handle(),
                config_dir.clone(),
                settings.inner().clone(),
                coordination.clone(),
            );
            // The source registry (`<app-config>/sources.json`): attached
            // sources start connecting now; launched ones register when their
            // project command spawns, so it is initialized BEFORE projects.
            app.state::<Sources>()
                .init(app.handle(), config_dir.clone());
            // The workspace file the settings name loads now (nothing of it
            // starts here: the window starts the trusted file's auto-start
            // commands at launch, before it restores the open project).
            app.state::<Workspace>().attach(
                app.state::<Registry>().inner().clone(),
                app.state::<Sources>().inner().clone(),
            );
            // Point the projects store at the app-config dir and start the
            // 500ms-alive ticker. Idempotent: setup runs once.
            app.state::<Projects>().init(
                app.handle(),
                config_dir.clone(),
                settings.inner().clone(),
                coordination.clone(),
                app.state::<Sources>().inner().clone(),
            );
            // The durable row records over both stores + the run ledger,
            // AFTER the stores loaded (it reconciles runs a crash left open),
            // and the registry reports every run's end to it.
            // The credential broker: baselines from the projects' trusted
            // files, the person's layer in the gate storage, tokens in the
            // OS keychain. The window is told when the waiting list changes
            // (it raises the notification for a new ask itself) and
            // decides.
            {
                let b = std::sync::Arc::new(broker_app::create(
                    &config_dir,
                    app.state::<Projects>().inner().clone(),
                ));
                let handle = app.handle().clone();
                b.set_listener(Box::new(move |_| {
                    use tauri::Emitter;
                    let _ = handle.emit(broker_app::PENDING_EVENT, ());
                }));
                if let Err(err) = broker_app::install(b) {
                    log::error!("[broker] {err}");
                }
            }
            // Pull request pages: hosts and viewed marks in the config
            // folder, the git cache under the data folder.
            forges::install(&config_dir, &dirs.data);
            // Review and push: scratch repositories under the config
            // folder; the window refreshes Needs you when an ask arrives.
            push_review::install(&config_dir, app.handle().clone());
            tool_proposals::install(app.handle().clone());
            // Automations: the person's store under the config folder; the
            // window refreshes what waits for approval when it changes.
            automation_approval::install(&config_dir, Some(app.handle().clone()));
            // Folders whose agent settings refused an agent's spawn: the
            // window refreshes Needs you when one arrives or is trusted.
            agent_files::install(app.handle().clone());
            let records = app.state::<Records>();
            records.init(
                app.state::<Projects>().inner().clone(),
                app.state::<Workspace>().inner().clone(),
                coordination,
            );
            app.state::<Registry>()
                .set_run_recorder(std::sync::Arc::new(records.inner().clone()));
            // The timer scheduler. Started BEFORE the control
            // surface so a `timer_set` cannot arrive at an inert service, and
            // after the coordination store so `restore` can read the
            // persisted timers (missed absolute ones fire once here).
            let timers = timers::TimerService::start(
                app.state::<Registry>().inner().clone(),
                settings.inner().clone(),
                app.state::<Coordination>().inner().clone(),
            );
            // The automation engine: reloads open automation runs from the
            // journal (an interrupted visit is tried again once) and starts
            // its loop. After the coordination store and the records, before
            // the control surface that carries agents' step reports.
            // Where instruction files that installs put in a worktree's
            // dependency folders go: the app's data folder, which launched
            // agents are told to refuse. Before the engine, which sweeps
            // its runs' folders, and before any contained agent starts.
            let quarantine = std::sync::Arc::new(dependency_quarantine::Quarantine::new(
                dirs.data.join(dependency_quarantine::QUARANTINE_SUBDIR),
                app.state::<Coordination>().inner().clone(),
                Some(app.state::<Projects>().inner().clone()),
            ));
            // Old quarantine folders go at start, off the setup thread.
            {
                let q = quarantine.clone();
                std::thread::spawn(move || q.prune(std::time::SystemTime::now()));
            }
            if let Err(err) = dependency_quarantine::install(quarantine) {
                log::error!("[quarantine] {err}");
            }
            automation_engine::install_app(app.handle());
            // Project environments: what each project describes, whether it
            // is still right, and what automation runs may use; handed to
            // the engine.
            project_environments::install_app(app.handle(), &config_dir);
            // Automation intake: which source items start which automation
            // (`<config>/automation/intake.yml`), heard from every fresh
            // Work and PRs payload of a trusted source.
            automation_engine::intake::install_app(app.handle(), &config_dir);
            // Data safety: what MCP, the control surface and timers deliver
            // to an agent next to data that may be real waits until the
            // stack's block clears; the watcher releases it and tells the
            // webview what is blocked.
            {
                let registry = app.state::<Registry>().inner().clone();
                let sources = app.state::<Sources>().inner().clone();
                registry.set_hold_gate(std::sync::Arc::new(sources.clone()));
                // Every pty spawn that comes without the launch gate's pass
                // is judged by the same gate.
                registry.set_spawn_gate(std::sync::Arc::new(spawn_gate::AppSpawnGate {
                    projects: app.state::<Projects>().inner().clone(),
                    settings: settings.inner().clone(),
                }));
                timers.set_hold(std::sync::Arc::new(registry.clone()));
                data_safety::spawn_watch(sources, registry, app.handle().clone());
            }
            // The control surface (127.0.0.1:8324, or an OS-chosen port
            // under a profile; bearer token) — ALL builds; the chappa-ai-mcp
            // stdio server talks to this.
            control_http::start(
                control_http::ControlState {
                    registry: app.state::<Registry>().inner().clone(),
                    projects: app.state::<Projects>().inner().clone(),
                    settings: settings.inner().clone(),
                    agent_tools: app.state::<AgentToolsState>().inner().clone(),
                    coordination: app.state::<Coordination>().inner().clone(),
                    records: app.state::<Records>().inner().clone(),
                    workspace: app.state::<Workspace>().inner().clone(),
                    sources: app.state::<Sources>().inner().clone(),
                    stack_jobs: stack_jobs::StackJobs::installed(&config_dir),
                    timers,
                    automation: app.state::<automation_engine::Engine>().inner().clone(),
                    // The webview adoption broadcast rides this.
                    app: Some(app.handle().clone()),
                    // Filled in by `start` from the argument below (it is the
                    // same path; `GET /` reports it as instance identity).
                    ..control_http::ControlState::default()
                },
                config_dir,
                control_http::bind_for(profile.as_ref()),
            );
            // The one process-stats poller. It parks immediately (the
            // registry is empty at setup) and is woken by the first terminal.
            stats::spawn_poller(
                app.state::<Registry>().inner().clone(),
                app.handle().clone(),
            );
            // The one docker-exec bridge probe (parks until the
            // first docker-exec agent spawns). Each tick also runs
            // an orphan sweep over the probe's containers, gated by the
            // setting; `app_reap_emitter` surfaces any reaping as ONE
            // notification-center entry per container.
            agents::spawn_bridge_probe(
                app.state::<Registry>().inner().clone(),
                settings.inner().clone(),
                app.state::<AgentToolsState>().inner().clone(),
                agents::app_bridge_emitter(app.handle().clone()),
                agents::app_reap_emitter(app.handle().clone()),
            );
            // The STARTUP orphan sweep — once, after the agent-tool
            // store is loaded and the registry is (still) empty, every
            // container named by an ENABLED docker_exec tool is swept, so a
            // hard-killed previous run's orphaned shells are reaped on boot.
            // Gated by the setting; runs off the setup thread (docker calls).
            {
                let sweep_registry = app.state::<Registry>().inner().clone();
                let sweep_tools = app.state::<AgentToolsState>().inner().clone();
                let sweep_settings = settings.inner().clone();
                let sweep_app = app.handle().clone();
                std::thread::spawn(move || {
                    if !sweep_settings.snapshot().agent_reap_orphans {
                        return;
                    }
                    agents::reap_orphans(
                        &sweep_registry,
                        &sweep_tools,
                        None,
                        Some(&*agents::app_reap_emitter(sweep_app)),
                    );
                });
            }
            // Every build keeps a log file: an internal error answers its
            // caller with a reference only, and the detail is here.
            app.handle().plugin(app_log::plugin(&app_log::plan(
                log_dir.clone(),
                cfg!(debug_assertions),
            )))?;
            log::info!(
                "starting version {}",
                build_info::describe(&app.package_info().version.to_string(), build_info::COMMIT)
            );
            app.manage(app_log::LogDir(log_dir));
            Ok(())
        });

    // macOS: Cmd+W closes the pane, not the only window (see app_menu).
    #[cfg(target_os = "macos")]
    let builder = builder
        .menu(app_menu::build)
        .on_menu_event(app_menu::on_event);

    #[cfg(debug_assertions)]
    let builder = builder.invoke_handler(tauri::generate_handler![
        is_debug,
        commands::create_terminal,
        commands::write_key,
        commands::paste,
        commands::mouse,
        commands::resize,
        commands::scroll,
        commands::set_display_offset,
        commands::ack,
        commands::request_full,
        commands::selection,
        commands::copy_selection,
        commands::write_clipboard_text,
        commands::read_clipboard_text,
        draft_reply::draft_reply,
        app_log::open_log_folder,
        app_log::error_detail,
        build_info::build_info,
        commands::search,
        commands::search_nav,
        commands::close_terminal,
        commands::stop_terminal,
        commands::debug_stats,
        commands::list_terminals,
        commands::attach_terminal,
        commands::spawn_shell,
        commands::os_notify,
        settings::get_settings,
        settings::set_settings,
        appearance::get_appearance,
        appearance::set_terminal_theme,
        appearance::save_theme,
        appearance::open_themes_folder,
        appearance::pick_color_scheme,
        open_path::home_dir,
        open_path::resolve_path,
        open_path::open_in_editor,
        start_folder::agent_start_folder,
        projects::list_projects,
        projects::add_project,
        item_project::work_item_project,
        item_project::create_work_item_project,
        projects::rename_project,
        projects::set_project_identity,
        projects::pick_directory,
        projects::remove_project,
        projects::open_project,
        projects::confirm_project_trust,
        projects::project_trust_prompt,
        projects::list_project_processes,
        projects::start_project_process,
        projects::stop_project_process,
        projects::restart_project_process,
        projects::set_notification_level,
        projects::save_project_process,
        projects::delete_project_process,
        projects::duplicate_project_processes,
        projects::set_process_favorite,
        projects::set_process_auto_rename,
        workspace::list_workspace_commands,
        workspace::save_workspace_command,
        workspace::delete_workspace_command,
        workspace::start_workspace_command,
        workspace::stop_workspace_command,
        workspace::restart_workspace_command,
        workspace::workspace_file_status,
        workspace::link_workspace_file,
        workspace::unlink_workspace_file,
        workspace::rename_workspace_file,
        workspace::trust_workspace_file,
        workspace::project_stack_choice,
        workspace::pick_workspace_file,
        agent_tools::list_agent_tools,
        agent_tools::upsert_agent_tool,
        agent_tools::delete_agent_tool,
        agent_tools::parse_agent_command,
        agent_tools::agent_tool_template,
        agent_jobs::agent_jobs_policy,
        agent_jobs::set_agent_jobs_policy,
        stack_jobs::job_mounts,
        stack_jobs::set_job_mounts,
        stack_jobs::stack_jobs_list,
        stack_jobs::stack_job_run,
        stack_jobs::stack_job_get,
        stack_jobs::stack_job_log,
        stack_jobs::stack_job_cancel,
        stack_jobs::stack_job_folder,
        stack_jobs::stack_job_open_folder,
        stack_jobs::job_registries,
        stack_jobs::set_job_registries,
        contained::contained_engine_state,
        contained::start_podman_machine,
        model_endpoints::model_endpoints,
        model_endpoints::set_model_endpoints,
        change_reviewer::change_reviewer,
        change_reviewer::set_change_reviewer,
        change_reviewer::set_change_reviewer_key,
        change_reviewer::clear_change_reviewer_key,
        change_reviewer::set_change_reviewer_policy,
        change_reviewer::test_change_reviewer,
        run_as::check_run_as_account,
        run_as::store_run_as_password,
        run_as::forget_run_as_password,
        agents::spawn_agent,
        agents::send_agent_input,
        agents::get_agent_events,
        coordination::list_scratchpads,
        coordination::read_scratchpad,
        records::list_records,
        records::get_record_runs,
        records::start_record,
        records::resume_record,
        records::agent_sessions,
        records::remove_record,
        records::update_agent_record,
        sources::list_sources,
        sources::list_notices,
        sources::source_trust_answer,
        sources::source_view,
        sources::set_source_view_hidden,
        sources::set_source_key_match,
        sources::attach_source,
        sources::detach_source,
        sources::refresh_source,
        sources::refresh_source_views,
        source_actions::source_actions,
        source_actions::source_run_action,
        source_actions::source_preview_action,
        source_actions::source_job,
        source_actions::source_cancel_job,
        quit_guard::confirm_quit,
        source_actions::source_panel,
        source_actions::open_source_link,
        source_actions::set_source_prompt_policy,
        secret_scan::secret_scan_info,
        secret_scan::acknowledge_secret_findings,
        secret_scan::add_agent_settings_ignore,
        secret_scan::agent_settings_warnings,
        projects::set_project_secret_scan,
        data_safety::data_safety_state,
        data_safety::held_deliveries,
        data_safety::release_held_delivery,
        data_safety::drop_held_delivery,
        touch_gate::gate_status,
        touch_gate::gate_setup,
        touch_gate::gate_add_key,
        touch_gate::gate_remove_key,
        touch_gate::gate_set_settings,
        touch_gate::gate_disable,
        touch_gate::gate_approve,
        touch_gate::gate_dismiss,
        touch_gate::gate_cancel,
        touch_gate::gate_close_window,
        broker_app::broker_state,
        broker_app::broker_pending,
        broker_app::broker_preview_always,
        broker_app::broker_decide,
        broker_app::broker_set_token,
        broker_app::broker_clear_token,
        broker_app::broker_set_github_app,
        broker_app::broker_clear_github_app,
        broker_app::broker_test_github_app,
        broker_app::broker_login,
        broker_app::broker_add_service,
        broker_app::broker_remove_service,
        broker_app::broker_remove_override,
        broker_app::broker_set_option,
        broker_app::broker_audit,
        forges::forge_hosts,
        forges::forge_save_host,
        forges::forge_remove_host,
        forges::forge_set_token,
        forges::forge_clear_token,
        forges::forge_test,
        forges::pr_open,
        forges::pr_files,
        forges::pr_file_diff,
        forges::pr_threads,
        forges::pr_checks,
        forges::pr_set_viewed,
        forges::pr_close,
        push_review::push_review_waiting,
        push_review::push_review_open,
        push_review::push_review_page,
        push_review::push_review_close,
        push_review::push_review_push,
        push_review::push_review_decide,
        tool_proposals::tool_proposals_waiting,
        tool_proposals::tool_proposal_open,
        tool_proposals::tool_proposal_edit,
        tool_proposals::tool_proposal_include,
        tool_proposals::tool_proposal_save,
        tool_proposals::tool_proposal_decline,
        automation_approval::automations_list,
        automation_approval::automation_review,
        automation_approval::automation_approve,
        automation_approval::automation_revoke,
        automation_autopost::automation_auto_post,
        automation_autopost::automation_auto_post_on,
        automation_autopost::automation_auto_post_off,
        automation_publish::automation_draft_edit,
        automation_publish::automation_draft_discard,
        automation_publish::automation_draft_preview,
        automation_publish::automation_draft_post,
        automation_publish::automation_draft_rerun,
        automation_approval::automation_map_role,
        automation_approval::automation_proposals_waiting,
        automation_approval::automation_proposal_open,
        automation_approval::automation_proposal_approve,
        automation_approval::automation_proposal_decline,
        automation_templates::automation_setup,
        automation_templates::automation_template_use,
        automation_templates::automation_template_update,
        automation_templates::automation_template_keep,
        mcp_page::mcp_status,
        mcp_page::mcp_test,
        mcp_outside::mcp_outside,
        mcp_outside::mcp_outside_apply,
        agent_files::agent_files_prompt,
        agent_files::confirm_agent_files_trust,
        agent_files::agent_files_waiting,
        agent_files::agent_files_dismiss,
        agent_files::agent_files_exemptions,
        agent_files::set_agent_files_exemptions,
        dependency_quarantine::dependency_instructions_keep,
        dependency_quarantine::set_dependency_instructions_keep,
        agent_files::agent_files_walk_settings,
        agent_files::set_agent_files_walk_settings,
        lan_links::lan_links,
        lan_links::allow_lan_link,
        lan_links::remove_lan_link,
        broker_network::broker_allow_plain_http,
        broker_network::broker_remove_plain_http,
        add_source::add_source_test,
        add_source::add_source_node_check,
        agent_files::agent_files_cancel_walk,
        // Automation runs: the Automation tab's reads and actions.
        automation_engine::automation_runs,
        automation_engine::automation_run_action,
        automation_engine::automation_set_stopped,
        automation_engine::intake::automation_start_options,
        automation_engine::intake::automation_start,
        automation_engine::intake::automation_run_now,
        automation_engine::intake::automation_dismiss_missed,
        // Project environments: the project's settings and Needs you.
        project_environments::project_environments,
        project_environments::project_environments_waiting,
        project_environments::project_environment_verify,
        project_environments::project_environment_mark_verified,
        project_environments::project_environment_draft,
        project_environments::project_environment_trust_overlay,
    ]);
    #[cfg(not(debug_assertions))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        is_debug,
        commands::create_terminal,
        commands::write_key,
        commands::paste,
        commands::mouse,
        commands::resize,
        commands::scroll,
        commands::set_display_offset,
        commands::ack,
        commands::request_full,
        commands::selection,
        commands::copy_selection,
        commands::write_clipboard_text,
        commands::read_clipboard_text,
        draft_reply::draft_reply,
        app_log::open_log_folder,
        app_log::error_detail,
        build_info::build_info,
        commands::search,
        commands::search_nav,
        commands::close_terminal,
        commands::stop_terminal,
        commands::debug_stats,
        commands::list_terminals,
        commands::attach_terminal,
        commands::spawn_shell,
        commands::os_notify,
        settings::get_settings,
        settings::set_settings,
        appearance::get_appearance,
        appearance::set_terminal_theme,
        appearance::save_theme,
        appearance::open_themes_folder,
        appearance::pick_color_scheme,
        open_path::home_dir,
        open_path::resolve_path,
        open_path::open_in_editor,
        start_folder::agent_start_folder,
        projects::list_projects,
        projects::add_project,
        item_project::work_item_project,
        item_project::create_work_item_project,
        projects::rename_project,
        projects::set_project_identity,
        projects::pick_directory,
        projects::remove_project,
        projects::open_project,
        projects::confirm_project_trust,
        projects::project_trust_prompt,
        projects::list_project_processes,
        projects::start_project_process,
        projects::stop_project_process,
        projects::restart_project_process,
        projects::set_notification_level,
        projects::save_project_process,
        projects::delete_project_process,
        projects::duplicate_project_processes,
        projects::set_process_favorite,
        projects::set_process_auto_rename,
        agent_tools::list_agent_tools,
        agent_tools::upsert_agent_tool,
        agent_tools::delete_agent_tool,
        agent_tools::parse_agent_command,
        agent_tools::agent_tool_template,
        agent_jobs::agent_jobs_policy,
        agent_jobs::set_agent_jobs_policy,
        stack_jobs::job_mounts,
        stack_jobs::set_job_mounts,
        stack_jobs::stack_jobs_list,
        stack_jobs::stack_job_run,
        stack_jobs::stack_job_get,
        stack_jobs::stack_job_log,
        stack_jobs::stack_job_cancel,
        stack_jobs::stack_job_folder,
        stack_jobs::stack_job_open_folder,
        stack_jobs::job_registries,
        stack_jobs::set_job_registries,
        contained::contained_engine_state,
        contained::start_podman_machine,
        model_endpoints::model_endpoints,
        model_endpoints::set_model_endpoints,
        change_reviewer::change_reviewer,
        change_reviewer::set_change_reviewer,
        change_reviewer::set_change_reviewer_key,
        change_reviewer::clear_change_reviewer_key,
        change_reviewer::set_change_reviewer_policy,
        change_reviewer::test_change_reviewer,
        run_as::check_run_as_account,
        run_as::store_run_as_password,
        run_as::forget_run_as_password,
        agents::spawn_agent,
        agents::send_agent_input,
        agents::get_agent_events,
        coordination::list_scratchpads,
        coordination::read_scratchpad,
        records::list_records,
        records::get_record_runs,
        records::start_record,
        records::resume_record,
        records::agent_sessions,
        records::remove_record,
        records::update_agent_record,
        sources::list_sources,
        sources::list_notices,
        sources::source_trust_answer,
        sources::source_view,
        sources::set_source_view_hidden,
        sources::set_source_key_match,
        sources::attach_source,
        sources::detach_source,
        sources::refresh_source,
        sources::refresh_source_views,
        source_actions::source_actions,
        source_actions::source_run_action,
        source_actions::source_preview_action,
        source_actions::source_job,
        source_actions::source_cancel_job,
        quit_guard::confirm_quit,
        source_actions::source_panel,
        source_actions::open_source_link,
        source_actions::set_source_prompt_policy,
        secret_scan::secret_scan_info,
        secret_scan::acknowledge_secret_findings,
        secret_scan::add_agent_settings_ignore,
        secret_scan::agent_settings_warnings,
        projects::set_project_secret_scan,
        data_safety::data_safety_state,
        data_safety::held_deliveries,
        data_safety::release_held_delivery,
        data_safety::drop_held_delivery,
        touch_gate::gate_status,
        touch_gate::gate_setup,
        touch_gate::gate_add_key,
        touch_gate::gate_remove_key,
        touch_gate::gate_set_settings,
        touch_gate::gate_disable,
        touch_gate::gate_approve,
        touch_gate::gate_dismiss,
        touch_gate::gate_cancel,
        touch_gate::gate_close_window,
        broker_app::broker_state,
        broker_app::broker_pending,
        broker_app::broker_preview_always,
        broker_app::broker_decide,
        broker_app::broker_set_token,
        broker_app::broker_clear_token,
        broker_app::broker_set_github_app,
        broker_app::broker_clear_github_app,
        broker_app::broker_test_github_app,
        broker_app::broker_login,
        broker_app::broker_add_service,
        broker_app::broker_remove_service,
        broker_app::broker_remove_override,
        broker_app::broker_set_option,
        broker_app::broker_audit,
        forges::forge_hosts,
        forges::forge_save_host,
        forges::forge_remove_host,
        forges::forge_set_token,
        forges::forge_clear_token,
        forges::forge_test,
        forges::pr_open,
        forges::pr_files,
        forges::pr_file_diff,
        forges::pr_threads,
        forges::pr_checks,
        forges::pr_set_viewed,
        forges::pr_close,
        push_review::push_review_waiting,
        push_review::push_review_open,
        push_review::push_review_page,
        push_review::push_review_close,
        push_review::push_review_push,
        push_review::push_review_decide,
        tool_proposals::tool_proposals_waiting,
        tool_proposals::tool_proposal_open,
        tool_proposals::tool_proposal_edit,
        tool_proposals::tool_proposal_include,
        tool_proposals::tool_proposal_save,
        tool_proposals::tool_proposal_decline,
        automation_approval::automations_list,
        automation_approval::automation_review,
        automation_approval::automation_approve,
        automation_approval::automation_revoke,
        automation_autopost::automation_auto_post,
        automation_autopost::automation_auto_post_on,
        automation_autopost::automation_auto_post_off,
        automation_publish::automation_draft_edit,
        automation_publish::automation_draft_discard,
        automation_publish::automation_draft_preview,
        automation_publish::automation_draft_post,
        automation_publish::automation_draft_rerun,
        automation_approval::automation_map_role,
        automation_approval::automation_proposals_waiting,
        automation_approval::automation_proposal_open,
        automation_approval::automation_proposal_approve,
        automation_approval::automation_proposal_decline,
        automation_templates::automation_setup,
        automation_templates::automation_template_use,
        automation_templates::automation_template_update,
        automation_templates::automation_template_keep,
        mcp_page::mcp_status,
        mcp_page::mcp_test,
        mcp_outside::mcp_outside,
        mcp_outside::mcp_outside_apply,
        agent_files::agent_files_prompt,
        agent_files::confirm_agent_files_trust,
        agent_files::agent_files_waiting,
        agent_files::agent_files_dismiss,
        agent_files::agent_files_exemptions,
        agent_files::set_agent_files_exemptions,
        dependency_quarantine::dependency_instructions_keep,
        dependency_quarantine::set_dependency_instructions_keep,
        agent_files::agent_files_walk_settings,
        agent_files::set_agent_files_walk_settings,
        lan_links::lan_links,
        lan_links::allow_lan_link,
        lan_links::remove_lan_link,
        broker_network::broker_allow_plain_http,
        broker_network::broker_remove_plain_http,
        add_source::add_source_test,
        add_source::add_source_node_check,
        agent_files::agent_files_cancel_walk,
        workspace::list_workspace_commands,
        workspace::save_workspace_command,
        workspace::delete_workspace_command,
        workspace::start_workspace_command,
        workspace::stop_workspace_command,
        workspace::restart_workspace_command,
        workspace::workspace_file_status,
        workspace::link_workspace_file,
        workspace::unlink_workspace_file,
        workspace::rename_workspace_file,
        workspace::trust_workspace_file,
        workspace::project_stack_choice,
        workspace::pick_workspace_file,
        // Automation runs: the Automation tab's reads and actions.
        automation_engine::automation_runs,
        automation_engine::automation_run_action,
        automation_engine::automation_set_stopped,
        automation_engine::intake::automation_start_options,
        automation_engine::intake::automation_start,
        automation_engine::intake::automation_run_now,
        automation_engine::intake::automation_dismiss_missed,
        // Project environments: the project's settings and Needs you.
        project_environments::project_environments,
        project_environments::project_environments_waiting,
        project_environments::project_environment_verify,
        project_environments::project_environment_mark_verified,
        project_environments::project_environment_draft,
        project_environments::project_environment_trust_overlay,
    ]);

    let app = builder
        .build(context)
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        // Children must not outlive the app (Windows especially): on any
        // exit, stop every project process (cancelling pending respawns) and
        // shut every actor down + join its pump before the process goes.
        // Idempotent — a second Exit finds the registry empty.
        if let RunEvent::ExitRequested { api, .. } = &event {
            if quit_guard::hold_quit(app_handle) {
                api.prevent_exit();
                return;
            }
        }
        if let RunEvent::ExitRequested { .. } | RunEvent::Exit = event {
            let projects = app_handle.state::<Projects>();
            let workspace = app_handle.state::<Workspace>();
            let registry = app_handle.state::<Registry>();
            // Every open run is `stopped` NOW, before the actors go: a clean
            // quit must not read as a crash at the next launch.
            app_handle.state::<Records>().stop_open_runs(&registry);
            // A clean exit, so the time until the next start reads as the
            // app closed rather than stopped.
            let engine = app_handle.state::<automation_engine::Engine>();
            engine.mark_clean_exit();
            // The machine may sleep again once the app is gone.
            engine.release_keep_awake();
            // Pollers end before their processes are killed, so the exit does
            // not read as a crash of every source.
            app_handle.state::<Sources>().shutdown();
            projects.shutdown(&registry);
            workspace.shutdown(&registry);
            registry.shutdown_all();
        }
    });
}
