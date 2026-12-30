//! A pty child started for another account: through the relay on Windows
//! (run here as the current user, which exercises the pipes, the lowered
//! integrity and the job without a second account), refused on Unix where
//! the caller wraps the command with sudo.

use term_core::pty::{PtySession, PtySpec};
use term_core::run_as::{Logon, RunAs, Secret};

/// A spec that no account can log on for: it must fail, never run as the
/// current user instead.
#[test]
fn a_child_for_an_account_that_cannot_log_on_never_starts() {
    let spec = PtySpec {
        command: if cfg!(windows) { "cmd.exe" } else { "sh" }.into(),
        args: vec![],
        cols: 80,
        rows: 24,
        run_as: Some(RunAs {
            logon: Logon::Account {
                account: "no-such-account-for-this-test".into(),
                password: Secret::new("not-a-password".into()),
            },
            relay: std::env::current_exe().unwrap(),
            relay_args: vec![],
            relay_env: vec![],
        }),
        ..PtySpec::default()
    };
    let err = match PtySession::spawn(&spec) {
        Ok(_) => panic!("a child started for an account that cannot log on"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("no-such-account-for-this-test"), "{err}");
    // The password is in no message.
    assert!(!err.contains("not-a-password"), "{err}");
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::io::Read;
    use std::sync::mpsc::Receiver;
    use std::time::{Duration, Instant};
    use term_core::run_as::{relay_main, LOW_INTEGRITY_RID};

    const RELAY: &str = "TERM_CORE_TEST_RELAY";
    const REPORT: &str = "TERM_CORE_TEST_REPORT";
    const SLEEP: &str = "TERM_CORE_TEST_SLEEP";
    const SENT: &str = "TERM_CORE_TEST_SENT";

    /// Runs in the grandchild (the program the relay started) or in the
    /// relay; `true` when this process played one of those parts.
    fn play_part() -> bool {
        if std::env::var(REPORT).is_ok() {
            let rid = term_core::run_as::current_integrity_rid().unwrap_or(u32::MAX);
            println!("IL<{rid}>");
            println!("SENT<{}>", std::env::var(SENT).unwrap_or_default());
            println!("PID<{}>", std::process::id());
            if std::env::var(SLEEP).is_ok() {
                std::thread::sleep(Duration::from_secs(120));
            }
            std::process::exit(7);
        }
        if std::env::var(RELAY).is_ok() {
            std::process::exit(relay_main());
        }
        false
    }

    fn relayed(test: &str, env: Vec<(String, String)>) -> PtySpec {
        let exe = std::env::current_exe().unwrap();
        let args = vec![
            "--exact".to_owned(),
            test.to_owned(),
            "--nocapture".to_owned(),
            "--test-threads=1".to_owned(),
        ];
        PtySpec {
            command: exe.display().to_string(),
            args: args.clone(),
            env,
            cols: 120,
            rows: 30,
            run_as: Some(RunAs {
                logon: Logon::CurrentUser,
                relay: exe,
                relay_args: args,
                relay_env: vec![(RELAY.to_owned(), "1".to_owned())],
            }),
            ..PtySpec::default()
        }
    }

    fn pump(session: &mut PtySession) -> Receiver<Vec<u8>> {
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
        rx
    }

    /// Collects output until `done` holds, answering the pseudoconsole's
    /// cursor query the way a terminal would.
    fn read_until(
        session: &PtySession,
        rx: &Receiver<Vec<u8>>,
        done: impl Fn(&str) -> bool,
    ) -> String {
        let mut out = String::new();
        let mut answered = 0;
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline && !done(&out) {
            if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(200)) {
                out.push_str(&String::from_utf8_lossy(&chunk));
            }
            while out.matches("\x1b[6n").count() > answered {
                answered += 1;
                let mut w = session.writer().unwrap();
                std::io::Write::write_all(&mut w, b"\x1b[1;1R").unwrap();
            }
        }
        out.chars().filter(|c| !c.is_control()).collect()
    }

    const LOW_TEST: &str =
        "windows::a_relayed_child_runs_at_low_integrity_and_hands_back_its_exit_code";

    #[test]
    fn a_relayed_child_runs_at_low_integrity_and_hands_back_its_exit_code() {
        if play_part() {
            return;
        }
        let spec = relayed(
            LOW_TEST,
            vec![
                (REPORT.to_owned(), "1".to_owned()),
                (SENT.to_owned(), "value-through-the-start".to_owned()),
            ],
        );
        let mut session = PtySession::spawn(&spec).expect("the relay starts");
        let rx = pump(&mut session);
        let out = read_until(&session, &rx, |o| o.contains("PID<"));
        assert!(
            out.contains(&format!("IL<{LOW_INTEGRITY_RID}>")),
            "the program did not run at low integrity: {out}"
        );
        assert!(out.contains("SENT<value-through-the-start>"), "{out}");
        let status = session.wait().expect("the relay ends");
        assert_eq!(status.code, Some(7), "{out}");
    }

    const KILL_TEST: &str = "windows::ending_the_relay_ends_the_program_it_started";

    #[test]
    fn ending_the_relay_ends_the_program_it_started() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject};
        const SYNCHRONIZE: u32 = 0x0010_0000;
        if play_part() {
            return;
        }
        let spec = relayed(
            KILL_TEST,
            vec![
                (REPORT.to_owned(), "1".to_owned()),
                (SLEEP.to_owned(), "1".to_owned()),
            ],
        );
        let mut session = PtySession::spawn(&spec).expect("the relay starts");
        let rx = pump(&mut session);
        let out = read_until(&session, &rx, |o| {
            o.contains("PID<") && o[o.find("PID<").unwrap()..].contains('>')
        });
        let at = out.find("PID<").expect("the program reported its id") + 4;
        let pid: u32 = out[at..at + out[at..].find('>').unwrap()].parse().unwrap();
        // SAFETY: a fresh handle with only the right to wait on it.
        let h = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        assert!(!h.is_null(), "the program is running");
        session.kill().unwrap();
        // SAFETY: waits on, then closes, the handle opened above.
        let ended = unsafe {
            let r = WaitForSingleObject(h, 10_000);
            CloseHandle(h);
            r == WAIT_OBJECT_0
        };
        assert!(ended, "the program outlived its relay");
    }
}
