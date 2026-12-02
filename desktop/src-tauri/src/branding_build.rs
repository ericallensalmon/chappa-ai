//! A build's own branding: its display name, accent colour, logo and default
//! theme, read from a branding file the build names and embedded into the
//! binary at build time.
//!
//! Shared by `build.rs` (which embeds the result) and the unit tests. Nothing
//! here runs in the app: the logo and theme come from the build's own tree,
//! checked once when it is built, and are never read from a person's or a
//! project's folders while the app runs.
//!
//! The branding file is JSON with four optional keys, the paths relative to
//! the file's own folder and never leaving it:
//!
//! ```json
//! { "name": "Acme Terminal", "accent": "#d9480f",
//!   "logo": "logo.svg", "theme": "acme.json" }
//! ```
//!
//! A logo is a PNG or an SVG. An SVG is rebuilt from an allow-list of shape
//! elements and presentation attributes: scripts, styles, links, foreign
//! content, event handlers and every reference outside the image are left
//! out, so what is embedded can only draw shapes.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

/// Longest display name.
pub const NAME_MAX_CHARS: usize = 40;
/// Largest PNG logo.
pub const PNG_MAX_BYTES: usize = 256 * 1024;
/// Largest PNG side, in pixels.
pub const PNG_MAX_SIDE: u32 = 1024;
/// Largest SVG logo, before it is rebuilt.
pub const SVG_MAX_BYTES: usize = 64 * 1024;
/// Largest theme file (the same cap as a person's theme files).
pub const THEME_MAX_BYTES: usize = 64 * 1024;

/// What the build embeds. `None` everywhere = the app's own identity.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Branding {
    pub name: Option<String>,
    /// `#rrggbb`, lower case.
    pub accent: Option<String>,
    /// A `data:` URL of the checked image.
    pub logo: Option<String>,
    /// The default theme's file text, checked for shape; the app validates
    /// it like any theme file before applying it.
    pub theme: Option<String>,
}

/// A loaded branding file: what to embed, the files it read (the build
/// reruns when one changes) and what the SVG rebuild left out.
#[derive(Debug, Default)]
pub struct Loaded {
    pub branding: Branding,
    pub files: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

/// Read and check the branding file at `config`.
pub fn load(config: &Path) -> Result<Loaded, String> {
    let text = std::fs::read_to_string(config)
        .map_err(|e| format!("cannot read the branding file {}: {e}", config.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("the branding file is not JSON: {e}"))?;
    let obj = value
        .as_object()
        .ok_or("the branding file must be a JSON object")?;
    let base = config.parent().unwrap_or(Path::new("."));
    let mut out = Loaded {
        files: vec![config.to_path_buf()],
        ..Loaded::default()
    };
    for (key, value) in obj {
        let text = value
            .as_str()
            .ok_or_else(|| format!("branding `{key}` must be a string"))?;
        match key.as_str() {
            "name" => out.branding.name = Some(check_name(text)?),
            "accent" => out.branding.accent = Some(check_accent(text)?),
            "logo" => {
                let path = inside(base, text)?;
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("cannot read the logo {}: {e}", path.display()))?;
                out.files.push(path.clone());
                out.branding.logo = Some(logo_data_url(&path, &bytes, &mut out.warnings)?);
            }
            "theme" => {
                let path = inside(base, text)?;
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("cannot read the theme {}: {e}", path.display()))?;
                out.files.push(path);
                out.branding.theme = Some(check_theme(&bytes)?);
            }
            other => return Err(format!("unknown branding key `{other}`")),
        }
    }
    Ok(out)
}

/// `rel` under `base`: relative, and made of plain names only, so a branding
/// file can only point into its own folder.
pub fn inside(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel);
    if rel.is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!(
            "branding path `{rel}` must name a file in the branding file's folder"
        ));
    }
    Ok(base.join(path))
}

/// A display name: printable, trimmed, 1..=40 characters.
pub fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX_CHARS {
        return Err(format!(
            "branding `name` must be 1 to {NAME_MAX_CHARS} characters"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("branding `name` must not contain control characters".into());
    }
    Ok(name.to_owned())
}

/// An accent colour: `#rrggbb`.
pub fn check_accent(accent: &str) -> Result<String, String> {
    let hex = accent.strip_prefix('#').unwrap_or("");
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(format!("#{}", hex.to_ascii_lowercase()))
    } else {
        Err(format!("branding `accent` must be #rrggbb, not `{accent}`"))
    }
}

/// A theme file: within the size cap, a JSON object of format version 1.
/// Its tokens are checked by the app like any theme file.
pub fn check_theme(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > THEME_MAX_BYTES {
        return Err(format!(
            "the branding theme is larger than {} KiB",
            THEME_MAX_BYTES / 1024
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "the branding theme is not UTF-8")?;
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("the branding theme is not JSON: {e}"))?;
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(1) {
        return Err("the branding theme must be an object with \"version\": 1".into());
    }
    Ok(text.to_owned())
}

/// The logo as a `data:` URL, by its extension.
fn logo_data_url(path: &Path, bytes: &[u8], warnings: &mut Vec<String>) -> Result<String, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => {
            check_png(bytes)?;
            Ok(format!("data:image/png;base64,{}", base64(bytes)))
        }
        Some("svg") => {
            if bytes.len() > SVG_MAX_BYTES {
                return Err(format!(
                    "the logo is larger than {} KiB",
                    SVG_MAX_BYTES / 1024
                ));
            }
            let text = std::str::from_utf8(bytes).map_err(|_| "the SVG logo is not UTF-8")?;
            let clean = sanitize_svg(text, warnings)?;
            Ok(format!(
                "data:image/svg+xml;base64,{}",
                base64(clean.as_bytes())
            ))
        }
        _ => Err("the logo must be a .png or .svg file".into()),
    }
}

/// A PNG within the caps: the signature, then an IHDR whose sides are at
/// most [`PNG_MAX_SIDE`].
pub fn check_png(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > PNG_MAX_BYTES {
        return Err(format!(
            "the logo is larger than {} KiB",
            PNG_MAX_BYTES / 1024
        ));
    }
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != SIGNATURE || &bytes[12..16] != b"IHDR" {
        return Err("the logo is not a PNG image".into());
    }
    let side =
        |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let (w, h) = (side(16), side(20));
    if w == 0 || h == 0 || w > PNG_MAX_SIDE || h > PNG_MAX_SIDE {
        return Err(format!(
            "the logo is {w}x{h}; at most {PNG_MAX_SIDE}x{PNG_MAX_SIDE} is embedded"
        ));
    }
    Ok(())
}

/// Elements an embedded SVG may keep: shapes, groups and gradients.
const SVG_ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
];

/// Attributes an embedded SVG may keep: geometry and paint. No `style`, no
/// `href`, no event handlers.
const SVG_ATTRIBUTES: &[&str] = &[
    "xmlns",
    "viewBox",
    "width",
    "height",
    "version",
    "preserveAspectRatio",
    "id",
    "x",
    "y",
    "x1",
    "y1",
    "x2",
    "y2",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "fx",
    "fy",
    "d",
    "points",
    "fill",
    "fill-opacity",
    "fill-rule",
    "stroke",
    "stroke-width",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-dasharray",
    "stroke-dashoffset",
    "opacity",
    "transform",
    "offset",
    "stop-color",
    "stop-opacity",
    "gradientUnits",
    "gradientTransform",
    "spreadMethod",
    "clip-path",
    "clip-rule",
    "clipPathUnits",
];

const SVG_NS: &str = "http://www.w3.org/2000/svg";

/// Rebuild an SVG from its allowed parts. Elements outside the allow-list
/// are left out with everything inside them, attributes outside it are left
/// out, text is left out; each omission is a warning. A document type,
/// entity declaration, CDATA section or processing instruction fails the
/// build, as does markup that does not nest.
pub fn sanitize_svg(text: &str, warnings: &mut Vec<String>) -> Result<String, String> {
    let mut p = Cursor {
        s: text.trim_start_matches('\u{feff}'),
        i: 0,
    };
    let mut out = String::new();
    // Open elements: (name, kept). Inside a dropped element everything is
    // dropped.
    let mut stack: Vec<(String, bool)> = Vec::new();
    let mut roots = 0;
    while p.i < p.s.len() {
        let rest = p.rest();
        if rest.starts_with("<?xml") && out.is_empty() && stack.is_empty() {
            p.skip_past("?>")?;
        } else if rest.starts_with("<!--") {
            p.skip_past("-->")?;
        } else if rest.starts_with("<!") || rest.starts_with("<?") {
            return Err("the SVG logo has a declaration or instruction (<! or <?); only shapes are embedded".into());
        } else if rest.starts_with("</") {
            p.i += 2;
            let name = p.name()?;
            p.ws();
            p.expect('>')?;
            let (open, kept) = stack
                .pop()
                .ok_or_else(|| format!("the SVG logo closes </{name}> that is not open"))?;
            if open != name {
                return Err(format!("the SVG logo closes </{name}> inside <{open}>"));
            }
            if kept {
                let _ = write!(out, "</{name}>");
            }
        } else if rest.starts_with('<') {
            p.i += 1;
            let name = p.name()?;
            let mut attrs = Vec::new();
            let self_closing = loop {
                p.ws();
                if p.rest().starts_with("/>") {
                    p.i += 2;
                    break true;
                }
                if p.rest().starts_with('>') {
                    p.i += 1;
                    break false;
                }
                let attr = p.name()?;
                p.ws();
                p.expect('=')?;
                p.ws();
                attrs.push((attr, p.quoted()?));
            };
            if stack.is_empty() {
                roots += 1;
                if roots > 1 || name != "svg" {
                    return Err("the SVG logo must be one <svg> element".into());
                }
            }
            let parent_kept = stack.last().is_none_or(|(_, kept)| *kept);
            let kept = parent_kept && SVG_ELEMENTS.contains(&name.as_str());
            if parent_kept && !kept {
                warnings.push(format!("SVG logo: <{name}> left out"));
            }
            if kept {
                let _ = write!(out, "<{name}");
                let mut has_ns = false;
                for (attr, value) in &attrs {
                    match keep_attribute(attr, value) {
                        Ok(()) => {
                            has_ns |= attr == "xmlns";
                            let _ = write!(out, " {attr}=\"{}\"", escape(value));
                        }
                        Err(why) => {
                            warnings.push(format!("SVG logo: {attr} on <{name}> left out ({why})"))
                        }
                    }
                }
                if stack.is_empty() && !has_ns {
                    let _ = write!(out, " xmlns=\"{SVG_NS}\"");
                }
                out.push_str(if self_closing { "/>" } else { ">" });
            }
            if !self_closing {
                stack.push((name, kept));
            }
        } else {
            // Text: whitespace between elements, or a title; never kept.
            let end = rest.find('<').unwrap_or(rest.len());
            if !rest[..end].trim().is_empty() && stack.last().is_none_or(|(_, kept)| *kept) {
                warnings.push("SVG logo: text left out".into());
            }
            p.i += end;
        }
    }
    if let Some((open, _)) = stack.last() {
        return Err(format!("the SVG logo ends inside <{open}>"));
    }
    if roots == 0 {
        return Err("the SVG logo has no <svg> element".into());
    }
    Ok(out)
}

/// Whether an allowed-looking attribute keeps its value: a known name, and
/// a value that references nothing outside the image.
fn keep_attribute(name: &str, value: &str) -> Result<(), &'static str> {
    if !SVG_ATTRIBUTES.contains(&name) {
        return Err("not a shape attribute");
    }
    if name == "xmlns" {
        return if value == SVG_NS {
            Ok(())
        } else {
            Err("not the SVG namespace")
        };
    }
    let lower = value.to_ascii_lowercase();
    if lower.contains("url(") {
        // Only a reference to a gradient or clip path in this image.
        let local = lower
            .strip_prefix("url(#")
            .and_then(|r| r.strip_suffix(')'))
            .is_some_and(|id| {
                !id.is_empty()
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            });
        return if local {
            Ok(())
        } else {
            Err("refers outside the image")
        };
    }
    if lower.contains("javascript:") || lower.contains("data:") || lower.contains("expression") {
        return Err("not a plain value");
    }
    Ok(())
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

struct Cursor<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Cursor<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn ws(&mut self) {
        let rest = self.rest();
        self.i += rest.len() - rest.trim_start().len();
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        if self.rest().starts_with(c) {
            self.i += c.len_utf8();
            Ok(())
        } else {
            Err(format!("the SVG logo is not well formed (expected `{c}`)"))
        }
    }

    fn skip_past(&mut self, end: &str) -> Result<(), String> {
        let at = self
            .rest()
            .find(end)
            .ok_or("the SVG logo is not well formed (unterminated)")?;
        self.i += at + end.len();
        Ok(())
    }

    fn name(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')))
            .unwrap_or(rest.len());
        if len == 0 {
            return Err("the SVG logo is not well formed (expected a name)".into());
        }
        self.i += len;
        Ok(rest[..len].to_owned())
    }

    /// A quoted attribute value with its character references decoded.
    fn quoted(&mut self) -> Result<String, String> {
        let quote = self
            .rest()
            .chars()
            .next()
            .filter(|c| *c == '"' || *c == '\'')
            .ok_or("the SVG logo is not well formed (unquoted attribute)")?;
        self.i += 1;
        let end = self
            .rest()
            .find(quote)
            .ok_or("the SVG logo is not well formed (unterminated attribute)")?;
        let raw = &self.rest()[..end];
        self.i += end + 1;
        if raw.contains('<') {
            return Err("the SVG logo is not well formed (`<` in an attribute)".into());
        }
        decode_entities(raw)
    }
}

fn decode_entities(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let end = tail
            .find(';')
            .ok_or("the SVG logo has an unterminated character reference")?;
        let name = &tail[..end];
        let c = match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) =
                    name.strip_prefix("#x").or_else(|| name.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = name.strip_prefix('#') {
                    dec.parse().ok()
                } else {
                    None
                };
                code.and_then(char::from_u32)
                    .ok_or_else(|| format!("the SVG logo uses an unknown entity &{name};"))?
            }
        };
        out.push(c);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Standard base64 with padding.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = ((chunk[0] as u32) << 16)
            | ((*chunk.get(1).unwrap_or(&0) as u32) << 8)
            | (*chunk.get(2).unwrap_or(&0) as u32);
        for k in 0..4 {
            if k <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * k)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The Rust source the app includes: one constant per field.
pub fn render(b: &Branding) -> String {
    let opt = |v: &Option<String>| match v {
        Some(s) => format!("Some({s:?})"),
        None => "None".to_owned(),
    };
    format!(
        "/// The build's display name; `None` = the app's own.\n\
         pub const NAME: Option<&str> = {};\n\
         /// The build's accent colour (`#rrggbb`).\n\
         pub const ACCENT: Option<&str> = {};\n\
         /// The build's logo as a `data:` URL.\n\
         pub const LOGO: Option<&str> = {};\n\
         /// The build's default theme file.\n\
         pub const THEME: Option<&str> = {};\n",
        opt(&b.name),
        opt(&b.accent),
        opt(&b.logo),
        opt(&b.theme),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(svg: &str) -> (String, Vec<String>) {
        let mut warnings = Vec::new();
        let out = sanitize_svg(svg, &mut warnings).unwrap();
        (out, warnings)
    }

    #[test]
    fn an_svg_logo_keeps_only_shapes_and_paint() {
        let (out, warnings) = clean(concat!(
            "<?xml version=\"1.0\"?>\n<!-- a comment -->\n",
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\" onload=\"alert(1)\">",
            "<script>alert(1)</script>",
            "<style>rect{fill:url(https://x/y)}</style>",
            "<defs><linearGradient id=\"g\"><stop offset=\"0\" stop-color=\"#fff\"/></linearGradient></defs>",
            "<a href=\"https://example.com\"><rect width=\"1\" height=\"1\"/></a>",
            "<foreignObject><div>hi</div></foreignObject>",
            "<image href=\"https://example.com/x.png\"/>",
            "<use href=\"#g\"/>",
            "<rect width=\"10\" height=\"10\" fill=\"url(#g)\" style=\"fill:red\" stroke=\"url(https://x)\"/>",
            "<path d=\"M0 0L10 10\" fill=\"javascript:alert(1)\" xlink:href=\"#g\"/>",
            "<title>Logo</title>",
            "</svg>"
        ));
        assert_eq!(
            out,
            concat!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\">",
                "<defs><linearGradient id=\"g\"><stop offset=\"0\" stop-color=\"#fff\"/></linearGradient></defs>",
                "<rect width=\"10\" height=\"10\" fill=\"url(#g)\"/>",
                "<path d=\"M0 0L10 10\"/>",
                "</svg>"
            )
        );
        for left_out in [
            "onload",
            "<script>",
            "<style>",
            "<a>",
            "<foreignObject>",
            "<image>",
            "<use>",
            "style on",
            "stroke on",
            "fill on <path>",
            "xlink:href",
        ] {
            assert!(
                warnings.iter().any(|w| w.contains(left_out)),
                "{left_out}: {warnings:?}"
            );
        }
    }

    #[test]
    fn an_svg_logo_gets_the_namespace_and_escaped_values() {
        let (out, _) =
            clean("<svg viewBox='0 0 1 1'><rect id='a&amp;&quot;b' width='1' height='1'/></svg>");
        assert_eq!(
            out,
            "<svg viewBox=\"0 0 1 1\" xmlns=\"http://www.w3.org/2000/svg\"><rect id=\"a&amp;&quot;b\" width=\"1\" height=\"1\"/></svg>"
        );
    }

    #[test]
    fn an_svg_logo_with_declarations_or_bad_nesting_fails_the_build() {
        for bad in [
            "<!DOCTYPE svg [<!ENTITY x \"y\">]><svg/>",
            "<svg><![CDATA[x]]></svg>",
            "<svg><?php x ?></svg>",
            "<svg><g></svg>",
            "<svg></g>",
            "<svg><rect width=1/></svg>",
            "<svg><rect id=\"&bogus;\"/></svg>",
            "<html><svg/></html>",
            "<svg/><svg/>",
            "",
        ] {
            assert!(sanitize_svg(bad, &mut Vec::new()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_png_logo_must_be_a_png_within_the_caps() {
        let png = |w: u32, h: u32| {
            let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
            b.extend_from_slice(&w.to_be_bytes());
            b.extend_from_slice(&h.to_be_bytes());
            b.extend_from_slice(&[8, 6, 0, 0, 0]);
            b
        };
        assert!(check_png(&png(64, 64)).is_ok());
        assert!(check_png(&png(PNG_MAX_SIDE, 1)).is_ok());
        assert!(check_png(&png(PNG_MAX_SIDE + 1, 1)).is_err());
        assert!(check_png(&png(0, 5)).is_err());
        assert!(check_png(b"GIF89a....................").is_err());
        let mut big = png(1, 1);
        big.resize(PNG_MAX_BYTES + 1, 0);
        assert!(check_png(&big).is_err());
    }

    #[test]
    fn branding_paths_stay_in_the_branding_folder() {
        let base = Path::new("brand");
        assert_eq!(inside(base, "logo.svg").unwrap(), base.join("logo.svg"));
        assert_eq!(
            inside(base, "art/logo.svg").unwrap(),
            base.join("art/logo.svg")
        );
        for bad in [
            "",
            "../logo.svg",
            "art/../../x",
            "/etc/passwd",
            "./logo.svg",
        ] {
            assert!(inside(base, bad).is_err(), "{bad}");
        }
        #[cfg(windows)]
        assert!(inside(base, "C:\\x\\logo.svg").is_err());
    }

    #[test]
    fn names_accents_and_themes_are_checked() {
        assert_eq!(check_name("  Acme Terminal ").unwrap(), "Acme Terminal");
        assert!(check_name("").is_err());
        assert!(check_name(&"x".repeat(NAME_MAX_CHARS + 1)).is_err());
        assert!(check_name("a\u{7}b").is_err());
        assert_eq!(check_accent("#D9480F").unwrap(), "#d9480f");
        for bad in ["d9480f", "#d948", "#d9480g", "red", "#d9480f;"] {
            assert!(check_accent(bad).is_err(), "{bad}");
        }
        assert!(check_theme(br#"{"version":1,"name":"x","base":"dark"}"#).is_ok());
        assert!(check_theme(br#"{"version":2}"#).is_err());
        assert!(check_theme(b"[1]").is_err());
        assert!(check_theme(&vec![b' '; THEME_MAX_BYTES + 1]).is_err());
    }

    #[test]
    fn a_branding_file_loads_into_the_embedded_constants() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("branding.json"),
            r##"{"name":"Acme","accent":"#D9480F","logo":"logo.svg","theme":"acme.json"}"##,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("logo.svg"),
            "<svg><circle r=\"1\"/><script>x</script></svg>",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("acme.json"),
            r#"{"version":1,"name":"Acme","base":"light"}"#,
        )
        .unwrap();
        let loaded = load(&dir.path().join("branding.json")).unwrap();
        let b = &loaded.branding;
        assert_eq!(b.name.as_deref(), Some("Acme"));
        assert_eq!(b.accent.as_deref(), Some("#d9480f"));
        assert_eq!(
            b.logo.as_deref(),
            Some(
                format!(
                    "data:image/svg+xml;base64,{}",
                    base64(br#"<svg xmlns="http://www.w3.org/2000/svg"><circle r="1"/></svg>"#)
                )
                .as_str()
            )
        );
        assert!(b.theme.as_deref().unwrap().contains("\"Acme\""));
        assert_eq!(loaded.files.len(), 3);
        assert!(loaded.warnings.iter().any(|w| w.contains("<script>")));
        let src = render(b);
        assert!(src.contains("pub const NAME: Option<&str> = Some(\"Acme\");"));
        assert!(src.contains("pub const THEME: Option<&str> = Some("));
        assert!(render(&Branding::default()).contains("pub const LOGO: Option<&str> = None;"));

        std::fs::write(
            dir.path().join("branding.json"),
            r#"{"name":"Acme","logo":"../x.png"}"#,
        )
        .unwrap();
        assert!(load(&dir.path().join("branding.json")).is_err());
        std::fs::write(dir.path().join("branding.json"), r#"{"title":"Acme"}"#).unwrap();
        assert!(load(&dir.path().join("branding.json")).is_err());
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe]), "//4=");
    }
}
