//! Appearance glue: the build's branding, the theme files a person keeps in
//! `<app-config>/themes/`, and the terminal palette every open terminal
//! draws with.
//!
//! The webview owns themes: it validates a theme file (tokens, contrast,
//! fonts) and applies it. This side only reads the files (size-capped, never
//! interpreted), writes the ones an import produced, watches the folder so a
//! saved edit shows at once, and hands the active terminal colours to
//! term-core. Those arrive as plain `#rrggbb` values and are checked again
//! here: nothing but sixteen ANSI colours and three specials ever reaches a
//! terminal.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use project_model::watcher::{ChangeMatcher, RecursiveMode, RestartWatcher};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use term_core::color::{
    palette_from, ColorScheme, Rgba, TerminalTheme, ThemeColors, DEFAULT_PALETTE,
};

use crate::registry::Registry;

/// The build's branding, embedded by build.rs from the file `CHAPPA_BRANDING`
/// names (every constant `None` without one).
pub mod branding {
    include!(concat!(env!("OUT_DIR"), "/branding.rs"));
}

/// The folder under the app-config folder that holds a person's themes.
pub const THEMES_DIR: &str = "themes";
/// Largest theme file read. A theme is a few hundred tokens.
pub const THEME_FILE_MAX_BYTES: u64 = 64 * 1024;
/// Most theme files listed.
pub const THEME_FILES_MAX: usize = 64;
/// Largest colour-scheme file an import reads.
pub const SCHEME_FILE_MAX_BYTES: u64 = 256 * 1024;
/// Longest file name (without `.json`) an import writes.
pub const THEME_NAME_MAX_CHARS: usize = 48;

/// Emitted when a file in the themes folder changed (after the usual
/// debounce). No payload: the webview reads the folder again.
pub const THEMES_CHANGED: &str = "appearance://themes-changed";

/// The terminal look every terminal spawned from now on starts with.
static TERMINAL_THEME: Mutex<Option<TerminalTheme>> = Mutex::new(None);

/// The active terminal look (the built-in palette until the webview sets
/// one).
pub fn terminal_theme() -> TerminalTheme {
    TERMINAL_THEME
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Managed state: the themes folder and its watcher.
#[derive(Default)]
pub struct AppearanceState {
    dir: Mutex<Option<PathBuf>>,
    watcher: Mutex<Option<RestartWatcher>>,
}

impl AppearanceState {
    /// Called once from setup: create the themes folder and watch it.
    pub fn init(&self, app: &AppHandle, config_dir: &Path) {
        let dir = config_dir.join(THEMES_DIR);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::warn!("[appearance] cannot create {}: {e}", dir.display());
        }
        let matcher = ChangeMatcher::new(dir.clone(), &["*.json".to_owned()]);
        match RestartWatcher::start_with_mode(dir.clone(), matcher, RecursiveMode::NonRecursive) {
            Ok((watcher, rx)) => {
                let app = app.clone();
                std::thread::spawn(move || {
                    while rx.recv().is_ok() {
                        let _ = app.emit(THEMES_CHANGED, ());
                    }
                });
                *self.watcher.lock().unwrap_or_else(|e| e.into_inner()) = Some(watcher);
            }
            Err(e) => log::warn!("[appearance] not watching {}: {e}", dir.display()),
        }
        *self.dir.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    }

    fn dir(&self) -> Result<PathBuf, String> {
        self.dir
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "the themes folder is not set up".to_owned())
    }
}

/// The build's branding, for the webview.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BrandingDto {
    pub name: Option<String>,
    pub accent: Option<String>,
    pub logo: Option<String>,
}

/// One file of the themes folder: its text, or why it was not read.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ThemeFileDto {
    /// `user:<file name without .json>`, the value the theme setting stores.
    pub id: String,
    pub file: String,
    pub text: Option<String>,
    pub error: Option<String>,
}

/// Everything the Appearance settings and the theme loader need.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceDto {
    pub branding: BrandingDto,
    /// The build's default theme file, if it has one.
    pub app_theme: Option<String>,
    pub user_themes: Vec<ThemeFileDto>,
    pub themes_dir: String,
}

pub fn branding_dto() -> BrandingDto {
    BrandingDto {
        name: branding::NAME.map(str::to_owned),
        accent: branding::ACCENT.map(str::to_owned),
        logo: branding::LOGO.map(str::to_owned),
    }
}

/// The `*.json` files of `dir`, by name, at most [`THEME_FILES_MAX`]; each
/// with its text when it is a readable UTF-8 file within the size cap.
pub fn read_theme_dir(dir: &Path) -> Vec<ThemeFileDto> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.len() > 5 && n.to_ascii_lowercase().ends_with(".json") && !n.starts_with('.'))
        .collect();
    names.sort();
    names.truncate(THEME_FILES_MAX);
    names
        .into_iter()
        .map(|file| {
            let stem = file[..file.len() - 5].to_owned();
            let (text, error) = match read_capped(&dir.join(&file), THEME_FILE_MAX_BYTES) {
                Ok(text) => (Some(text), None),
                Err(e) => (None, Some(e)),
            };
            ThemeFileDto {
                id: format!("user:{stem}"),
                file,
                text,
                error,
            }
        })
        .collect()
}

/// A regular file's text, refused past `cap` bytes or when it is not UTF-8.
fn read_capped(path: &Path, cap: u64) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("cannot read: {e}"))?;
    if !meta.is_file() {
        return Err("not a file".into());
    }
    if meta.len() > cap {
        return Err(format!("larger than {} KiB", cap / 1024));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read: {e}"))?;
    if bytes.len() as u64 > cap {
        return Err(format!("larger than {} KiB", cap / 1024));
    }
    String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_owned())
}

/// A file name for an imported theme: letters, digits, space, `-` and `_`
/// from `name`, at most [`THEME_NAME_MAX_CHARS`]; `theme` when nothing is
/// left. Never a path, never hidden.
pub fn theme_file_stem(name: &str) -> String {
    let kept: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                ' '
            }
        })
        .collect();
    let stem: String = kept
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(THEME_NAME_MAX_CHARS)
        .collect();
    let stem = stem.trim().to_owned();
    if stem.is_empty() {
        "theme".to_owned()
    } else {
        stem
    }
}

/// Write `text` as a new theme file in `dir` named after `name` (a number
/// added when the name is taken). The text must be a JSON object of format
/// version 1 within the size cap; the webview validated it fully before.
pub fn save_theme_file(dir: &Path, name: &str, text: &str) -> Result<String, String> {
    if text.len() as u64 > THEME_FILE_MAX_BYTES {
        return Err(format!(
            "the theme is larger than {} KiB",
            THEME_FILE_MAX_BYTES / 1024
        ));
    }
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("the theme is not JSON: {e}"))?;
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        return Err("the theme must be an object with \"version\": 1".into());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create the themes folder: {e}"))?;
    let stem = theme_file_stem(name);
    for n in 1..=99 {
        let candidate = if n == 1 {
            stem.clone()
        } else {
            format!("{stem} {n}")
        };
        let path = dir.join(format!("{candidate}.json"));
        // `create_new`: never replace a file, even one that appeared since
        // the name was checked.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(text.as_bytes())
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                return Ok(format!("user:{candidate}"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("cannot write {}: {e}", path.display())),
        }
    }
    Err("too many themes with that name".into())
}

/// The terminal colours of a theme, as the webview sends them.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminalColorsDto {
    pub ansi: Vec<String>,
    pub foreground: String,
    pub background: String,
    pub cursor: String,
}

/// `#rrggbb` only.
fn hex(value: &str) -> Option<Rgba> {
    let h = value.strip_prefix('#')?;
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some(Rgba::rgb(byte(0)?, byte(2)?, byte(4)?))
}

/// The terminal look for `colors` (`None` = the built-in palette) and the
/// scheme; refused unless there are exactly sixteen ANSI colours and every
/// value is `#rrggbb`.
pub fn terminal_theme_from(
    colors: Option<&TerminalColorsDto>,
    dark: bool,
) -> Result<TerminalTheme, String> {
    let scheme = if dark {
        ColorScheme::Dark
    } else {
        ColorScheme::Light
    };
    let Some(c) = colors else {
        return Ok(TerminalTheme::new(DEFAULT_PALETTE, scheme));
    };
    if c.ansi.len() != 16 {
        return Err(format!(
            "a terminal palette has 16 ANSI colours, not {}",
            c.ansi.len()
        ));
    }
    let bad = |v: &str| format!("not a #rrggbb colour: {v:?}");
    let mut ansi = [Rgba::rgb(0, 0, 0); 16];
    for (slot, v) in ansi.iter_mut().zip(&c.ansi) {
        *slot = hex(v).ok_or_else(|| bad(v))?;
    }
    let colors = ThemeColors {
        ansi,
        foreground: hex(&c.foreground).ok_or_else(|| bad(&c.foreground))?,
        background: hex(&c.background).ok_or_else(|| bad(&c.background))?,
        cursor: hex(&c.cursor).ok_or_else(|| bad(&c.cursor))?,
    };
    Ok(TerminalTheme::new(palette_from(&colors), scheme))
}

/// Make `theme` the terminal look: terminals spawned from now on start with
/// it, and every open one repaints with it. Returns whether it changed.
pub fn set_terminal_theme_on(registry: &Registry, theme: TerminalTheme) -> bool {
    {
        let mut current = TERMINAL_THEME.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_ref() == Some(&theme) {
            return false;
        }
        *current = Some(theme.clone());
    }
    for handle in registry.handles() {
        handle.set_theme(theme.clone());
    }
    true
}

/// The branding, the build's default theme and the person's theme files.
#[tauri::command]
pub fn get_appearance(state: State<'_, AppearanceState>) -> AppearanceDto {
    let dir = state.dir().ok();
    AppearanceDto {
        branding: branding_dto(),
        app_theme: branding::THEME.map(str::to_owned),
        user_themes: dir.as_deref().map(read_theme_dir).unwrap_or_default(),
        themes_dir: dir.map(|d| d.display().to_string()).unwrap_or_default(),
    }
}

/// The active theme's terminal colours (`None` = the built-in palette) and
/// whether it is dark. Every open terminal repaints; a program that asked
/// to hear about scheme changes is told.
#[tauri::command]
pub fn set_terminal_theme(
    registry: State<'_, Registry>,
    colors: Option<TerminalColorsDto>,
    dark: bool,
) -> Result<(), String> {
    let theme = terminal_theme_from(colors.as_ref(), dark)?;
    set_terminal_theme_on(&registry, theme);
    Ok(())
}

/// Save an imported theme into the themes folder; its id.
#[tauri::command]
pub fn save_theme(
    state: State<'_, AppearanceState>,
    name: String,
    text: String,
) -> Result<String, String> {
    save_theme_file(&state.dir()?, &name, &text)
}

/// Open the themes folder in the system file manager.
#[tauri::command]
pub fn open_themes_folder(state: State<'_, AppearanceState>) -> Result<(), String> {
    let dir = state.dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create the themes folder: {e}"))?;
    tauri_plugin_opener::open_path(&dir, None::<&str>)
        .map_err(|e| format!("cannot open the themes folder: {e}"))
}

/// A colour-scheme file the person picked to import.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemeFileDto {
    pub name: String,
    pub text: String,
}

/// Pick a Windows Terminal scheme (`.json`) or an iTerm2 `.itermcolors`
/// file and return its text for the webview to convert. Nothing in it is
/// run or loaded: it is read as text, size-capped. Async on the blocking
/// pool for the same reason as `pick_directory` (the picker parks its
/// thread).
#[tauri::command]
pub async fn pick_color_scheme(window: tauri::Window) -> Result<Option<SchemeFileDto>, String> {
    use tauri_plugin_dialog::DialogExt;
    tauri::async_runtime::spawn_blocking(move || {
        let picked = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Import a colour scheme")
            .add_filter("Colour schemes", &["json", "itermcolors"])
            .blocking_pick_file()
            .and_then(|p| p.into_path().ok());
        let Some(path) = picked else {
            return Ok(None);
        };
        let text = read_capped(&path, SCHEME_FILE_MAX_BYTES)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("scheme")
            .to_owned();
        Ok(Some(SchemeFileDto { name, text }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors(ansi: usize) -> TerminalColorsDto {
        TerminalColorsDto {
            ansi: (0..ansi).map(|i| format!("#{:02x}0000", i)).collect(),
            foreground: "#1F2328".into(),
            background: "#ffffff".into(),
            cursor: "#0969da".into(),
        }
    }

    #[test]
    fn terminal_colours_are_sixteen_plain_hex_values() {
        let t = terminal_theme_from(Some(&colors(16)), false).unwrap();
        assert_eq!(t.scheme, ColorScheme::Light);
        assert_eq!(t.palette[1], Rgba::rgb(1, 0, 0));
        assert_eq!(t.palette[256], Rgba::rgb(0x1f, 0x23, 0x28));
        assert_eq!(t.palette[257], Rgba::rgb(0xff, 0xff, 0xff));
        assert!(terminal_theme_from(Some(&colors(15)), true).is_err());
        assert!(terminal_theme_from(Some(&colors(17)), true).is_err());
        for bad in [
            "#fff",
            "red",
            "#12345g",
            "rgb(1,2,3)",
            "#1234567",
            "url(x)",
            "",
        ] {
            let mut c = colors(16);
            c.background = bad.into();
            assert!(terminal_theme_from(Some(&c), true).is_err(), "{bad}");
            let mut c = colors(16);
            c.ansi[3] = bad.into();
            assert!(terminal_theme_from(Some(&c), true).is_err(), "{bad}");
        }
        let built_in = terminal_theme_from(None, true).unwrap();
        assert_eq!(built_in, TerminalTheme::default());
    }

    #[test]
    fn theme_files_are_listed_capped_and_never_interpreted() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.json"), r#"{"version":1}"#).unwrap();
        std::fs::write(dir.path().join("a.JSON"), "not json at all").unwrap();
        std::fs::write(dir.path().join(".hidden.json"), "{}").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "{}").unwrap();
        std::fs::write(
            dir.path().join("big.json"),
            vec![b' '; THEME_FILE_MAX_BYTES as usize + 1],
        )
        .unwrap();
        std::fs::write(dir.path().join("bin.json"), [0xff, 0xfe, 0x00]).unwrap();
        std::fs::create_dir(dir.path().join("dir.json")).unwrap();
        let files = read_theme_dir(dir.path());
        let ids: Vec<&str> = files.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            ["user:a", "user:b", "user:big", "user:bin", "user:dir"]
        );
        assert_eq!(files[0].text.as_deref(), Some("not json at all"));
        assert_eq!(files[1].text.as_deref(), Some(r#"{"version":1}"#));
        assert!(files[2]
            .error
            .as_deref()
            .unwrap()
            .contains("larger than 64 KiB"));
        assert_eq!(files[3].error.as_deref(), Some("not UTF-8 text"));
        assert_eq!(files[4].error.as_deref(), Some("not a file"));
    }

    #[test]
    fn an_imported_theme_gets_a_safe_new_file_name() {
        assert_eq!(theme_file_stem("Solarized Dark"), "Solarized Dark");
        assert_eq!(theme_file_stem("../../etc/passwd"), "etc passwd");
        assert_eq!(theme_file_stem("C:\\x\\y.json"), "C x y json");
        assert_eq!(theme_file_stem("..."), "theme");
        assert_eq!(
            theme_file_stem(&"x".repeat(100)).len(),
            THEME_NAME_MAX_CHARS
        );
        let dir = tempfile::tempdir().unwrap();
        let text = r#"{"version":1,"name":"Nord"}"#;
        assert_eq!(
            save_theme_file(dir.path(), "Nord", text).unwrap(),
            "user:Nord"
        );
        assert_eq!(
            save_theme_file(dir.path(), "Nord", text).unwrap(),
            "user:Nord 2"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Nord.json")).unwrap(),
            text
        );
        assert!(save_theme_file(dir.path(), "x", "{}").is_err());
        assert!(save_theme_file(dir.path(), "x", "nope").is_err());
        let big = format!(
            r#"{{"version":1,"pad":"{}"}}"#,
            " ".repeat(THEME_FILE_MAX_BYTES as usize)
        );
        assert!(save_theme_file(dir.path(), "x", &big).is_err());
    }
}
