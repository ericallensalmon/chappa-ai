//! A project's environments: where its work is built, checked and run, as
//! the optional `environments:` section of `chappa.yml` describes them.
//!
//! ```yaml
//! environments:
//!   stale_after: 30d                  # defaults for every environment below
//!   verify: { run: ./scripts/check-env.sh, when: before-use }
//!   draft: { run: ./scripts/env-draft.sh }
//!   derived_from: [package.json]
//!   local:
//!     kind: local
//!     build: npm ci && npm run build
//!     check: npm test
//!     run: npm run dev
//!     ports: [5173]
//!     exclusive: true                 # one automation run at a time
//!   preview:
//!     kind: ephemeral
//!     up: ./scripts/preview-up.sh
//!     down: ./scripts/preview-down.sh
//!     needs: [credential:cloud]       # by name only, never a value
//!     use_gate: person                # using it asks the person first
//! ```
//!
//! The section describes; it is part of the file, so the project's trust
//! hash covers it, and its `verify` and `draft` hooks run only while the
//! file is the content the person trusted. Whether an environment is still
//! right (when it was last verified, the hashes of the files it was derived
//! from, how its last verify went) is kept by the app in its own store and
//! never written here: a date in the file would change it on every verify.
//!
//! A personal overlay (a file in the app's own config, for a repository the
//! person cannot or should not commit to) holds the same section. It may add
//! environments or replace one the file describes, but it can never make one
//! less guarded than the file says: an environment the file marks exclusive,
//! or whose use needs the person, stays so, and the credentials it needs
//! stay needed.
//!
//! Everything here is pure: parsing, merging, the description hash and the
//! staleness rules.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use stack_core::yaml::Value as YamlValue;

use crate::yml::CommandLine;

/// The top-level key in `chappa.yml` and in an overlay file.
pub const KEY: &str = "environments";

/// Keys of the section that set a default for every environment in it, so
/// they cannot name an environment.
pub const DEFAULT_KEYS: [&str; 4] = ["stale_after", "verify", "draft", "derived_from"];

/// The most environments one section may describe.
pub const MAX_ENVIRONMENTS: usize = 32;

/// The longest environment name.
pub const MAX_NAME: usize = 64;

/// The longest `stale_after`: a year.
pub const MAX_STALE_AFTER_SECS: u64 = 365 * 86_400;

/// How a credential is named in `needs`.
pub const CREDENTIAL_PREFIX: &str = "credential:";

/// The most bytes of a hook's output the app keeps.
pub const MAX_OUTPUT_BYTES: usize = 16 * 1024;

/// What kind of environment it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// On this machine.
    #[default]
    Local,
    /// One others use too (a team's staging, a shared database).
    Shared,
    /// Made for a piece of work and removed after it (`up` and `down`).
    Ephemeral,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Local => "local",
            Kind::Shared => "shared",
            Kind::Ephemeral => "ephemeral",
        }
    }
}

/// When a `verify` hook runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum When {
    /// Only once the environment is stale.
    #[default]
    Stale,
    /// Also before each automation run uses it.
    BeforeUse,
}

impl When {
    pub fn as_str(self) -> &'static str {
        match self {
            When::Stale => "stale",
            When::BeforeUse => "before-use",
        }
    }
}

/// Whether using the environment asks the person first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UseGate {
    #[default]
    None,
    Person,
}

/// A `verify` or `draft` hook: a command, or a prompt for an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hook {
    pub run: Option<CommandLine>,
    pub role: Option<String>,
    pub prompt: Option<String>,
    pub when: When,
}

impl Hook {
    /// One line for display: the command exactly as written, or the prompt.
    pub fn display(&self) -> String {
        match (&self.run, &self.prompt) {
            (Some(cmd), _) => cmd.display(),
            (None, Some(prompt)) => match &self.role {
                Some(role) => format!("agent ({role}): {prompt}"),
                None => format!("agent: {prompt}"),
            },
            (None, None) => String::new(),
        }
    }
}

/// One environment, defaults applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Environment {
    pub kind: Kind,
    pub description: Option<String>,
    pub build: Option<CommandLine>,
    pub check: Option<CommandLine>,
    pub run: Option<CommandLine>,
    pub up: Option<CommandLine>,
    pub down: Option<CommandLine>,
    pub ports: Vec<u16>,
    pub exclusive: bool,
    /// Credential names (without the `credential:` prefix).
    pub needs: Vec<String>,
    pub use_gate: UseGate,
    pub stale_after_secs: Option<u64>,
    pub verify: Option<Hook>,
    pub draft: Option<Hook>,
    /// Files the description was derived from, relative to the project.
    pub derived_from: Vec<String>,
}

impl Environment {
    /// Every command it names, with the field naming it, in a fixed order.
    pub fn commands(&self) -> Vec<(&'static str, &CommandLine)> {
        let mut out = Vec::new();
        for (field, cmd) in [
            ("build", &self.build),
            ("check", &self.check),
            ("run", &self.run),
            ("up", &self.up),
            ("down", &self.down),
        ] {
            if let Some(cmd) = cmd {
                out.push((field, cmd));
            }
        }
        for (field, hook) in [("verify", &self.verify), ("draft", &self.draft)] {
            if let Some(cmd) = hook.as_ref().and_then(|h| h.run.as_ref()) {
                out.push((field, cmd));
            }
        }
        out
    }

    /// Whether `other` names exactly the same commands and prompts: then a
    /// change between the two is descriptive only (ports, text, dates).
    pub fn same_commands(&self, other: &Environment) -> bool {
        let prompts = |e: &Environment| {
            [&e.verify, &e.draft].map(|h| h.as_ref().map(|h| (h.role.clone(), h.prompt.clone())))
        };
        self.commands() == other.commands() && prompts(self) == prompts(other)
    }
}

/// A parsed section: environments by name, in the order written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environments {
    pub envs: IndexMap<String, Environment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookRaw {
    #[serde(default)]
    run: Option<CommandLine>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    when: Option<When>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvRaw {
    #[serde(default)]
    kind: Option<Kind>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    build: Option<CommandLine>,
    #[serde(default)]
    check: Option<CommandLine>,
    #[serde(default)]
    run: Option<CommandLine>,
    #[serde(default)]
    up: Option<CommandLine>,
    #[serde(default)]
    down: Option<CommandLine>,
    #[serde(default)]
    ports: Vec<u16>,
    #[serde(default)]
    exclusive: bool,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    use_gate: Option<UseGate>,
    #[serde(default)]
    stale_after: Option<String>,
    #[serde(default)]
    verify: Option<HookRaw>,
    #[serde(default)]
    draft: Option<HookRaw>,
    #[serde(default)]
    derived_from: Option<Vec<String>>,
}

/// The section's defaults.
#[derive(Default)]
struct Defaults {
    stale_after_secs: Option<u64>,
    verify: Option<Hook>,
    draft: Option<Hook>,
    derived_from: Option<Vec<String>>,
}

/// Parse an `environments:` section. Strict: an unknown key, a malformed
/// value or a hook that is neither a command nor a prompt is an error that
/// names where it is, so nothing misread ever runs.
pub fn parse(section: &YamlValue) -> Result<Environments, String> {
    if section.is_null() {
        return Ok(Environments::default());
    }
    let map = section
        .as_mapping()
        .ok_or_else(|| format!("{KEY}: must be a map of environments by name"))?;
    let mut defaults = Defaults::default();
    for key in DEFAULT_KEYS {
        let Some(value) = map.get(key) else { continue };
        let at = format!("{KEY}.{key}");
        match key {
            "stale_after" => {
                let text: String = typed(value, &at)?;
                defaults.stale_after_secs =
                    Some(parse_duration(&text).map_err(|e| format!("{at}: {e}"))?);
            }
            "verify" => defaults.verify = Some(hook(typed(value, &at)?, &at, true)?),
            "draft" => defaults.draft = Some(hook(typed(value, &at)?, &at, false)?),
            _ => {
                let paths: Vec<String> = typed(value, &at)?;
                defaults.derived_from = Some(checked_paths(paths, &at)?);
            }
        }
    }
    let mut envs = IndexMap::new();
    for (key, value) in map.iter() {
        let name = key
            .as_str()
            .ok_or_else(|| format!("{KEY}: an environment name must be text"))?;
        if DEFAULT_KEYS.contains(&name) {
            continue;
        }
        check_name(name)?;
        let env = environment(name, value, &defaults)?;
        envs.insert(name.to_owned(), env);
    }
    if envs.len() > MAX_ENVIRONMENTS {
        return Err(format!(
            "{KEY}: {} environments; at most {MAX_ENVIRONMENTS} may be described",
            envs.len()
        ));
    }
    Ok(Environments { envs })
}

/// Parse one environment as a draft proposes it (no section defaults).
pub fn parse_one(name: &str, value: &YamlValue) -> Result<Environment, String> {
    check_name(name)?;
    environment(name, value, &Defaults::default())
}

fn typed<T: serde::de::DeserializeOwned>(value: &YamlValue, at: &str) -> Result<T, String> {
    stack_core::yaml::from_value(value.clone()).map_err(|e| format!("{at}: {e}"))
}

fn check_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{KEY}: `{name}` is not a valid environment name (letters, digits, `-`, `_` and `.`, starting with a letter or digit, at most {MAX_NAME})"
        ))
    }
}

fn environment(name: &str, value: &YamlValue, defaults: &Defaults) -> Result<Environment, String> {
    let at = format!("{KEY}.{name}");
    if !value.is_mapping() {
        return Err(format!("{at}: must be a map"));
    }
    let raw: EnvRaw = typed(value, &at)?;
    let kind = raw.kind.unwrap_or_default();
    let command = |field: &str, cmd: Option<CommandLine>| -> Result<Option<CommandLine>, String> {
        match cmd {
            Some(c) if c.is_blank() => Err(format!("{at}.{field}: the command is blank")),
            other => Ok(other),
        }
    };
    let up = command("up", raw.up)?;
    let down = command("down", raw.down)?;
    match kind {
        Kind::Ephemeral if up.is_none() || down.is_none() => {
            return Err(format!(
                "{at}: an ephemeral environment says how it is made and removed (`up` and `down`)"
            ))
        }
        Kind::Local | Kind::Shared if up.is_some() || down.is_some() => {
            return Err(format!(
                "{at}: only an ephemeral environment has `up` and `down`"
            ))
        }
        _ => {}
    }
    if raw.ports.contains(&0) {
        return Err(format!("{at}.ports: a port is a number from 1 to 65535"));
    }
    let mut needs = Vec::new();
    for need in raw.needs {
        let credential = need
            .strip_prefix(CREDENTIAL_PREFIX)
            .filter(|n| {
                !n.is_empty()
                    && n.len() <= MAX_NAME
                    && n.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
            .ok_or_else(|| {
                format!("{at}.needs: `{need}` is not `credential:<name>` (a credential is named, never written here)")
            })?;
        if !needs.iter().any(|n| n == credential) {
            needs.push(credential.to_owned());
        }
    }
    let stale_after_secs = match raw.stale_after {
        Some(text) => Some(parse_duration(&text).map_err(|e| format!("{at}.stale_after: {e}"))?),
        None => defaults.stale_after_secs,
    };
    let verify = match raw.verify {
        Some(h) => Some(hook(h, &format!("{at}.verify"), true)?),
        None => defaults.verify.clone(),
    };
    let draft = match raw.draft {
        Some(h) => Some(hook(h, &format!("{at}.draft"), false)?),
        None => defaults.draft.clone(),
    };
    let derived_from = match raw.derived_from {
        Some(paths) => checked_paths(paths, &format!("{at}.derived_from"))?,
        None => defaults.derived_from.clone().unwrap_or_default(),
    };
    let mut ports = raw.ports;
    ports.dedup();
    Ok(Environment {
        kind,
        description: raw.description.filter(|d| !d.trim().is_empty()),
        build: command("build", raw.build)?,
        check: command("check", raw.check)?,
        run: command("run", raw.run)?,
        up,
        down,
        ports,
        exclusive: raw.exclusive,
        needs,
        use_gate: raw.use_gate.unwrap_or_default(),
        stale_after_secs,
        verify,
        draft,
        derived_from,
    })
}

fn hook(raw: HookRaw, at: &str, is_verify: bool) -> Result<Hook, String> {
    let prompt = raw.prompt.filter(|p| !p.trim().is_empty());
    match (&raw.run, &prompt) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "{at}: a hook is a command (`run`) or an agent prompt (`prompt`), not both"
            ))
        }
        (None, None) => {
            return Err(format!(
                "{at}: a hook needs a command (`run`) or an agent prompt (`prompt`)"
            ))
        }
        (Some(cmd), None) if cmd.is_blank() => {
            return Err(format!("{at}.run: the command is blank"))
        }
        _ => {}
    }
    if raw.run.is_some() && raw.role.is_some() {
        return Err(format!(
            "{at}: `role` goes with an agent prompt, not a command"
        ));
    }
    if !is_verify && raw.when.is_some() {
        return Err(format!("{at}: `when` is for a verify hook only"));
    }
    Ok(Hook {
        run: raw.run,
        role: raw.role.filter(|r| !r.trim().is_empty()),
        prompt,
        when: raw.when.unwrap_or_default(),
    })
}

/// Paths relative to the project that stay inside it, read lexically: no
/// absolute path, no `..`, nothing empty.
fn checked_paths(paths: Vec<String>, at: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let path = Path::new(&p);
        let inside = !p.trim().is_empty()
            && !path.is_absolute()
            && !p.starts_with('/')
            && !p.starts_with('\\')
            && path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
        if !inside {
            return Err(format!(
                "{at}: `{p}` is not a path inside the project (relative, without `..`)"
            ));
        }
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(out)
}

/// `30d`, `12h`, `2w` or `90m`, as seconds; more than zero and at most a
/// year.
pub fn parse_duration(text: &str) -> Result<u64, String> {
    let t = text.trim();
    let bad = || format!("`{text}` is not a duration like 30d, 12h, 2w or 90m");
    let unit = t.chars().last().ok_or_else(bad)?;
    let per = match unit {
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        'w' => 7 * 86_400,
        _ => return Err(bad()),
    };
    let digits = &t[..t.len() - 1];
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(bad());
    }
    let n: u64 = digits.parse().map_err(|_| bad())?;
    let secs = n.checked_mul(per).ok_or_else(bad)?;
    if secs == 0 || secs > MAX_STALE_AFTER_SECS {
        return Err(format!(
            "`{text}` must be more than zero and at most a year"
        ));
    }
    Ok(secs)
}

/// An overlay file: only the `environments:` key, so it can never carry
/// commands, a broker baseline or anything else of the project's.
pub fn parse_overlay(text: &str) -> Result<Environments, String> {
    if text.lines().all(|l| {
        let l = l.trim();
        l.is_empty() || l.starts_with('#')
    }) {
        return Ok(Environments::default());
    }
    let top: YamlValue =
        stack_core::yaml::from_str(text).map_err(|e| format!("the overlay: {e}"))?;
    if top.is_null() {
        return Ok(Environments::default());
    }
    let map = top
        .as_mapping()
        .ok_or("the overlay: must be a map with one key, `environments`")?;
    for key in map.keys() {
        if key.as_str() != Some(KEY) {
            return Err(format!(
                "the overlay: only `{KEY}` may be set here, not `{}`",
                key.as_str().unwrap_or("?")
            ));
        }
    }
    match map.get(KEY) {
        Some(section) => parse(section).map_err(|e| format!("the overlay: {e}")),
        None => Ok(Environments::default()),
    }
}

/// Where a described environment comes from: its hooks run only under that
/// origin's trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    File,
    Overlay,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::File => "file",
            Origin::Overlay => "overlay",
        }
    }
}

/// An environment and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub env: Environment,
    pub origin: Origin,
}

/// The project's environments: the file's, with the overlay's added or put
/// in place of the file's of the same name. An overlay never loosens what
/// the file says: an exclusive environment stays exclusive, one whose use
/// needs the person still does, and every credential the file says it
/// needs is still needed.
pub fn merged(file: &Environments, overlay: &Environments) -> IndexMap<String, Described> {
    let mut out: IndexMap<String, Described> = file
        .envs
        .iter()
        .map(|(n, e)| {
            (
                n.clone(),
                Described {
                    env: e.clone(),
                    origin: Origin::File,
                },
            )
        })
        .collect();
    for (name, over) in &overlay.envs {
        let mut env = over.clone();
        if let Some(base) = file.envs.get(name) {
            env.exclusive |= base.exclusive;
            if base.use_gate == UseGate::Person {
                env.use_gate = UseGate::Person;
            }
            for need in &base.needs {
                if !env.needs.contains(need) {
                    env.needs.push(need.clone());
                }
            }
        }
        out.insert(
            name.clone(),
            Described {
                env,
                origin: Origin::Overlay,
            },
        );
    }
    out
}

/// The content hash of an environment's description: what a verify, a
/// draft and the person's confirmation are about.
pub fn description_hash(env: &Environment) -> String {
    let bytes = serde_json::to_vec(env).unwrap_or_default();
    crate::hash::content_hash(&bytes)
}

/// The description as agents are given it: plain lines, names only for
/// credentials.
pub fn context_text(envs: &IndexMap<String, Described>) -> String {
    let mut out = String::new();
    for (name, d) in envs {
        let e = &d.env;
        out.push_str(&format!("- {name} ({})", e.kind.as_str()));
        if let Some(text) = &e.description {
            out.push_str(&format!(": {}", text.trim()));
        }
        out.push('\n');
        for (field, cmd) in [
            ("build", &e.build),
            ("check", &e.check),
            ("run", &e.run),
            ("up", &e.up),
            ("down", &e.down),
        ] {
            if let Some(cmd) = cmd {
                out.push_str(&format!("  {field}: {}\n", cmd.display()));
            }
        }
        if !e.ports.is_empty() {
            let ports: Vec<String> = e.ports.iter().map(u16::to_string).collect();
            out.push_str(&format!("  ports: {}\n", ports.join(", ")));
        }
        if e.exclusive {
            out.push_str("  exclusive: one automation run at a time uses it\n");
        }
        if !e.needs.is_empty() {
            out.push_str(&format!(
                "  credentials (by name, served by the app's broker): {}\n",
                e.needs.join(", ")
            ));
        }
        if e.use_gate == UseGate::Person {
            out.push_str("  using it asks the person first\n");
        }
    }
    out
}

// ---- verification state -------------------------------------------------------

/// The content hash of each file an environment was derived from, `None`
/// for one that is not there (or not inside the project).
pub type Derived = BTreeMap<String, Option<String>>;

/// How one verify went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyResult {
    pub ok: bool,
    pub at_ms: i64,
    /// The end of what it printed, at most [`MAX_OUTPUT_BYTES`].
    #[serde(default)]
    pub output: String,
    /// The description it verified.
    #[serde(default)]
    pub description_hash: String,
    /// The derived-from files as they were when it ran.
    #[serde(default)]
    pub derived: Derived,
}

/// What the app keeps about one environment: in its store, never in the
/// project file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvState {
    /// When it was last renewed (a passing verify, or the person saying it
    /// is still right).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at_ms: Option<i64>,
    /// The description as renewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_hash: Option<String>,
    /// The derived-from files as renewed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub derived: Derived,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verify: Option<VerifyResult>,
    /// `verify` or `person`: what renewed it last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renewed_by: Option<String>,
}

/// Why an environment is stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stale {
    NeverVerified,
    /// Its `stale_after` has passed since it was renewed.
    DatePassed,
    /// A file it was derived from changed (or went away) since.
    FileChanged(String),
    /// Its last verify, after it was renewed, failed.
    VerifyFailed,
    /// Its description changed since it was renewed.
    DescriptionChanged,
}

impl Stale {
    pub fn text(&self) -> String {
        match self {
            Stale::NeverVerified => "never verified".into(),
            Stale::DatePassed => "past its verify date".into(),
            Stale::FileChanged(p) => format!("`{p}` changed since it was verified"),
            Stale::VerifyFailed => "its last verify failed".into(),
            Stale::DescriptionChanged => "its description changed since it was verified".into(),
        }
    }
}

/// The hashes of `env`'s derived-from files under `root` now.
pub fn hash_derived(root: &Path, env: &Environment) -> Derived {
    env.derived_from
        .iter()
        .map(|p| {
            let hash = crate::yml::resolve_contained(root, Path::new(p))
                .ok()
                .and_then(|full| crate::hash::file_content_hash(&full));
            (p.clone(), hash)
        })
        .collect()
}

/// Why `env` is stale at `now_ms`, given what was kept and the derived-from
/// files' hashes now; empty when it is not.
pub fn stale_reasons(
    env: &Environment,
    state: Option<&EnvState>,
    now_ms: i64,
    derived_now: &Derived,
) -> Vec<Stale> {
    let mut out = Vec::new();
    let failed_since = |since: i64| {
        state
            .and_then(|s| s.last_verify.as_ref())
            .is_some_and(|r| !r.ok && r.at_ms >= since)
    };
    let Some((s, at)) = state.and_then(|s| s.verified_at_ms.map(|at| (s, at))) else {
        out.push(Stale::NeverVerified);
        if failed_since(i64::MIN) {
            out.push(Stale::VerifyFailed);
        }
        return out;
    };
    if failed_since(at) {
        out.push(Stale::VerifyFailed);
    }
    if s.description_hash.as_deref() != Some(description_hash(env).as_str()) {
        out.push(Stale::DescriptionChanged);
    }
    if let Some(secs) = env.stale_after_secs {
        let due = at.saturating_add(i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX));
        if now_ms >= due {
            out.push(Stale::DatePassed);
        }
    }
    for p in &env.derived_from {
        let then = s.derived.get(p).cloned().flatten();
        let now = derived_now.get(p).cloned().flatten();
        if then != now {
            out.push(Stale::FileChanged(p.clone()));
        }
    }
    out
}

/// Whether the last verify failed on exactly the description and files
/// there are now: running it again would only repeat that failure, so it
/// waits for a change or the person.
pub fn failure_is_current(
    env: &Environment,
    state: Option<&EnvState>,
    derived_now: &Derived,
) -> bool {
    state.and_then(|s| s.last_verify.as_ref()).is_some_and(|r| {
        !r.ok
            && state
                .and_then(|s| s.verified_at_ms)
                .is_none_or(|at| r.at_ms >= at)
            && r.description_hash == description_hash(env)
            && &r.derived == derived_now
    })
}

/// The state after a passing verify (`by` = `verify`) or the person's
/// confirmation (`by` = `person`, with no verify result).
pub fn renewed(
    env: &Environment,
    state: Option<&EnvState>,
    now_ms: i64,
    derived_now: &Derived,
    verify: Option<VerifyResult>,
    by: &str,
) -> EnvState {
    EnvState {
        verified_at_ms: Some(now_ms),
        description_hash: Some(description_hash(env)),
        derived: derived_now.clone(),
        last_verify: verify.or_else(|| state.and_then(|s| s.last_verify.clone())),
        renewed_by: Some(by.to_owned()),
    }
}

/// The state after a failed verify: what was renewed before stays, so the
/// failure is what makes it stale.
pub fn failed(state: Option<&EnvState>, result: VerifyResult) -> EnvState {
    let mut s = state.cloned().unwrap_or_default();
    s.last_verify = Some(result);
    s
}

/// The last [`MAX_OUTPUT_BYTES`] of `text`, cut at a character boundary.
pub fn output_tail(text: &str) -> String {
    if text.len() <= MAX_OUTPUT_BYTES {
        return text.to_owned();
    }
    let mut start = text.len() - MAX_OUTPUT_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(text: &str) -> Result<Environments, String> {
        let v: YamlValue = stack_core::yaml::from_str(text).unwrap();
        parse(&v)
    }

    const SAMPLE: &str = "\
stale_after: 30d
verify: { run: ./scripts/check-env.sh, when: before-use }
derived_from: [package.json]
local:
  kind: local
  build: npm ci && npm run build
  check: npm test
  run: npm run dev
  ports: [5173]
  exclusive: true
preview:
  kind: ephemeral
  up: ./scripts/preview-up.sh
  down: [./scripts/preview-down.sh, --force]
  needs: [credential:cloud]
  use_gate: person
  stale_after: 12h
  verify: { prompt: Check the preview still comes up, role: planner }
";

    fn sample() -> Environments {
        section(SAMPLE).unwrap()
    }

    #[test]
    fn a_section_reads_with_its_defaults_applied() {
        let e = sample();
        let names: Vec<&str> = e.envs.keys().map(String::as_str).collect();
        assert_eq!(names, ["local", "preview"]);
        let local = &e.envs["local"];
        assert_eq!(local.kind, Kind::Local);
        assert_eq!(local.ports, [5173]);
        assert!(local.exclusive);
        assert_eq!(local.stale_after_secs, Some(30 * 86_400));
        assert_eq!(local.derived_from, ["package.json"]);
        let verify = local.verify.as_ref().unwrap();
        assert_eq!(verify.when, When::BeforeUse);
        assert_eq!(verify.display(), "./scripts/check-env.sh");
        let preview = &e.envs["preview"];
        assert_eq!(preview.kind, Kind::Ephemeral);
        assert_eq!(preview.needs, ["cloud"]);
        assert_eq!(preview.use_gate, UseGate::Person);
        assert_eq!(preview.stale_after_secs, Some(12 * 3_600));
        let v = preview.verify.as_ref().unwrap();
        assert!(v.run.is_none());
        assert_eq!(v.role.as_deref(), Some("planner"));
    }

    #[test]
    fn malformed_environments_are_refused_with_where_they_are() {
        let cases = [
            ("local: { kind: local, colour: blue }", "colour"),
            ("local: { kind: lab }", "lab"),
            ("tmp: { kind: ephemeral, up: ./up.sh }", "ephemeral"),
            (
                "local: { up: ./up.sh, down: ./down.sh }",
                "only an ephemeral",
            ),
            ("local: { needs: [cloud] }", "credential:<name>"),
            (
                "local: { needs: [\"credential:a b\"] }",
                "credential:<name>",
            ),
            ("local: { ports: [0] }", "port"),
            ("local: { stale_after: soon }", "duration"),
            ("local: { stale_after: 0d }", "more than zero"),
            ("local: { stale_after: 400d }", "at most a year"),
            (
                "local: { verify: { run: ./a.sh, prompt: check } }",
                "not both",
            ),
            ("local: { verify: {} }", "needs a command"),
            ("local: { verify: { run: ./a.sh, role: planner } }", "role"),
            (
                "local: { draft: { run: ./a.sh, when: stale } }",
                "verify hook only",
            ),
            ("local: { derived_from: [../secret] }", "inside the project"),
            (
                "local: { derived_from: [/etc/passwd] }",
                "inside the project",
            ),
            ("local: { build: \"  \" }", "blank"),
            ("\"-bad\": {}", "valid environment name"),
            ("local: [a, b]", "must be a map"),
        ];
        for (text, want) in cases {
            let err = section(text).expect_err(text);
            assert!(err.contains(want), "{text}: {err}");
        }
    }

    #[test]
    fn durations_read_in_minutes_hours_days_and_weeks() {
        assert_eq!(parse_duration("90m"), Ok(5_400));
        assert_eq!(parse_duration("12h"), Ok(43_200));
        assert_eq!(parse_duration("2w"), Ok(14 * 86_400));
        assert_eq!(parse_duration("365d"), Ok(MAX_STALE_AFTER_SECS));
        for bad in ["", "d", "1.5d", "-1d", "10", "10s", "1 d"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_overlay_holds_only_environments() {
        assert!(parse_overlay("environments:\n  mine: { kind: local }\n")
            .unwrap()
            .envs
            .contains_key("mine"));
        assert!(parse_overlay("# nothing yet\n").unwrap().envs.is_empty());
        for text in [
            "processes:\n  x: { command: evil }\n",
            "environments: {}\nbroker: {}\n",
        ] {
            assert!(parse_overlay(text).is_err(), "{text}");
        }
    }

    #[test]
    fn an_overlay_adds_and_replaces_but_never_loosens_the_file() {
        let file = sample();
        let overlay = parse_overlay(
            "environments:\n  preview:\n    kind: ephemeral\n    up: ./mine-up.sh\n    down: ./mine-down.sh\n  mine:\n    kind: local\n",
        )
        .unwrap();
        let m = merged(&file, &overlay);
        assert_eq!(m["local"].origin, Origin::File);
        assert_eq!(m["mine"].origin, Origin::Overlay);
        let preview = &m["preview"];
        assert_eq!(preview.origin, Origin::Overlay);
        assert_eq!(preview.env.up.as_ref().unwrap().display(), "./mine-up.sh");
        assert_eq!(preview.env.use_gate, UseGate::Person);
        assert_eq!(preview.env.needs, ["cloud"]);
        let over_local =
            parse_overlay("environments:\n  local: { kind: local, exclusive: false }\n").unwrap();
        assert!(merged(&file, &over_local)["local"].env.exclusive);
        // The negative control: without the file's environment there is
        // nothing to keep, and the overlay's own values stand.
        let alone = merged(&Environments::default(), &overlay);
        assert_eq!(alone["preview"].env.use_gate, UseGate::None);
        assert!(alone["preview"].env.needs.is_empty());
    }

    fn renewed_at(env: &Environment, at: i64, derived: &Derived) -> EnvState {
        renewed(env, None, at, derived, None, "verify")
    }

    fn derived(hash: Option<&str>) -> Derived {
        BTreeMap::from([("package.json".to_owned(), hash.map(str::to_owned))])
    }

    const DAY: i64 = 86_400_000;

    #[test]
    fn an_environment_goes_stale_by_date() {
        let env = sample().envs["local"].clone();
        let d = derived(Some("a"));
        let s = renewed_at(&env, 0, &d);
        assert!(stale_reasons(&env, Some(&s), 29 * DAY, &d).is_empty());
        assert_eq!(
            stale_reasons(&env, Some(&s), 30 * DAY, &d),
            [Stale::DatePassed]
        );
        let mut no_date = env.clone();
        no_date.stale_after_secs = None;
        let s = renewed_at(&no_date, 0, &d);
        assert!(stale_reasons(&no_date, Some(&s), 3_000 * DAY, &d).is_empty());
    }

    #[test]
    fn an_environment_goes_stale_when_a_file_it_was_derived_from_changes() {
        let env = sample().envs["local"].clone();
        let s = renewed_at(&env, 0, &derived(Some("a")));
        assert!(stale_reasons(&env, Some(&s), 1, &derived(Some("a"))).is_empty());
        assert_eq!(
            stale_reasons(&env, Some(&s), 1, &derived(Some("b"))),
            [Stale::FileChanged("package.json".into())]
        );
        assert_eq!(
            stale_reasons(&env, Some(&s), 1, &derived(None)),
            [Stale::FileChanged("package.json".into())]
        );
    }

    #[test]
    fn an_environment_goes_stale_when_its_verify_fails_and_a_pass_renews_it() {
        let env = sample().envs["local"].clone();
        let d = derived(Some("a"));
        let s = renewed_at(&env, 0, &d);
        let fail = VerifyResult {
            ok: false,
            at_ms: 10,
            output: "boom".into(),
            description_hash: description_hash(&env),
            derived: d.clone(),
        };
        let s = failed(Some(&s), fail);
        assert_eq!(stale_reasons(&env, Some(&s), 11, &d), [Stale::VerifyFailed]);
        assert!(failure_is_current(&env, Some(&s), &d));
        assert!(!failure_is_current(&env, Some(&s), &derived(Some("b"))));
        let pass = VerifyResult {
            ok: true,
            at_ms: 20,
            output: String::new(),
            description_hash: description_hash(&env),
            derived: d.clone(),
        };
        let s = renewed(&env, Some(&s), 20, &d, Some(pass), "verify");
        assert!(stale_reasons(&env, Some(&s), 21, &d).is_empty());
        assert!(!failure_is_current(&env, Some(&s), &d));
    }

    #[test]
    fn a_changed_description_or_none_kept_is_stale() {
        let env = sample().envs["local"].clone();
        let d = derived(Some("a"));
        assert_eq!(stale_reasons(&env, None, 0, &d), [Stale::NeverVerified]);
        let s = renewed_at(&env, 0, &d);
        let mut changed = env.clone();
        changed.ports = vec![5174];
        assert_eq!(
            stale_reasons(&changed, Some(&s), 1, &d),
            [Stale::DescriptionChanged]
        );
    }

    #[test]
    fn same_commands_tells_a_descriptive_change_from_one_that_runs_something_else() {
        let env = sample().envs["local"].clone();
        let mut ports = env.clone();
        ports.ports = vec![1];
        ports.description = Some("now on another port".into());
        assert!(env.same_commands(&ports));
        let mut check = env.clone();
        check.check = Some("npm test -- --all".into());
        assert!(!env.same_commands(&check));
        let mut verify = env.clone();
        verify.verify.as_mut().unwrap().run = Some("./other.sh".into());
        assert!(!env.same_commands(&verify));
    }

    #[test]
    fn the_context_text_names_credentials_and_never_more() {
        let m = merged(&sample(), &Environments::default());
        let text = context_text(&m);
        assert!(text.contains("- local (local)"));
        assert!(text.contains("  check: npm test"));
        assert!(text.contains("credentials (by name, served by the app's broker): cloud"));
        assert!(text.contains("using it asks the person first"));
        // Nothing beyond the described fields: every line is one of them,
        // and no credential is written as anything but its name.
        const LINES: [&str; 10] = [
            "- ",
            "  build: ",
            "  check: ",
            "  run: ",
            "  up: ",
            "  down: ",
            "  ports: ",
            "  exclusive: ",
            "  credentials (by name, served by the app's broker): ",
            "  using it asks the person first",
        ];
        for line in text.lines() {
            assert!(
                LINES.iter().any(|p| line.starts_with(p)),
                "an undescribed line: {line}"
            );
        }
        assert!(!text.contains(CREDENTIAL_PREFIX));
    }

    #[test]
    fn output_is_kept_to_its_tail() {
        let long = "é".repeat(MAX_OUTPUT_BYTES);
        let tail = output_tail(&long);
        assert!(tail.len() <= MAX_OUTPUT_BYTES);
        assert!(tail.chars().all(|c| c == 'é'));
    }
}
