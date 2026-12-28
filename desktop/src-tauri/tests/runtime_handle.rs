//! Every app handle carries the window runtime's main-thread context, and the
//! app clones and drops handles on worker threads all the time (its tickers,
//! servers and pumps). On Windows the event loop's window target counts its
//! references without atomics, so a context that held the target itself
//! would race the main thread on those counts: a lost update frees the live
//! event loop and the app crashes in it. The runtime the app ships must
//! reach the target only through a `Weak` (atomic counts), with the owning
//! reference kept by the runtime on the main thread.
//!
//! The check is at compile time: a runtime that goes back to holding the
//! target directly makes this file stop compiling.

use std::sync::Weak;

use tauri::EventLoopMessage;
use tauri_runtime_wry::DispatcherMainThreadContext;

/// The runtime named here is the one the app is built on, not some other
/// copy of the crate in the tree.
fn app_runtime_is_this_crate(runtime: tauri::Wry) -> tauri_runtime_wry::Wry<EventLoopMessage> {
    runtime
}

/// Fails to compile unless the context's window target is a `Weak`.
fn window_target_is_weak(context: &DispatcherMainThreadContext<EventLoopMessage>) -> usize {
    let target: &Weak<_> = &context.window_target;
    target.weak_count()
}

#[test]
fn the_runtime_context_holds_the_event_loop_target_only_weakly() {
    // Naming the checks makes the compiler type-check them in this test;
    // nothing needs to run.
    let _: fn(tauri::Wry) -> tauri_runtime_wry::Wry<EventLoopMessage> = app_runtime_is_this_crate;
    let _: fn(&DispatcherMainThreadContext<EventLoopMessage>) -> usize = window_target_is_weak;
}
