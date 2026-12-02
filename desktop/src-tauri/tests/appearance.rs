//! The terminal palette at the app level: setting the theme's colours
//! repaints every open terminal and seeds every terminal spawned after.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_lib::appearance::{
    set_terminal_theme_on, terminal_theme, terminal_theme_from, TerminalColorsDto,
};
use app_lib::registry::{actor_config, EventSink, JsonEvent, Registry};
use project_model::settings::Settings;
use term_core::color::{ColorScheme, TerminalTheme};
use term_core::pty::PtySpec;

#[derive(Default)]
struct MockSink {
    binary: Mutex<Vec<Vec<u8>>>,
}

impl EventSink for MockSink {
    fn send_binary(&self, bytes: Vec<u8>) {
        self.binary.lock().unwrap().push(bytes);
    }

    fn emit_json(&self, _event: JsonEvent) {}
}

/// A child that stays up quietly for the length of the test.
#[cfg(not(windows))]
fn spec() -> PtySpec {
    PtySpec {
        command: "sh".into(),
        args: vec!["-c".into(), "sleep 20".into()],
        cols: 20,
        rows: 5,
        ..PtySpec::default()
    }
}

#[cfg(windows)]
fn spec() -> PtySpec {
    PtySpec {
        command: "cmd.exe".into(),
        args: vec!["/c".into(), "ping -n 20 127.0.0.1 >NUL".into()],
        cols: 20,
        rows: 5,
        ..PtySpec::default()
    }
}

fn wait_until<T>(mut pred: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = pred() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether a wire frame holds a blank cell on a white background (cell =
/// ch u32 | fg u32 | bg u32 | flags u16 | link u16).
fn has_white_blank(frame: &[u8]) -> bool {
    frame
        .windows(12)
        .any(|w| w[..4] == [0x20, 0, 0, 0] && w[8..12] == [0xff; 4])
}

fn light_colors() -> TerminalColorsDto {
    TerminalColorsDto {
        ansi: (0..16).map(|i| format!("#{i:02x}{i:02x}{i:02x}")).collect(),
        foreground: "#1f2328".into(),
        background: "#ffffff".into(),
        cursor: "#1f2328".into(),
    }
}

#[test]
fn a_theme_switch_repaints_open_terminals_and_seeds_new_ones() {
    assert_eq!(terminal_theme(), TerminalTheme::default());
    let registry = Registry::default();
    let sink = Arc::new(MockSink::default());
    let id = registry
        .create_terminal(
            actor_config(spec(), None, &Settings::default()),
            sink.clone(),
            None,
            "theme test".into(),
        )
        .expect("pty spawn");
    let first = wait_until(|| sink.binary.lock().unwrap().first().cloned());
    assert!(
        !has_white_blank(&first),
        "starts on the built-in dark palette"
    );
    let seq = u32::from_le_bytes(first[2..6].try_into().unwrap());
    registry.handle(id).unwrap().ack(seq);

    let light = terminal_theme_from(Some(&light_colors()), false).unwrap();
    assert!(set_terminal_theme_on(&registry, light.clone()));
    assert!(
        !set_terminal_theme_on(&registry, light.clone()),
        "the same look again changes nothing"
    );

    // The open terminal repaints on white. Every frame is acked as it
    // comes, the way the webview does: a console host that prints more
    // after the first frame must not hold the repaint behind an unacked one.
    wait_until(|| {
        let frames = sink.binary.lock().unwrap();
        if let Some(last) = frames.last() {
            let seq = u32::from_le_bytes(last[2..6].try_into().unwrap());
            registry.handle(id).unwrap().ack(seq);
        }
        frames.iter().any(|f| has_white_blank(f)).then_some(())
    });
    // A terminal spawned now starts with it.
    let cfg = actor_config(spec(), None, &Settings::default());
    assert_eq!(cfg.theme, light);
    assert_eq!(cfg.theme.scheme, ColorScheme::Light);

    // Back to the built-in palette.
    assert!(set_terminal_theme_on(
        &registry,
        terminal_theme_from(None, true).unwrap()
    ));
    assert_eq!(terminal_theme(), TerminalTheme::default());
    registry.close(id);
}
