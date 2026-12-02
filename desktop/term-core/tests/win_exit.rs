//! A Windows program may exit with code 259, the value Windows also uses
//! for "still running". The session must still report it as exited, with
//! that code, instead of treating it as alive forever.
#![cfg(windows)]

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use term_core::pty::{PtySession, PtySpec};

const TIMEOUT: Duration = Duration::from_secs(15);

fn reader_collect(mut reader: Box<dyn Read + Send>) -> Arc<Mutex<String>> {
    let buf = Arc::new(Mutex::new(String::new()));
    let buf2 = buf.clone();
    std::thread::spawn(move || {
        let mut tmp = [0u8; 4096];
        loop {
            match reader.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf2
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&tmp[..n])),
            }
        }
    });
    buf
}

fn exit_code_of(code: u32) -> Option<i32> {
    let mut session = PtySession::spawn(&PtySpec {
        command: "cmd.exe".into(),
        args: vec!["/d".into(), "/c".into(), format!("exit {code}")],
        cols: 80,
        rows: 24,
        ..PtySpec::default()
    })
    .expect("spawn cmd.exe");
    let buf = reader_collect(session.take_reader().unwrap());
    // ConPTY opens with a cursor-position query and holds the child until
    // the terminal answers it.
    let mut writer = session.writer().unwrap();
    let mut answered = false;
    let start = Instant::now();
    let mut status = None;
    while start.elapsed() < TIMEOUT {
        if !answered && buf.lock().unwrap().contains("[6n") {
            let _ = writer.write_all(b"\x1b[1;1R");
            let _ = writer.flush();
            answered = true;
        }
        if let Ok(Some(s)) = session.try_wait() {
            status = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = status.unwrap_or_else(|| {
        let _ = session.kill();
        panic!("`exit {code}` still reads as running after {TIMEOUT:?}");
    });
    status.code
}

#[test]
fn a_child_that_exits_with_the_still_active_code_reads_as_exited() {
    assert_eq!(exit_code_of(259), Some(259));
}

#[test]
fn an_ordinary_exit_code_still_reads_as_exited() {
    assert_eq!(exit_code_of(3), Some(3));
}
