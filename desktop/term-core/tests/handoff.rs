//! A handoff reaches a pty child over an inherited pipe, never through its
//! environment: the child is this test binary run again, which reads the
//! pipe its variable names and reports what it found.

use std::io::Read;
use std::time::{Duration, Instant};

use term_core::pty::{Handoff, PtySession, PtySpec, HANDOFF_ENV};

const SECRET: &str = "handoff-secret-7f3a9c";
const CHILD: &str = "TERM_CORE_HANDOFF_CHILD";
const TEST: &str = "a_handoff_reaches_the_child_over_an_inherited_pipe_and_never_its_environment";

/// In the child: read the pipe, then say what was read and whether the
/// secret is anywhere in the environment.
fn child() {
    let number: u64 = std::env::var(HANDOFF_ENV)
        .expect("the handoff variable is set")
        .parse()
        .expect("a number");
    let mut file = open(number);
    let mut text = String::new();
    file.read_to_string(&mut text)
        .expect("the pipe reads to its end");
    let in_env = std::env::vars().any(|(k, v)| k.contains(SECRET) || v.contains(SECRET));
    println!("PIPE<{text}>");
    println!("{}", if in_env { "ENV-HAS-IT" } else { "ENV-CLEAN" });
}

#[cfg(unix)]
fn open(n: u64) -> std::fs::File {
    use std::os::fd::FromRawFd;
    // SAFETY: the parent handed this descriptor to this process alone.
    unsafe { std::fs::File::from_raw_fd(n as i32) }
}

#[cfg(windows)]
fn open(n: u64) -> std::fs::File {
    use std::os::windows::io::FromRawHandle;
    // SAFETY: the parent let this process inherit this handle alone.
    unsafe { std::fs::File::from_raw_handle(n as usize as std::os::windows::io::RawHandle) }
}

#[test]
fn a_handoff_reaches_the_child_over_an_inherited_pipe_and_never_its_environment() {
    if std::env::var(CHILD).is_ok() {
        child();
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let spec = PtySpec {
        command: exe.display().to_string(),
        args: vec![
            "--exact".into(),
            TEST.into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ],
        env: vec![(CHILD.into(), "1".into())],
        cols: 200,
        rows: 50,
        handoff: Some(Handoff(SECRET.as_bytes().to_vec())),
        ..PtySpec::default()
    };
    let mut session = PtySession::spawn(&spec).expect("the child starts");
    let mut reader = session.take_reader().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut out = String::new();
    let mut answered = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && !(out.contains("ENV-CLEAN") || out.contains("ENV-HAS-IT")) {
        if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(200)) {
            out.push_str(&String::from_utf8_lossy(&chunk));
        }
        // A pseudoconsole asks where the cursor is before it lets the child
        // run; answer as a terminal would.
        while out.matches("\x1b[6n").count() > answered {
            answered += 1;
            let mut w = session.writer().unwrap();
            std::io::Write::write_all(&mut w, b"\x1b[1;1R").unwrap();
        }
    }
    let flat: String = out.chars().filter(|c| !c.is_control()).collect();
    assert!(flat.contains(&format!("PIPE<{SECRET}>")), "{out}");
    assert!(flat.contains("ENV-CLEAN"), "{out}");
    // Debug output of a spec never shows the handoff.
    assert!(!format!("{spec:?}").contains(SECRET));
}

/// Without a handoff, no pipe and no variable reach the child.
#[test]
fn a_spec_without_a_handoff_names_no_pipe() {
    let spec = PtySpec::default();
    assert!(spec.handoff.is_none());
    assert!(!spec.env.iter().any(|(k, _)| k == HANDOFF_ENV));
}
