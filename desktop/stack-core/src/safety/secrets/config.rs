//! Which gitleaks config a scan uses, how the configs are layered, and the
//! rules a project's (or workspace file's) own config must pass.
//!
//! A project may name a gitleaks config of its own in `chappa.yml`, and so
//! may the shared workspace file:
//!
//! ```yaml
//! secretScan:
//!   config: tools/gitleaks.toml   # relative to the file's folder
//! ```
//!
//! That config is in the tree it helps scan, so anyone who can edit the
//! tree can edit what the scan looks for. It is therefore treated like a
//! command: its content hash is part of the file's trust, the trust prompt
//! shows it (allowlisted `paths` called out as files the scan skips
//! entirely), and a scan uses it only while it is exactly the trusted
//! content. Every scan re-reads the file and checks its hash, then hands
//! gitleaks the bytes it checked (composed into the scan's scratch folder),
//! never the path, so a file changed between the check and the scan is
//! never read. Below, "the project config" is whichever file's config the
//! scan was handed: a project's for the project's own runner and its
//! pre-agent scans, the workspace file's for the stack runner the workspace
//! file starts (and so for the worktrees of that stack).
//!
//! **Precedence** ([`choose`]): the project config is used while trusted
//! and valid; otherwise it is left out and [`Chosen::review`] says why, and
//! the gates show it as a banner asking the person to review it. Whatever
//! is chosen is layered on the same base, so leaving a project config out
//! can only report more, never fewer, findings.
//!
//! **Layering** ([`compose`]): every scan runs one generated config that
//! holds, from the bottom up,
//!
//! 1. gitleaks' default rules (`[extend] useDefault = true`, always);
//! 2. the app's own rules ([`super::gitleaks::DEFAULT_CONFIG`]: credentials
//!    written inline in commands), always;
//! 3. the config Settings ▸ Security names, with any file it extends;
//! 4. the project config.
//!
//! Each layer adds to those below it and never replaces them: its rules are
//! added (one with the id of a rule below is merged into that rule the way
//! gitleaks merges an extended config: its fields win, its allowlists are
//! added), its allowlists are applied on top of everything, and its
//! `[extend] disabledRules` switch off rules of the layers below (shown in
//! the trust prompt for a project config). A Settings config that drops
//! gitleaks' defaults (`useDefault = false`) does not drop them here.
//! The layers are merged into one file rather than chained with
//! `[extend] path`, because gitleaks follows at most two levels of
//! `[extend] path` and silently drops the rest (measured with 8.30: a
//! third level's defaults were not loaded).
//!
//! **Rules** ([`check`]) for a project config, applied when the file is
//! loaded and before trust is offered, and again before every scan: it must
//! keep gitleaks' defaults (`[extend] useDefault = true`), and
//! `[extend] path` is refused, because it would pull in a second file the
//! trust hash does not cover. The file is parsed as TOML; a file that fails
//! a rule is shown as an error and never used. A Settings config is the
//! person's own file, outside every project: it may extend another file
//! (read relative to it, at most two files deep, as gitleaks would).

use std::fs;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

/// The largest project config read.
pub const MAX_CONFIG_BYTES: u64 = 256 * 1024;

/// sha256 of the exact bytes, lowercase hex: what the trust covers and what
/// the stack runner is handed to check against.
pub fn content_hash(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// What a valid config says that the trust prompt calls out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigFacts {
    /// Allowlisted `paths` patterns: files these match are skipped
    /// entirely (by every rule for a top-level allowlist, by one rule for a
    /// rule's own), as `(rule id or None, pattern)`.
    pub skipped_paths: Vec<(Option<String>, String)>,
    /// `[extend] disabledRules`: rules of the configs below it (gitleaks'
    /// defaults, the app's own) this file switches off.
    pub disabled_rules: Vec<String>,
}

impl ConfigFacts {
    /// The prompt's lines: the rules it turns off, then one line per
    /// skipped-paths pattern.
    pub fn prompt_lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !self.disabled_rules.is_empty() {
            out.push(format!(
                "turns off these rules: {}",
                self.disabled_rules.join(", ")
            ));
        }
        out.extend(self.skipped_paths.iter().map(|(rule, p)| match rule {
            None => format!("skips these files entirely: {p}"),
            Some(r) => format!("skips these files entirely for rule `{r}`: {p}"),
        }));
        out
    }
}

/// Check a config's text against the rules (see the module docs).
pub fn check(text: &str) -> Result<ConfigFacts, String> {
    let table: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| format!("it is not valid TOML: {}", e.message()))?;
    let extend = match table.get("extend") {
        Some(toml::Value::Table(t)) => t,
        Some(_) => return Err("`extend` must be a table (`[extend]`)".into()),
        None => {
            return Err(
                "it must keep gitleaks' default rules: add `[extend]` with `useDefault = true`"
                    .into(),
            )
        }
    };
    if extend.contains_key("path") {
        return Err("`[extend] path` is refused: it would pull in another file, which the project's trust does not cover".into());
    }
    if let Some(key) = extend
        .keys()
        .find(|k| !matches!(k.as_str(), "useDefault" | "disabledRules"))
    {
        return Err(format!(
            "`[extend] {key}` is not allowed (only `useDefault` and `disabledRules`)"
        ));
    }
    if extend.get("useDefault") != Some(&toml::Value::Boolean(true)) {
        return Err("it must keep gitleaks' default rules: `[extend] useDefault = true`".into());
    }
    let mut facts = ConfigFacts::default();
    match extend.get("disabledRules") {
        None => {}
        Some(toml::Value::Array(ids)) => {
            for id in ids {
                match id.as_str() {
                    Some(s) => facts.disabled_rules.push(s.to_owned()),
                    None => return Err("`[extend] disabledRules` must list rule ids".into()),
                }
            }
        }
        Some(_) => return Err("`[extend] disabledRules` must list rule ids".into()),
    }
    collect_paths(&table, None, &mut facts);
    if let Some(toml::Value::Array(rules)) = table.get("rules") {
        for rule in rules {
            if let toml::Value::Table(r) = rule {
                let id = r
                    .get("id")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                collect_paths(r, Some(&id), &mut facts);
            }
        }
    }
    Ok(facts)
}

/// The `paths` of `allowlist` and of each `allowlists` entry of `t`.
fn collect_paths(t: &toml::Table, rule: Option<&str>, facts: &mut ConfigFacts) {
    let mut lists: Vec<&toml::Table> = Vec::new();
    if let Some(toml::Value::Table(a)) = t.get("allowlist") {
        lists.push(a);
    }
    if let Some(toml::Value::Array(all)) = t.get("allowlists") {
        lists.extend(all.iter().filter_map(toml::Value::as_table));
    }
    for list in lists {
        if let Some(toml::Value::Array(paths)) = list.get("paths") {
            for p in paths {
                let shown = p
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| p.to_string());
                facts.skipped_paths.push((rule.map(str::to_owned), shown));
            }
        }
    }
}

/// Why `rel` (as written in `chappa.yml`) is not a usable path to the
/// project's config: it must be relative to the project folder and stay
/// inside it. Both separators count on every OS, as `chappa.yml` is shared
/// between machines.
pub fn path_problem(rel: &str) -> Option<String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Some("the path is empty".into());
    }
    let unified = rel.replace('\\', "/");
    let drive = unified.len() >= 2 && unified.as_bytes()[1] == b':';
    if unified.starts_with('/') || drive || Path::new(rel).is_absolute() {
        return Some(format!(
            "`{rel}` is absolute; name the file relative to the project folder"
        ));
    }
    if unified.split('/').any(|part| part == "..") {
        return Some(format!(
            "`{rel}` leaves the project folder (`..` is not allowed)"
        ));
    }
    None
}

/// `rel` resolved inside `root`: checked by [`path_problem`], then, where the
/// file exists, its real location must still be inside the project (a link
/// out of it is refused).
pub fn resolve_in_project(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if let Some(p) = path_problem(rel) {
        return Err(p);
    }
    let mut path = root.to_path_buf();
    for part in rel.trim().split(['/', '\\']) {
        if !part.is_empty() && part != "." {
            path.push(part);
        }
    }
    if let (Ok(real), Ok(real_root)) = (fs::canonicalize(&path), fs::canonicalize(root)) {
        if !real.starts_with(&real_root) {
            return Err(format!("`{}` leads out of the project folder", rel.trim()));
        }
    }
    Ok(path)
}

/// Whether `path` lies inside `folder` (both made absolute; resolved where
/// they exist, so a link or a `..` cannot hide it).
pub fn is_inside(path: &Path, folder: &Path) -> bool {
    let (p, f) = (resolved(path), resolved(folder));
    let lower = |p: &Path| {
        if cfg!(windows) {
            PathBuf::from(p.to_string_lossy().to_lowercase())
        } else {
            p.to_path_buf()
        }
    };
    lower(&p).starts_with(lower(&f))
}

/// `p` made absolute with `.`/`..` folded, its longest existing part
/// resolved (links followed), and the Windows `\\?\` prefix dropped, so
/// two spellings of one place compare equal whether or not it exists.
fn resolved(p: &Path) -> PathBuf {
    let abs = lexical(&std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()));
    let mut existing = abs.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                existing = parent.to_path_buf();
            }
            _ => break,
        }
    }
    let mut out = fs::canonicalize(&existing).unwrap_or(existing);
    let s = out.to_string_lossy().into_owned();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        out = PathBuf::from(format!(r"\\{rest}"));
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        out = PathBuf::from(rest);
    }
    for part in tail.iter().rev() {
        out.push(part);
    }
    out
}

fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Read a config file: its text, its hash and what [`check`] says about it.
/// The text is `Err` only when the file cannot be read at all.
pub fn read(path: &Path) -> Result<(String, String, Result<ConfigFacts, String>), String> {
    let meta = fs::metadata(path).map_err(|e| format!("it cannot be read: {e}"))?;
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(format!("it is larger than {} KiB", MAX_CONFIG_BYTES / 1024));
    }
    let bytes = fs::read(path).map_err(|e| format!("it cannot be read: {e}"))?;
    let hash = content_hash(&bytes);
    let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_string())?;
    let facts = check(&text);
    Ok((text, hash, facts))
}

/// The project's config as the gates know it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProjectScanConfig {
    /// The project names none.
    #[default]
    None,
    /// Named and trusted with this content hash.
    Trusted { path: PathBuf, hash: String },
    /// Named but not trusted (or not valid): never used. `reason` says why.
    NotUsed { path: PathBuf, reason: String },
}

/// The value of the trusted-hash argument that says nothing is trusted.
pub const UNTRUSTED: &str = "none";

impl ProjectScanConfig {
    /// From what the app hands the stack runner: the config's path and its
    /// trusted hash (a 64-hex hash, or [`UNTRUSTED`]). A path without a
    /// hash is not trusted; a hash without a path is a mistake.
    pub fn from_args(path: Option<PathBuf>, hash: Option<&str>) -> Result<Self, String> {
        match (path, hash.map(str::trim)) {
            (None, None) => Ok(ProjectScanConfig::None),
            (None, Some(_)) => Err("a project config hash needs the config's path".into()),
            (Some(path), Some(h)) if h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => {
                Ok(ProjectScanConfig::Trusted {
                    path,
                    hash: h.to_ascii_lowercase(),
                })
            }
            (Some(path), None) | (Some(path), Some(UNTRUSTED)) => {
                let reason = untrusted_reason(&path);
                Ok(ProjectScanConfig::NotUsed { path, reason })
            }
            (Some(_), Some(other)) => Err(format!(
                "the project config hash must be 64 hex characters or `{UNTRUSTED}`, not `{other}`"
            )),
        }
    }

    /// The trusted-hash argument for this config ([`UNTRUSTED`] unless
    /// trusted); `None` when the project names no config.
    pub fn args(&self) -> Option<(&Path, &str)> {
        match self {
            ProjectScanConfig::None => None,
            ProjectScanConfig::Trusted { path, hash } => Some((path, hash)),
            ProjectScanConfig::NotUsed { path, .. } => Some((path, UNTRUSTED)),
        }
    }
}

/// Why a config nobody trusted is not used: what [`check`] says when it
/// fails a rule, else that it is not trusted.
pub fn untrusted_reason(path: &Path) -> String {
    match read(path) {
        Err(e) => format!("is not used: {e}"),
        Ok((_, _, Err(e))) => format!("is not used: {e}"),
        Ok(_) => "is not trusted (it is new, or it changed since it was trusted)".into(),
    }
}

/// Where the config a scan uses came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigSource {
    Project,
    Settings,
    Default,
}

/// The config one scan uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub source: ConfigSource,
    /// The project config's checked text ([`ConfigSource::Project`]).
    pub text: Option<String>,
    /// The Settings config's path ([`ConfigSource::Settings`]), or the base a
    /// project config is layered on ([`ConfigSource::Project`]; `None`: the
    /// app's own).
    pub path: Option<PathBuf>,
    /// Why the project's own config is not used, for the review banner.
    pub review: Option<String>,
}

impl Chosen {
    /// Point `scanner` at this config.
    pub fn apply(&self, scanner: &mut super::GitleaksScanner) {
        scanner.config_text = self.text.clone();
        scanner.config = self.path.clone();
    }
}

/// The config a scan uses now (see the module docs for the order). A
/// trusted project config is read and its hash checked here, so call this
/// before every scan and use the text it returns.
pub fn choose(project: &ProjectScanConfig, settings: Option<&Path>) -> Chosen {
    let fallback = |review: Option<String>| match settings {
        Some(p) => Chosen {
            source: ConfigSource::Settings,
            text: None,
            path: Some(p.to_path_buf()),
            review,
        },
        None => Chosen {
            source: ConfigSource::Default,
            text: None,
            path: None,
            review,
        },
    };
    let uses = if settings.is_some() {
        "the built-in rules and the Settings ▸ Security config"
    } else {
        "the built-in rules"
    };
    let review = |path: &Path, why: &str| {
        format!(
            "The secret-scan config named in chappa.yml ({}) {why}, so scans use {uses} without it (which can only find more). Review it in the trust prompt of the file that names it: the project's, or the workspace file's in Settings ▸ Workspace.",
            path.display()
        )
    };
    match project {
        ProjectScanConfig::None => fallback(None),
        ProjectScanConfig::NotUsed { path, reason } => fallback(Some(review(path, reason))),
        ProjectScanConfig::Trusted { path, hash } => match read(path) {
            Err(e) => fallback(Some(review(path, &format!("is not used: {e}")))),
            Ok((_, now, _)) if &now != hash => {
                fallback(Some(review(path, "changed since it was trusted")))
            }
            Ok((_, _, Err(e))) => fallback(Some(review(path, &format!("is not used: {e}")))),
            Ok((text, _, Ok(_))) => Chosen {
                source: ConfigSource::Project,
                text: Some(text),
                // The Settings config it is layered above (see `compose`).
                path: settings.map(Path::to_path_buf),
                review: None,
            },
        },
    }
}

/// How many files a Settings config may span: itself and what it extends,
/// two levels deep, as far as gitleaks itself would follow.
const SETTINGS_DEPTH: usize = 3;

/// The files a Settings ▸ Security config is made of, bottom first: the
/// file and, through `[extend] path` (read relative to the file that names
/// it), what it extends. Each is read whole and parsed; a file that cannot
/// be read or parsed, or a chain deeper than gitleaks follows, is an error
/// (the scan then fails rather than run without the person's rules).
pub fn settings_files(path: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let mut chain: Vec<(PathBuf, String)> = Vec::new();
    let mut next = Some(path.to_path_buf());
    while let Some(p) = next.take() {
        if chain.len() == SETTINGS_DEPTH {
            return Err(format!(
                "{} extends files more than two levels deep, which gitleaks does not follow",
                path.display()
            ));
        }
        let (text, _, _) = read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
            format!("{}: it is not valid TOML: {}", p.display(), e.message())
        })?;
        if let Some(toml::Value::Table(extend)) = table.get("extend") {
            if let Some(rel) = extend.get("path") {
                let rel = rel
                    .as_str()
                    .ok_or_else(|| format!("{}: `[extend] path` must be text", p.display()))?;
                let base = p.parent().unwrap_or(Path::new("."));
                next = Some(base.join(rel));
            }
        }
        chain.push((p, text));
    }
    chain.reverse();
    Ok(chain)
}

/// One config's part of a composed config (see [`compose`]).
#[derive(Default)]
struct Layer {
    rules: Vec<toml::Table>,
    allowlists: Vec<toml::Value>,
    disabled: Vec<String>,
}

/// The rules, allowlists and turned-off rules of one config's text. The
/// older single `[allowlist]` (top level or a rule's) becomes one entry of
/// `allowlists`: gitleaks refuses a config that has both forms.
fn layer_of(text: &str, what: &str) -> Result<Layer, String> {
    let bad = |e: String| format!("{what}: {e}");
    let mut table: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| bad(format!("it is not valid TOML: {}", e.message())))?;
    let mut layer = Layer::default();
    if let Some(toml::Value::Table(extend)) = table.get("extend") {
        match extend.get("disabledRules") {
            None => {}
            Some(toml::Value::Array(ids)) => {
                for id in ids {
                    let id = id
                        .as_str()
                        .ok_or_else(|| bad("`[extend] disabledRules` must list rule ids".into()))?;
                    layer.disabled.push(id.to_owned());
                }
            }
            Some(_) => return Err(bad("`[extend] disabledRules` must list rule ids".into())),
        }
    }
    layer.allowlists = allowlists_of(&mut table).map_err(bad)?;
    match table.remove("rules") {
        None => {}
        Some(toml::Value::Array(rules)) => {
            for rule in rules {
                let toml::Value::Table(mut rule) = rule else {
                    return Err(bad("every `[[rules]]` entry must be a table".into()));
                };
                if !rule.get("id").is_some_and(toml::Value::is_str) {
                    return Err(bad("every rule needs an `id`".into()));
                }
                let lists = allowlists_of(&mut rule).map_err(bad)?;
                if !lists.is_empty() {
                    rule.insert("allowlists".into(), toml::Value::Array(lists));
                }
                layer.rules.push(rule);
            }
        }
        Some(_) => return Err(bad("`rules` must be a list of tables (`[[rules]]`)".into())),
    }
    Ok(layer)
}

/// `allowlist` and `allowlists` taken out of `t`, as one list.
fn allowlists_of(t: &mut toml::Table) -> Result<Vec<toml::Value>, String> {
    let mut out = Vec::new();
    match t.remove("allowlist") {
        None => {}
        Some(v @ toml::Value::Table(_)) => out.push(v),
        Some(_) => return Err("`allowlist` must be a table".into()),
    }
    match t.remove("allowlists") {
        None => {}
        Some(toml::Value::Array(all)) if all.iter().all(toml::Value::is_table) => out.extend(all),
        Some(_) => return Err("`allowlists` must be a list of tables (`[[allowlists]]`)".into()),
    }
    Ok(out)
}

fn rule_id(rule: &toml::Table) -> &str {
    rule.get("id").and_then(toml::Value::as_str).unwrap_or("")
}

/// The one config a scan runs (see the module docs): gitleaks' defaults, the
/// app's own rules ([`super::gitleaks::DEFAULT_CONFIG`]), then the Settings
/// config's files ([`settings_files`], bottom first) and the checked text of
/// the project config, each layered on what is below it.
pub fn compose(
    settings: &[(PathBuf, String)],
    project_text: Option<&str>,
) -> Result<String, String> {
    let mut layers = vec![layer_of(
        super::gitleaks::DEFAULT_CONFIG,
        "the app's own rules",
    )?];
    for (path, text) in settings {
        layers.push(layer_of(
            text,
            &format!("the Settings ▸ Security config {}", path.display()),
        )?);
    }
    if let Some(text) = project_text {
        layers.push(layer_of(text, "the config named in chappa.yml")?);
    }
    let mut rules: Vec<toml::Table> = Vec::new();
    let mut allowlists: Vec<toml::Value> = Vec::new();
    let mut disabled: Vec<String> = Vec::new();
    for layer in layers {
        // A layer turns off rules of the layers below it, never its own (as
        // gitleaks' `disabledRules` does).
        rules.retain(|r| !layer.disabled.iter().any(|d| d == rule_id(r)));
        for d in layer.disabled {
            if !disabled.contains(&d) {
                disabled.push(d);
            }
        }
        for rule in layer.rules {
            match rules.iter_mut().find(|r| rule_id(r) == rule_id(&rule)) {
                Some(below) => merge_rule(below, rule),
                None => rules.push(rule),
            }
        }
        allowlists.extend(layer.allowlists);
    }
    let mut extend = toml::Table::new();
    extend.insert("useDefault".into(), toml::Value::Boolean(true));
    if !disabled.is_empty() {
        extend.insert(
            "disabledRules".into(),
            toml::Value::Array(disabled.into_iter().map(toml::Value::String).collect()),
        );
    }
    let mut out = toml::Table::new();
    out.insert("title".into(), toml::Value::String("chappa layered".into()));
    out.insert("extend".into(), toml::Value::Table(extend));
    if !rules.is_empty() {
        out.insert(
            "rules".into(),
            toml::Value::Array(rules.into_iter().map(toml::Value::Table).collect()),
        );
    }
    if !allowlists.is_empty() {
        out.insert("allowlists".into(), toml::Value::Array(allowlists));
    }
    toml::to_string(&out).map_err(|e| e.to_string())
}

/// `over` merged into the same-id rule `below`, as gitleaks merges a rule of
/// an extending config into the one it extends: the fields `over` sets win,
/// and its allowlists are added to those `below` has.
fn merge_rule(below: &mut toml::Table, over: toml::Table) {
    for (key, value) in over {
        match (key.as_str(), value) {
            ("allowlists", toml::Value::Array(more)) => {
                match below
                    .entry("allowlists")
                    .or_insert_with(|| toml::Value::Array(Vec::new()))
                {
                    toml::Value::Array(have) => have.extend(more),
                    other => *other = toml::Value::Array(more),
                }
            }
            (_, value) => {
                below.insert(key, value);
            }
        }
    }
}

/// Why a Settings ▸ Security config path cannot be used: it lies inside one
/// of the open project folders `roots`. Such a file is part of a tree it
/// would configure the scan of; a project's own config goes through
/// `chappa.yml`, where it is trusted like a command.
pub fn settings_path_refusal<'a>(
    path: &Path,
    roots: impl IntoIterator<Item = &'a Path>,
) -> Option<String> {
    let root = roots.into_iter().find(|r| is_inside(path, r))?;
    Some(format!(
        "the gitleaks config {} is inside the project folder {}; use the project's own config through chappa.yml (`secretScan: {{ config: <path> }}`), which is trusted like a command",
        path.display(),
        root.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "title = \"project\"\n[extend]\nuseDefault = true\n\n[allowlist]\npaths = ['''fixtures/.*''']\nregexes = ['''^example$''']\n\n[[rules]]\nid = \"house\"\nregex = '''HOUSE-[0-9]{6}'''\n[[rules.allowlists]]\npaths = ['''docs/''']\n";

    #[test]
    fn a_config_must_keep_the_defaults_and_may_not_pull_in_another_file() {
        let facts = check(GOOD).unwrap();
        assert_eq!(
            facts.prompt_lines(),
            [
                "skips these files entirely: fixtures/.*",
                "skips these files entirely for rule `house`: docs/",
            ]
        );
        for (text, says) in [
            ("[allowlist]\npaths = ['''.*''']\n", "useDefault = true"),
            ("[extend]\nuseDefault = false\n", "useDefault = true"),
            ("[extend]\nuseDefault = \"true\"\n", "useDefault = true"),
            (
                "[extend]\nuseDefault = true\npath = \"other.toml\"\n",
                "`[extend] path` is refused",
            ),
            (
                "[extend]\npath = \"other.toml\"\n",
                "`[extend] path` is refused",
            ),
            (
                "[extend]\nuseDefault = true\nurl = \"x\"\n",
                "is not allowed",
            ),
            ("extend = 1\n", "must be a table"),
            ("[extend\nuseDefault = true\n", "not valid TOML"),
        ] {
            let err = check(text).unwrap_err();
            assert!(err.contains(says), "{text:?}: {err}");
        }
        // A string search would be fooled by a comment or a string value.
        let commented = "# [extend]\n# useDefault = true\ntitle = \"useDefault = true\"\n";
        assert!(check(commented).is_err());
    }

    #[test]
    fn turned_off_rules_are_listed_and_the_composed_config_turns_them_off_below() {
        let text = "[extend]\nuseDefault = true\ndisabledRules = [\"generic-api-key\", \"inline-url-password\"]\n\n[allowlist]\npaths = ['''^samples/''']\n";
        let facts = check(text).unwrap();
        assert_eq!(
            facts.prompt_lines(),
            [
                "turns off these rules: generic-api-key, inline-url-password",
                "skips these files entirely: ^samples/",
            ]
        );
        assert!(check("[extend]\nuseDefault = true\ndisabledRules = \"x\"\n").is_err());
        let out = composed(&[], Some(text));
        let extend = out["extend"].as_table().unwrap();
        assert_eq!(extend["useDefault"].as_bool(), Some(true));
        assert!(!extend.contains_key("path"), "one file, no chain");
        assert_eq!(
            extend["disabledRules"].as_array().unwrap().len(),
            2,
            "gitleaks' own rules are turned off by gitleaks"
        );
        let ids = rule_ids(&out);
        assert!(
            !ids.contains(&"inline-url-password".to_owned()),
            "an app rule is turned off here: {ids:?}"
        );
        assert!(ids.contains(&"inline-credential-assignment".to_owned()));
        assert_eq!(
            out["allowlists"][0]["paths"][0].as_str(),
            Some("^samples/"),
            "the older single allowlist becomes one entry of the list"
        );
        assert!(!out.contains_key("allowlist"));
    }

    fn composed(settings: &[(PathBuf, String)], project: Option<&str>) -> toml::Table {
        compose(settings, project).unwrap().parse().unwrap()
    }

    fn rule_ids(t: &toml::Table) -> Vec<String> {
        t.get("rules")
            .and_then(toml::Value::as_array)
            .map(|rules| {
                rules
                    .iter()
                    .map(|r| r["id"].as_str().unwrap().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The app's rules are never replaced: a Settings config (and a project
    /// config above it) only add to them, and every allowlist ends up in the
    /// one list gitleaks accepts.
    #[test]
    fn a_settings_config_and_a_project_config_extend_the_built_in_rules() {
        let app_rules = rule_ids(&composed(&[], None));
        assert!(app_rules.contains(&"inline-credential-assignment".to_owned()));
        let settings = (
            PathBuf::from("settings.toml"),
            "[extend]\nuseDefault = false\n\n[allowlist]\nregexes = ['''^known$''']\n\n[[rules]]\nid = \"house\"\nregex = '''HOUSE-[0-9]{6}'''\n".to_owned(),
        );
        let out = composed(std::slice::from_ref(&settings), Some(GOOD));
        assert_eq!(
            out["extend"]["useDefault"].as_bool(),
            Some(true),
            "gitleaks' defaults stay, whatever the Settings config says"
        );
        let ids = rule_ids(&out);
        for want in &app_rules {
            assert!(ids.contains(want), "{want} kept: {ids:?}");
        }
        // The project's `house` rule merges into the Settings one: its
        // allowlist is added, the regex stays.
        assert_eq!(ids.iter().filter(|i| *i == "house").count(), 1, "{ids:?}");
        let house = out["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"].as_str() == Some("house"))
            .unwrap();
        assert_eq!(house["allowlists"][0]["paths"][0].as_str(), Some("docs/"));
        let lists = out["allowlists"].as_array().unwrap();
        assert_eq!(lists.len(), 2, "{lists:?}");
        assert_eq!(lists[0]["regexes"][0].as_str(), Some("^known$"));
        assert_eq!(lists[1]["paths"][0].as_str(), Some("fixtures/.*"));
        // A Settings rule turned off by the project config goes; one the
        // Settings config turns off for itself does not.
        let off = "[extend]\nuseDefault = true\ndisabledRules = [\"house\"]\n";
        assert!(
            !rule_ids(&composed(std::slice::from_ref(&settings), Some(off)))
                .contains(&"house".to_owned())
        );
        let self_off = (
            PathBuf::from("s.toml"),
            "[extend]\ndisabledRules = [\"own\"]\n[[rules]]\nid = \"own\"\nregex = '''OWN'''\n"
                .to_owned(),
        );
        assert!(rule_ids(&composed(&[self_off], None)).contains(&"own".to_owned()));
        // Broken text is an error naming the layer, never a silent skip.
        for (bad, says) in [
            ("[[rules]]\nregex = 'x'\n", "needs an `id`"),
            ("rules = 1\n", "`rules` must be"),
            ("allowlists = 1\n", "`allowlists` must be"),
            ("[x\n", "not valid TOML"),
        ] {
            let e = compose(&[(PathBuf::from("bad.toml"), bad.to_owned())], None).unwrap_err();
            assert!(e.contains("Settings ▸ Security config bad.toml"), "{e}");
            assert!(e.contains(says), "{bad}: {e}");
        }
    }

    #[test]
    fn a_settings_config_is_read_with_the_files_it_extends_two_levels_deep() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::create_dir_all(d.join("base")).unwrap();
        fs::write(d.join("top.toml"), "[extend]\npath = \"base/mid.toml\"\n").unwrap();
        fs::write(
            d.join("base").join("mid.toml"),
            "[extend]\npath = \"low.toml\"\n",
        )
        .unwrap();
        fs::write(
            d.join("base").join("low.toml"),
            "[extend]\nuseDefault = true\n",
        )
        .unwrap();
        let files: Vec<PathBuf> = settings_files(&d.join("top.toml"))
            .unwrap()
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert_eq!(
            files,
            [
                d.join("base").join("low.toml"),
                d.join("base").join("mid.toml"),
                d.join("top.toml"),
            ],
            "bottom first, each read relative to the file naming it"
        );
        fs::write(
            d.join("base").join("low.toml"),
            "[extend]\npath = \"x.toml\"\n",
        )
        .unwrap();
        let e = settings_files(&d.join("top.toml")).unwrap_err();
        assert!(e.contains("more than two levels"), "{e}");
        let e = settings_files(&d.join("missing.toml")).unwrap_err();
        assert!(e.contains("cannot be read"), "{e}");
    }

    #[test]
    fn the_path_must_be_relative_and_stay_in_the_project() {
        for ok in [
            "gitleaks.toml",
            "tools/gitleaks.toml",
            "tools\\scan.toml",
            "./a.toml",
        ] {
            assert_eq!(path_problem(ok), None, "{ok}");
        }
        for bad in [
            "",
            "/etc/x.toml",
            "C:\\x.toml",
            "c:/x.toml",
            "../x.toml",
            "a/../../x",
            "a\\..\\x",
        ] {
            assert!(path_problem(bad).is_some(), "{bad}");
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("p");
        fs::create_dir_all(root.join("tools")).unwrap();
        assert_eq!(
            resolve_in_project(&root, "tools/x.toml").unwrap(),
            root.join("tools").join("x.toml")
        );
        assert!(resolve_in_project(&root, "../x.toml").is_err());
    }

    #[test]
    fn a_trusted_project_config_comes_first_and_anything_else_falls_back_with_a_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("gitleaks.toml");
        fs::write(&path, GOOD).unwrap();
        let hash = content_hash(GOOD.as_bytes());
        let settings = tmp.path().join("settings.toml");
        fs::write(&settings, "[extend]\nuseDefault = true\n").unwrap();
        let trusted = ProjectScanConfig::Trusted {
            path: path.clone(),
            hash: hash.clone(),
        };

        let c = choose(&trusted, Some(&settings));
        assert_eq!(
            (c.source, c.review.as_deref()),
            (ConfigSource::Project, None)
        );
        assert_eq!(
            c.text.as_deref(),
            Some(GOOD),
            "gitleaks gets the checked bytes, not the path"
        );
        assert_eq!(
            c.path.as_deref(),
            Some(settings.as_path()),
            "layered on the Settings config"
        );
        assert_eq!(choose(&trusted, None).path, None, "layered on the app's");

        // A Settings config that extends a file is layered on like any other.
        let nested = tmp.path().join("nested.toml");
        fs::write(&nested, "[extend]\npath = \"settings.toml\"\n").unwrap();
        let c = choose(&trusted, Some(&nested));
        assert_eq!(
            (c.source, c.review.as_deref()),
            (ConfigSource::Project, None)
        );

        // Changed on disk: Settings, then the default, each with the reason.
        fs::write(&path, GOOD.replace("fixtures", "src")).unwrap();
        let c = choose(&trusted, Some(&settings));
        assert_eq!(c.source, ConfigSource::Settings);
        assert_eq!(c.path.as_deref(), Some(settings.as_path()));
        assert!(c
            .review
            .as_deref()
            .unwrap()
            .contains("changed since it was trusted"));
        let c = choose(&trusted, None);
        assert_eq!((c.source, c.text.clone()), (ConfigSource::Default, None));
        assert!(c.review.unwrap().contains("the built-in rules"));

        // Trusted bytes that break a rule are still never used.
        let bad = "[extend]\nuseDefault = true\npath = \"x.toml\"\n";
        fs::write(&path, bad).unwrap();
        let c = choose(
            &ProjectScanConfig::Trusted {
                path: path.clone(),
                hash: content_hash(bad.as_bytes()),
            },
            None,
        );
        assert_eq!(c.source, ConfigSource::Default);
        assert!(c.review.unwrap().contains("`[extend] path` is refused"));

        let c = choose(
            &ProjectScanConfig::NotUsed {
                path: path.clone(),
                reason: "is not trusted yet".into(),
            },
            None,
        );
        assert!(c.review.unwrap().contains("is not trusted yet"));
        assert_eq!(choose(&ProjectScanConfig::None, None).review, None);
    }

    #[test]
    fn a_settings_path_inside_an_open_project_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        fs::create_dir_all(project.join("cfg")).unwrap();
        let inside = project.join("cfg").join("g.toml");
        let outside = tmp.path().join("g.toml");
        let roots = [project.as_path()];
        let why = settings_path_refusal(&inside, roots).unwrap();
        assert!(
            why.contains("use the project's own config through chappa.yml"),
            "{why}"
        );
        assert!(
            settings_path_refusal(&project.join("x").join("..").join("g.toml"), roots).is_some()
        );
        assert_eq!(settings_path_refusal(&outside, roots), None);
    }
}
