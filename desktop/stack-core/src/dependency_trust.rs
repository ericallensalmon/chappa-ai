//! Dependency files as part of a command's trust.
//!
//! A trusted `npm run dev` runs whatever the lockfile under it installs: a
//! `git pull` that changes `package-lock.json` changes what runs, including
//! code that runs at install time (lifecycle scripts, build scripts), while
//! the command line, and so its trust, stays the same. So when a command
//! runs a package manager (the program it starts, or a script it names that
//! calls one), the manifests, lockfiles and package-manager settings in its
//! working folder, and in each folder above it up to the top of the
//! repository (where a workspace keeps its lockfile), join the trust by
//! their bytes ([`add_dependency_files`]). A changed file is new content and
//! asks again.
//!
//! The prompt for such a file leads with fixed findings computed from the
//! file against the copy kept when it was last trusted ([`reports`]):
//! packages added, changed and removed; packages that run an install
//! script; packages that come from somewhere other than the default
//! registry (git, a local path, a plain URL, another registry); entries
//! without an integrity hash; new or changed install-time scripts, build
//! scripts and registry settings in the manifests and settings. A lockfile
//! this module cannot read is never reported clean: it says it was not
//! understood and asks for the diff to be read. Nothing here looks anything
//! up over the network.
//!
//! Settings files can hold registry credentials. The trust hashes their
//! raw bytes, but their text is shown, and kept for the next prompt, only
//! with the values of credential-shaped keys masked
//! ([`mask_dependency_text`]); their copies never go to the general copies
//! of the commands' files, whose diffs show raw text.
//!
//! Every file is read only up to [`DEPENDENCY_FILE_CAP`]: one over it makes
//! the commands' files untrustable, with the reason, rather than trusted
//! without it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::content_diff::COPY_FILE_CAP;
use crate::content_trust::{ContentManifest, ContentSet, FileState};
use crate::credentials::MASK;
use crate::gate_store::{for_dir, GateError, Scope};

/// Largest dependency file the trust covers. A larger one is refused (the
/// set says why), never left out.
pub const DEPENDENCY_FILE_CAP: u64 = 16 * 1024 * 1024;
/// Largest script read to see whether it calls a package manager.
const SCRIPT_SCAN_CAP: u64 = 1024 * 1024;
/// Most "added / changed / removed" lines one file lists; the warnings are
/// always listed in full.
const LISTED_LINES_CAP: usize = 300;
/// Packages named in one grouped "comes from another registry" warning.
const GROUP_SHOWN: usize = 10;
/// Most folders walked up from a command's working folder.
const ANCESTOR_CAP: usize = 64;

/// A family of package managers sharing manifests and lockfiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ecosystem {
    Node,
    Cargo,
    Python,
}

impl Ecosystem {
    fn manifests(self) -> &'static [&'static str] {
        match self {
            Ecosystem::Node => &["package.json"],
            Ecosystem::Cargo => &["Cargo.toml"],
            Ecosystem::Python => &["pyproject.toml", "setup.py", "setup.cfg", "Pipfile"],
        }
    }

    fn lockfiles(self) -> &'static [&'static str] {
        match self {
            Ecosystem::Node => &[
                "package-lock.json",
                "npm-shrinkwrap.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lock",
                "bun.lockb",
            ],
            Ecosystem::Cargo => &["Cargo.lock"],
            Ecosystem::Python => &["uv.lock", "poetry.lock", "Pipfile.lock"],
        }
    }

    /// Settings that can point the package manager at another registry or
    /// turn install scripts on.
    fn settings(self) -> &'static [&'static str] {
        match self {
            Ecosystem::Node => &[
                ".npmrc",
                ".yarnrc",
                ".yarnrc.yml",
                "pnpm-workspace.yaml",
                ".pnpmfile.cjs",
                "bunfig.toml",
            ],
            Ecosystem::Cargo => &[".cargo/config.toml", ".cargo/config"],
            Ecosystem::Python => &["pip.conf", "uv.toml", "poetry.toml"],
        }
    }

    fn is_manifest(self, name: &str) -> bool {
        self.manifests().contains(&name) || (self == Ecosystem::Python && is_requirements(name))
    }
}

/// Programs that install or resolve dependencies, by the name they are run
/// as (without `.exe`, `.cmd` and the like).
const PROGRAMS: &[(&str, Ecosystem)] = &[
    ("npm", Ecosystem::Node),
    ("npx", Ecosystem::Node),
    ("pnpm", Ecosystem::Node),
    ("pnpx", Ecosystem::Node),
    ("yarn", Ecosystem::Node),
    ("yarnpkg", Ecosystem::Node),
    ("bun", Ecosystem::Node),
    ("bunx", Ecosystem::Node),
    ("corepack", Ecosystem::Node),
    ("cargo", Ecosystem::Cargo),
    ("pip", Ecosystem::Python),
    ("uv", Ecosystem::Python),
    ("uvx", Ecosystem::Python),
    ("poetry", Ecosystem::Python),
    ("pipenv", Ecosystem::Python),
];

/// Words that stand between a command position and the program it runs.
/// Their options (and the values of [`WRAPPER_OPTION_VALUES`]) and their
/// count or duration words (`nice -n 10`, `timeout 30s`) are passed over.
const WRAPPERS: &[&str] = &[
    "env",
    "exec",
    "sudo",
    "doas",
    "time",
    "nice",
    "ionice",
    "chrt",
    "nohup",
    "setsid",
    "timeout",
    "stdbuf",
    "xargs",
    "command",
    "builtin",
    "call",
    "start",
    "cmd",
    "/c",
    "/k",
    "/s",
    "/d",
    "/q",
    "/b",
    "/wait",
    "-c",
    "sh",
    "bash",
    "zsh",
    "dash",
    "fish",
    "pwsh",
    "powershell",
    "-command",
    "-noprofile",
    "-noninteractive",
    "-nologo",
    "-executionpolicy",
    "bypass",
];

/// The options of a wrapper that take the next word as their value.
const WRAPPER_OPTION_VALUES: &[(&str, &[&str])] = &[
    ("nice", &["-n", "--adjustment"]),
    ("env", &["-u", "--unset", "-C", "--chdir"]),
    ("time", &["-o", "--output", "-f", "--format"]),
    (
        "sudo",
        &[
            "-u", "-g", "-C", "-h", "-p", "-U", "-r", "-t", "-D", "--user", "--group",
        ],
    ),
    ("doas", &["-u", "-C"]),
    ("timeout", &["-s", "--signal", "-k", "--kill-after"]),
    ("exec", &["-a"]),
    ("xargs", &["-I", "-n", "-P", "-d", "-L", "-s", "-E", "-a"]),
    ("stdbuf", &["-i", "-o", "-e"]),
    ("ionice", &["-c", "-n", "-p"]),
];

/// Whether `option` of the wrapper `wrapper` takes the next word as its
/// value.
fn takes_value(wrapper: &str, option: &str) -> bool {
    WRAPPER_OPTION_VALUES
        .iter()
        .any(|(w, opts)| *w == wrapper && opts.contains(&option))
}

/// A count or a duration a wrapper takes before the program (`10`, `-5`,
/// `30s`, `1.5m`).
fn is_count(word: &str) -> bool {
    let w = word.trim_start_matches(['-', '+']);
    let w = w.trim_end_matches(['s', 'm', 'h', 'd']);
    !w.is_empty() && w.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Words after which the next word is a command again.
const SEPARATORS: &[&str] = &[
    "&&", "||", ";", "|", "&", "(", ")", "{", "}", "then", "do", "else",
];

/// The program name a word runs: its file name, lowercase, without a
/// Windows program extension or the quotes around it.
fn program_name(word: &str) -> String {
    let w = word.trim_matches(['"', '\'', '`', '(', ')']);
    let file = w
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(w)
        .to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1", ".cjs", ".js"] {
        if let Some(stem) = file.strip_suffix(ext) {
            return stem.to_owned();
        }
    }
    file
}

/// The ecosystem of the package manager `word` runs, if it runs one
/// (`pip3.12` and `npm-cli` count as `pip` and `npm`).
fn ecosystem_of(word: &str) -> Option<Ecosystem> {
    let name = program_name(word);
    let base = name.strip_suffix("-cli").unwrap_or(&name);
    let base = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    PROGRAMS
        .iter()
        .find(|(p, _)| *p == name || *p == base)
        .map(|(_, e)| *e)
}

/// The words of `words` split further on whitespace and shell separators,
/// each separator its own word.
fn tokens(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for w in words {
        let chars: Vec<char> = w.chars().collect();
        let mut cur = String::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            // A line break ends a command line, as `;` does.
            if matches!(c, '\n' | '\r') {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                if out.last().map(String::as_str) != Some(";") {
                    out.push(";".to_owned());
                }
            } else if c.is_whitespace() {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            } else if matches!(c, ';' | '|' | '&' | '(' | ')') {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                let mut sep = c.to_string();
                if matches!(c, '|' | '&') && chars.get(i + 1) == Some(&c) {
                    sep.push(c);
                    i += 1;
                }
                out.push(sep);
            } else {
                cur.push(c);
            }
            i += 1;
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The package managers a command line runs: a package manager at a
/// command position (the first word, or the first after a shell separator
/// or a line break, past variable assignments and wrappers such as
/// `cmd /c`, `sh -c`, `nice -n 10`, `env -u X` or `timeout 30s`, with
/// their options), or `python -m pip`.
pub fn ecosystems_in_command(words: &[String]) -> BTreeSet<Ecosystem> {
    let toks = tokens(words);
    let mut out = BTreeSet::new();
    let mut at_start = true;
    // The wrapper whose options may come next, and whether the next word is
    // the value of one of them.
    let mut wrapper: Option<String> = None;
    let mut value_next = false;
    for (i, t) in toks.iter().enumerate() {
        let lower = t.trim_matches(['"', '\'']).to_ascii_lowercase();
        if SEPARATORS.contains(&lower.as_str()) {
            at_start = true;
            wrapper = None;
            value_next = false;
            continue;
        }
        if !at_start {
            continue;
        }
        if value_next {
            value_next = false;
            continue;
        }
        // A wrapper's options first: `env -C dir` is not `cmd /c`.
        if let Some(w) = &wrapper {
            let option = t.trim_matches(['"', '\'']);
            if option.len() > 1 && option.starts_with('-') && !is_count(option) {
                value_next = !option.contains('=') && takes_value(w, option);
                continue;
            }
            if is_count(&lower) {
                continue;
            }
        }
        let program = program_name(t);
        if WRAPPERS.contains(&lower.as_str()) || WRAPPERS.contains(&program.as_str()) {
            wrapper = Some(program);
            continue;
        }
        if is_assignment(&lower) {
            continue;
        }
        if let Some(e) = ecosystem_of(t) {
            out.insert(e);
        } else if matches!(
            program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.'),
            "python" | "py"
        ) && toks.get(i + 1).is_some_and(|x| x.as_str() == "-m")
        {
            if let Some(e) = toks.get(i + 2).and_then(|m| ecosystem_of(m.as_str())) {
                out.insert(e);
            }
        }
        at_start = false;
        wrapper = None;
    }
    out
}

/// The package managers a script's text names anywhere. Broader than a
/// command line on purpose: a script that only mentions one covers a few
/// more files, which costs nothing; one that calls one in a way not parsed
/// here must not be missed.
pub fn ecosystems_in_script(text: &str) -> BTreeSet<Ecosystem> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '\\')))
        .filter(|w| !w.is_empty())
        .filter_map(ecosystem_of)
        .collect()
}

/// The files inside `root_real` the words of a command name, for a look at
/// whether they call a package manager.
fn named_scripts(root_real: &Path, cwd: &Path, words: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for t in tokens(words) {
        let t = t.trim_matches(['"', '\'']);
        let value = t.split_once('=').map_or(t, |(_, v)| v);
        if value.is_empty() || value.starts_with('-') {
            continue;
        }
        let p = Path::new(value);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        if let Ok(real) = std::fs::canonicalize(&full) {
            if real.is_file() && real.starts_with(root_real) && !out.contains(&real) {
                out.push(real);
            }
        }
    }
    out
}

/// At most `cap` bytes of `path`; `None` when it cannot be read or is
/// larger.
fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

/// The top of the repository `root_real` is in (the nearest folder with a
/// `.git`), if any.
fn repo_top(root_real: &Path) -> Option<PathBuf> {
    root_real
        .ancestors()
        .take(ANCESTOR_CAP)
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The folders whose dependency files a command in `cwd_real` uses: it and
/// each folder above it up to the repository's top (the project folder
/// when it is in no repository).
fn folder_chain(cwd_real: &Path, root_real: &Path) -> Vec<PathBuf> {
    let top = repo_top(root_real).unwrap_or_else(|| root_real.to_path_buf());
    if !cwd_real.starts_with(&top) {
        return vec![cwd_real.to_path_buf()];
    }
    cwd_real
        .ancestors()
        .take_while(|d| d.starts_with(&top))
        .take(ANCESTOR_CAP)
        .map(Path::to_path_buf)
        .collect()
}

fn joined(p: &Path) -> String {
    p.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The key of `path` in a set rooted at `root_real`: relative with `/`, and
/// for a file above the project (a workspace root) with a `../` per level.
fn key_for(root_real: &Path, path: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root_real) {
        return joined(rel);
    }
    let common = root_real
        .ancestors()
        .find(|a| path.starts_with(a))
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let ups = root_real
        .strip_prefix(&common)
        .map(|r| r.components().count())
        .unwrap_or(0);
    let rest = path
        .strip_prefix(&common)
        .map(joined)
        .unwrap_or_else(|_| path.display().to_string());
    format!("{}{rest}", "../".repeat(ups))
}

fn is_requirements(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    (n.starts_with("requirements") && n.ends_with(".txt")) || n == "constraints.txt"
}

/// The dependency files of `eco` that are in `dir`, by name.
fn present_files(eco: Ecosystem, dir: &Path) -> Vec<(String, PathBuf)> {
    let mut names: Vec<String> = eco
        .manifests()
        .iter()
        .chain(eco.lockfiles())
        .chain(eco.settings())
        .map(|s| (*s).to_owned())
        .collect();
    if eco == Ecosystem::Python {
        if let Ok(rd) = std::fs::read_dir(dir) {
            let mut reqs: Vec<String> = rd
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| is_requirements(n))
                .collect();
            reqs.sort();
            names.extend(reqs);
        }
    }
    names
        .into_iter()
        .filter_map(|n| {
            let p = dir.join(&n);
            p.is_file().then_some((n, p))
        })
        .collect()
}

/// Add to `set` the dependency files of a command run in `cwd` whose words
/// are `words`, when it runs a package manager (see the module docs). In
/// the nearest folder with a manifest, the lockfiles and settings that are
/// not there are recorded as missing, so one appearing later asks again.
/// Nothing is added for a command that runs no package manager.
pub fn add_dependency_files(set: &mut ContentSet, root: &Path, cwd: &Path, words: &[String]) {
    let Ok(root_real) = std::fs::canonicalize(root) else {
        return;
    };
    let cwd_real = std::fs::canonicalize(cwd).unwrap_or_else(|_| root_real.clone());
    let mut found = ecosystems_in_command(words);
    for script in named_scripts(&root_real, &cwd_real, words) {
        if let Some(bytes) = read_capped(&script, SCRIPT_SCAN_CAP) {
            found.extend(ecosystems_in_script(&String::from_utf8_lossy(&bytes)));
        }
    }
    for eco in found {
        let mut nearest = true;
        for dir in folder_chain(&cwd_real, &root_real) {
            let present = present_files(eco, &dir);
            if present.is_empty() {
                continue;
            }
            for (_, path) in &present {
                set.add_dependency_file(&key_for(&root_real, path), path, DEPENDENCY_FILE_CAP);
            }
            if nearest && present.iter().any(|(n, _)| eco.is_manifest(n)) {
                nearest = false;
                for name in eco.lockfiles().iter().chain(eco.settings()) {
                    let path = dir.join(name);
                    if !present.iter().any(|(_, p)| *p == path) {
                        set.add_dependency_missing(&key_for(&root_real, &path));
                    }
                }
            }
        }
    }
}

/// What kind of dependency file a key names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    PackageJson,
    NpmLock,
    PnpmLock,
    YarnLock,
    BunLock,
    BunLockb,
    CargoToml,
    CargoLock,
    PyProject,
    Requirements,
    UvLock,
    PoetryLock,
    Pipfile,
    PipfileLock,
    /// Code a package manager runs while installing (`setup.py`,
    /// `.pnpmfile.cjs`) or the settings beside it (`setup.cfg`).
    InstallCode,
    /// Package-manager settings (`.npmrc`, `.cargo/config.toml`, …).
    Settings,
}

impl Format {
    /// The format of the file `key` names.
    pub fn of(key: &str) -> Option<Format> {
        let name = key.rsplit('/').next().unwrap_or(key);
        Some(match name {
            "package.json" => Format::PackageJson,
            "package-lock.json" | "npm-shrinkwrap.json" => Format::NpmLock,
            "pnpm-lock.yaml" => Format::PnpmLock,
            "yarn.lock" => Format::YarnLock,
            "bun.lock" => Format::BunLock,
            "bun.lockb" => Format::BunLockb,
            "Cargo.toml" => Format::CargoToml,
            "Cargo.lock" => Format::CargoLock,
            "pyproject.toml" => Format::PyProject,
            "uv.lock" => Format::UvLock,
            "poetry.lock" => Format::PoetryLock,
            "Pipfile" => Format::Pipfile,
            "Pipfile.lock" => Format::PipfileLock,
            "setup.py" | "setup.cfg" | ".pnpmfile.cjs" => Format::InstallCode,
            ".npmrc"
            | ".yarnrc"
            | ".yarnrc.yml"
            | "pnpm-workspace.yaml"
            | "bunfig.toml"
            | "config.toml"
            | "config"
            | "pip.conf"
            | "uv.toml"
            | "poetry.toml" => Format::Settings,
            n if is_requirements(n) => Format::Requirements,
            _ => return None,
        })
    }

    /// What the prompt calls it.
    pub fn label(self) -> &'static str {
        match self {
            Format::PackageJson => "npm package manifest",
            Format::NpmLock => "npm lockfile",
            Format::PnpmLock => "pnpm lockfile",
            Format::YarnLock => "yarn lockfile",
            Format::BunLock => "bun lockfile",
            Format::BunLockb => "bun binary lockfile",
            Format::CargoToml => "Cargo manifest",
            Format::CargoLock => "Cargo lockfile",
            Format::PyProject => "Python project file",
            Format::Requirements => "pip requirements",
            Format::UvLock => "uv lockfile",
            Format::PoetryLock => "poetry lockfile",
            Format::Pipfile => "Pipfile",
            Format::PipfileLock => "Pipfile lockfile",
            Format::InstallCode => "code or settings run when the project is installed",
            Format::Settings => "package manager settings",
        }
    }

    pub fn is_lockfile(self) -> bool {
        matches!(
            self,
            Format::NpmLock
                | Format::PnpmLock
                | Format::YarnLock
                | Format::BunLock
                | Format::BunLockb
                | Format::CargoLock
                | Format::UvLock
                | Format::PoetryLock
                | Format::PipfileLock
        )
    }
}

/// Where a package comes from, when not from the default registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// As the prompt says it (credentials in it masked).
    pub text: String,
    /// Worth a warning (git, a URL, a local tarball, another registry), or
    /// only worth naming (a workspace member, a path crate).
    pub risky: bool,
    /// Packages from one other registry are named in one warning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl Source {
    fn risky(text: String) -> Source {
        Source {
            text,
            risky: true,
            group: None,
        }
    }

    fn grouped(group: String) -> Source {
        Source {
            text: group.clone(),
            risky: true,
            group: Some(group),
        }
    }

    fn local(text: String) -> Source {
        Source {
            text,
            risky: false,
            group: None,
        }
    }
}

/// One package as a dependency file lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pkg {
    pub name: String,
    /// The version (a lockfile) or the requirement (a manifest).
    pub version: String,
    /// Named by the project itself rather than pulled in by a package.
    #[serde(default)]
    pub direct: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// The lockfile says it runs a script when installed.
    #[serde(default)]
    pub install_script: bool,
    /// Downloaded without an integrity hash or checksum to check it by.
    #[serde(default)]
    pub no_integrity: bool,
}

/// A setting of a manifest or a settings file worth naming when it is new
/// or changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fact {
    /// What it is, as the prompt says it.
    pub what: String,
    /// Its value (credentials masked).
    pub value: String,
    pub warn: bool,
}

impl Fact {
    fn new(what: impl Into<String>, value: impl Into<String>, warn: bool) -> Fact {
        Fact {
            what: what.into(),
            value: value.into(),
            warn,
        }
    }
}

/// What a dependency file says, as far as the findings need it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepIndex {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<Pkg>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, Fact>,
    /// Why the file could not be read for findings. Never read as clean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_understood: Option<String>,
    /// What the format does not record (shown as it is).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl DepIndex {
    fn not_understood(why: impl Into<String>) -> DepIndex {
        DepIndex {
            not_understood: Some(why.into()),
            ..DepIndex::default()
        }
    }
}

const NPM_REGISTRIES: &[&str] = &[
    "https://registry.npmjs.org/",
    "https://registry.yarnpkg.com/",
];
const CARGO_REGISTRIES: &[&str] = &[
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];
const PYPI: &[&str] = &[
    "https://pypi.org/simple",
    "https://pypi.python.org/simple",
    "https://files.pythonhosted.org/",
];
/// `package.json` scripts npm, pnpm, yarn or bun run on install or pack.
const LIFECYCLE: &[&str] = &[
    "preinstall",
    "install",
    "postinstall",
    "prepublish",
    "preprepare",
    "prepare",
    "postprepare",
    "prepack",
    "postpack",
    "dependencies",
];
const NO_INSTALL_SCRIPTS_RECORDED: &str =
    "this lockfile format does not record which packages run install scripts: check new packages, or turn install scripts off (see the docs)";

/// `url` with the user and password of every `scheme://user:pass@host`
/// masked.
fn mask_userinfo(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(['/', ' ', '"', '\'', '#', '?', '\t'])
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str(MASK);
                out.push_str(&tail[at..end]);
            }
            None => out.push_str(&tail[..end]),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// A text the prompt shows: user info in URLs and secret-shaped spans
/// masked.
fn shown(text: &str) -> String {
    crate::credentials::mask_text(&mask_userinfo(text))
}

fn host_of(url: &str) -> String {
    let after = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = after.split(['/', '?', '#']).next().unwrap_or(after);
    authority.rsplit('@').next().unwrap_or(authority).to_owned()
}

/// Where a resolved URL or spec points, when not at one of `defaults`.
fn url_source(url: &str, defaults: &[&str]) -> Option<Source> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    if defaults.iter().any(|d| lower.starts_with(d)) {
        return None;
    }
    if lower.starts_with("git+")
        || lower.starts_with("git:")
        || lower.starts_with("git@")
        || lower.starts_with("github:")
        || lower.starts_with("gitlab:")
        || lower.starts_with("bitbucket:")
        || lower.starts_with("ssh://")
    {
        return Some(Source::risky(format!("git: {}", shown(u))));
    }
    if lower.starts_with("file:") || lower.starts_with("link:") || lower.starts_with("portal:") {
        return Some(Source::risky(format!("a local path: {}", shown(u))));
    }
    if lower.starts_with("http://") {
        return Some(Source::risky(format!("plain http: {}", shown(u))));
    }
    if lower.starts_with("https://") {
        return Some(Source::grouped(host_of(u)));
    }
    Some(Source::risky(format!("an unusual source: {}", shown(u))))
}

/// Where a `package.json` dependency spec points, when not at a registry.
fn npm_spec_source(spec: &str) -> Option<Source> {
    let s = spec.trim();
    let l = s.to_ascii_lowercase();
    if l.starts_with("workspace:") || l.starts_with("npm:") || l.starts_with("catalog:") {
        return None;
    }
    if l.starts_with("file:")
        || l.starts_with("link:")
        || l.starts_with("portal:")
        || s.starts_with("./")
        || s.starts_with("../")
        || s.starts_with('/')
        || s.starts_with("~/")
    {
        return Some(Source::risky(format!("a local path: {}", shown(s))));
    }
    if l.starts_with("http://")
        || l.starts_with("https://")
        || l.starts_with("git")
        || l.starts_with("github:")
        || l.starts_with("gitlab:")
        || l.starts_with("bitbucket:")
        || l.starts_with("ssh:")
    {
        return url_source(s, &[]);
    }
    // `owner/repo` is a GitHub shorthand.
    if s.contains('/') && !s.starts_with('@') && !s.contains(' ') {
        return Some(Source::risky(format!("git: GitHub {}", shown(s))));
    }
    None
}

/// A value as one line of a finding: a string as it is, anything else as
/// compact JSON, cut to a readable length.
fn compact_json(v: &serde_json::Value) -> String {
    let s = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
    cut(&s)
}

fn cut(s: &str) -> String {
    const MAX: usize = 300;
    if s.chars().count() <= MAX {
        return s.to_owned();
    }
    let head: String = s.chars().take(MAX).collect();
    format!("{head}…")
}

/// `name@version`: the name is everything before the first `@` that is not
/// the first character (`@scope/name@1.0.0`).
fn split_at_version(spec: &str) -> Option<(&str, &str)> {
    let i = spec.get(1..)?.find('@')? + 1;
    Some((&spec[..i], &spec[i + 1..]))
}

fn object_keys(v: Option<&serde_json::Value>) -> Vec<String> {
    v.and_then(serde_json::Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

fn parse_package_json(text: &str) -> DepIndex {
    let v: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return DepIndex::not_understood(format!("it is not valid JSON: {e}")),
    };
    let mut idx = DepIndex::default();
    if let Some(scripts) = v.get("scripts").and_then(serde_json::Value::as_object) {
        for (name, cmd) in scripts {
            if LIFECYCLE.contains(&name.as_str()) {
                idx.facts.insert(
                    format!("script:{name}"),
                    Fact::new(
                        format!("install-time script `{name}`"),
                        shown(&compact_json(cmd)),
                        true,
                    ),
                );
            }
        }
    }
    for field in [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ] {
        if let Some(deps) = v.get(field).and_then(serde_json::Value::as_object) {
            for (name, spec) in deps {
                let spec = spec.as_str().unwrap_or("");
                if spec.starts_with("workspace:") {
                    continue;
                }
                idx.packages.push(Pkg {
                    name: name.clone(),
                    version: spec.to_owned(),
                    direct: true,
                    source: npm_spec_source(spec),
                    ..Pkg::default()
                });
            }
        }
    }
    for (key, what, warn) in [
        ("packageManager", "package manager pin", true),
        (
            "trustedDependencies",
            "packages allowed to run install scripts",
            true,
        ),
        ("overrides", "dependency overrides", false),
        ("resolutions", "dependency resolutions", false),
    ] {
        if let Some(x) = v.get(key) {
            idx.facts.insert(
                key.to_owned(),
                Fact::new(what, shown(&compact_json(x)), warn),
            );
        }
    }
    if let Some(p) = v.get("pnpm") {
        for (key, what, warn) in [
            (
                "onlyBuiltDependencies",
                "packages allowed to run install scripts",
                true,
            ),
            (
                "neverBuiltDependencies",
                "packages kept from running install scripts",
                false,
            ),
            ("overrides", "dependency overrides", false),
        ] {
            if let Some(x) = p.get(key) {
                idx.facts.insert(
                    format!("pnpm.{key}"),
                    Fact::new(what, shown(&compact_json(x)), warn),
                );
            }
        }
    }
    idx
}

fn parse_npm_lock(text: &str) -> DepIndex {
    let v: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return DepIndex::not_understood(format!("it is not valid JSON: {e}")),
    };
    let Some(pkgs) = v.get("packages").and_then(serde_json::Value::as_object) else {
        let version = v
            .get("lockfileVersion")
            .map_or_else(|| "unknown".to_owned(), |x| x.to_string());
        return DepIndex::not_understood(format!(
            "lockfile version {version} has no `packages` list; only versions 2 and 3 are read"
        ));
    };
    let mut direct: BTreeSet<String> = BTreeSet::new();
    if let Some(root) = pkgs.get("") {
        for field in [
            "dependencies",
            "devDependencies",
            "optionalDependencies",
            "peerDependencies",
        ] {
            direct.extend(object_keys(root.get(field)));
        }
    }
    let mut idx = DepIndex::default();
    for (path, entry) in pkgs {
        // The project itself, and a workspace member's own folder.
        if path.is_empty() || !path.contains("node_modules/") {
            continue;
        }
        let Some(e) = entry.as_object() else {
            continue;
        };
        let flag = |k: &str| e.get(k).and_then(serde_json::Value::as_bool) == Some(true);
        if flag("link") || flag("inBundle") {
            continue;
        }
        let name = e
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                path.rsplit("node_modules/")
                    .next()
                    .unwrap_or(path)
                    .to_owned()
            });
        let version = e
            .get("version")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let resolved = e.get("resolved").and_then(serde_json::Value::as_str);
        let tarball =
            resolved.is_some_and(|r| r.starts_with("http://") || r.starts_with("https://"));
        let has_integrity = matches!(
            e.get("integrity").and_then(serde_json::Value::as_str),
            Some(s) if !s.is_empty()
        );
        idx.packages.push(Pkg {
            direct: *path == format!("node_modules/{name}") && direct.contains(&name),
            source: resolved.and_then(|r| url_source(r, NPM_REGISTRIES)),
            install_script: flag("hasInstallScript"),
            no_integrity: tarball && !has_integrity,
            name,
            version,
        });
    }
    idx
}

fn yaml_str(v: &crate::yaml::Value) -> Option<String> {
    match v {
        crate::yaml::Value::String(s) => Some(s.clone()),
        crate::yaml::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn yaml_keys(v: Option<&crate::yaml::Value>) -> Vec<String> {
    v.and_then(crate::yaml::Value::as_mapping)
        .map(|m| m.keys().filter_map(yaml_str).collect())
        .unwrap_or_default()
}

/// The name and version in a pnpm `packages:` key (`/name@1.0.0(peer)`,
/// `name@1.0.0`, or before version 6 `/name/1.0.0_peer`).
fn pnpm_key(key: &str, v5: bool) -> Option<(String, String)> {
    let k = key.trim_start_matches('/');
    if v5 {
        let k = k.split('_').next().unwrap_or(k);
        let i = k.rfind('/')?;
        return Some((k[..i].to_owned(), k[i + 1..].to_owned()));
    }
    let k = k.split('(').next().unwrap_or(k);
    let (name, version) = split_at_version(k)?;
    Some((name.to_owned(), version.to_owned()))
}

fn parse_pnpm_lock(text: &str) -> DepIndex {
    let v: crate::yaml::Value = match crate::yaml::from_lockfile_str(text) {
        Ok(v) => v,
        Err(e) => return DepIndex::not_understood(format!("it is not valid YAML: {e}")),
    };
    if !v.is_mapping() {
        return DepIndex::not_understood("it is not a pnpm lockfile");
    }
    let version = v
        .get("lockfileVersion")
        .and_then(yaml_str)
        .unwrap_or_default();
    let major: u32 = version
        .split('.')
        .next()
        .and_then(|m| m.trim_matches(['\'', '"']).parse().ok())
        .unwrap_or(0);
    if major == 0 {
        return DepIndex::not_understood(format!(
            "lockfile version `{version}` is not one this reads"
        ));
    }
    let mut direct: BTreeSet<String> = BTreeSet::new();
    let fields = ["dependencies", "devDependencies", "optionalDependencies"];
    match v.get("importers").and_then(crate::yaml::Value::as_mapping) {
        Some(importers) => {
            for (_, imp) in importers {
                for f in fields {
                    direct.extend(yaml_keys(imp.get(f)));
                }
            }
        }
        None => {
            for f in fields {
                direct.extend(yaml_keys(v.get(f)));
            }
        }
    }
    let mut idx = DepIndex::default();
    if major >= 9 {
        idx.notes.push(NO_INSTALL_SCRIPTS_RECORDED.to_owned());
    }
    let Some(pkgs) = v.get("packages").and_then(crate::yaml::Value::as_mapping) else {
        return idx;
    };
    for (k, e) in pkgs {
        let Some(key) = yaml_str(k) else { continue };
        let Some((name, version)) = pnpm_key(&key, major < 6) else {
            idx.not_understood = Some(format!(
                "the package key `{}` is not one this reads",
                shown(&key)
            ));
            continue;
        };
        let res = e.get("resolution");
        let get = |f: &str| res.and_then(|r| r.get(f)).and_then(yaml_str);
        let source = if let Some(t) = get("tarball") {
            url_source(&t, NPM_REGISTRIES)
        } else if get("type").as_deref() == Some("git") || get("repo").is_some() {
            Some(Source::risky(format!(
                "git: {}{}",
                shown(&get("repo").unwrap_or_default()),
                get("commit").map(|c| format!("#{c}")).unwrap_or_default()
            )))
        } else {
            get("directory").map(|d| Source::risky(format!("a local path: {}", shown(&d))))
        };
        let git_or_local = source.as_ref().is_some_and(|s| s.group.is_none());
        idx.packages.push(Pkg {
            direct: direct.contains(&name),
            no_integrity: get("integrity").is_none() && !git_or_local,
            install_script: e.get("requiresBuild").and_then(crate::yaml::Value::as_bool)
                == Some(true),
            source,
            name,
            version,
        });
    }
    idx
}

fn parse_yarn_lock(text: &str) -> DepIndex {
    if text.lines().any(|l| l.starts_with("__metadata:")) {
        parse_yarn_berry(text)
    } else {
        parse_yarn_classic(text)
    }
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_owned()
}

fn parse_yarn_classic(text: &str) -> DepIndex {
    struct Entry {
        name: String,
        version: String,
        resolved: Option<String>,
        integrity: bool,
    }
    let mut idx = DepIndex::default();
    let mut entries: Vec<Entry> = Vec::new();
    let mut content = false;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        content = true;
        if !line.starts_with(' ') && line.ends_with(':') {
            let first = line
                .trim_end_matches(':')
                .split(',')
                .next()
                .map(unquote)
                .unwrap_or_default();
            let name = match split_at_version(&first) {
                Some((n, _)) => n.to_owned(),
                None => first.clone(),
            };
            entries.push(Entry {
                name,
                version: String::new(),
                resolved: None,
                integrity: false,
            });
            continue;
        }
        let Some(cur) = entries.last_mut() else {
            continue;
        };
        if line.starts_with("  ") && !line.starts_with("   ") {
            if let Some(v) = t.strip_prefix("version ") {
                cur.version = unquote(v);
            } else if let Some(r) = t.strip_prefix("resolved ") {
                cur.resolved = Some(unquote(r));
            } else if t.starts_with("integrity ") {
                cur.integrity = true;
            }
        }
    }
    if content && entries.is_empty() {
        return DepIndex::not_understood("no entries were found in it");
    }
    for e in entries {
        let url = e
            .resolved
            .as_deref()
            .map(|r| r.split('#').next().unwrap_or(r).to_owned());
        let tarball = url
            .as_deref()
            .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"));
        idx.packages.push(Pkg {
            source: url.as_deref().and_then(|u| url_source(u, NPM_REGISTRIES)),
            no_integrity: tarball && !e.integrity,
            name: e.name,
            version: e.version,
            ..Pkg::default()
        });
    }
    idx
}

fn parse_yarn_berry(text: &str) -> DepIndex {
    let v: crate::yaml::Value = match crate::yaml::from_lockfile_str(text) {
        Ok(v) => v,
        Err(e) => return DepIndex::not_understood(format!("it is not valid YAML: {e}")),
    };
    let Some(map) = v.as_mapping() else {
        return DepIndex::not_understood("it is not a yarn lockfile");
    };
    let mut idx = DepIndex::default();
    idx.notes.push(NO_INSTALL_SCRIPTS_RECORDED.to_owned());
    let mut direct: BTreeSet<String> = BTreeSet::new();
    let mut found: Vec<(String, String, String, String, bool)> = Vec::new();
    for (k, e) in map {
        if yaml_str(k).as_deref() == Some("__metadata") {
            continue;
        }
        let Some(resolution) = e.get("resolution").and_then(yaml_str) else {
            continue;
        };
        let Some((name, rest)) = split_at_version(&resolution) else {
            continue;
        };
        let protocol = rest.split(':').next().unwrap_or("").to_owned();
        if protocol == "workspace" {
            for f in ["dependencies", "devDependencies", "optionalDependencies"] {
                direct.extend(yaml_keys(e.get(f)));
            }
            continue;
        }
        let version = e.get("version").and_then(yaml_str).unwrap_or_default();
        let checksum = e.get("checksum").is_some();
        found.push((
            name.to_owned(),
            version,
            protocol,
            rest.to_owned(),
            checksum,
        ));
    }
    for (name, version, protocol, rest, checksum) in found {
        let source = match protocol.as_str() {
            "npm" => None,
            "patch" => Some(Source::local("a local patch".to_owned())),
            "link" | "portal" | "file" => {
                Some(Source::risky(format!("a local path: {}", shown(&rest))))
            }
            _ => url_source(&rest, &[]),
        };
        idx.packages.push(Pkg {
            direct: direct.contains(&name),
            no_integrity: protocol == "npm" && !checksum,
            source,
            name,
            version,
            ..Pkg::default()
        });
    }
    idx
}

/// `text` with the commas JSON does not allow before `}` and `]` removed
/// (bun writes them), strings left alone.
fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut in_string, mut escaped) = (false, false);
    for (i, &c) in chars.iter().enumerate() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
        } else if c == ',' {
            let next = chars[i + 1..].iter().find(|n| !n.is_whitespace());
            if matches!(next.copied(), Some('}' | ']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn parse_bun_lock(text: &str) -> DepIndex {
    let v: serde_json::Value = match serde_json::from_str(&strip_trailing_commas(text)) {
        Ok(v) => v,
        Err(e) => return DepIndex::not_understood(format!("it is not valid JSON: {e}")),
    };
    let Some(pkgs) = v.get("packages").and_then(serde_json::Value::as_object) else {
        return DepIndex::not_understood("it has no `packages` list");
    };
    let mut direct: BTreeSet<String> = BTreeSet::new();
    if let Some(ws) = v.get("workspaces").and_then(serde_json::Value::as_object) {
        for w in ws.values() {
            for f in [
                "dependencies",
                "devDependencies",
                "optionalDependencies",
                "peerDependencies",
            ] {
                direct.extend(object_keys(w.get(f)));
            }
        }
    }
    let mut idx = DepIndex::default();
    idx.notes.push(NO_INSTALL_SCRIPTS_RECORDED.to_owned());
    for entry in pkgs.values() {
        let Some(a) = entry.as_array() else {
            continue;
        };
        let Some((name, spec)) = a
            .first()
            .and_then(serde_json::Value::as_str)
            .and_then(split_at_version)
        else {
            idx.not_understood =
                Some("an entry of its `packages` list is not one this reads".into());
            continue;
        };
        if spec.starts_with("workspace:") {
            continue;
        }
        let registry = a.get(1).and_then(serde_json::Value::as_str);
        let (source, registry_package) = if spec.contains(':') {
            (
                npm_spec_source(spec).or_else(|| url_source(spec, &[])),
                false,
            )
        } else {
            match registry {
                Some(r) if !r.is_empty() => (url_source(r, NPM_REGISTRIES), true),
                _ => (None, true),
            }
        };
        let has_integrity = a
            .iter()
            .skip(2)
            .filter_map(serde_json::Value::as_str)
            .any(|s| s.starts_with("sha"));
        idx.packages.push(Pkg {
            name: name.to_owned(),
            version: spec.to_owned(),
            direct: direct.contains(name),
            source,
            no_integrity: registry_package && !has_integrity,
            ..Pkg::default()
        });
    }
    idx
}

fn toml_table(text: &str) -> Result<toml::Table, DepIndex> {
    text.parse().map_err(|e: toml::de::Error| {
        DepIndex::not_understood(format!("it is not valid TOML: {}", e.message()))
    })
}

fn toml_text(v: &toml::Value) -> String {
    cut(&shown(&match v {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    }))
}

fn cargo_deps(v: Option<&toml::Value>, out: &mut Vec<Pkg>) {
    let Some(tab) = v.and_then(toml::Value::as_table) else {
        return;
    };
    for (name, spec) in tab {
        let (version, source) = match spec {
            toml::Value::String(s) => (s.clone(), None),
            toml::Value::Table(d) => {
                let s = |k: &str| d.get(k).and_then(toml::Value::as_str);
                let source = if let Some(g) = s("git") {
                    let pin = s("rev").or(s("tag")).or(s("branch"));
                    Some(Source::risky(format!(
                        "git: {}{}",
                        shown(g),
                        pin.map(|p| format!(" ({p})")).unwrap_or_default()
                    )))
                } else if let Some(r) = s("registry") {
                    Some(Source::grouped(format!("the `{r}` registry")))
                } else {
                    s("path").map(|p| Source::local(format!("a local path: {p}")))
                };
                (s("version").unwrap_or("").to_owned(), source)
            }
            _ => (String::new(), None),
        };
        out.push(Pkg {
            name: name.clone(),
            version,
            direct: true,
            source,
            ..Pkg::default()
        });
    }
}

fn parse_cargo_toml(text: &str, path: Option<&Path>) -> DepIndex {
    let t = match toml_table(text) {
        Ok(t) => t,
        Err(idx) => return idx,
    };
    let mut idx = DepIndex::default();
    if let Some(pkg) = t.get("package").and_then(toml::Value::as_table) {
        match pkg.get("build") {
            Some(toml::Value::String(s)) => {
                idx.facts.insert(
                    "build".into(),
                    Fact::new(
                        "build script (runs when the crate is built)",
                        s.clone(),
                        true,
                    ),
                );
            }
            Some(toml::Value::Boolean(false)) => {}
            _ => {
                if path
                    .and_then(Path::parent)
                    .is_some_and(|d| d.join("build.rs").is_file())
                {
                    idx.facts.insert(
                        "build".into(),
                        Fact::new(
                            "build script (runs when the crate is built)",
                            "build.rs",
                            true,
                        ),
                    );
                }
            }
        }
    }
    cargo_deps(t.get("dependencies"), &mut idx.packages);
    cargo_deps(t.get("dev-dependencies"), &mut idx.packages);
    if let Some(ws) = t.get("workspace").and_then(toml::Value::as_table) {
        cargo_deps(ws.get("dependencies"), &mut idx.packages);
    }
    let mut build_deps: Vec<&toml::Table> = Vec::new();
    if let Some(b) = t.get("build-dependencies").and_then(toml::Value::as_table) {
        build_deps.push(b);
    }
    if let Some(targets) = t.get("target").and_then(toml::Value::as_table) {
        for tt in targets.values() {
            cargo_deps(tt.get("dependencies"), &mut idx.packages);
            if let Some(b) = tt.get("build-dependencies").and_then(toml::Value::as_table) {
                build_deps.push(b);
            }
        }
    }
    for b in build_deps {
        for (name, spec) in b {
            idx.facts.insert(
                format!("build-dependency:{name}"),
                Fact::new(format!("build dependency `{name}`"), toml_text(spec), true),
            );
        }
    }
    for sec in ["patch", "replace"] {
        if let Some(p) = t.get(sec).and_then(toml::Value::as_table) {
            for (src, entries) in p {
                match entries.as_table() {
                    Some(e) if sec == "patch" => {
                        for (name, spec) in e {
                            idx.facts.insert(
                                format!("patch:{src}:{name}"),
                                Fact::new(
                                    format!("`[patch]` replacing `{name}` from {src}"),
                                    toml_text(spec),
                                    true,
                                ),
                            );
                        }
                    }
                    _ => {
                        idx.facts.insert(
                            format!("{sec}:{src}"),
                            Fact::new(format!("`[{sec}]` of `{src}`"), toml_text(entries), true),
                        );
                    }
                }
            }
        }
    }
    idx
}

fn parse_cargo_lock(text: &str) -> DepIndex {
    let t = match toml_table(text) {
        Ok(t) => t,
        Err(idx) => return idx,
    };
    let mut idx = DepIndex::default();
    let Some(arr) = t.get("package").and_then(toml::Value::as_array) else {
        return idx;
    };
    // Lockfiles before version 2 keep checksums in `[metadata]`.
    let old_checksums = t.get("metadata").is_some();
    let mut direct: BTreeSet<String> = BTreeSet::new();
    for p in arr {
        if p.get("source").is_none() {
            for d in p
                .get("dependencies")
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(name) = d.as_str().and_then(|s| s.split_whitespace().next()) {
                    direct.insert(name.to_owned());
                }
            }
        }
    }
    for p in arr {
        let s = |k: &str| p.get(k).and_then(toml::Value::as_str);
        let Some(name) = s("name") else {
            idx.not_understood = Some("a `[[package]]` without a name".into());
            continue;
        };
        let source = match s("source") {
            None => Some(Source::local(
                "a local path (a workspace member or a path dependency)".to_owned(),
            )),
            Some(src) if CARGO_REGISTRIES.iter().any(|d| src.starts_with(d)) => None,
            Some(src) if src.starts_with("git+") => {
                Some(Source::risky(format!("git: {}", shown(src))))
            }
            Some(src) => Some(Source::grouped(format!(
                "registry {}",
                shown(
                    src.trim_start_matches("registry+")
                        .trim_start_matches("sparse+")
                )
            ))),
        };
        let registry =
            s("source").is_some_and(|x| x.starts_with("registry+") || x.starts_with("sparse+"));
        idx.packages.push(Pkg {
            name: name.to_owned(),
            version: s("version").unwrap_or("").to_owned(),
            direct: s("source").is_some() && direct.contains(name),
            no_integrity: registry && s("checksum").is_none() && !old_checksums,
            source,
            ..Pkg::default()
        });
    }
    idx
}

/// A PEP 508 requirement (`name[extra]>=1.0; marker`, `name @ url`).
fn requirement(spec: &str, direct: bool) -> Option<Pkg> {
    let s = spec.split(';').next().unwrap_or("").trim();
    if s.is_empty() {
        return None;
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(s.len());
    let name = s[..end].to_ascii_lowercase().replace('_', "-");
    if name.is_empty() {
        return None;
    }
    let mut rest = s[end..].trim();
    if rest.starts_with('[') {
        rest = rest.split_once(']').map_or("", |(_, r)| r).trim();
    }
    if let Some(url) = rest.strip_prefix('@') {
        return Some(Pkg {
            name,
            direct,
            source: url_source(url.trim(), PYPI),
            ..Pkg::default()
        });
    }
    let version = rest.split(" --").next().unwrap_or("").trim().to_owned();
    Some(Pkg {
        name,
        version,
        direct,
        ..Pkg::default()
    })
}

fn parse_requirements(text: &str) -> DepIndex {
    let mut idx = DepIndex::default();
    let mut lines: Vec<String> = Vec::new();
    let mut logical = String::new();
    for raw in text.lines() {
        if let Some(cont) = raw.strip_suffix('\\') {
            logical.push_str(cont);
            logical.push(' ');
            continue;
        }
        logical.push_str(raw);
        lines.push(std::mem::take(&mut logical));
    }
    if !logical.is_empty() {
        lines.push(logical);
    }
    for line in lines {
        let l = if line.trim_start().starts_with('#') {
            ""
        } else {
            line.split(" #").next().unwrap_or("")
        };
        let l = l.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with('-') {
            let (opt, val) = match l.split_once(|c: char| c == '=' || c.is_whitespace()) {
                Some((o, v)) => (o, v.trim()),
                None => (l, ""),
            };
            match opt {
                "-i" | "--index-url" | "--extra-index-url" | "-f" | "--find-links"
                | "--trusted-host" | "--no-index" => {
                    let value = shown(val);
                    idx.facts.insert(
                        format!("option:{opt}:{value}"),
                        Fact::new(format!("pip option `{opt}`"), value, true),
                    );
                }
                "-r" | "--requirement" | "-c" | "--constraint" => {
                    idx.facts.insert(
                        format!("include:{val}"),
                        Fact::new("another requirements file it reads", val, false),
                    );
                }
                "-e" | "--editable" => {
                    let name = val.split("#egg=").nth(1).unwrap_or(val).to_owned();
                    let source = if val.contains("://") || val.starts_with("git+") {
                        url_source(val, PYPI)
                    } else {
                        Some(Source::local(format!("a local path: {val}")))
                    };
                    idx.packages.push(Pkg {
                        name,
                        direct: true,
                        source,
                        ..Pkg::default()
                    });
                }
                _ => {}
            }
            continue;
        }
        if l.contains("://") && !l.contains(" @ ") {
            let url = l.split_whitespace().next().unwrap_or(l);
            let name = url
                .split("#egg=")
                .nth(1)
                .map(str::to_owned)
                .unwrap_or_else(|| shown(url));
            idx.packages.push(Pkg {
                name,
                direct: true,
                source: url_source(url, PYPI),
                ..Pkg::default()
            });
            continue;
        }
        if let Some(p) = requirement(l, true) {
            idx.packages.push(p);
        }
    }
    idx
}

/// Package indexes a TOML array of `{ name, url }` tables names.
fn index_facts(v: Option<&toml::Value>, what: &str, idx: &mut DepIndex) {
    for s in v.and_then(toml::Value::as_array).into_iter().flatten() {
        let name = s.get("name").and_then(toml::Value::as_str).unwrap_or("");
        let url = s.get("url").and_then(toml::Value::as_str).unwrap_or("");
        idx.facts.insert(
            format!("index:{what}:{name}"),
            Fact::new(format!("{what} `{name}`"), shown(url), true),
        );
    }
}

/// The packages of a poetry or Pipfile style table (`name = "spec"` or
/// `name = { version, git, path, url }`).
fn table_deps(v: Option<&toml::Value>, out: &mut Vec<Pkg>) {
    for (name, spec) in v.and_then(toml::Value::as_table).into_iter().flatten() {
        if name == "python" {
            continue;
        }
        let (version, source) = match spec {
            toml::Value::String(s) => (s.clone(), None),
            toml::Value::Table(d) => {
                let s = |k: &str| d.get(k).and_then(toml::Value::as_str);
                let source = if let Some(g) = s("git") {
                    Some(Source::risky(format!("git: {}", shown(g))))
                } else if let Some(u) = s("url").or(s("file")) {
                    url_source(u, PYPI)
                } else {
                    s("path").map(|p| Source::local(format!("a local path: {p}")))
                };
                (s("version").unwrap_or("").to_owned(), source)
            }
            _ => (String::new(), None),
        };
        out.push(Pkg {
            name: name.clone(),
            version,
            direct: true,
            source,
            ..Pkg::default()
        });
    }
}

fn parse_pyproject(text: &str) -> DepIndex {
    let t = match toml_table(text) {
        Ok(t) => t,
        Err(idx) => return idx,
    };
    let mut idx = DepIndex::default();
    if let Some(bs) = t.get("build-system").and_then(toml::Value::as_table) {
        if let Some(b) = bs.get("build-backend") {
            idx.facts.insert(
                "build-backend".into(),
                Fact::new(
                    "build backend (runs when the project is installed)",
                    toml_text(b),
                    true,
                ),
            );
        }
        if let Some(r) = bs.get("requires") {
            idx.facts.insert(
                "build-requires".into(),
                Fact::new("build requirements", toml_text(r), true),
            );
        }
    }
    if let Some(p) = t.get("project").and_then(toml::Value::as_table) {
        let mut lists: Vec<&toml::Value> = p.get("dependencies").into_iter().collect();
        if let Some(opt) = p
            .get("optional-dependencies")
            .and_then(toml::Value::as_table)
        {
            lists.extend(opt.values());
        }
        for list in lists {
            for d in list.as_array().into_iter().flatten() {
                if let Some(pkg) = d.as_str().and_then(|s| requirement(s, true)) {
                    idx.packages.push(pkg);
                }
            }
        }
    }
    let tool = t.get("tool");
    if let Some(poetry) = tool.and_then(|x| x.get("poetry")) {
        table_deps(poetry.get("dependencies"), &mut idx.packages);
        table_deps(poetry.get("dev-dependencies"), &mut idx.packages);
        for g in poetry
            .get("group")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|m| m.values())
        {
            table_deps(g.get("dependencies"), &mut idx.packages);
        }
        index_facts(poetry.get("source"), "package index", &mut idx);
    }
    if let Some(uv) = tool.and_then(|x| x.get("uv")) {
        index_facts(uv.get("index"), "package index", &mut idx);
        for (name, src) in uv
            .get("sources")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flatten()
        {
            idx.facts.insert(
                format!("uv.source:{name}"),
                Fact::new(format!("where `{name}` comes from"), toml_text(src), true),
            );
        }
    }
    idx
}

fn parse_pipfile(text: &str) -> DepIndex {
    let t = match toml_table(text) {
        Ok(t) => t,
        Err(idx) => return idx,
    };
    let mut idx = DepIndex::default();
    index_facts(t.get("source"), "package index", &mut idx);
    table_deps(t.get("packages"), &mut idx.packages);
    table_deps(t.get("dev-packages"), &mut idx.packages);
    idx
}

fn parse_pipfile_lock(text: &str) -> DepIndex {
    let v: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return DepIndex::not_understood(format!("it is not valid JSON: {e}")),
    };
    let mut idx = DepIndex::default();
    for s in v
        .pointer("/_meta/sources")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = s
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let url = s
            .get("url")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        idx.facts.insert(
            format!("index:package index:{name}"),
            Fact::new(format!("package index `{name}`"), shown(url), true),
        );
    }
    for section in ["default", "develop"] {
        for (name, e) in v
            .get(section)
            .and_then(serde_json::Value::as_object)
            .into_iter()
            .flatten()
        {
            let s = |k: &str| e.get(k).and_then(serde_json::Value::as_str);
            let source = if let Some(g) = s("git") {
                Some(Source::risky(format!("git: {}", shown(g))))
            } else if let Some(u) = s("file") {
                url_source(u, PYPI)
            } else {
                s("path").map(|p| Source::local(format!("a local path: {p}")))
            };
            let hashes = e
                .get("hashes")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|h| !h.is_empty());
            idx.packages.push(Pkg {
                name: name.clone(),
                version: s("version").unwrap_or("").to_owned(),
                no_integrity: source.is_none() && !hashes,
                source,
                ..Pkg::default()
            });
        }
    }
    idx
}

fn parse_uv_lock(text: &str) -> DepIndex {
    let t = match toml_table(text) {
        Ok(t) => t,
        Err(idx) => return idx,
    };
    let mut idx = DepIndex::default();
    let Some(arr) = t.get("package").and_then(toml::Value::as_array) else {
        return idx;
    };
    let is_project = |p: &toml::Value| {
        let src = p.get("source");
        ["editable", "virtual"]
            .iter()
            .any(|k| src.and_then(|s| s.get(*k)).and_then(toml::Value::as_str) == Some("."))
    };
    let mut direct: BTreeSet<String> = BTreeSet::new();
    for p in arr.iter().filter(|p| is_project(p)) {
        for d in p
            .get("dependencies")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(n) = d.get("name").and_then(toml::Value::as_str) {
                direct.insert(n.to_owned());
            }
        }
    }
    for p in arr.iter().filter(|p| !is_project(p)) {
        let Some(name) = p.get("name").and_then(toml::Value::as_str) else {
            idx.not_understood = Some("a `[[package]]` without a name".into());
            continue;
        };
        let src = p.get("source").and_then(toml::Value::as_table);
        let s = |k: &str| src.and_then(|t| t.get(k)).and_then(toml::Value::as_str);
        let (source, registry) = if let Some(r) = s("registry") {
            (url_source(r, PYPI), true)
        } else if let Some(g) = s("git") {
            (Some(Source::risky(format!("git: {}", shown(g)))), false)
        } else if let Some(u) = s("url") {
            (url_source(u, PYPI), false)
        } else if let Some(l) = s("path")
            .or(s("directory"))
            .or(s("editable"))
            .or(s("virtual"))
        {
            (Some(Source::local(format!("a local path: {l}"))), false)
        } else {
            (None, true)
        };
        let hashed = p.get("sdist").and_then(|x| x.get("hash")).is_some()
            || p.get("wheels")
                .and_then(toml::Value::as_array)
                .is_some_and(|w| w.iter().any(|x| x.get("hash").is_some()));
        idx.packages.push(Pkg {
            name: name.to_owned(),
            version: p
                .get("version")
                .and_then(toml::Value::as_str)
                .unwrap_or("")
                .to_owned(),
            direct: direct.contains(name),
            no_integrity: registry && !hashed,
            source,
            ..Pkg::default()
        });
    }
    idx
}

fn parse_poetry_lock(text: &str) -> DepIndex {
    let t = match toml_table(text) {
        Ok(t) => t,
        Err(idx) => return idx,
    };
    let mut idx = DepIndex::default();
    let old_files = t
        .get("metadata")
        .and_then(|m| m.get("files"))
        .and_then(toml::Value::as_table);
    for p in t
        .get("package")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = p.get("name").and_then(toml::Value::as_str) else {
            idx.not_understood = Some("a `[[package]]` without a name".into());
            continue;
        };
        let src = p.get("source");
        let s = |k: &str| src.and_then(|x| x.get(k)).and_then(toml::Value::as_str);
        let source = match s("type") {
            None => None,
            Some("git") => Some(Source::risky(format!(
                "git: {}",
                shown(s("url").unwrap_or(""))
            ))),
            Some("directory") | Some("file") => Some(Source::risky(format!(
                "a local path: {}",
                shown(s("url").unwrap_or(""))
            ))),
            Some("url") => url_source(s("url").unwrap_or(""), PYPI),
            Some(_) => s("url").and_then(|u| url_source(u, PYPI)),
        };
        let files = p
            .get("files")
            .and_then(toml::Value::as_array)
            .is_some_and(|f| !f.is_empty())
            || old_files.is_some_and(|f| f.contains_key(name));
        idx.packages.push(Pkg {
            name: name.to_owned(),
            version: p
                .get("version")
                .and_then(toml::Value::as_str)
                .unwrap_or("")
                .to_owned(),
            no_integrity: source.is_none() && !files,
            source,
            ..Pkg::default()
        });
    }
    idx
}

/// Key words that make a setting worth naming: where packages come from,
/// whether install scripts run, how downloads are checked.
const SETTING_WORDS: &[&str] = &[
    "registry",
    "index",
    "replace-with",
    "script",
    "strict-ssl",
    "cafile",
    "ca-file",
    "proxy",
    "git",
    "source",
    "trusted",
    "built",
    "hook",
    "release-age",
    "releaseage",
    "exclude-newer",
];

/// The key and value of a settings line (`key=value`, `key: value`,
/// `key = value`, `key value`); the value is the rest of the line.
fn setting_split(t: &str) -> Option<(&str, &str)> {
    if t.starts_with('#') || t.starts_with(';') {
        return None;
    }
    let eq = t.find('=');
    let colon = t
        .match_indices(':')
        .map(|(i, _)| i)
        .find(|&i| t[i + 1..].is_empty() || t[i + 1..].starts_with([' ', '\t']));
    let at = match (eq, colon) {
        (Some(e), Some(c)) if c < e => c,
        (Some(e), _) => e,
        (None, Some(c)) => c,
        (None, None) => t.find([' ', '\t'])?,
    };
    let key = &t[..at];
    if key.trim().is_empty() {
        return None;
    }
    Some((key, t[at + 1..].trim_start()))
}

/// Key names that hold a credential wherever they appear.
const SECRET_KEYS: &[&str] = &[
    "_auth",
    "_authtoken",
    "authtoken",
    "_password",
    "password",
    "token",
    "npmauthtoken",
    "npmauthident",
    "npmpassword",
    "secret",
    "api_key",
    "apikey",
    "access_token",
    "auth_token",
];
/// Parts of a key name that make it a credential in a settings file.
const SECRET_KEY_PARTS: &[&str] = &[
    "auth",
    "token",
    "password",
    "passwd",
    "secret",
    "credential",
    "apikey",
    "api_key",
    "api-key",
];

/// Whether `key` names a credential. In a settings file any key with a
/// credential-like part counts (`//registry/:_authToken`,
/// `npmAuthIdent`); elsewhere only the exact names, so a package called
/// `js-tokens` stays readable.
fn is_secret_key(key: &str, settings: bool) -> bool {
    let k = key
        .trim()
        .trim_matches(['"', '\'', '-', ' '])
        .to_ascii_lowercase();
    let last = k.rsplit([':', '.', '/']).next().unwrap_or(&k);
    SECRET_KEYS.contains(&last)
        || (settings
            && SECRET_KEY_PARTS.iter().any(|p| k.contains(p))
            && !k.contains("always-auth"))
}

/// `text` as a prompt may show it and the app may keep it: the value of
/// every credential-named key replaced by `••••` (a YAML block value
/// under one too), the user and password in URLs masked, and in a settings
/// file (`settings`) every other secret-shaped span as well. The trust
/// covers the raw bytes; only what is shown is masked.
pub fn mask_dependency_text(text: &str, settings: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut block: Option<usize> = None;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let ending = &line[body.len()..];
        let trimmed = body.trim_start();
        let indent = body.len() - trimmed.len();
        if let Some(b) = block {
            if !trimmed.is_empty() && indent > b {
                out.push_str(&body[..indent]);
                out.push_str(MASK);
                out.push_str(ending);
                continue;
            }
            if !trimmed.is_empty() {
                block = None;
            }
        }
        match setting_split(trimmed) {
            Some((key, value)) if is_secret_key(key, settings) => {
                out.push_str(&body[..body.len() - value.len()]);
                let v = value.trim();
                if v.is_empty() || matches!(v, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
                    out.push_str(value);
                    block = Some(indent);
                } else {
                    out.push_str(MASK);
                }
            }
            _ if settings => out.push_str(&shown(body)),
            _ => out.push_str(&mask_userinfo(body)),
        }
        out.push_str(ending);
    }
    out
}

fn parse_settings(text: &str) -> DepIndex {
    let mut idx = DepIndex::default();
    let mut section = String::new();
    let mut nesting: Vec<(usize, String)> = Vec::new();
    // Inside a YAML block value (`key: |`), up to the next line indented
    // no deeper than its key.
    let mut block: Option<usize> = None;
    for line in text.lines() {
        let body = line.trim_end();
        let t = body.trim_start();
        if t.is_empty() || t.starts_with('#') || t.starts_with(';') {
            continue;
        }
        let indent = body.len() - t.len();
        if let Some(b) = block {
            if indent > b {
                continue;
            }
            block = None;
        }
        if t.starts_with('[') && t.ends_with(']') {
            section = t.trim_matches(['[', ']']).trim().to_owned();
            nesting.clear();
            continue;
        }
        let Some((key, value)) = setting_split(t) else {
            continue;
        };
        if matches!(value.trim(), "|" | ">" | "|-" | ">-" | "|+" | ">+") {
            block = Some(indent);
            continue;
        }
        while nesting.last().is_some_and(|(i, _)| *i >= indent) {
            nesting.pop();
        }
        let key = key.trim().trim_matches(['"', '\'']).to_owned();
        if value.trim().is_empty() {
            nesting.push((indent, key));
            continue;
        }
        if is_secret_key(&key, true) {
            continue;
        }
        let mut path: Vec<String> = Vec::new();
        if !section.is_empty() {
            path.push(section.clone());
        }
        path.extend(nesting.iter().map(|(_, k)| k.clone()));
        path.push(key);
        let full = path.join(".");
        let lower = full.to_ascii_lowercase();
        if SETTING_WORDS.iter().any(|w| lower.contains(w)) {
            idx.facts.insert(
                full.clone(),
                Fact::new(format!("setting `{full}`"), cut(&shown(value.trim())), true),
            );
        }
    }
    idx
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a dependency file says, read from its text. `path` is where it is
/// (a Cargo manifest's `build.rs` is looked for beside it). Every text in
/// it is masked as the prompt shows it ([`masked`]): the index is kept in
/// the app's store as the baseline of the next prompt, and a spec or a
/// version can carry a credential (`git+https://user:token@host/…`).
pub fn parse(format: Format, text: &str, path: Option<&Path>) -> DepIndex {
    masked(parse_raw(format, text, path))
}

/// `idx` with the user information in URLs and every secret-shaped span
/// masked in each package's name, version and source and each fact.
fn masked(mut idx: DepIndex) -> DepIndex {
    for p in &mut idx.packages {
        p.name = shown(&p.name);
        p.version = shown(&p.version);
        if let Some(src) = &mut p.source {
            src.text = shown(&src.text);
            if let Some(g) = &mut src.group {
                *g = shown(g);
            }
        }
    }
    for fact in idx.facts.values_mut() {
        fact.value = shown(&fact.value);
    }
    idx
}

fn parse_raw(format: Format, text: &str, path: Option<&Path>) -> DepIndex {
    match format {
        Format::PackageJson => parse_package_json(text),
        Format::NpmLock => parse_npm_lock(text),
        Format::PnpmLock => parse_pnpm_lock(text),
        Format::YarnLock => parse_yarn_lock(text),
        Format::BunLock => parse_bun_lock(text),
        Format::BunLockb => DepIndex::not_understood(
            "a binary lockfile cannot be read here; the text `bun.lock` can",
        ),
        Format::CargoToml => parse_cargo_toml(text, path),
        Format::CargoLock => parse_cargo_lock(text),
        Format::PyProject => parse_pyproject(text),
        Format::Requirements => parse_requirements(text),
        Format::UvLock => parse_uv_lock(text),
        Format::PoetryLock => parse_poetry_lock(text),
        Format::Pipfile => parse_pipfile(text),
        Format::PipfileLock => parse_pipfile_lock(text),
        Format::InstallCode => {
            let name = path
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut idx = DepIndex::default();
            idx.facts.insert(
                "code".into(),
                Fact::new(
                    format!("{name}, run when the project is installed"),
                    format!(
                        "{} lines, sha256 {}",
                        text.lines().count(),
                        &sha256_hex(text.as_bytes())[..12]
                    ),
                    true,
                ),
            );
            idx
        }
        Format::Settings => parse_settings(text),
    }
}

/// The findings of a file now against the same file as last trusted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Findings {
    /// Each worth a look before trusting, listed in full.
    pub warn: Vec<String>,
    /// What else changed (packages added, changed and removed), cut to a
    /// readable length.
    pub info: Vec<String>,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
}

type Id = (String, String);

/// The packages by `(name, version)`, duplicates (one package at several
/// places in a tree) merged.
fn by_id(packages: &[Pkg]) -> BTreeMap<Id, Pkg> {
    let mut out: BTreeMap<Id, Pkg> = BTreeMap::new();
    for p in packages {
        let entry = out
            .entry((p.name.clone(), p.version.clone()))
            .or_insert_with(|| Pkg {
                direct: false,
                install_script: false,
                no_integrity: false,
                ..p.clone()
            });
        entry.direct |= p.direct;
        entry.install_script |= p.install_script;
        entry.no_integrity |= p.no_integrity;
        if entry.source.as_ref().is_none_or(|s| !s.risky) && p.source.is_some() {
            entry.source = p.source.clone();
        }
    }
    out
}

fn versions(ids: &BTreeMap<Id, Pkg>) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut out: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (name, version) in ids.keys() {
        out.entry(name.as_str())
            .or_default()
            .insert(version.as_str());
    }
    out
}

fn id_text(name: &str, version: &str) -> String {
    if version.is_empty() {
        name.to_owned()
    } else {
        format!("{name}@{version}")
    }
}

fn joined_versions(v: &BTreeSet<&str>) -> String {
    let shown: Vec<&str> = v
        .iter()
        .map(|s| if s.is_empty() { "(any)" } else { s })
        .collect();
    shown.join(", ")
}

/// What changed from `before` (the file as last trusted; `None`: never
/// trusted, so everything is new) to `now`.
pub fn findings(now: &DepIndex, before: Option<&DepIndex>) -> Findings {
    let empty = DepIndex::default();
    let old = before.unwrap_or(&empty);
    let mut f = Findings::default();
    if let Some(why) = &now.not_understood {
        f.warn.push(format!(
            "not understood ({why}): read the file below; nothing in it is known to be safe"
        ));
    }
    for (key, fact) in &now.facts {
        let line = match old.facts.get(key) {
            None => format!("new {}: {}", fact.what, fact.value),
            Some(o) if o.value != fact.value => {
                format!("changed {}: {} → {}", fact.what, o.value, fact.value)
            }
            Some(_) => continue,
        };
        if fact.warn {
            f.warn.push(line);
        } else {
            f.info.push(line);
        }
    }
    for (key, fact) in &old.facts {
        if !now.facts.contains_key(key) {
            f.info
                .push(format!("removed {}: {}", fact.what, fact.value));
        }
    }
    let now_ids = by_id(&now.packages);
    let old_ids = by_id(&old.packages);
    let now_names = versions(&now_ids);
    let old_names = versions(&old_ids);
    let mut listed: Vec<String> = Vec::new();
    for (name, vers) in &now_names {
        match old_names.get(name) {
            None => {
                for v in vers {
                    f.added += 1;
                    let p = &now_ids[&((*name).to_owned(), (*v).to_owned())];
                    let mut about: Vec<&str> = Vec::new();
                    if p.direct {
                        about.push("direct");
                    }
                    if let Some(s) = p.source.as_ref().filter(|s| !s.risky) {
                        about.push(&s.text);
                    }
                    let about = if about.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", about.join(", "))
                    };
                    listed.push(format!("+ added {}{about}", id_text(name, v)));
                }
            }
            Some(ov) if ov != vers => {
                f.changed += 1;
                listed.push(format!(
                    "~ changed {name}: {} → {}",
                    joined_versions(ov),
                    joined_versions(vers)
                ));
            }
            Some(_) => {}
        }
    }
    for name in old_names.keys() {
        if !now_names.contains_key(name) {
            f.removed += 1;
            listed.push(format!("− removed {name}"));
        }
    }
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, p) in &now_ids {
        let o = old_ids.get(id);
        let label = id_text(&id.0, &id.1);
        if p.install_script && !o.is_some_and(|o| o.install_script) {
            f.warn.push(match o {
                None => format!("runs an install script: {label}"),
                Some(_) => format!("now runs an install script: {label}"),
            });
        }
        if let Some(src) = p.source.as_ref().filter(|s| s.risky) {
            if !o.is_some_and(|o| o.source.as_ref() == Some(src)) {
                match &src.group {
                    Some(g) => groups.entry(g.clone()).or_default().push(label.clone()),
                    None => f.warn.push(format!("{label} comes from {}", src.text)),
                }
            }
        }
        if p.no_integrity && o.is_none() {
            f.warn.push(format!(
                "{label} has no integrity hash to check the download by"
            ));
        }
    }
    for (group, ids) in groups {
        if ids.len() <= 3 {
            for id in ids {
                f.warn
                    .push(format!("{id} comes from {group}, not the default registry"));
            }
        } else {
            let first: Vec<&str> = ids.iter().take(GROUP_SHOWN).map(String::as_str).collect();
            let more = if ids.len() > GROUP_SHOWN {
                format!(", … and {} more", ids.len() - GROUP_SHOWN)
            } else {
                String::new()
            };
            f.warn.push(format!(
                "{} packages come from {group}, not the default registry: {}{more}",
                ids.len(),
                first.join(", ")
            ));
        }
    }
    if listed.len() > LISTED_LINES_CAP {
        let more = listed.len() - LISTED_LINES_CAP;
        listed.truncate(LISTED_LINES_CAP);
        listed.push(format!("… and {more} more"));
    }
    f.info.extend(listed);
    f.info.extend(now.notes.iter().cloned());
    for line in f.warn.iter_mut().chain(f.info.iter_mut()) {
        *line = shown(line);
    }
    f
}

/// A dependency file as read for a prompt or a baseline.
struct ReadFile {
    format: Format,
    index: DepIndex,
    /// Its text masked, when it is UTF-8 and within the copies' cap.
    text: Option<String>,
    /// Why no text is shown, when none is.
    why_no_text: Option<String>,
}

/// The file `key` at `path`, read only when it still hashes to `sha256`
/// (the bytes the trust hash was computed from).
fn read_file(key: &str, path: &Path, sha256: &str) -> Option<ReadFile> {
    let format = Format::of(key)?;
    let bytes = read_capped(path, DEPENDENCY_FILE_CAP)?;
    if sha256_hex(&bytes) != sha256 {
        return None;
    }
    let text = std::str::from_utf8(&bytes)
        .ok()
        .filter(|_| !bytes.contains(&0));
    let index = match text {
        Some(t) => parse(format, t, Some(path)),
        None if format == Format::BunLockb => parse(format, "", Some(path)),
        None => DepIndex::not_understood("it is not UTF-8 text"),
    };
    let (shown_text, why_no_text) = match text {
        Some(t) if t.len() as u64 <= COPY_FILE_CAP => (
            Some(mask_dependency_text(t, format == Format::Settings)),
            None,
        ),
        Some(_) => (
            None,
            Some("The file is over 1 MiB, so its lines are not shown; the findings above cover all of it.".to_owned()),
        ),
        None => (
            None,
            Some("The file is not text, so its lines cannot be shown.".to_owned()),
        ),
    };
    Some(ReadFile {
        format,
        index,
        text: shown_text,
        why_no_text,
    })
}

/// What was trusted of each dependency file, kept so the next prompt can
/// compute findings and a diff against it: its hash, what it said, and its
/// masked text (within the copies' cap). Lives in the app-private store
/// with the copies of the commands' files and goes with them; like them it
/// explains a change and never decides one, and it is used only when its
/// hash is the one the trusted manifest holds for the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyBaseline {
    #[serde(default)]
    pub files: BTreeMap<String, KeptDependency>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeptDependency {
    pub sha256: String,
    pub index: DepIndex,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// The baseline of the dependency files `set` covers as they are now.
pub fn baseline_of(set: &ContentSet) -> DependencyBaseline {
    let mut out = DependencyBaseline::default();
    for (key, path, sha) in set.dependency_files() {
        if let Some(r) = read_file(key, path, sha) {
            out.files.insert(
                key.to_owned(),
                KeptDependency {
                    sha256: sha.to_owned(),
                    index: r.index,
                    text: r.text,
                },
            );
        }
    }
    out
}

/// The gate-store record name of the baseline kept with the manifest
/// record `record` (in the copies' collection, so it goes with them).
pub fn baseline_record(record: &str) -> String {
    crate::content_diff::copies_record(&format!("{record}-dependencies"))
}

/// Keep `baseline` with the manifest record `record` in `dir`'s store,
/// replacing any before (an empty one removes it).
pub fn keep_baseline(
    dir: &Path,
    record: &str,
    baseline: &DependencyBaseline,
) -> Result<(), GateError> {
    let g = for_dir(dir)?;
    let name = baseline_record(record);
    if baseline.files.is_empty() {
        return g.remove(Scope::Project, &name).map(|_| ());
    }
    g.write(Scope::Project, &name, baseline).inspect_err(|_| {
        let _ = g.remove(Scope::Project, &name);
    })
}

/// The baseline kept with the manifest record `record` in `dir`'s store.
pub fn kept_baseline(dir: &Path, record: &str) -> Option<DependencyBaseline> {
    for_dir(dir)
        .ok()?
        .read(Scope::Project, &baseline_record(record))
        .ok()
        .flatten()
}

/// One dependency file as the trust prompt shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyReport {
    pub key: String,
    pub lockfile: bool,
    /// Any finding worth a warning.
    pub warn: bool,
    /// What the file is, then the findings, one per line.
    pub lines: Vec<String>,
    pub sha256: String,
    /// Its text now, masked; `None` with `why_no_text` when not shown.
    pub text: Option<String>,
    pub why_no_text: Option<String>,
    /// The file as last trusted, when on record.
    pub before: Option<Before>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Before {
    pub sha256: String,
    /// Its masked text, when it was kept.
    pub text: Option<String>,
}

/// The prompt entries of the dependency files `set` covers, against the
/// manifest of the files as last trusted (`trusted`) and the baseline kept
/// with it. A baseline entry is used only when its hash is the trusted
/// one; otherwise the file is reported as new, every entry listed.
pub fn reports(
    set: &ContentSet,
    trusted: Option<&ContentManifest>,
    baseline: Option<&DependencyBaseline>,
) -> Vec<DependencyReport> {
    let mut out = Vec::new();
    for (key, path, sha) in set.dependency_files() {
        let Some(read) = read_file(key, path, sha) else {
            continue;
        };
        let trusted_sha = trusted
            .and_then(|m| m.files.get(key))
            .and_then(|e| match &e.state {
                FileState::File { sha256, .. } => Some(sha256.as_str()),
                _ => None,
            });
        let kept = baseline
            .and_then(|b| b.files.get(key))
            .filter(|k| Some(k.sha256.as_str()) == trusted_sha);
        let unchanged = trusted_sha == Some(sha);
        let f = if unchanged {
            findings(&read.index, Some(&read.index))
        } else {
            findings(&read.index, kept.map(|k| &k.index))
        };
        let state = if unchanged {
            "unchanged since it was last trusted"
        } else if kept.is_some() {
            "changed since it was last trusted"
        } else if trusted_sha.is_some() {
            "changed, and what was trusted before is not on record: every entry is listed as new"
        } else {
            "not trusted before: every entry is listed as new"
        };
        let mut lines = vec![format!("{} — {} ({state})", key, read.format.label())];
        if !unchanged && f.added + f.changed + f.removed > 0 {
            lines.push(format!(
                "    {} added, {} changed, {} removed",
                f.added, f.changed, f.removed
            ));
        }
        if read.format == Format::Settings {
            lines.push(
                "    values of credential settings are masked here; the trust covers the file as it is"
                    .to_owned(),
            );
        }
        lines.extend(f.warn.iter().map(|w| format!("    ⚠ {w}")));
        lines.extend(f.info.iter().map(|i| format!("    {i}")));
        out.push(DependencyReport {
            key: key.to_owned(),
            lockfile: read.format.is_lockfile(),
            warn: !f.warn.is_empty(),
            lines,
            sha256: sha.to_owned(),
            text: read.text,
            why_no_text: read.why_no_text,
            before: if unchanged {
                Some(Before {
                    sha256: sha.to_owned(),
                    text: None,
                })
            } else {
                kept.map(|k| Before {
                    sha256: k.sha256.clone(),
                    text: k.text.clone(),
                })
            },
        });
    }
    out
}

#[cfg(test)]
mod tests;
