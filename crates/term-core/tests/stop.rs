//! A clean stop against real processes: the interrupt reaches the program in
//! the foreground, each later step reaches what the previous one left, a
//! process that left the session is found by its run's marker, and on
//! Windows the job object takes a detached grandchild along.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use term_core::actor::{spawn_actor, ActorConfig, TermEvent, TermHandle};
use term_core::pty::PtySpec;
use term_core::stop::{identity_of, Plan, StopControl, StopEnd, SPAWN_MARKER_ENV};

fn spawn(
    command: &str,
    args: &[&str],
    env: Vec<(String, String)>,
) -> (TermHandle, Receiver<TermEvent>) {
    let (tx, rx) = channel();
    let cfg = ActorConfig {
        spec: PtySpec {
            command: command.into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: None,
            env,
            cols: 100,
            rows: 30,
            handoff: None,
            run_as: None,
        },
        ..ActorConfig::default()
    };
    (spawn_actor(cfg, tx).expect("spawn"), rx)
}

/// A fresh folder for one test's files.
fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "term-core-stop-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Wait until the screen shows `needle`; the whole screen as text.
fn wait_for_text(term: &TermHandle, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = term.dump_text(200).join("\n");
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "never printed {needle:?}: {text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait (bounded) until `pid` is gone.
fn gone_soon(pid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if identity_of(pid).is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn marker(name: &str) -> Vec<(String, String)> {
    vec![(
        SPAWN_MARKER_ENV.to_owned(),
        format!("stop-test-{name}-{}", std::process::id()),
    )]
}

#[cfg(unix)]
mod unix {
    use super::*;

    #[test]
    fn a_program_that_handles_the_interrupt_cleans_up_and_the_stop_ends_there() {
        let dir = scratch("interrupt");
        let flag = dir.join("cleaned");
        let script = format!(
            "trap 'echo cleaned > \"{}\"; exit 0' INT; echo ready; while :; do sleep 0.1; done",
            flag.display()
        );
        let (term, _rx) = spawn("sh", &["-c", &script], marker("interrupt"));
        wait_for_text(&term, "ready");
        let end = term.stop(&Plan::native(), &StopControl::new());
        assert_eq!(end, StopEnd::Interrupt);
        assert_eq!(std::fs::read_to_string(&flag).unwrap().trim(), "cleaned");
        assert!(!term.io().child_alive());
        term.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_program_that_ignores_the_interrupt_ends_on_terminate() {
        let script = "trap '' INT; trap 'exit 0' TERM; echo ready; while :; do sleep 0.1; done";
        let (term, _rx) = spawn("sh", &["-c", script], marker("terminate"));
        wait_for_text(&term, "ready");
        let started = Instant::now();
        let end = term.stop(&Plan::native(), &StopControl::new());
        assert_eq!(end, StopEnd::Terminate);
        assert!(started.elapsed() >= Duration::from_millis(900));
        assert!(!term.io().child_alive());
        term.shutdown();
    }

    #[test]
    fn a_program_that_ignores_every_signal_is_killed_at_the_end_of_the_grace() {
        let script = "trap '' INT TERM HUP; echo ready; while :; do sleep 0.1; done";
        let (term, _rx) = spawn("sh", &["-c", script], marker("forced"));
        wait_for_text(&term, "ready");
        let root = term.child_pid().unwrap();
        let started = Instant::now();
        let end = term.stop(&Plan::native(), &StopControl::new());
        assert_eq!(end, StopEnd::Forced);
        assert!(started.elapsed() >= Duration::from_millis(2900));
        assert!(gone_soon(root), "the root outlived the kill");
        term.shutdown();
    }

    /// A child that double-forks into a session of its own (re-parented away
    /// from the root, out of its process group) and ignores the interrupt
    /// and the hangup. Returns the escaped process's pid.
    fn escape(name: &str, env: Vec<(String, String)>) -> (TermHandle, Receiver<TermEvent>, u32) {
        let dir = scratch(name);
        let script = dir.join("escape.pl");
        let pidfile = dir.join("escaped.pid");
        std::fs::write(
            &script,
            r#"use POSIX ();
my $pidfile = shift;
defined(my $p = fork) or die "fork: $!"; exit 0 if $p;
POSIX::setsid();
defined($p = fork) or die "fork: $!"; exit 0 if $p;
$SIG{INT} = 'IGNORE';
$SIG{HUP} = 'IGNORE';
open(my $f, '>', "$pidfile.tmp") or die "open: $!";
print $f $$;
close $f;
rename("$pidfile.tmp", $pidfile) or die "rename: $!";
sleep 300;
"#,
        )
        .unwrap();
        let (term, rx) = spawn(
            "sh",
            &[
                "-c",
                "perl \"$0\" \"$1\"; echo ready; exec sleep 300",
                &script.display().to_string(),
                &pidfile.display().to_string(),
            ],
            env,
        );
        wait_for_text(&term, "ready");
        let deadline = Instant::now() + Duration::from_secs(10);
        let pid = loop {
            if let Ok(text) = std::fs::read_to_string(&pidfile) {
                break text.trim().parse::<u32>().unwrap();
            }
            assert!(
                Instant::now() < deadline,
                "the escaped child never wrote its pid"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(identity_of(pid).is_some(), "the escaped child is running");
        (term, rx, pid)
    }

    #[test]
    fn a_child_that_left_the_session_is_found_by_its_marker_and_stopped() {
        let (term, _rx, escaped) = escape("marker", marker("escaped"));
        let end = term.stop(&Plan::native(), &StopControl::new());
        // The root ends on the interrupt; the escaped child only on the
        // terminate signal it was found for.
        assert_eq!(end, StopEnd::Terminate);
        assert!(gone_soon(escaped), "the escaped child outlived the stop");
        term.shutdown();
    }

    /// The other half of the marker test: without the marker nothing ties
    /// the escaped child to the run, and the stop ends with it still alive.
    #[test]
    fn without_the_marker_an_escaped_child_is_out_of_reach() {
        let (term, _rx, escaped) = escape("no-marker", Vec::new());
        let end = term.stop(&Plan::native(), &StopControl::new());
        assert_eq!(end, StopEnd::Interrupt);
        let still_running = identity_of(escaped).is_some();
        // Clean up after the test whatever it found.
        unsafe { libc::kill(escaped as i32, libc::SIGKILL) };
        assert!(
            still_running,
            "without the marker the escaped child was reached anyway"
        );
        term.shutdown();
    }

    /// A child whose parent exits (so it is re-parented away from the root)
    /// and that clears its environment (so it no longer carries the run's
    /// marker), but never leaves the session, ignoring the interrupt and the
    /// hangup. Only its session still ties it to the run, and the stop
    /// reaches it there.
    #[test]
    fn a_child_that_left_the_tree_and_its_marker_but_not_the_session_is_stopped() {
        let dir = scratch("session");
        let script = dir.join("orphan.pl");
        let pidfile = dir.join("orphan.pid");
        // The pid is written by the program that runs with the cleared
        // environment, so the stop never meets the child still carrying
        // the marker.
        std::fs::write(
            &script,
            r#"my $pidfile = shift;
defined(my $p = fork) or die "fork: $!"; exit 0 if $p;
$SIG{INT} = 'IGNORE';
$SIG{HUP} = 'IGNORE';
exec('/usr/bin/env', '-i', '/bin/sh', '-c',
     'echo $$ > "$0.tmp" && mv "$0.tmp" "$0"; exec sleep 300', $pidfile)
    or die "exec: $!";
"#,
        )
        .unwrap();
        let (term, _rx) = spawn(
            "sh",
            &[
                "-c",
                "perl \"$0\" \"$1\"; echo ready; exec sleep 300",
                &script.display().to_string(),
                &pidfile.display().to_string(),
            ],
            marker("session"),
        );
        wait_for_text(&term, "ready");
        let deadline = Instant::now() + Duration::from_secs(10);
        let orphan = loop {
            if let Some(pid) = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < deadline, "the child never wrote its pid");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(identity_of(orphan).is_some(), "the child is running");
        let end = term.stop(&Plan::native(), &StopControl::new());
        let gone = gone_soon(orphan);
        // Clean up after the test whatever it found.
        unsafe { libc::kill(orphan as i32, libc::SIGKILL) };
        assert!(
            gone,
            "the child still in the run's session outlived the stop"
        );
        // The root ends on the interrupt; the child only on the terminate.
        assert_eq!(end, StopEnd::Terminate);
        term.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The pid guard against real processes: a run whose root is recorded
    /// with another start time than the process now holding that pid (the
    /// pid was reused) kills nothing, and the same run with the true
    /// identity kills it.
    #[test]
    fn a_running_process_whose_identity_differs_from_the_runs_root_is_never_killed() {
        use std::process::{Command, Stdio};
        use term_core::stop::{kill_owned, Found};

        let mut child = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let start = identity_of(pid).expect("the child's identity");
        let impostor = Found {
            pid,
            start: start + 1,
        };
        kill_owned(&[(Some(impostor), None)]);
        std::thread::sleep(Duration::from_millis(300));
        if child.try_wait().unwrap().is_some() {
            panic!("a process whose identity did not match was killed");
        }
        kill_owned(&[(Some(Found { pid, start }), None)]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("the process with the matching identity was not killed");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// What the stop counts as gone must hold nothing any more: a killed
    /// process that can no longer be read (on macOS that happens a little
    /// before its files are closed) reads as still exiting until its
    /// listening socket is released, so a restart never finds the port
    /// taken.
    #[test]
    fn a_killed_process_counts_as_gone_only_once_it_has_let_go_of_its_port() {
        use std::net::TcpListener;
        use std::process::{Command, Stdio};
        use term_core::stop::exiting;

        let port_free = |port: u16| TcpListener::bind(("127.0.0.1", port)).is_ok();
        let mut round = 0;
        let mut retries = 0;
        while round < 20 {
            let port = TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let mut child = Command::new("perl")
                .args([
                    "-MIO::Socket::INET",
                    "-e",
                    "my $s = IO::Socket::INET->new(LocalAddr => '127.0.0.1', LocalPort => $ARGV[0], \
                     Listen => 5) or die \"listen: $!\"; sleep 300",
                    &port.to_string(),
                ])
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            // The port was free a moment ago; another test may take it before
            // the child binds, and then the child exits. Try another port.
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut died = None;
            while port_free(port) {
                if let Some(status) = child.try_wait().unwrap() {
                    died = Some(status);
                    break;
                }
                assert!(Instant::now() < deadline, "the child never listened");
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Some(status) = died {
                retries += 1;
                assert!(
                    retries < 10,
                    "the child kept exiting before it listened: {status}"
                );
                continue;
            }
            // SAFETY: a plain kill(2) of this test's own child.
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
            // Look as often as possible: the window is well under a
            // millisecond on an idle machine.
            let deadline = Instant::now() + Duration::from_secs(10);
            while identity_of(pid).is_some() || exiting(pid) {
                assert!(Instant::now() < deadline, "the killed child never left");
            }
            let free = port_free(port);
            let _ = child.wait();
            assert!(
                free,
                "round {round}: the killed child counted as gone while it still held its port"
            );
            round += 1;
        }
    }

    #[test]
    fn force_cuts_the_grace_short() {
        let script = "trap '' INT TERM HUP; echo ready; while :; do sleep 0.1; done";
        let (term, _rx) = spawn("sh", &["-c", script], marker("force"));
        wait_for_text(&term, "ready");
        let control = std::sync::Arc::new(StopControl::new());
        let forcer = control.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            forcer.force();
        });
        let started = Instant::now();
        assert_eq!(term.stop(&Plan::native(), &control), StopEnd::Forced);
        assert!(started.elapsed() < Duration::from_millis(2500));
        t.join().unwrap();
        term.shutdown();
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    fn has_node() -> bool {
        std::process::Command::new("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn ctrl_c_reaches_a_node_child_and_the_stop_ends_there() {
        if !has_node() {
            eprintln!("node is not installed; skipped");
            return;
        }
        let dir = scratch("ctrl-c");
        let flag = dir.join("cleaned");
        let script = "process.on('SIGINT', () => { require('fs').writeFileSync(process.argv[1], 'cleaned'); process.exit(0); }); console.log('ready'); setInterval(() => {}, 1000);";
        let flag_arg = flag.display().to_string();
        let (term, _rx) = spawn("node", &["-e", script, &flag_arg], marker("ctrl-c"));
        wait_for_text(&term, "ready");
        let end = term.stop(&Plan::native(), &StopControl::new());
        assert_eq!(end, StopEnd::Interrupt);
        assert_eq!(std::fs::read_to_string(&flag).unwrap().trim(), "cleaned");
        term.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_detached_grandchild_dies_with_the_job() {
        if !has_node() {
            eprintln!("node is not installed; skipped");
            return;
        }
        let script = "const c = require('child_process').spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { detached: true, stdio: 'ignore' }); c.unref(); process.on('SIGINT', () => {}); console.log('child ' + c.pid + ' up'); setInterval(() => {}, 1000);";
        let (term, _rx) = spawn("node", &["-e", script], marker("job"));
        let text = wait_for_text(&term, " up");
        let grandchild: u32 = text
            .split_whitespace()
            .skip_while(|w| *w != "child")
            .nth(1)
            .and_then(|pid| pid.parse().ok())
            .expect("the grandchild's pid");
        assert!(
            identity_of(grandchild).is_some(),
            "the grandchild is running"
        );
        let end = term.stop(&Plan::native(), &StopControl::new());
        assert_eq!(end, StopEnd::Forced);
        assert!(
            gone_soon(grandchild),
            "the detached grandchild outlived the job"
        );
        term.shutdown();
    }

    /// The child is in its job from the start, and so is what it starts;
    /// this process (the app) is not.
    #[test]
    fn a_child_and_what_it_starts_are_in_its_job() {
        use std::io::Read as _;
        use term_core::pty::PtySession;

        let spec = PtySpec {
            command: "cmd.exe".into(),
            args: ["/c", "ping", "-n", "30", "127.0.0.1"]
                .iter()
                .map(|a| a.to_string())
                .collect(),
            cwd: None,
            env: marker("job-member"),
            cols: 100,
            rows: 30,
            handoff: None,
            run_as: None,
        };
        let mut session = PtySession::spawn(&spec).expect("spawn");
        // Keep the console's output moving, and answer its cursor-position
        // query the way a terminal does: the console holds the child back
        // until it has an answer.
        let mut reader = session.take_reader().unwrap();
        let mut writer = session.writer().unwrap();
        std::thread::spawn(move || {
            use std::io::Write as _;
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if buf[..n].windows(4).any(|w| w == b"\x1b[6n") {
                    let _ = writer.write_all(b"\x1b[1;1R");
                    let _ = writer.flush();
                }
            }
        });
        let root = session.process_id().expect("the child's pid");
        let job = session.job().expect("the child is in a job");
        let deadline = Instant::now() + Duration::from_secs(20);
        let held = loop {
            let held = job.pids();
            if held.contains(&root) && held.iter().any(|pid| *pid != root) {
                break held;
            }
            assert!(
                Instant::now() < deadline,
                "the job holds {held:?}, the child is {root}"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            !held.contains(&std::process::id()),
            "the app itself is in its child's job"
        );
        job.terminate();
        let _ = session.wait();
    }

    #[test]
    fn an_ordinary_exit_still_reports_its_code() {
        let (term, rx) = spawn("cmd.exe", &["/c", "exit 3"], marker("exit"));
        let deadline = Instant::now() + Duration::from_secs(20);
        let code = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(TermEvent::Exited(status)) => break status.code,
                Ok(_) => continue,
                Err(e) => panic!("no exit: {e}"),
            }
        };
        assert_eq!(code, Some(3));
        term.shutdown();
    }
}
