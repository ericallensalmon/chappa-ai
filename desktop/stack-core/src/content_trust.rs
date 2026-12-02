//! Content trust: the bytes of the files a trusted command runs.
//!
//! Trusting a definition (a project's `chappa.yml`, the workspace file, a
//! stack definition, a source's manifest) covers what it says, but what it
//! says is often "run `scripts/status.js`". Without the script's bytes in
//! the trust, a `git pull` or an agent's edit of that file changes what
//! runs on the next launch or poll while the definition, and so its trust,
//! stays the same. So everything that runs without a click hashes the files
//! it names into its trust hash: a changed file is new content, and new
//! content asks again.
//!
//! One [`ContentSet`] is built per trust decision:
//!
//! - [`ContentSet::add_argv`]: the files an argv names, read against the
//!   command's working folder, kept only when they resolve inside the
//!   folder the definition belongs to (`root`). A word is looked at when it
//!   names an existing file, or looks like a path (a separator, a script
//!   extension) — a path-like word naming nothing yet is recorded as
//!   *missing*, so creating that file later changes the hash too. Words
//!   outside `root` are not project content (a program on `PATH`, a path
//!   inside a container) and are left out; a relative word or a link that
//!   leads out of `root` is recorded as *outside*: named, never followed,
//!   and listed as not covered.
//! - [`ContentSet::add_named`]: one file a definition field names (a rules
//!   file), under the same containment.
//! - [`ContentSet::add_tree`]: every file under a folder (a source's script
//!   folder), skipping [`SKIPPED_DIRS`], never following a link out of the
//!   folder, capped at [`FILES_CAP`] files and [`BYTES_CAP`] bytes: past the
//!   cap the set carries a refusal and cannot be trusted.
//! - [`ContentSet::add_file_as`]: one file by an explicit key (a resolved
//!   program).
//! - [`ContentSet::add_script_imports`]: the files a JavaScript or
//!   TypeScript script loads, followed from its import and require string
//!   literals with Node's rules for relative paths, kept when they resolve
//!   inside `root` (or the script's own folder); what leads out, what is
//!   computed when it runs and what is an installed package are listed as
//!   not covered, never followed.
//!
//! [`ContentSet::digest`] is what goes into the trust hash. The bytes are
//! read when the hash is taken, so trusting covers the bytes as they were
//! when the person was asked.
//!
//! [`ContentManifest`] is what is kept beside a trust decision so a later
//! prompt can name what changed: each file's hash and, for text files, a
//! salted hash per line (never the text), from which the prompt says how
//! many lines were added and removed. It decides nothing: whether content
//! is trusted is always the trust hash; a manifest only explains a
//! mismatch.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Most bytes one set may cover. A folder over it is refused, not cut.
pub const BYTES_CAP: u64 = 64 * 1024 * 1024;
/// Most files one set may cover.
pub const FILES_CAP: usize = 20_000;
/// Folders a tree walk never enters: installed dependencies and git's own
/// store, neither of which is the source's code.
pub const SKIPPED_DIRS: [&str; 2] = ["node_modules", ".git"];
/// Folders the app's stack runner writes inside a project (its job records
/// and baselines), skipped when a whole folder is covered.
pub const APP_STATE_DIRS: [&str; 1] = [".work"];
/// Files larger than this get no per-line summary (their hash still counts).
const LINES_CAP: u64 = 4 * 1024 * 1024;
/// Extensions that make a word a path even without a separator, so a
/// script named but not there yet is still recorded.
const SCRIPT_EXTENSIONS: &[&str] = &[
    "js", "mjs", "cjs", "ts", "mts", "cts", "jsx", "tsx", "py", "sh", "bash", "zsh", "fish", "ps1",
    "psm1", "cmd", "bat", "rb", "pl", "php", "lua", "jar", "yml", "yaml", "json", "toml",
];
/// Characters that make a word something other than a plain path
/// (placeholders, variables, globs, redirections, pipes).
const NOT_A_PATH: &[char] = &['{', '}', '$', '%', '*', '?', '<', '>', '|', '`', '&', ';'];
/// Scripts whose imports are followed: JavaScript and TypeScript modules.
const MODULE_EXTENSIONS: &[&str] = &["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"];
/// What a relative import without an extension may name, tried in this
/// order after the exact path (Node's CommonJS list, then the TypeScript
/// loaders' additions). Trying more than ESM does only covers more.
const RESOLVE_EXTENSIONS: &[&str] = &[
    "js", "mjs", "cjs", "json", "node", "ts", "mts", "cts", "tsx", "jsx",
];
/// Node's built-in modules (the first path segment), which come with the
/// program and are covered by its bytes.
const NODE_BUILTINS: &[&str] = &[
    "assert",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "domain",
    "events",
    "fs",
    "http",
    "http2",
    "https",
    "inspector",
    "module",
    "net",
    "os",
    "path",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "repl",
    "stream",
    "string_decoder",
    "sys",
    "timers",
    "tls",
    "trace_events",
    "tty",
    "url",
    "util",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
];
/// Largest JavaScript or TypeScript module read for its imports. A module
/// over it is refused, not skipped: its imports could not be followed.
pub const SCAN_CAP: u64 = 4 * 1024 * 1024;
/// Largest `package.json` read for a local package's entry points.
const PACKAGE_JSON_CAP: u64 = 1024 * 1024;

/// What a covered path was when the hash was taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "state")]
pub enum FileState {
    /// A file: the SHA-256 of its bytes (lowercase hex) and its length.
    File { sha256: String, bytes: u64 },
    /// Named but not there.
    Missing,
    /// Named, but it leads out of the folder (a relative path or a link):
    /// not followed, not covered. `target` is where it leads, as far as it
    /// could be told.
    Outside { target: String },
    /// Named, but what it is cannot be read before it runs (a computed
    /// import, an installed package, a script whose imports are not
    /// followed): listed, not covered, with the reason.
    NotCovered { reason: String },
}

impl FileState {
    fn hash_part(&self) -> String {
        match self {
            FileState::File { sha256, bytes } => format!("file\0{sha256}\0{bytes}"),
            FileState::Missing => "missing".to_owned(),
            FileState::Outside { target } => format!("outside\0{target}"),
            FileState::NotCovered { reason } => format!("not-covered\0{reason}"),
        }
    }
}

/// The files one trust decision covers, by key (a path relative to the
/// folder, with `/` separators, so the same file gives the same key on
/// every platform).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContentSet {
    entries: BTreeMap<String, FileState>,
    /// Where each covered file was read from, to read it again for a
    /// manifest.
    paths: BTreeMap<String, PathBuf>,
    bytes: u64,
    refusal: Option<String>,
}

/// The digest over `entries` (sorted by key) and a refusal, if any.
fn digest_of<'a>(
    entries: impl Iterator<Item = (&'a String, &'a FileState)>,
    refusal: Option<&str>,
) -> String {
    let mut h = Sha256::new();
    h.update(b"chappa content v1\0");
    for (key, state) in entries {
        h.update(key.as_bytes());
        h.update(b"\0");
        h.update(state.hash_part().as_bytes());
        h.update(b"\0");
    }
    if let Some(r) = refusal {
        h.update(b"refused\0");
        h.update(r.as_bytes());
    }
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `path` resolved through every link, or `None` when it does not exist.
fn real(path: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(path).ok()
}

/// `path` with `.` and `..` folded away, without touching the disk.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path` relative to `root` with `/` separators, when it is inside.
fn rel_key(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Whether `word` reads as a path even when nothing is there.
fn path_like(word: &str) -> bool {
    if word.contains('/') || word.contains('\\') {
        return true;
    }
    Path::new(word)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SCRIPT_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The pieces of an argv that may name a file: each word, and the pieces
/// of a word holding spaces (a shell line passed as one argument), with
/// quotes trimmed; the value of `--flag=value` and `NAME=value`.
fn candidates(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for word in words {
        let mut pieces = vec![word.clone()];
        if word.contains(char::is_whitespace) {
            pieces.extend(word.split_whitespace().map(str::to_owned));
        }
        for piece in pieces {
            let piece = piece.trim_matches(['"', '\'']);
            let value = match piece.split_once('=') {
                Some((_, v)) => v,
                None if piece.starts_with('-') => continue,
                None => piece,
            };
            let value = value.trim_matches(['"', '\'']);
            if value.is_empty()
                || value.starts_with('-')
                || value.starts_with('~')
                || value.contains("://")
                || value.contains(NOT_A_PATH)
            {
                continue;
            }
            out.push(value.to_owned());
        }
    }
    out
}

/// SHA-256 (lowercase hex) and length of a file, read in pieces.
pub fn hash_file(path: &Path) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut n_total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        n_total += n as u64;
        h.update(&buf[..n]);
    }
    Ok((hex(&h.finalize()), n_total))
}

impl ContentSet {
    pub fn new() -> ContentSet {
        ContentSet::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.refusal.is_none()
    }

    /// How many paths it covers or names.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The covered keys and what each was.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &FileState)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Why this content cannot be trusted (over a cap, unreadable), if it
    /// cannot. A set with a refusal still hashes, so the trust it would
    /// give is never the one of the same set without it.
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    /// The digest that goes into a trust hash.
    pub fn digest(&self) -> String {
        digest_of(self.entries.iter(), self.refusal.as_deref())
    }

    fn refuse(&mut self, why: String) {
        if self.refusal.is_none() {
            self.refusal = Some(why);
        }
    }

    fn insert_file(&mut self, key: String, path: &Path) {
        if self.entries.contains_key(&key) || self.refusal.is_some() {
            return;
        }
        if self.entries.len() >= FILES_CAP {
            self.refuse(format!(
                "it covers more than {FILES_CAP} files, over the cap for trusting by content"
            ));
            return;
        }
        match hash_file(path) {
            Ok((sha256, bytes)) => {
                self.bytes += bytes;
                if self.bytes > BYTES_CAP {
                    self.refuse(format!(
                        "it covers more than {} MiB, over the cap for trusting by content",
                        BYTES_CAP / (1024 * 1024)
                    ));
                    return;
                }
                self.paths.insert(key.clone(), path.to_path_buf());
                self.entries.insert(key, FileState::File { sha256, bytes });
            }
            Err(e) => self.refuse(format!("{key} cannot be read: {e}")),
        }
    }

    /// The files `words` (an argv, or a shell line split on spaces) name,
    /// read against `cwd`, kept when they resolve inside `root`. See the
    /// module docs for which words count.
    pub fn add_argv(&mut self, root: &Path, cwd: &Path, words: &[String]) {
        let Some(root_real) = real(root) else {
            return;
        };
        for word in candidates(words) {
            self.add_word(&root_real, root, cwd, &word, false);
        }
    }

    /// One file a definition field names (`rel`, read against `base`),
    /// under the same containment as [`ContentSet::add_argv`]; recorded as
    /// missing when it is not there.
    pub fn add_named(&mut self, root: &Path, base: &Path, rel: &Path) {
        let Some(root_real) = real(root) else {
            return;
        };
        self.add_word(&root_real, root, base, &rel.to_string_lossy(), true);
    }

    fn add_word(&mut self, root_real: &Path, root: &Path, cwd: &Path, word: &str, named: bool) {
        let p = Path::new(word);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        let full_lexical = lexical(&full);
        let lexically_inside =
            full_lexical.starts_with(lexical(root)) || full_lexical.starts_with(root_real);
        match real(&full) {
            Some(resolved) if resolved.is_dir() => {}
            Some(resolved) => {
                if let Some(key) = rel_key(root_real, &resolved) {
                    self.insert_file(key, &resolved);
                } else if p.is_absolute() && !lexically_inside {
                    // A program on PATH or a path in another tree: not
                    // this folder's content, and not claimed to be.
                } else {
                    let key = rel_key(root_real, &full_lexical)
                        .or_else(|| rel_key(&lexical(root), &full_lexical))
                        .unwrap_or_else(|| word.to_owned());
                    self.entries.entry(key).or_insert(FileState::Outside {
                        target: resolved.display().to_string(),
                    });
                }
            }
            None => {
                if !(named || path_like(word)) {
                    return;
                }
                let key = rel_key(root_real, &full_lexical)
                    .or_else(|| rel_key(&lexical(root), &full_lexical));
                match key {
                    Some(key) => {
                        self.entries.entry(key).or_insert(FileState::Missing);
                    }
                    None if p.is_absolute() => {}
                    None => {
                        self.entries
                            .entry(word.to_owned())
                            .or_insert(FileState::Outside {
                                target: full_lexical.display().to_string(),
                            });
                    }
                }
            }
        }
    }

    /// One path by an explicit key, with its state read by the caller (a
    /// program it hashes once and remembers). Not counted against the caps.
    pub fn insert_state(&mut self, key: &str, state: FileState) {
        self.entries.entry(key.to_owned()).or_insert(state);
    }

    /// One file by an explicit key (a resolved program, wherever it is).
    pub fn add_file_as(&mut self, key: &str, path: &Path) {
        match real(path) {
            Some(p) if p.is_file() => self.insert_file(key.to_owned(), &p),
            Some(_) => {}
            None => {
                self.entries
                    .entry(key.to_owned())
                    .or_insert(FileState::Missing);
            }
        }
    }

    /// Every file under `dir`, keyed `<prefix><path under dir>`. Skips
    /// [`SKIPPED_DIRS`]; a link whose target is outside `dir` is recorded
    /// as outside and not followed; past [`FILES_CAP`] or [`BYTES_CAP`] the
    /// set is refused.
    pub fn add_tree(&mut self, prefix: &str, dir: &Path) {
        self.walk(prefix, dir, &SKIPPED_DIRS);
    }

    /// Every file of a whole project or workspace folder, as
    /// [`ContentSet::add_tree`] reads a tree, also skipping the folders the
    /// app and its runner write there themselves ([`APP_STATE_DIRS`]): what
    /// they write is the app's record of a run, not what a source runs, and
    /// counting it would make every run ask again.
    pub fn add_folder(&mut self, prefix: &str, dir: &Path) {
        let skipped: Vec<&str> = SKIPPED_DIRS
            .iter()
            .chain(&APP_STATE_DIRS)
            .copied()
            .collect();
        self.walk(prefix, dir, &skipped);
    }

    /// Each covered file's path as read (links resolved) and the SHA-256 of
    /// its bytes, for a check of the same files at the moment they load.
    pub fn covered_files(&self) -> impl Iterator<Item = (&Path, &str)> {
        self.entries.iter().filter_map(|(k, state)| match state {
            FileState::File { sha256, .. } => {
                self.paths.get(k).map(|p| (p.as_path(), sha256.as_str()))
            }
            _ => None,
        })
    }

    fn walk(&mut self, prefix: &str, dir: &Path, skipped: &[&str]) {
        let Some(top) = real(dir) else {
            self.refuse(format!("{} cannot be read", dir.display()));
            return;
        };
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        let mut todo: Vec<(PathBuf, String)> = vec![(top.clone(), String::new())];
        while let Some((folder, rel)) = todo.pop() {
            if !seen.insert(folder.clone()) {
                continue;
            }
            let mut names: Vec<(String, PathBuf)> = match std::fs::read_dir(&folder) {
                Ok(rd) => rd
                    .filter_map(Result::ok)
                    .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                    .collect(),
                Err(e) => {
                    self.refuse(format!("{} cannot be read: {e}", folder.display()));
                    return;
                }
            };
            names.sort();
            for (name, path) in names {
                if self.refusal.is_some() {
                    return;
                }
                let key_rel = if rel.is_empty() {
                    name.clone()
                } else {
                    format!("{rel}/{name}")
                };
                let key = format!("{prefix}{key_rel}");
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                let target = if meta.file_type().is_symlink() {
                    match real(&path) {
                        Some(t) if t.starts_with(&top) => t,
                        other => {
                            let shown = other
                                .map(|t| t.display().to_string())
                                .or_else(|| {
                                    std::fs::read_link(&path)
                                        .ok()
                                        .map(|t| t.display().to_string())
                                })
                                .unwrap_or_default();
                            self.entries
                                .insert(key, FileState::Outside { target: shown });
                            continue;
                        }
                    }
                } else {
                    path.clone()
                };
                if target.is_dir() {
                    if skipped.contains(&name.as_str()) {
                        continue;
                    }
                    todo.push((target, key_rel));
                } else if target.is_file() {
                    self.insert_file(key, &target);
                }
            }
        }
    }

    /// A path that is named but not covered (outside, computed, a
    /// package), counted against [`FILES_CAP`] so a script naming endless
    /// imports is refused rather than listed forever.
    fn note(&mut self, key: String, state: FileState) {
        if self.refusal.is_some() || self.entries.contains_key(&key) {
            return;
        }
        if self.entries.len() >= FILES_CAP {
            self.refuse(format!(
                "it covers more than {FILES_CAP} files, over the cap for trusting by content"
            ));
            return;
        }
        self.entries.insert(key, state);
    }

    /// The files `script` loads, followed from it and from every file it
    /// loads in turn: each `import … from '…'`, `export … from '…'`,
    /// `import '…'`, `import('…')` and `require('…')` with a string literal.
    /// A relative or absolute specifier is resolved with Node's rules (the
    /// exact path, then with an extension, then a folder's `package.json`
    /// `main`/`exports` and `index` files) and covered by its bytes when it
    /// resolves inside `root` or inside `tree` (the script's own folder,
    /// already covered as a tree, whose files are keyed `<tree_prefix><path
    /// under tree>` as [`ContentSet::add_tree`] keys them). Anything else is
    /// listed, never followed: a path or link leading out as outside, a
    /// computed import, an installed package or a URL as not covered.
    /// Built-in modules come with the program and are skipped.
    ///
    /// The scan reads the text, not the syntax: an import inside a comment
    /// or a string is covered too (more is covered, nothing is run), which
    /// keeps a malformed or unusual file from hiding an import. A script in
    /// another language is not scanned; the set says so.
    pub fn add_script_imports(
        &mut self,
        root: &Path,
        script: &Path,
        tree_prefix: &str,
        tree: &Path,
    ) {
        let tree_real = real(tree);
        let root_real = real(root);
        let Some(script_real) = real(script) else {
            return;
        };
        let key_of = |p: &Path| -> String {
            if let Some(rel) = tree_real.as_deref().and_then(|t| rel_key(t, p)) {
                return format!("{tree_prefix}{rel}");
            }
            if let Some(rel) = root_real.as_deref().and_then(|r| rel_key(r, p)) {
                return format!("{}{}{rel}", root.display(), std::path::MAIN_SEPARATOR);
            }
            p.display().to_string()
        };
        let inside = |p: &Path| {
            tree_real.as_deref().is_some_and(|t| p.starts_with(t))
                || root_real.as_deref().is_some_and(|r| p.starts_with(r))
        };
        if !is_module(&script_real) {
            let what = match script_real.extension().and_then(|e| e.to_str()) {
                Some(ext) => format!("a .{ext} script"),
                None => "this script".to_owned(),
            };
            self.note(
                format!("{}: what it loads", key_of(&script_real)),
                FileState::NotCovered {
                    reason: format!(
                        "the files {what} loads from outside its folder are not followed"
                    ),
                },
            );
            return;
        }
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        let mut todo = vec![script_real];
        while let Some(file) = todo.pop() {
            if self.refusal.is_some() {
                return;
            }
            if !seen.insert(file.clone()) {
                continue;
            }
            let key = key_of(&file);
            let Some(dir) = file.parent() else {
                continue;
            };
            let text = match std::fs::metadata(&file) {
                Ok(m) if m.len() <= SCAN_CAP => match std::fs::read(&file) {
                    Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    Err(e) => {
                        self.refuse(format!("{key} cannot be read: {e}"));
                        return;
                    }
                },
                Ok(_) => {
                    // Unread imports would be code that runs without being
                    // covered, so a module too large to read is refused
                    // rather than listed.
                    self.refuse(format!(
                        "{key} is over the {} MiB limit for reading a script's imports; \
                         split it into smaller modules to trust it by content",
                        SCAN_CAP / (1024 * 1024)
                    ));
                    return;
                }
                Err(e) => {
                    self.refuse(format!("{key} cannot be read: {e}"));
                    return;
                }
            };
            for reference in module_refs(&text) {
                let spec = match reference {
                    ModuleRef::Computed(expr) => {
                        self.note(
                            format!("{key}: {expr}"),
                            FileState::NotCovered {
                                reason: "computed when it runs, so what it loads is not known"
                                    .to_owned(),
                            },
                        );
                        continue;
                    }
                    ModuleRef::Literal(spec) => spec,
                };
                let base = match module_target(&spec, dir) {
                    ModuleTarget::Builtin => continue,
                    ModuleTarget::Package(name) => {
                        self.note(
                            format!("package {name}"),
                            FileState::NotCovered {
                                reason: "an installed dependency".to_owned(),
                            },
                        );
                        continue;
                    }
                    ModuleTarget::NotFollowed(why) => {
                        self.note(
                            format!("{key} imports {spec}"),
                            FileState::NotCovered {
                                reason: why.to_owned(),
                            },
                        );
                        continue;
                    }
                    ModuleTarget::Path(base) => base,
                };
                let mut modules = Vec::new();
                let mut manifests = Vec::new();
                resolve_module(&base, 2, &mut modules, &mut manifests);
                if modules.is_empty() {
                    let lexical_base = lexical(&base);
                    if inside(&lexical_base) {
                        let k = key_of(&lexical_base);
                        self.note(k, FileState::Missing);
                    } else {
                        self.note(
                            format!("{key} imports {spec}"),
                            FileState::Outside {
                                target: lexical_base.display().to_string(),
                            },
                        );
                    }
                }
                for (path, follow) in manifests
                    .iter()
                    .map(|p| (p, false))
                    .chain(modules.iter().map(|p| (p, true)))
                {
                    let Some(resolved) = real(path) else {
                        continue;
                    };
                    if inside(&resolved) {
                        self.insert_file(key_of(&resolved), &resolved);
                        if follow && is_module(&resolved) {
                            todo.push(resolved);
                        }
                    } else {
                        self.note(
                            format!("{key} imports {spec}"),
                            FileState::Outside {
                                target: resolved.display().to_string(),
                            },
                        );
                    }
                }
            }
        }
    }

    /// Everything `other` covers, added to this set.
    pub fn merge(&mut self, other: &ContentSet) {
        for (k, v) in &other.entries {
            if !self.entries.contains_key(k) {
                self.entries.insert(k.clone(), v.clone());
                if let Some(p) = other.paths.get(k) {
                    self.paths.insert(k.clone(), p.clone());
                }
            }
        }
        self.bytes += other.bytes;
        if let Some(r) = &other.refusal {
            self.refuse(r.clone());
        }
    }

    /// The set as kept beside a trust decision: each file's state and, for
    /// text files, a salted hash per line.
    pub fn manifest(&self) -> ContentManifest {
        let mut salt = [0u8; 16];
        let _ = getrandom::fill(&mut salt);
        let salt = hex(&salt);
        let files = self
            .entries
            .iter()
            .map(|(k, state)| {
                let lines = match (state, self.paths.get(k)) {
                    (FileState::File { bytes, .. }, Some(p)) if *bytes <= LINES_CAP => {
                        line_hashes(&salt, p)
                    }
                    _ => None,
                };
                (
                    k.clone(),
                    ManifestEntry {
                        state: state.clone(),
                        lines,
                    },
                )
            })
            .collect();
        ContentManifest { salt, files }
    }

    /// What changed from `trusted` to this set, changed files only, in key
    /// order.
    pub fn changes_since(&self, trusted: &ContentManifest) -> Vec<FileChange> {
        let mut out = Vec::new();
        let keys: BTreeSet<&String> = self.entries.keys().chain(trusted.files.keys()).collect();
        for key in keys {
            let now = self.entries.get(key);
            let then = trusted.files.get(key);
            let kind = match (then.map(|e| &e.state), now) {
                (Some(a), Some(b)) if a == b => continue,
                (None, Some(FileState::File { .. })) => ChangeKind::Added,
                (None, Some(_)) => ChangeKind::NewlyNamed,
                (Some(_), None) => ChangeKind::NoLongerNamed,
                (Some(FileState::File { .. }), Some(FileState::Missing)) => ChangeKind::Removed,
                (Some(FileState::Missing), Some(FileState::File { .. })) => ChangeKind::Added,
                _ => ChangeKind::Changed,
            };
            let (added, removed) = match (then.and_then(|e| e.lines.as_ref()), now) {
                (Some(old), Some(FileState::File { bytes, .. })) if *bytes <= LINES_CAP => self
                    .paths
                    .get(key)
                    .and_then(|p| line_hashes(&trusted.salt, p))
                    .map(|new| line_delta(old, &new))
                    .unwrap_or((None, None)),
                _ => (None, None),
            };
            out.push(FileChange {
                path: key.clone(),
                kind,
                added,
                removed,
            });
        }
        out
    }

    /// The trust prompt's entries for this set: what changed since
    /// `trusted` first (when given and different), then every path it
    /// covers (count and list), then why it cannot be trusted, if so.
    /// Empty when it covers nothing. `what` names whose files they are.
    pub fn prompt_entries(&self, what: &str, trusted: Option<&ContentManifest>) -> Vec<String> {
        if self.is_empty() {
            return Vec::new();
        }
        let shown = |s: &str| crate::trust::visible(s);
        let mut out = Vec::new();
        if let Some(t) = trusted.filter(|t| t.digest() != self.digest()) {
            let changes = self.changes_since(t);
            if !changes.is_empty() {
                let mut entry = format!(
                    "{}{CHANGED_MARK}{}):",
                    shown(what),
                    plural(changes.len(), "file")
                );
                for c in &changes {
                    entry.push_str("\n    ");
                    entry.push_str(&shown(&c.describe()));
                }
                out.push(entry);
            }
        }
        let mut entry = format!(
            "{} covered by content ({}; a change to any asks again):",
            shown(what),
            plural(self.entries.len(), "file")
        );
        for (key, state) in &self.entries {
            entry.push_str("\n    ");
            entry.push_str(&shown(key));
            match state {
                FileState::File { .. } => {}
                FileState::Missing => entry.push_str(" (missing)"),
                FileState::Outside { .. } => {
                    entry.push_str(" (leads outside the folder: not covered)")
                }
                FileState::NotCovered { reason } => {
                    entry.push_str(" (not covered: ");
                    entry.push_str(&shown(reason));
                    entry.push(')');
                }
            }
        }
        out.push(entry);
        if let Some(r) = &self.refusal {
            out.push(format!("{} cannot be trusted: {}", shown(what), shown(r)));
        }
        out
    }
}

/// Whether `path` is a JavaScript or TypeScript module, whose imports are
/// followed.
fn is_module(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MODULE_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// One module a script's text loads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ModuleRef {
    /// A string literal specifier.
    Literal(String),
    /// An `import(…)` or `require(…)` whose argument is not one string
    /// literal, shown as written (shortened).
    Computed(String),
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80
}

/// The first index at or after `i` that is not whitespace (spaces and tabs
/// only, unless `newlines`).
fn skip_space(b: &[u8], mut i: usize, newlines: bool) -> usize {
    while i < b.len() && (b[i] == b' ' || b[i] == b'\t' || (newlines && b[i].is_ascii_whitespace()))
    {
        i += 1;
    }
    i
}

/// The string literal starting at `i`, if one does: `Some((Some(text),
/// end))` for a plain literal, `Some((None, end))` for a template literal
/// with a substitution. Quotes in `quotes` start one; `'` and `"` end at
/// the line.
fn string_at(text: &str, i: usize, quotes: &[u8]) -> Option<(Option<String>, usize)> {
    let b = text.as_bytes();
    let q = *b.get(i)?;
    if !quotes.contains(&q) {
        return None;
    }
    let mut j = i + 1;
    let mut computed = false;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'\n' if q != b'`' => return None,
            b'$' if q == b'`' && b.get(j + 1) == Some(&b'{') => {
                computed = true;
                j += 1;
            }
            c if c == q => {
                let lit = (!computed).then(|| text[i + 1..j].to_owned());
                return Some((lit, j + 1));
            }
            _ => j += 1,
        }
    }
    None
}

/// The text of a call's argument list opening at `open` (the `(`), up to
/// its closing parenthesis or 60 characters, on one line.
fn call_text(text: &str, open: usize) -> String {
    let b = text.as_bytes();
    let mut depth = 0usize;
    let mut end = b.len();
    for (j, c) in b.iter().enumerate().skip(open) {
        match c {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    end = j + 1;
                    break;
                }
            }
            _ => {}
        }
    }
    let inner = text[open..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut shown: String = inner.chars().take(60).collect();
    if shown.len() < inner.len() {
        shown.push('…');
    }
    shown
}

/// The modules `text` loads, read off its words: a string literal after
/// `from` or right after `import`, and the argument of `import(` and
/// `require(`. Comments and strings are not skipped (see
/// [`ContentSet::add_script_imports`]).
fn module_refs(text: &str) -> Vec<ModuleRef> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !is_ident_byte(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && is_ident_byte(b[i]) {
            i += 1;
        }
        let call = match &text[start..i] {
            "from" => {
                if let Some((Some(lit), _)) = string_at(text, skip_space(b, i, true), b"'\"") {
                    out.push(ModuleRef::Literal(lit));
                }
                None
            }
            "import" => {
                let j = skip_space(b, i, true);
                if let Some((Some(lit), _)) = string_at(text, j, b"'\"") {
                    out.push(ModuleRef::Literal(lit));
                }
                (b.get(j) == Some(&b'(')).then_some(j)
            }
            "require" => {
                let j = skip_space(b, i, false);
                (b.get(j) == Some(&b'(')).then_some(j)
            }
            _ => None,
        };
        if let Some(open) = call {
            let arg = skip_space(b, open + 1, true);
            let literal = match string_at(text, arg, b"'\"`") {
                Some((Some(lit), end)) => {
                    let after = skip_space(b, end, true);
                    matches!(b.get(after), Some(b')') | Some(b',')).then_some(lit)
                }
                _ => None,
            };
            out.push(match literal {
                Some(lit) => ModuleRef::Literal(lit),
                None => {
                    ModuleRef::Computed(format!("{}{}", &text[start..i], call_text(text, open)))
                }
            });
        }
    }
    out
}

/// What an import specifier names.
enum ModuleTarget {
    /// A module that comes with the program.
    Builtin,
    /// An installed package, by name.
    Package(String),
    /// A path to resolve.
    Path(PathBuf),
    /// Something that is never followed, and why.
    NotFollowed(&'static str),
}

fn module_target(spec: &str, importer_dir: &Path) -> ModuleTarget {
    if spec.starts_with("node:") {
        return ModuleTarget::Builtin;
    }
    let relative = spec == "."
        || spec == ".."
        || spec.starts_with("./")
        || spec.starts_with("../")
        || spec.starts_with(".\\")
        || spec.starts_with("..\\");
    if relative || spec.starts_with('/') || Path::new(spec).is_absolute() {
        return ModuleTarget::Path(importer_dir.join(spec));
    }
    if spec.contains(':') {
        return ModuleTarget::NotFollowed("a URL, not a file in the folder");
    }
    if spec.starts_with('#') {
        return ModuleTarget::NotFollowed("a package import alias, not followed");
    }
    if spec.is_empty() {
        return ModuleTarget::NotFollowed("an empty specifier");
    }
    let mut parts = spec.split('/');
    let first = parts.next().unwrap_or_default();
    if NODE_BUILTINS.contains(&first) {
        return ModuleTarget::Builtin;
    }
    let name = match (first.starts_with('@'), parts.next()) {
        (true, Some(second)) => format!("{first}/{second}"),
        _ => first.to_owned(),
    };
    ModuleTarget::Package(name)
}

/// `base` resolved as Node resolves a relative specifier: the file itself,
/// else with each of [`RESOLVE_EXTENSIONS`], else a folder's
/// `package.json` entry points (`main`, every target of `exports` for
/// `.`) and its `index` file. The `package.json` read goes to
/// `manifests`; every module found to `modules`.
fn resolve_module(
    base: &Path,
    depth: u8,
    modules: &mut Vec<PathBuf>,
    manifests: &mut Vec<PathBuf>,
) {
    if base.is_file() {
        modules.push(base.to_path_buf());
        return;
    }
    for ext in RESOLVE_EXTENSIONS {
        let mut name = base.as_os_str().to_owned();
        name.push(".");
        name.push(ext);
        let p = PathBuf::from(name);
        if p.is_file() {
            modules.push(p);
            return;
        }
    }
    if !base.is_dir() || depth == 0 {
        return;
    }
    let before = modules.len();
    let pkg = base.join("package.json");
    if pkg.is_file() {
        manifests.push(pkg.clone());
        for target in package_entries(&pkg) {
            resolve_module(&base.join(target), depth - 1, modules, manifests);
        }
    }
    if modules.len() == before {
        for ext in RESOLVE_EXTENSIONS {
            let p = base.join(format!("index.{ext}"));
            if p.is_file() {
                modules.push(p);
                return;
            }
        }
    }
}

/// The relative entry points a local package's `package.json` names:
/// `main`, and every string under `exports` for the package itself (`.`,
/// or the whole value when it is a string, a list or conditions only).
/// Every condition counts, since which one Node picks depends on how it is
/// loaded.
fn package_entries(pkg: &Path) -> Vec<String> {
    fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
        match v {
            serde_json::Value::String(s) => out.push(s.clone()),
            serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
            serde_json::Value::Object(o) => o.values().for_each(|x| strings(x, out)),
            _ => {}
        }
    }
    let readable = std::fs::metadata(pkg).is_ok_and(|m| m.len() <= PACKAGE_JSON_CAP);
    let Some(json) = readable
        .then(|| std::fs::read(pkg).ok())
        .flatten()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(main) = json.get("main").and_then(|m| m.as_str()) {
        out.push(main.to_owned());
    }
    match json.get("exports") {
        Some(serde_json::Value::Object(o)) if o.keys().any(|k| k.starts_with('.')) => {
            if let Some(dot) = o.get(".") {
                strings(dot, &mut out);
            }
        }
        Some(v) => strings(v, &mut out),
        None => {}
    }
    out.retain(|t| !t.is_empty() && !Path::new(t).is_absolute());
    out
}

/// The words that mark the "changed since trusted" entry of
/// [`ContentSet::prompt_entries`] (its first line).
const CHANGED_MARK: &str = " changed since trusted (";

/// Whether a prompt entry is a "changed since trusted" entry, which a
/// prompt lists before everything else.
pub fn is_change_entry(entry: &str) -> bool {
    entry
        .lines()
        .next()
        .is_some_and(|l| l.contains(CHANGED_MARK))
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// The salted per-line hashes of a text file, `None` for a file that is
/// not text (holds a NUL) or cannot be read.
fn line_hashes(salt: &str, path: &Path) -> Option<Vec<u64>> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    Some(
        bytes
            .split(|b| *b == b'\n')
            .map(|line| {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                let mut h = Sha256::new();
                h.update(salt.as_bytes());
                h.update(b"\0");
                h.update(line);
                let d = h.finalize();
                u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
            })
            .collect(),
    )
}

/// Lines added and removed between two line-hash lists, counted as
/// multisets (moved lines count as neither).
fn line_delta(old: &[u64], new: &[u64]) -> (Option<usize>, Option<usize>) {
    let mut counts: BTreeMap<u64, i64> = BTreeMap::new();
    for h in old {
        *counts.entry(*h).or_default() -= 1;
    }
    for h in new {
        *counts.entry(*h).or_default() += 1;
    }
    let added = counts.values().filter(|c| **c > 0).sum::<i64>() as usize;
    let removed = counts.values().filter(|c| **c < 0).map(|c| -c).sum::<i64>() as usize;
    (Some(added), Some(removed))
}

/// What a set covered when it was trusted, kept to explain a later change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentManifest {
    /// The salt of the line hashes, random per manifest.
    pub salt: String,
    pub files: BTreeMap<String, ManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    pub state: FileState,
    /// Salted line hashes; `None` for a file that is not text or is large.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<u64>>,
}

impl ContentManifest {
    /// The digest of the set this manifest was made from (the same as
    /// [`ContentSet::digest`] for a set without a refusal).
    pub fn digest(&self) -> String {
        digest_of(self.files.iter().map(|(k, e)| (k, &e.state)), None)
    }

    /// The covered keys and their states.
    pub fn states(&self) -> impl Iterator<Item = (&str, &FileState)> {
        self.files.iter().map(|(k, e)| (k.as_str(), &e.state))
    }
}

/// How a covered path changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeKind {
    Changed,
    Added,
    Removed,
    /// A path the definition did not name before.
    NewlyNamed,
    /// A path the definition no longer names.
    NoLongerNamed,
}

/// One changed path, with a line summary when both sides are text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<usize>,
}

impl FileChange {
    /// `scripts/status.js: changed (+1 −0 lines)`.
    pub fn describe(&self) -> String {
        let what = match self.kind {
            ChangeKind::Changed => "changed",
            ChangeKind::Added => "new",
            ChangeKind::Removed => "removed",
            ChangeKind::NewlyNamed => "newly named",
            ChangeKind::NoLongerNamed => "no longer named",
        };
        match (self.added, self.removed) {
            (Some(a), Some(r)) => format!("{}: {what} (+{a} −{r} lines)", self.path),
            _ => format!("{}: {what}", self.path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    fn set_of(root: &Path, line: &str) -> ContentSet {
        let mut s = ContentSet::new();
        s.add_argv(root, root, &words(line));
        s
    }

    #[test]
    fn the_files_an_argv_names_are_hashed_by_their_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(root.join("scripts/status.js"), "console.log(1)\n").unwrap();
        let s = set_of(root, "node scripts/status.js --verbose");
        let keys: Vec<&str> = s.entries().map(|(k, _)| k).collect();
        assert_eq!(keys, ["scripts/status.js"]);
        let before = s.digest();
        fs::write(root.join("scripts/status.js"), "console.log(1)\n// x\n").unwrap();
        assert_ne!(
            set_of(root, "node scripts/status.js --verbose").digest(),
            before
        );
        fs::write(root.join("scripts/status.js"), "console.log(1)\n").unwrap();
        assert_eq!(
            set_of(root, "node scripts/status.js --verbose").digest(),
            before
        );
        // Programs, flags and words that are not paths are not content.
        assert!(set_of(root, "npm run dev --port=3000").is_empty());
    }

    #[test]
    fn a_named_script_that_is_not_there_yet_is_recorded_as_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = set_of(root, "node scripts/later.js");
        assert_eq!(
            s.entries().collect::<Vec<_>>(),
            [("scripts/later.js", &FileState::Missing)]
        );
        let before = s.digest();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(root.join("scripts/later.js"), "x").unwrap();
        assert_ne!(set_of(root, "node scripts/later.js").digest(), before);
    }

    #[test]
    fn paths_outside_the_folder_are_named_never_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        fs::create_dir_all(&root).unwrap();
        fs::write(tmp.path().join("outside.sh"), "echo out").unwrap();
        let s = set_of(&root, "sh ../outside.sh");
        let e: Vec<_> = s.entries().collect();
        assert_eq!(e.len(), 1);
        assert!(matches!(e[0].1, FileState::Outside { .. }), "{e:?}");
        // An absolute program elsewhere is not this folder's content.
        let abs = tmp.path().join("outside.sh").display().to_string();
        assert!(set_of(&root, &format!("{abs} up")).is_empty());
        // Changing the outside file changes nothing: it is not covered.
        let before = s.digest();
        fs::write(tmp.path().join("outside.sh"), "echo other").unwrap();
        assert_eq!(set_of(&root, "sh ../outside.sh").digest(), before);
        let lines = s.prompt_entries("x", None).join("\n");
        assert!(lines.contains("not covered"), "{lines}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_folder_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        fs::create_dir_all(&root).unwrap();
        fs::write(tmp.path().join("real.sh"), "echo out").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real.sh"), root.join("run.sh")).unwrap();
        let s = set_of(&root, "sh run.sh");
        assert!(
            matches!(
                s.entries().next(),
                Some(("run.sh", FileState::Outside { .. }))
            ),
            "{:?}",
            s.entries().collect::<Vec<_>>()
        );
        // In a tree too.
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("index.mjs"), "x").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real.sh"), src.join("lib.sh")).unwrap();
        let mut t = ContentSet::new();
        t.add_tree("", &src);
        let e: BTreeMap<&str, &FileState> = t.entries().collect();
        assert!(matches!(e["index.mjs"], FileState::File { .. }));
        assert!(matches!(e["lib.sh"], FileState::Outside { .. }));
    }

    #[test]
    fn a_tree_skips_dependencies_and_git_and_is_refused_past_the_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path();
        fs::create_dir_all(src.join("node_modules/dep")).unwrap();
        fs::create_dir_all(src.join(".git")).unwrap();
        fs::create_dir_all(src.join("lib")).unwrap();
        fs::write(src.join("index.mjs"), "import './lib/a.mjs'\n").unwrap();
        fs::write(src.join("lib/a.mjs"), "export {}\n").unwrap();
        fs::write(src.join("node_modules/dep/x.js"), "x").unwrap();
        fs::write(src.join(".git/HEAD"), "x").unwrap();
        let mut t = ContentSet::new();
        t.add_tree("src:", src);
        let keys: Vec<&str> = t.entries().map(|(k, _)| k).collect();
        assert_eq!(keys, ["src:index.mjs", "src:lib/a.mjs"]);
        assert!(t.refusal().is_none());
        // Past the file cap: refused, with a reason.
        let big = tempfile::tempdir().unwrap();
        for i in 0..=FILES_CAP {
            fs::write(big.path().join(format!("f{i}")), "").unwrap();
        }
        let mut b = ContentSet::new();
        b.add_tree("", big.path());
        let why = b.refusal().unwrap();
        assert!(why.contains("cap"), "{why}");
        assert!(b
            .prompt_entries("The source's files", None)
            .last()
            .unwrap()
            .contains("cannot be trusted"));
    }

    /// A whole folder covers every file in it but dependencies, git's store
    /// and the app's own records, and lists each covered file's hash for
    /// the check at load time; past the cap it is refused like a tree.
    #[test]
    fn a_whole_folder_covers_every_file_but_dependencies_git_and_the_apps_records() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["node_modules/dep", ".git", ".work/jobs", "docs", "src"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("src/feed.py"), "print(1)\n").unwrap();
        fs::write(root.join("docs/notes.md"), "n\n").unwrap();
        fs::write(root.join("node_modules/dep/x.js"), "x").unwrap();
        fs::write(root.join(".git/HEAD"), "x").unwrap();
        fs::write(root.join(".work/jobs/1.json"), "{}").unwrap();
        let mut set = ContentSet::new();
        set.add_folder("p:", root);
        let keys: Vec<&str> = set.entries().map(|(k, _)| k).collect();
        assert_eq!(keys, ["p:docs/notes.md", "p:src/feed.py"]);
        let files: Vec<(&Path, &str)> = set.covered_files().collect();
        assert_eq!(files.len(), 2);
        let (sha, _) = hash_file(&root.join("docs/notes.md")).unwrap();
        assert!(files
            .iter()
            .any(|(p, h)| p.ends_with("notes.md") && *h == sha));
        let before = set.digest();
        fs::write(root.join(".work/jobs/2.json"), "{}").unwrap();
        let mut again = ContentSet::new();
        again.add_folder("p:", root);
        assert_eq!(
            again.digest(),
            before,
            "the app's records are not part of it"
        );
        fs::write(root.join("docs/notes.md"), "n\nm\n").unwrap();
        let mut changed = ContentSet::new();
        changed.add_folder("p:", root);
        assert_ne!(changed.digest(), before);
    }

    /// A source's launch set: its script's folder as a tree, then what the
    /// script loads.
    fn launch_set(root: &Path, script: &Path) -> ContentSet {
        let dir = script.parent().unwrap();
        let prefix = format!("{}{}", dir.display(), std::path::MAIN_SEPARATOR);
        let mut s = ContentSet::new();
        s.add_tree(&prefix, dir);
        s.add_script_imports(root, script, &prefix, dir);
        s
    }

    #[test]
    fn a_helper_the_script_imports_from_outside_its_folder_is_covered_by_its_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["src/fixture", "src/lib", "src/pkg/dist"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let script = root.join("src/fixture/index.mjs");
        fs::write(
            &script,
            "import { a } from \"../lib/x.mjs\";\nimport fs from 'node:fs';\n\
             import path from \"path\";\nimport _ from 'lodash';\nimport \"../pkg\";\n\
             const y = require('../lib/y');\n",
        )
        .unwrap();
        fs::write(
            root.join("src/lib/x.mjs"),
            "export * from './deep.mjs';\nexport const a = 1;\n",
        )
        .unwrap();
        fs::write(root.join("src/lib/deep.mjs"), "export const d = 1;\n").unwrap();
        fs::write(root.join("src/lib/y.cjs"), "module.exports = 1;\n").unwrap();
        fs::write(root.join("src/lib/unused.mjs"), "x").unwrap();
        fs::write(
            root.join("src/pkg/package.json"),
            r#"{"main": "dist/main.js"}"#,
        )
        .unwrap();
        fs::write(root.join("src/pkg/dist/main.js"), "module.exports = 2;\n").unwrap();

        let s = launch_set(root, &script);
        let e: BTreeMap<&str, &FileState> = s.entries().collect();
        // Keys carry the platform's separator in their folder part.
        let covered = |tail: &str| {
            e.iter().any(|(k, v)| {
                k.replace('\\', "/").ends_with(tail) && matches!(v, FileState::File { .. })
            })
        };
        for f in [
            "fixture/index.mjs",
            "lib/x.mjs",
            "lib/deep.mjs",
            "lib/y.cjs",
            "pkg/package.json",
            "pkg/dist/main.js",
        ] {
            assert!(covered(f), "{f}: {e:?}");
        }
        // What nothing loads is not covered; built-ins come with the
        // program; an installed package is listed as not covered.
        assert!(!e.keys().any(|k| k.ends_with("unused.mjs")), "{e:?}");
        assert!(
            matches!(e.get("package lodash"), Some(FileState::NotCovered { .. })),
            "{e:?}"
        );
        assert_eq!(e.len(), 7, "{e:?}");
        assert!(s.refusal().is_none());

        // Unchanged: the same digest.
        let before = s.digest();
        let trusted = s.manifest();
        assert_eq!(launch_set(root, &script).digest(), before);
        // A helper two imports away gains a line: new content, named.
        fs::write(
            root.join("src/lib/deep.mjs"),
            "export const d = 1;\n// more\n",
        )
        .unwrap();
        let now = launch_set(root, &script);
        assert_ne!(now.digest(), before);
        let changes = now.changes_since(&trusted);
        assert_eq!(changes.len(), 1, "{changes:?}");
        assert!(
            changes[0]
                .describe()
                .ends_with("deep.mjs: changed (+1 −0 lines)"),
            "{changes:?}"
        );
        fs::write(root.join("src/lib/deep.mjs"), "export const d = 1;\n").unwrap();
        assert_eq!(launch_set(root, &script).digest(), before);
    }

    #[test]
    fn an_import_that_leaves_the_folder_is_named_never_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let shared = tmp.path().join("shared");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("h.mjs"), "import './deeper.mjs';\n").unwrap();
        fs::write(shared.join("deeper.mjs"), "export {}\n").unwrap();
        let script = root.join("src/index.mjs");
        fs::write(&script, "import { h } from \"../../shared/h.mjs\";\n").unwrap();

        let s = launch_set(&root, &script);
        let e: Vec<(&str, &FileState)> = s.entries().collect();
        assert_eq!(e.len(), 2, "{e:?}");
        assert!(
            e.iter()
                .any(|(k, v)| k.ends_with("imports ../../shared/h.mjs")
                    && matches!(v, FileState::Outside { .. })),
            "{e:?}"
        );
        assert!(!e.iter().any(|(k, _)| k.contains("deeper")), "{e:?}");
        let lines = s.prompt_entries("x", None).join("\n");
        assert!(
            lines.contains("leads outside the folder: not covered"),
            "{lines}"
        );
        // Editing the outside file changes nothing: it is not covered.
        let before = s.digest();
        fs::write(shared.join("h.mjs"), "import './deeper.mjs';\n// x\n").unwrap();
        assert_eq!(launch_set(&root, &script).digest(), before);

        // A link inside the folder that leads out is not followed either.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(shared.join("h.mjs"), root.join("lib.mjs")).unwrap();
            fs::write(&script, "import \"../lib.mjs\";\n").unwrap();
            let s = launch_set(&root, &script);
            let e: Vec<(&str, &FileState)> = s.entries().collect();
            assert!(
                e.iter().any(|(k, v)| k.ends_with("imports ../lib.mjs")
                    && matches!(v, FileState::Outside { .. })),
                "{e:?}"
            );
            assert!(!e.iter().any(|(k, _)| k.contains("deeper")), "{e:?}");
        }
    }

    #[test]
    fn a_computed_import_is_listed_as_not_covered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("helpers")).unwrap();
        fs::write(root.join("helpers/c.mjs"), "export {}\n").unwrap();
        let script = root.join("src/index.mjs");
        fs::write(
            &script,
            "const name = './a.mjs';\nawait import(name);\n\
             const m = require(`../helpers/${x}.js`);\nawait import(`../helpers/c.mjs`);\n",
        )
        .unwrap();
        let s = launch_set(root, &script);
        let e: BTreeMap<&str, &FileState> = s.entries().collect();
        let not_covered = |tail: &str| {
            e.iter()
                .any(|(k, v)| k.ends_with(tail) && matches!(v, FileState::NotCovered { .. }))
        };
        assert!(not_covered(": import(name)"), "{e:?}");
        assert!(not_covered(": require(`../helpers/${x}.js`)"), "{e:?}");
        // A template without a substitution is a literal, and followed.
        assert!(
            e.iter()
                .any(|(k, v)| k.ends_with("helpers/c.mjs") && matches!(v, FileState::File { .. })),
            "{e:?}"
        );
        let lines = s.prompt_entries("x", None).join("\n");
        assert!(
            lines.contains("(not covered: computed when it runs"),
            "{lines}"
        );
        // The listed imports change the digest: a new one asks again.
        let before = s.digest();
        let mut text = fs::read_to_string(&script).unwrap();
        text.push_str("await import(other);\n");
        fs::write(&script, &text).unwrap();
        let now = launch_set(root, &script);
        assert_ne!(now.digest(), before);
        assert!(now.entries().any(|(k, _)| k.ends_with(": import(other)")));

        // A script naming endless imports is refused, not listed forever.
        let endless: String = (0..=FILES_CAP)
            .map(|i| format!("import(v{i});\n"))
            .collect();
        fs::write(&script, endless).unwrap();
        let why = launch_set(root, &script).refusal().unwrap().to_owned();
        assert!(why.contains("cap"), "{why}");
    }

    #[test]
    fn a_module_too_large_to_read_for_its_imports_refuses_trust() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        let script = root.join("src/index.mjs");
        fs::write(&script, "import \"../lib/bundle.mjs\";\n").unwrap();
        // Just under the limit: read, and trusted by content.
        let mut body = vec![b'/'; SCAN_CAP as usize];
        body[SCAN_CAP as usize - 1] = b'\n';
        fs::write(root.join("lib/bundle.mjs"), &body).unwrap();
        assert!(launch_set(root, &script).refusal().is_none());
        // One byte over, two imports in: refused, naming the file and the
        // limit, and saying how to get under it.
        body.push(b'\n');
        fs::write(root.join("lib/bundle.mjs"), &body).unwrap();
        let s = launch_set(root, &script);
        let why = s.refusal().unwrap();
        assert!(why.contains("bundle.mjs"), "{why}");
        assert!(why.contains("4 MiB limit"), "{why}");
        assert!(why.contains("split it"), "{why}");
        let lines = s.prompt_entries("x", None).join("\n");
        assert!(lines.contains("cannot be trusted"), "{lines}");
        // The entry script itself is held to the same limit.
        fs::write(&script, &body).unwrap();
        let why = launch_set(root, &script).refusal().unwrap().to_owned();
        assert!(why.contains("index.mjs"), "{why}");
    }

    #[test]
    fn a_script_in_another_language_says_what_it_loads_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("tools")).unwrap();
        let script = root.join("tools/run.py");
        fs::write(&script, "import helpers\n").unwrap();
        let s = launch_set(root, &script);
        let e: Vec<(&str, &FileState)> = s.entries().collect();
        assert!(
            e.iter().any(|(k, v)| k.ends_with("run.py: what it loads")
                && matches!(v, FileState::NotCovered { reason } if reason.contains(".py"))),
            "{e:?}"
        );
        let lines = s.prompt_entries("x", None).join("\n");
        assert!(lines.contains("not covered"), "{lines}");
    }

    #[test]
    fn the_prompt_lists_changed_files_first_with_lines_added_and_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("a.sh"), "one\ntwo\nthree\n").unwrap();
        fs::write(root.join("b.sh"), "same\n").unwrap();
        let line = "sh a.sh && sh b.sh";
        let mut trusted_set = ContentSet::new();
        trusted_set.add_argv(root, root, &[line.to_owned()]);
        let trusted = trusted_set.manifest();
        assert_eq!(trusted.digest(), trusted_set.digest());
        fs::write(root.join("a.sh"), "one\nTWO\nthree\nfour\n").unwrap();
        let mut now = ContentSet::new();
        now.add_argv(root, root, &[line.to_owned()]);
        let changes = now.changes_since(&trusted);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].describe(), "a.sh: changed (+2 −1 lines)");
        let entries = now.prompt_entries("Scripts", Some(&trusted));
        assert!(entries[0].starts_with("Scripts changed since trusted (1 file):"));
        assert!(entries[0].contains("a.sh: changed (+2 −1 lines)"));
        assert!(entries[1].contains("(2 files;"), "{entries:?}");
        // The manifest keeps no text.
        let kept = serde_json::to_string(&trusted).unwrap();
        assert!(!kept.contains("three"), "{kept}");
    }
}
