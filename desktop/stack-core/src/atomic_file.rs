//! The pieces every "write a temp beside the file, then rename it over the
//! file" writer shares, so a replace behaves the same in every store.
//!
//! Windows refuses an operation on a file another handle is using in a way
//! that conflicts: a rename over a target someone holds open without
//! `FILE_SHARE_DELETE` (a virus scanner or the search indexer looking at a
//! file just written, another program reading it), or a new file in a
//! folder whose access list another thread of this process is rewriting at
//! that moment. Those refusals (`ERROR_ACCESS_DENIED`,
//! `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION`) last as long as the
//! other handle or the rewrite, usually milliseconds, so a save that meets
//! one waits briefly and tries again instead of failing. On Unix none of
//! this happens (a rename replaces a file that is open), nothing is retried
//! and every call here is the plain call.
//!
//! The app's own readers use std's default sharing, which on Windows is
//! read, write AND delete sharing, so a reader never blocks a replace;
//! [`open_shared`] spells that out for a reader that must not depend on the
//! default.
//!
//! Writers whose temp file has a fixed name (`<file>.tmp`) must not run two
//! at a time for one target, or one would remove or rename the other's half
//! written temp: [`lock_path`] serializes them within the process.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// How long a contended operation waits before each new try: about one
/// second in all, then the last refusal is the error.
const BACKOFF_MS: [u64; 9] = [5, 10, 20, 40, 80, 160, 240, 240, 240];

/// Whether `e` is Windows refusing an operation because another handle
/// holds the file (or its folder is being re-secured): a refusal that ends
/// on its own. Never true on Unix.
pub fn is_contention(e: &io::Error) -> bool {
    if cfg!(windows) {
        // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
        matches!(e.raw_os_error(), Some(5 | 32 | 33))
    } else {
        false
    }
}

/// Run `op`, and while it fails with [`is_contention`] wait and run it
/// again, for about a second in all. `op` must be safe to repeat after a
/// refusal (it changed nothing).
pub fn retry_contended<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut waits = BACKOFF_MS.iter();
    loop {
        match op() {
            Err(e) if is_contention(&e) => match waits.next() {
                Some(ms) => std::thread::sleep(Duration::from_millis(*ms)),
                None => return Err(e),
            },
            other => return other,
        }
    }
}

/// Rename `from` over `to`, waiting out a brief hold on either (see the
/// module doc). The caller removes `from` when this fails.
pub fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    retry_contended(|| fs::rename(from, to))
}

/// Open `path` for reading so that it never stands in the way of a writer
/// replacing it: on Windows with read, write and delete sharing (std's
/// default, stated here so it stays so), elsewhere a plain open.
pub fn open_shared(path: &Path) -> io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        o.share_mode(0x1 | 0x2 | 0x4);
    }
    o.open(path)
}

/// Read `path` whole as text through [`open_shared`].
pub fn read_shared(path: &Path) -> io::Result<String> {
    use std::io::Read;
    let mut text = String::new();
    open_shared(path)?.read_to_string(&mut text)?;
    Ok(text)
}

/// Hold this while writing `path` through a temp file whose name is fixed,
/// so two writers of one file in this process take turns. Paths share a
/// small set of locks by hash: two different files may wait on each other
/// for a moment, never deadlock (a writer holds one lock at a time).
pub fn lock_path(path: &Path) -> MutexGuard<'static, ()> {
    use std::hash::{Hash, Hasher};
    const STRIPES: usize = 64;
    static LOCKS: [Mutex<()>; STRIPES] = [const { Mutex::new(()) }; STRIPES];
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut h = std::collections::hash_map::DefaultHasher::new();
    full.hash(&mut h);
    LOCKS[(h.finish() as usize) % STRIPES]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_refusal_that_ends_is_waited_out_and_any_other_error_is_not() {
        let tries = AtomicUsize::new(0);
        let denied = || io::Error::from_raw_os_error(if cfg!(windows) { 5 } else { 13 });
        let r = retry_contended(|| {
            if tries.fetch_add(1, Ordering::SeqCst) < 3 {
                Err(denied())
            } else {
                Ok(7)
            }
        });
        if cfg!(windows) {
            assert_eq!(r.unwrap(), 7);
            assert_eq!(tries.load(Ordering::SeqCst), 4);
        } else {
            // Unix never retries: the first error is the answer.
            assert!(r.is_err());
            assert_eq!(tries.load(Ordering::SeqCst), 1);
        }
        let tries = AtomicUsize::new(0);
        let r: io::Result<()> = retry_contended(|| {
            tries.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::from(io::ErrorKind::NotFound))
        });
        assert!(r.is_err());
        assert_eq!(tries.load(Ordering::SeqCst), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_refusal_that_never_ends_fails_after_about_a_second() {
        let started = std::time::Instant::now();
        let tries = AtomicUsize::new(0);
        let r: io::Result<()> = retry_contended(|| {
            tries.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::from_raw_os_error(32))
        });
        assert_eq!(r.unwrap_err().raw_os_error(), Some(32));
        assert_eq!(tries.load(Ordering::SeqCst), BACKOFF_MS.len() + 1);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(900), "{took:?}");
        assert!(took < Duration::from_secs(5), "{took:?}");
    }

    /// The app's readers (std's default open, and `open_shared`) share
    /// delete access, so a save replaces the file while they hold it. A
    /// reader that does not share delete access blocks the replace.
    #[cfg(windows)]
    #[test]
    fn a_reader_holding_the_file_does_not_stop_a_replace() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("projects.json");
        let tmp = d.path().join("projects.json.tmp");
        fs::write(&target, "old").unwrap();
        let reader = fs::File::open(&target).unwrap();
        let shared = open_shared(&target).unwrap();
        fs::write(&tmp, "new").unwrap();
        rename_over(&tmp, &target).unwrap();
        assert_eq!(read_shared(&target).unwrap(), "new");
        drop((reader, shared));

        // Negative control: the same reader without delete sharing.
        let strict = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(&target)
            .unwrap();
        fs::write(&tmp, "newer").unwrap();
        let err = fs::rename(&tmp, &target).unwrap_err();
        assert!(is_contention(&err), "{err}");
        drop(strict);
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    }

    /// A handle that holds the file without delete sharing (a scanner, an
    /// indexer) for a moment is waited out; a single rename at that moment
    /// is refused.
    #[cfg(windows)]
    #[test]
    fn a_brief_hold_on_the_file_is_waited_out() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("settings.json");
        let tmp = d.path().join("settings.json.tmp");
        fs::write(&target, "old").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&target)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(held);
        });
        fs::write(&tmp, "new").unwrap();
        // Negative control: without the wait the save fails.
        let err = fs::rename(&tmp, &target).unwrap_err();
        assert!(is_contention(&err), "{err}");
        rename_over(&tmp, &target).unwrap();
        release.join().unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert!(!tmp.exists());
    }

    #[test]
    fn one_path_is_one_lock_whatever_its_spelling() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f.json");
        let held = lock_path(&p);
        let other = std::thread::spawn({
            let q = d.path().join(".").join("f.json");
            move || {
                let started = std::time::Instant::now();
                drop(lock_path(&q));
                started.elapsed()
            }
        });
        std::thread::sleep(Duration::from_millis(150));
        drop(held);
        assert!(other.join().unwrap() >= Duration::from_millis(100));
    }
}
