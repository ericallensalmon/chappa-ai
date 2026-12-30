//! Reading a child's output pipe without ever waiting on it for good.
//!
//! A pipe stays open as long as any process holds its write end, and a
//! grandchild the child started inherits it. So "the child exited" never
//! means "its output is complete": a reader that waits for the end of the
//! pipe can wait forever, and one that gives up and drops what it read
//! loses output that was there all along. A [`Capture`] keeps every byte as
//! it arrives (up to a cap) on a thread of its own, and [`Capture::finish`]
//! waits for the end of the pipe only up to a limit, then hands over what
//! was read. A reader still blocked then ends by itself once the pipe
//! closes; nothing waits for it.

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// What a [`Capture`] read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Captured {
    pub bytes: Vec<u8>,
    /// More arrived than the cap kept.
    pub overflowed: bool,
    /// The pipe ended (every writer closed it) before the wait was over.
    pub complete: bool,
}

#[derive(Default)]
struct Shared {
    bytes: Vec<u8>,
    overflowed: bool,
}

/// One pipe, read on its own thread into a capped buffer.
pub struct Capture {
    shared: Arc<Mutex<Shared>>,
    reader: JoinHandle<()>,
}

impl Capture {
    /// Start reading `pipe`, keeping at most `cap` bytes.
    pub fn start(mut pipe: impl Read + Send + 'static, cap: usize) -> Capture {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let into = shared.clone();
        let reader = thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut s = into.lock().unwrap_or_else(|p| p.into_inner());
                        let room = cap.saturating_sub(s.bytes.len());
                        if n > room {
                            s.overflowed = true;
                        }
                        s.bytes.extend_from_slice(&buf[..n.min(room)]);
                    }
                }
            }
        });
        Capture { shared, reader }
    }

    /// Whether the pipe has ended.
    pub fn is_finished(&self) -> bool {
        self.reader.is_finished()
    }

    /// Wait until the pipe ends or `deadline` passes, then take what was
    /// read so far.
    pub fn finish_by(self, deadline: Instant) -> Captured {
        while !self.reader.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let complete = self.reader.is_finished();
        if complete {
            let _ = self.reader.join();
        }
        let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
        Captured {
            bytes: std::mem::take(&mut s.bytes),
            overflowed: s.overflowed,
            complete,
        }
    }

    /// [`Capture::finish_by`] `grace` from now.
    pub fn finish(self, grace: Duration) -> Captured {
        self.finish_by(Instant::now() + grace)
    }
}

/// Start capturing `pipe` when there is one.
pub fn capture(pipe: Option<impl Read + Send + 'static>, cap: usize) -> Option<Capture> {
    pipe.map(|p| Capture::start(p, cap))
}

/// Finish an optional capture (nothing captured for a missing pipe).
pub fn finish_by(capture: Option<Capture>, deadline: Instant) -> Captured {
    capture.map(|c| c.finish_by(deadline)).unwrap_or(Captured {
        complete: true,
        ..Captured::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pipe that hands out `data`, then blocks until `release` is dropped.
    struct HeldOpen {
        data: Option<Vec<u8>>,
        release: std::sync::mpsc::Receiver<()>,
    }

    impl Read for HeldOpen {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(data) = self.data.take() {
                buf[..data.len()].copy_from_slice(&data);
                return Ok(data.len());
            }
            let _ = self.release.recv();
            Ok(0)
        }
    }

    #[test]
    fn output_read_before_a_pipe_that_stays_open_is_kept_and_the_wait_is_bounded() {
        let (hold, release) = std::sync::mpsc::channel::<()>();
        let c = Capture::start(
            HeldOpen {
                data: Some(b"{\"ok\":true}\n".to_vec()),
                release,
            },
            1024,
        );
        let t = Instant::now();
        let got = c.finish(Duration::from_millis(300));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        assert_eq!(got.bytes, b"{\"ok\":true}\n");
        assert!(!got.complete);
        drop(hold);
    }

    #[test]
    fn a_closed_pipe_is_complete_and_capped() {
        let c = Capture::start(&b"abcdef"[..], 4);
        let got = c.finish(Duration::from_secs(5));
        assert_eq!(got.bytes, b"abcd");
        assert!(got.overflowed);
        assert!(got.complete);
    }
}
