# Vendored crates

## tauri-runtime-wry

`tauri-runtime-wry/` is the published crate **tauri-runtime-wry 2.12.4**
from crates.io, patched in by `[patch.crates-io]` in `desktop/Cargo.toml`,
with one change in `src/lib.rs`.

### The change

`DispatcherMainThreadContext.window_target` is an
`Arc<EventLoopWindowTarget<Message<T>>>` instead of a plain
`EventLoopWindowTarget<Message<T>>`, and `Wry::init` builds it with
`Arc::new(event_loop.deref().clone())`. The field carries a comment saying
why.

The context is cloned on every `AppHandle` clone, from any thread. Cloning a
plain event-loop target clones the non-atomic `Rc`s it holds on Windows (tao
shares the event-loop runner through them), so a clone on a worker thread
races the main thread on those counts. A lost update frees the live runner,
and the app crashes in the event loop. Behind an `Arc` a clone only touches
an atomic count. Every other use of the field derefs through the `Arc`
unchanged.

Drop the vendored copy, and the patch entry, once upstream holds the target
behind an `Arc` (or tao shares the runner through atomics).

### Layout

The crate's files as published, minus `.cargo_vcs_info.json`, `Cargo.lock`
and `Cargo.toml.orig`, which cargo does not need for a path dependency.

### Re-vendoring on a tauri update

1. Find the tauri-runtime-wry version the new `tauri` requires
   (`cargo update -p tauri --dry-run`, or its `Cargo.toml`).
2. Download `https://static.crates.io/crates/tauri-runtime-wry/tauri-runtime-wry-<version>.crate`
   and check its SHA-256 against the `cksum` of that version in the
   registry index, `https://index.crates.io/ta/ur/tauri-runtime-wry`.
3. Replace `tauri-runtime-wry/` with the unpacked crate, then delete the
   three files listed under Layout.
4. In `src/lib.rs`, change the `window_target` field of
   `DispatcherMainThreadContext` to the `Arc` form with its comment, and wrap
   the value built for it in `Wry::init` in `Arc::new(...)`. A diff of the old
   copy against the old upstream release shows exactly these two hunks.
5. Update the version named here and in `desktop/Cargo.toml`, run
   `cargo update -p tauri-runtime-wry`, and build: cargo warns if the patch
   was not used.

## portable-pty

`portable-pty/` is the published crate **portable-pty 0.9.0** from
crates.io (SHA-256 of the `.crate`
`b4a596a2b3d2752d94f51fac2d4a96737b8705dddd311a32b9af47211f08671e`, the
checksum in `Cargo.lock`), patched in by `[patch.crates-io]` in
`desktop/Cargo.toml`. Every changed spot carries a `Chappa'Ai change`
comment.

### The change

A pty child can be told to inherit exactly one handle or descriptor:
`CommandBuilder::inherit_handle(raw)` and `inherited_handles()`, a new
`inherit` field.

- Windows (`src/win/psuedocon.rs`, `src/win/procthreadattr.rs`): with a
  handle listed, the child is created with handle inheritance on and a
  `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` naming only those handles, so nothing
  else inheritable in the app reaches it. Without one, creation is exactly
  as upstream (inheritance off).
- Unix (`src/unix.rs`): `close_random_fds_except(keep)` spares the listed
  descriptors (and clears their close-on-exec flag) where upstream closes
  every descriptor above 2 before exec; `close_random_fds()` is that with an
  empty list.

The stack runner gets its bearer token and the key the app's person proofs
are MACed with over such a pipe (see `term_core::pty::PtySpec::handoff`):
an environment can be read by other processes of the same user, an
inherited pipe that was read to its end cannot.

### A job object for the child (Windows)

`CommandBuilder::assign_to_job(raw)` and `job()`, a new `job` field. When
a job is named, `src/win/psuedocon.rs` creates the child suspended
(`CREATE_SUSPENDED`), places it in the job (`AssignProcessToJobObject`)
and only then resumes it, so nothing it starts can run outside the job; a
refused assignment is logged and the child runs outside it (the caller
checks membership). `jobapi2` is listed among the `winapi` features for
that call. Ignored on Unix. A clean stop ends the job, and with it every
process the child started, detached or not (see `term_core::stop`).

### Exit code 259 on Windows

`WinChild::is_complete` (`src/win/mod.rs`) decides that the child has
exited from its process handle being signaled (`WaitForSingleObject` with
a zero timeout), and only then reads the exit code. Upstream reads the
exit code alone and treats `STILL_ACTIVE` (259) as "running", but 259 is
also a code any program can exit with; such a child read as running
forever. `winbase` is listed among the `winapi` features for
`WAIT_OBJECT_0`. Covered by `term-core/tests/win_exit.rs`.

### Layout

The crate's files as published, minus `.cargo_vcs_info.json`, `.cargo-ok`,
`Cargo.lock` and `Cargo.toml.orig`.

### Re-vendoring

As for tauri-runtime-wry: download the matching `.crate`, check its SHA-256
against the registry index, replace the folder, delete the files listed
under Layout, re-apply the hunks marked `Chappa'Ai change`, update the
version here and in `desktop/Cargo.toml`, and build (cargo warns if the
patch was not used).
