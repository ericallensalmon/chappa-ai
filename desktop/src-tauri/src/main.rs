// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Started as the relay for an agent that runs as another account (see
    // `term_core::run_as`): relay and exit, never open the app.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == term_core::run_as::RELAY_ARG)
    {
        std::process::exit(term_core::run_as::relay_main());
    }
    app_lib::run();
}
