//! The terminal palette at runtime: a theme's palette drawn and reported,
//! colour queries answered from it (a program's own colours first), the
//! dark/light scheme query and the mode-2031 change reports.

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use term_core::actor::{
    spawn_actor_nopty, ActorConfig, Cell, FrameData, FrameKind, TermEvent, TermHandle,
};
use term_core::color::{palette_from, ColorScheme, Rgba, TerminalTheme, ThemeColors};
use term_core::pty::PtySpec;

fn cfg(theme: TerminalTheme) -> ActorConfig {
    ActorConfig {
        spec: PtySpec {
            cols: 20,
            rows: 5,
            ..PtySpec::default()
        },
        theme,
        ..ActorConfig::default()
    }
}

/// A no-pty actor drawing with `theme`, its first frame consumed and acked.
fn actor(theme: TerminalTheme) -> (TermHandle, Receiver<TermEvent>, Arc<Mutex<Vec<u8>>>) {
    let (events, rx) = std::sync::mpsc::channel();
    let (handle, sink) = spawn_actor_nopty(cfg(theme), events);
    let first = next_frame(&rx);
    handle.ack(first.seq);
    (handle, rx, sink)
}

fn next_frame(rx: &Receiver<TermEvent>) -> FrameData {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(TermEvent::Frame(frame)) => return frame,
            Ok(_) => continue,
            Err(err) => panic!("timed out waiting for a frame: {err}"),
        }
    }
}

fn find_cell(frame: &FrameData, ch: char) -> Option<&Cell> {
    frame
        .rows
        .iter()
        .flat_map(|r| r.cells.iter())
        .find(|c| c.ch == ch)
}

/// Wait until the writer received `needle`; the text written so far.
fn wait_written(sink: &Arc<Mutex<Vec<u8>>>, needle: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = String::from_utf8_lossy(&sink.lock().unwrap()).into_owned();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "never written: {needle:?}; got {text:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Everything the writer received once the actor caught up with what was
/// sent to it (cleared after), for proving a reply was or was NOT sent.
/// Controls and bytes travel on two channels: a control round trip settles
/// the first, a DSR fed last and its answer awaited settles the second.
fn written_settled(handle: &TermHandle, sink: &Arc<Mutex<Vec<u8>>>) -> String {
    let _ = handle.modes();
    handle.feed(b"\x1b[6n");
    let text = wait_written(sink, "R");
    sink.lock().unwrap().clear();
    text
}

fn light() -> TerminalTheme {
    let colors = ThemeColors {
        ansi: std::array::from_fn(|i| Rgba::rgb(i as u8, i as u8, i as u8)),
        foreground: Rgba::rgb(0x1F, 0x23, 0x28),
        background: Rgba::rgb(0xFF, 0xFF, 0xFF),
        cursor: Rgba::rgb(0x09, 0x69, 0xDA),
    };
    TerminalTheme::new(palette_from(&colors), ColorScheme::Light)
}

#[test]
fn a_colour_query_is_answered_from_the_active_palette() {
    let (handle, _rx, sink) = actor(TerminalTheme::default());
    handle.feed(b"\x1b]11;?\x07");
    wait_written(&sink, "\x1b]11;rgb:1818/1818/1818\x07");
    handle.feed(b"\x1b]10;?\x1b\\");
    wait_written(&sink, "\x1b]10;rgb:d8d8/d8d8/d8d8\x1b\\");
    handle.feed(b"\x1b]4;1;?\x07");
    wait_written(&sink, "\x1b]4;1;rgb:acac/4242/4242\x07");

    handle.set_theme(light());
    written_settled(&handle, &sink);
    handle.feed(b"\x1b]11;?\x07\x1b]12;?\x07\x1b]4;3;?\x07");
    wait_written(&sink, "\x1b]11;rgb:ffff/ffff/ffff\x07");
    wait_written(&sink, "\x1b]12;rgb:0909/6969/dada\x07");
    wait_written(&sink, "\x1b]4;3;rgb:0303/0303/0303\x07");
    handle.shutdown();
}

#[test]
fn a_programs_own_colour_wins_over_the_palette() {
    let (handle, _rx, sink) = actor(TerminalTheme::default());
    handle.feed(b"\x1b]11;#102030\x07\x1b]11;?\x07");
    wait_written(&sink, "\x1b]11;rgb:1010/2020/3030\x07");
    // A theme switch leaves the program's colour alone.
    handle.set_theme(light());
    written_settled(&handle, &sink);
    handle.feed(b"\x1b]11;?\x07");
    wait_written(&sink, "\x1b]11;rgb:1010/2020/3030\x07");
    // Until the program resets it: then the new palette shows.
    sink.lock().unwrap().clear();
    handle.feed(b"\x1b]111\x07\x1b]11;?\x07");
    wait_written(&sink, "\x1b]11;rgb:ffff/ffff/ffff\x07");
    handle.shutdown();
}

#[test]
fn a_colour_answer_keeps_its_place_before_the_device_attributes_answer() {
    let (handle, _rx, sink) = actor(TerminalTheme::default());
    // A program that sniffs the background asks for it, then for the
    // device attributes, and takes the second answer as "no more coming".
    handle.feed(b"\x1b]11;?\x07\x1b[c");
    let text = wait_written(&sink, "\x1b[?6c");
    let colour = text
        .find("\x1b]11;rgb:")
        .expect("the background was answered");
    let da = text.find("\x1b[?6c").unwrap();
    assert!(colour < da, "colour answer must come first: {text:?}");
    handle.shutdown();
}

#[test]
fn the_scheme_query_reports_dark_or_light() {
    let (handle, _rx, sink) = actor(TerminalTheme::default());
    handle.feed(b"\x1b[?996n");
    wait_written(&sink, "\x1b[?997;1n");
    handle.set_theme(light());
    written_settled(&handle, &sink);
    handle.feed(b"\x1b[?996n");
    wait_written(&sink, "\x1b[?997;2n");
    handle.shutdown();
}

#[test]
fn a_theme_switch_reports_only_to_terminals_that_asked() {
    let (asked, _rx_a, sink_a) = actor(TerminalTheme::default());
    let (quiet, _rx_b, sink_b) = actor(TerminalTheme::default());
    // Mode 2031 set among other modes counts too; DECRQM tells it is set.
    asked.feed(b"\x1b[?25;2031h\x1b[?2031$p");
    wait_written(&sink_a, "\x1b[?2031;1$y");
    quiet.feed(b"\x1b[?2031$p");
    wait_written(&sink_b, "\x1b[?2031;2$y");
    sink_a.lock().unwrap().clear();
    sink_b.lock().unwrap().clear();

    asked.set_theme(light());
    quiet.set_theme(light());
    assert!(written_settled(&asked, &sink_a).contains("\x1b[?997;2n"));
    assert!(!written_settled(&quiet, &sink_b).contains("\x1b[?997"));

    // Back to dark: the report says so. The same theme again changes
    // nothing and reports nothing.
    asked.set_theme(TerminalTheme::default());
    assert!(written_settled(&asked, &sink_a).contains("\x1b[?997;1n"));
    asked.set_theme(TerminalTheme::default());
    assert!(!written_settled(&asked, &sink_a).contains("\x1b[?997"));

    // Turned off again, by the mode or by a reset: no more reports.
    asked.feed(b"\x1b[?2031l");
    written_settled(&asked, &sink_a);
    asked.set_theme(light());
    assert!(!written_settled(&asked, &sink_a).contains("\x1b[?997"));
    asked.feed(b"\x1b[?2031h\x1bc");
    written_settled(&asked, &sink_a);
    asked.set_theme(TerminalTheme::default());
    assert!(!written_settled(&asked, &sink_a).contains("\x1b[?997"));
    asked.shutdown();
    quiet.shutdown();
}

#[test]
fn a_new_palette_repaints_every_cell_in_a_full_frame() {
    let (handle, rx, _sink) = actor(TerminalTheme::default());
    handle.feed(b"T\x1b[31mR\x1b[0m");
    let frame = next_frame(&rx);
    assert_eq!(
        find_cell(&frame, 'T').unwrap().bg,
        Rgba::rgb(0x18, 0x18, 0x18)
    );
    handle.ack(frame.seq);

    handle.set_theme(light());
    let frame = next_frame(&rx);
    assert_eq!(frame.kind, FrameKind::Full);
    let t = find_cell(&frame, 'T').unwrap();
    assert_eq!(t.fg, Rgba::rgb(0x1F, 0x23, 0x28));
    assert_eq!(t.bg, Rgba::rgb(0xFF, 0xFF, 0xFF));
    assert_eq!(find_cell(&frame, 'R').unwrap().fg, Rgba::rgb(1, 1, 1));
    handle.shutdown();
}

#[test]
fn a_terminal_starts_with_the_palette_it_was_given() {
    let (events, rx) = std::sync::mpsc::channel();
    let (handle, _sink) = spawn_actor_nopty(cfg(light()), events);
    handle.feed(b"T");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let frame = next_frame(&rx);
        handle.ack(frame.seq);
        if let Some(t) = find_cell(&frame, 'T') {
            assert_eq!(t.bg, Rgba::rgb(0xFF, 0xFF, 0xFF));
            break;
        }
        assert!(Instant::now() < deadline);
    }
    handle.shutdown();
}

#[test]
fn inverse_video_is_drawn_with_its_colours_swapped() {
    let (handle, rx, _sink) = actor(TerminalTheme::default());
    handle.feed(b"N\x1b[7mI\x1b[31mR\x1b[0m");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let frame = next_frame(&rx);
        handle.ack(frame.seq);
        if let (Some(n), Some(i), Some(r)) = (
            find_cell(&frame, 'N'),
            find_cell(&frame, 'I'),
            find_cell(&frame, 'R'),
        ) {
            let fg = Rgba::rgb(0xD8, 0xD8, 0xD8);
            let bg = Rgba::rgb(0x18, 0x18, 0x18);
            assert_eq!((n.fg, n.bg), (fg, bg), "plain text keeps its colours");
            assert_eq!((i.fg, i.bg), (bg, fg), "inverse swaps fg and bg");
            assert_eq!(
                (r.fg, r.bg),
                (bg, Rgba::rgb(0xAC, 0x42, 0x42)),
                "an inverse red is red behind the default background colour"
            );
            break;
        }
        assert!(Instant::now() < deadline, "the fed text never arrived");
    }
    handle.shutdown();
}
