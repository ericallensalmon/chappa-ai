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
//!   inside `root` (or the script's own folder); what leads out and what is
//!   computed when it runs are listed as not covered, never followed. A
//!   bare specifier names an installed package: it is found the way Node
//!   finds it, every file of its folder is covered, then the packages it
//!   depends on in turn (see [`ContentSet::add_script_imports`]).
//! - [`ContentSet::add_script_packages`]: only the installed packages a
//!   script reaches, for a set that already covers the script's folder.
//!
//! [`ContentSet::digest`] is what goes into the trust hash. The bytes are
//! read when the hash is taken, so trusting covers the bytes as they were
//! when the person was asked.
//!
//! [`ContentManifest`] is what is kept beside a trust decision so a later
//! prompt can name what changed: each file's hash and, for text files, a
//! salted hash per line (never the text), from which the prompt says how
//! many lines were added and removed. Beside it, in its own record, a copy
//! of each text file's content ([`ContentSet::copies`],
//! [`crate::content_diff`]) lets the prompt show the changed lines. Neither
//! decides anything: whether content is trusted is always the trust hash;
//! a manifest and the copies only explain a mismatch.

use crate::content_diff::{
    ContentCopies, FileDiff, KeptText, NotKept, COPY_FILE_CAP, COPY_TOTAL_CAP, PROMPT_DIFF_LINES,
};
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
/// Build output a whole-folder walk skips: a folder with this name that
/// sits beside the file that makes it build output (Cargo's `target` next
/// to a `Cargo.toml`). What is in it is rebuilt from the sources the walk
/// does cover, so counting it would ask again after every build and push a
/// project over the caps. Narrow on purpose: a `target` folder anywhere
/// else is hashed like any other folder, and `dist`/`build` are not skipped
/// at all, since a script often runs from them as they are.
pub const BUILD_OUTPUT_DIRS: [(&str, &str); 1] = [("target", "Cargo.toml")];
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
    /// import, a package that is not installed or lies outside the folder,
    /// a script whose imports are not followed): listed, not covered,
    /// with the reason.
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
#[derive(Debug, Clone, Default)]
pub struct ContentSet {
    entries: BTreeMap<String, FileState>,
    /// Where each covered file was read from, to read it again for a
    /// manifest.
    paths: BTreeMap<String, PathBuf>,
    bytes: u64,
    refusal: Option<String>,
    /// The installed packages it covers, by the key prefix of their files
    /// (ending in `/`), so a prompt can show a package as one row.
    packages: BTreeMap<String, PackageInfo>,
    /// The build output folders a whole-folder walk skipped
    /// ([`BUILD_OUTPUT_DIRS`]), by key, with the folder's real path. Shown,
    /// never part of the digest or of equality: a build creating or filling
    /// one is not a change of what is trusted.
    build_output: BTreeMap<String, PathBuf>,
    /// Files and bytes per top-level folder of a walk, so a refusal over
    /// the caps can name the folders that made it large.
    tally: BTreeMap<String, (usize, u64)>,
    /// The keys of dependency files ([`crate::dependency_trust`]): covered
    /// by their bytes like the rest, but their text is never copied or
    /// diffed here, since a settings file among them can hold a registry
    /// credential. Their own prompt entry shows them, masked.
    apart: BTreeSet<String>,
}

impl PartialEq for ContentSet {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
            && self.paths == other.paths
            && self.bytes == other.bytes
            && self.refusal == other.refusal
            && self.packages == other.packages
            && self.apart == other.apart
    }
}

impl Eq for ContentSet {}

/// One installed package a set covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfo {
    /// `name@version` (just the name when it has no version).
    pub label: String,
    pub files: usize,
    pub bytes: u64,
    /// Its folder as found and by its real path (once when no link leads
    /// to it), for a watch on what it runs.
    pub dirs: Vec<PathBuf>,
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

/// Whether `word` is shaped like a Windows-style command-line switch (`/c`,
/// `/k`, `/?`, `/x:value`): a `/`, then letters or `?`, then optionally `:`
/// and a value, with no further `/`, `\` or `.` anywhere. The shape alone
/// decides nothing: on Windows such a word is also a path from the top of
/// the drive, so it is read like any other word and left out only when what
/// it names lies outside the folder (see [`ContentSet::add_argv`]). A word
/// with a separator or a dot after the `/` (`/./x`, `//srv/x`, `/x.sh`) is
/// not switch-shaped.
fn is_switch(word: &str) -> bool {
    let Some(rest) = word.strip_prefix('/') else {
        return false;
    };
    if rest.contains(['/', '\\', '.']) {
        return false;
    }
    let name = rest.split_once(':').map_or(rest, |(name, _)| name);
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphabetic() || c == '?')
}

/// The pieces of an argv that may name a file: each word, and the pieces
/// of a word holding spaces (a shell line passed as one argument), with
/// quotes trimmed; the value of `--flag=value` and `NAME=value`. Each comes
/// with whether it is switch-shaped ([`is_switch`]; a word holding spaces
/// is when its first piece is, like `/d /c x.cmd`).
fn candidates(words: &[String]) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for word in words {
        let first = word.split_whitespace().next().unwrap_or("");
        let mut pieces = vec![(word.clone(), is_switch(first.trim_matches(['"', '\''])))];
        if word.contains(char::is_whitespace) {
            pieces.extend(word.split_whitespace().map(|w| (w.to_owned(), false)));
        }
        for (piece, starts_with_switch) in pieces {
            let piece = piece.trim_matches(['"', '\'']);
            let shaped = starts_with_switch || is_switch(piece);
            if is_switch(piece) {
                out.push((piece.to_owned(), true));
                continue;
            }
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
            out.push((value.to_owned(), shaped || is_switch(value)));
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
    ///
    /// A switch-shaped word (`/c`, `/x:value`) is read like every other
    /// word, and kept exactly as before when it names something in the
    /// folder (on Windows, `/evil` in a project at the top of a drive is
    /// that drive's `evil`, a file of the folder). It is left out only when
    /// what it names lies outside the folder: there it is a switch, not a
    /// file, and listing it would only say "outside" about an option.
    pub fn add_argv(&mut self, root: &Path, cwd: &Path, words: &[String]) {
        let Some(root_real) = real(root) else {
            return;
        };
        for (word, switch) in candidates(words) {
            let p = Path::new(&word);
            let full = if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd.join(p)
            };
            self.add_resolved(
                &root_real,
                root,
                &full,
                p.is_absolute(),
                &word,
                false,
                switch,
            );
        }
    }

    /// One file a definition field names (`rel`, read against `base`),
    /// under the same containment as [`ContentSet::add_argv`]; recorded as
    /// missing when it is not there.
    pub fn add_named(&mut self, root: &Path, base: &Path, rel: &Path) {
        let Some(root_real) = real(root) else {
            return;
        };
        let p = rel.to_string_lossy();
        let full = if rel.is_absolute() {
            rel.to_path_buf()
        } else {
            base.join(rel)
        };
        self.add_resolved(&root_real, root, &full, rel.is_absolute(), &p, true, false);
    }

    /// Record what `word` names, `full` being where it leads (`word` read
    /// against the working folder; `absolute` whether `word` was absolute on
    /// its own). A file inside the folder is covered by its bytes, a missing
    /// one inside as missing, and one leading out as outside. With `switch`
    /// (a switch-shaped word), only what is keyed inside the folder is
    /// recorded, exactly as any other word would be; one that names nothing
    /// inside the folder is left out.
    #[allow(clippy::too_many_arguments)]
    fn add_resolved(
        &mut self,
        root_real: &Path,
        root: &Path,
        full: &Path,
        absolute: bool,
        word: &str,
        named: bool,
        switch: bool,
    ) {
        let full_lexical = lexical(full);
        let lexically_inside =
            full_lexical.starts_with(lexical(root)) || full_lexical.starts_with(root_real);
        let key_inside =
            || rel_key(root_real, &full_lexical).or_else(|| rel_key(&lexical(root), &full_lexical));
        match real(full) {
            Some(resolved) if resolved.is_dir() => {}
            Some(resolved) => {
                if let Some(key) = rel_key(root_real, &resolved) {
                    self.insert_file(key, &resolved);
                } else if absolute && !lexically_inside {
                    // A program on PATH or a path in another tree: not
                    // this folder's content, and not claimed to be.
                } else {
                    let key = match key_inside() {
                        Some(key) => key,
                        // A switch, not a file of the folder.
                        None if switch => return,
                        None => word.to_owned(),
                    };
                    self.entries.entry(key).or_insert(FileState::Outside {
                        target: resolved.display().to_string(),
                    });
                }
            }
            None => {
                if !(named || path_like(word)) {
                    return;
                }
                match key_inside() {
                    Some(key) => {
                        self.entries.entry(key).or_insert(FileState::Missing);
                    }
                    None if absolute || switch => {}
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

    /// A dependency file (see [`crate::dependency_trust`]) by `key`: covered
    /// by its bytes, or recorded as missing. One larger than `cap` refuses
    /// the set with the reason: it is never left out.
    pub fn add_dependency_file(&mut self, key: &str, path: &Path, cap: u64) {
        self.apart.insert(key.to_owned());
        match std::fs::metadata(path) {
            Ok(m) if m.len() > cap => self.refuse(format!(
                "{key} is {}, over the {} cap for a dependency file trusted by content",
                size_text(m.len()),
                size_text(cap)
            )),
            Ok(_) => self.insert_file(key.to_owned(), path),
            Err(_) => {
                if self.refusal.is_none() {
                    self.entries
                        .entry(key.to_owned())
                        .or_insert(FileState::Missing);
                }
            }
        }
    }

    /// A dependency file that is not there, so one appearing asks again.
    pub fn add_dependency_missing(&mut self, key: &str) {
        self.apart.insert(key.to_owned());
        if self.refusal.is_none() {
            self.entries
                .entry(key.to_owned())
                .or_insert(FileState::Missing);
        }
    }

    /// Whether `key` is a dependency file, whose text this set never shows.
    pub fn is_dependency_file(&self, key: &str) -> bool {
        self.apart.contains(key)
    }

    /// The dependency files covered by their bytes: key, path as read and
    /// SHA-256.
    pub fn dependency_files(&self) -> impl Iterator<Item = (&str, &Path, &str)> {
        self.covered_keys()
            .filter(|(k, _, _)| self.apart.contains(*k))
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
        self.walk(prefix, dir, &SKIPPED_DIRS, false);
    }

    /// Every file of a whole project or workspace folder, as
    /// [`ContentSet::add_tree`] reads a tree, also skipping the folders the
    /// app and its runner write there themselves ([`APP_STATE_DIRS`]): what
    /// they write is the app's record of a run, not what a source runs, and
    /// counting it would make every run ask again. Build output beside its
    /// build file ([`BUILD_OUTPUT_DIRS`]) is skipped for the same reason and
    /// listed ([`ContentSet::build_output`]).
    pub fn add_folder(&mut self, prefix: &str, dir: &Path) {
        let skipped: Vec<&str> = SKIPPED_DIRS
            .iter()
            .chain(&APP_STATE_DIRS)
            .copied()
            .collect();
        self.walk(prefix, dir, &skipped, true);
    }

    /// The build output folders a whole-folder walk skipped: each key (the
    /// prefix and the folder's path under the walked folder) and its real
    /// path.
    pub fn build_output(&self) -> impl Iterator<Item = (&str, &Path)> {
        self.build_output
            .iter()
            .map(|(k, p)| (k.as_str(), p.as_path()))
    }

    /// When a cap was passed during a walk: say which top-level folders
    /// held the most, so the person sees what to leave out.
    fn name_large_folders(&mut self) {
        if !self
            .refusal
            .as_deref()
            .is_some_and(|r| r.contains("over the cap") && !r.contains("largest folders"))
        {
            return;
        }
        let mut big: Vec<(&String, &(usize, u64))> = self.tally.iter().collect();
        big.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(b.1 .0.cmp(&a.1 .0)));
        let named: Vec<String> = big
            .into_iter()
            .take(3)
            .map(|(name, (files, bytes))| format!("{name} ({files} files, {})", size_text(*bytes)))
            .collect();
        if named.is_empty() {
            return;
        }
        if let Some(r) = self.refusal.as_mut() {
            r.push_str(&format!(
                " (the largest folders read before it stopped: {})",
                named.join(", ")
            ));
        }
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

    /// [`Self::covered_files`] with each file's key.
    pub fn covered_keys(&self) -> impl Iterator<Item = (&str, &Path, &str)> {
        self.entries.iter().filter_map(|(k, state)| match state {
            FileState::File { sha256, .. } => self
                .paths
                .get(k)
                .map(|p| (k.as_str(), p.as_path(), sha256.as_str())),
            _ => None,
        })
    }

    /// `skip_build`: leave out build output beside its build file
    /// ([`BUILD_OUTPUT_DIRS`]), recording each folder left out.
    fn walk(&mut self, prefix: &str, dir: &Path, skipped: &[&str], skip_build: bool) {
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
                    if skip_build
                        && BUILD_OUTPUT_DIRS
                            .iter()
                            .any(|(dir, beside)| name == *dir && folder.join(beside).is_file())
                    {
                        self.build_output.insert(key, target);
                        continue;
                    }
                    todo.push((target, key_rel));
                } else if target.is_file() {
                    let top_folder = match key_rel.split_once('/') {
                        Some((first, _)) => format!("{first}/"),
                        None => "the files at the top".to_owned(),
                    };
                    let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
                    let t = self.tally.entry(top_folder).or_insert((0, 0));
                    t.0 += 1;
                    t.1 += size;
                    self.insert_file(key, &target);
                    self.name_large_folders();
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
    /// computed import or a URL as not covered. Built-in modules come with
    /// the program and are skipped.
    ///
    /// A bare specifier (`lodash`, `@scope/name/sub`) names an installed
    /// package, found as Node finds it from the importing file's folder
    /// (see [`find_package`]). Every file of the package's folder is
    /// covered, not only the ones the scan would follow, since a package
    /// computes what it loads inside itself; its own nested `node_modules`
    /// hold other packages, reached in turn. Then the packages it depends
    /// on (`dependencies`, `optionalDependencies`, `peerDependencies`), each
    /// found from the package's own folder the same way: a required one that
    /// is not installed is listed as not covered, a missing optional or peer
    /// one is skipped (the package runs without it). A package whose real
    /// folder lies outside `root` and `tree` (a link into a store elsewhere)
    /// is listed as not covered, with where it is. Package files count
    /// against the caps; past them the set is refused, naming the largest
    /// packages.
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
        self.scan_script(root, script, tree_prefix, tree, true);
    }

    /// Only the installed packages `script` reaches, found and covered as
    /// [`ContentSet::add_script_imports`] covers them, for a set that
    /// already covers every file of `tree` (a whole folder): the script's
    /// own files and what they import inside the folder are read to find
    /// the packages, not listed again. A module too large to read for its
    /// imports is listed as not covered (its packages could not be
    /// followed). A script in another language reaches no packages.
    pub fn add_script_packages(
        &mut self,
        root: &Path,
        script: &Path,
        tree_prefix: &str,
        tree: &Path,
    ) {
        self.scan_script(root, script, tree_prefix, tree, false);
    }

    fn scan_script(
        &mut self,
        root: &Path,
        script: &Path,
        tree_prefix: &str,
        tree: &Path,
        record: bool,
    ) {
        let scope = Scope {
            tree_prefix: tree_prefix.to_owned(),
            tree_real: real(tree),
            root_shown: root.display().to_string(),
            root_real: real(root),
        };
        let Some(script_real) = real(script) else {
            return;
        };
        if !is_module(&script_real) {
            if record {
                let what = match script_real.extension().and_then(|e| e.to_str()) {
                    Some(ext) => format!("a .{ext} script"),
                    None => "this script".to_owned(),
                };
                self.note(
                    format!("{}: what it loads", scope.key_of(&script_real)),
                    FileState::NotCovered {
                        reason: format!(
                            "the files {what} loads from outside its folder are not followed"
                        ),
                    },
                );
            }
            return;
        }
        let mut reached: Vec<Wanted> = Vec::new();
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        let mut todo = vec![script_real];
        while let Some(file) = todo.pop() {
            if self.refusal.is_some() {
                return;
            }
            if !seen.insert(file.clone()) {
                continue;
            }
            let key = scope.key_of(&file);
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
                Ok(_) if !record => {
                    // The folder's trust already covers this file; what it
                    // cannot say is which packages the file reaches.
                    self.note(
                        format!("{key}: the packages it loads"),
                        FileState::NotCovered {
                            reason: format!(
                                "over the {} MiB limit for reading a script's imports, so the \
                                 installed packages it loads are not followed",
                                SCAN_CAP / (1024 * 1024)
                            ),
                        },
                    );
                    continue;
                }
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
                        if record {
                            self.note(
                                format!("{key}: {expr}"),
                                FileState::NotCovered {
                                    reason: "computed when it runs, so what it loads is not known"
                                        .to_owned(),
                                },
                            );
                        }
                        continue;
                    }
                    ModuleRef::Literal(spec) => spec,
                };
                let base = match module_target(&spec, dir) {
                    ModuleTarget::Builtin => continue,
                    ModuleTarget::Package(name) => {
                        reached.push(Wanted {
                            name,
                            from: dir.to_path_buf(),
                            by: None,
                            required: true,
                        });
                        continue;
                    }
                    ModuleTarget::NotFollowed(why) => {
                        if record {
                            self.note(
                                format!("{key} imports {spec}"),
                                FileState::NotCovered {
                                    reason: why.to_owned(),
                                },
                            );
                        }
                        continue;
                    }
                    ModuleTarget::Path(base) => base,
                };
                let mut modules = Vec::new();
                let mut manifests = Vec::new();
                resolve_module(&base, 2, &mut modules, &mut manifests);
                if modules.is_empty() && record {
                    let lexical_base = lexical(&base);
                    if scope.inside(&lexical_base) {
                        let k = scope.key_of(&lexical_base);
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
                    if scope.inside(&resolved) {
                        if record {
                            self.insert_file(scope.key_of(&resolved), &resolved);
                        }
                        if follow && is_module(&resolved) {
                            todo.push(resolved);
                        }
                    } else if record {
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
        if self.refusal.is_none() {
            self.add_packages(&scope, reached);
        }
    }

    /// The packages `wanted` names, and the packages they depend on, found
    /// and covered (see [`ContentSet::add_script_imports`]).
    fn add_packages(&mut self, scope: &Scope, wanted: Vec<Wanted>) {
        let mut queue: std::collections::VecDeque<Wanted> = wanted.into();
        let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
        let mut found: Vec<FoundPackage> = Vec::new();
        while let Some(w) = queue.pop_front() {
            if self.refusal.is_some() {
                return;
            }
            let shown = match &w.by {
                Some(parent) => format!("package {} (a dependency of {parent})", w.name),
                None => format!("package {}", w.name),
            };
            if !valid_package_name(&w.name) {
                if w.required {
                    self.note(
                        shown,
                        FileState::NotCovered {
                            reason: "not a package name, so it is not followed".to_owned(),
                        },
                    );
                }
                continue;
            }
            let Some(dir) = find_package(&w.from, &w.name) else {
                if w.required {
                    self.note(
                        shown,
                        FileState::NotCovered {
                            reason: format!(
                                "not installed: no node_modules/{} in {} or a folder above it",
                                w.name,
                                w.from.display()
                            ),
                        },
                    );
                }
                continue;
            };
            let Some(real_dir) = real(&dir) else {
                continue;
            };
            if !scope.inside(&real_dir) {
                self.note(
                    shown,
                    FileState::NotCovered {
                        reason: format!(
                            "installed outside the folder, at {}, so it is not covered and \
                             the source cannot read it",
                            real_dir.display()
                        ),
                    },
                );
                continue;
            }
            if !seen.insert(real_dir.clone()) {
                continue;
            }
            let meta = read_package_json(&real_dir.join("package.json"));
            let label = match (&meta.name, &meta.version) {
                (Some(n), Some(v)) => format!("{n}@{v}"),
                (Some(n), None) => n.clone(),
                (None, Some(v)) => format!("{}@{v}", w.name),
                (None, None) => w.name.clone(),
            };
            let prefix = format!("{}/", scope.key_of(&real_dir));
            if !meta.readable {
                self.note(
                    format!("package {label}: what it depends on"),
                    FileState::NotCovered {
                        reason: "its package.json cannot be read, so the packages it depends \
                                 on are not followed"
                            .to_owned(),
                    },
                );
            }
            for (dep, required) in &meta.deps {
                queue.push_back(Wanted {
                    name: dep.clone(),
                    from: real_dir.clone(),
                    by: Some(label.clone()),
                    required: *required,
                });
            }
            let mut dirs = vec![real_dir.clone()];
            if dir != real_dir {
                dirs.push(dir);
            }
            let listing = list_package(&real_dir, &prefix);
            if let Some(e) = listing.error {
                self.refuse(format!("package {label} cannot be read: {e}"));
                return;
            }
            found.push(FoundPackage {
                prefix,
                label,
                dirs,
                listing,
            });
        }
        let files: usize = found.iter().map(|p| p.listing.files.len()).sum();
        let bytes: u64 = found.iter().map(|p| p.listing.bytes).sum();
        let over = found.iter().any(|p| p.listing.over)
            || self.entries.len() + files > FILES_CAP
            || self.bytes + bytes > BYTES_CAP;
        if over {
            let mut largest: Vec<&FoundPackage> = found.iter().collect();
            largest.sort_by(|a, b| {
                (b.listing.bytes, b.listing.files.len())
                    .cmp(&(a.listing.bytes, a.listing.files.len()))
            });
            let named: Vec<String> = largest
                .iter()
                .take(3)
                .map(|p| {
                    format!(
                        "{} ({}, {})",
                        p.label,
                        size_text(p.listing.bytes),
                        plural(p.listing.files.len(), "file")
                    )
                })
                .collect();
            self.refuse(format!(
                "the installed packages it reaches add {} and {}, over the cap for trusting by \
                 content ({FILES_CAP} files, {} MiB in all); the largest: {}",
                plural(files, "file"),
                size_text(bytes),
                BYTES_CAP / (1024 * 1024),
                named.join(", ")
            ));
        }
        for p in found {
            if !over {
                for (key, path, _) in &p.listing.files {
                    self.insert_file(key.clone(), path);
                }
                for (key, target) in p.listing.outside {
                    self.entries
                        .entry(key)
                        .or_insert(FileState::Outside { target });
                }
            }
            self.packages.insert(
                p.prefix,
                PackageInfo {
                    label: p.label,
                    files: p.listing.files.len(),
                    bytes: p.listing.bytes,
                    dirs: p.dirs,
                },
            );
        }
    }

    /// The installed packages this set covers, by the key prefix of their
    /// files.
    pub fn packages(&self) -> impl Iterator<Item = (&str, &PackageInfo)> {
        self.packages.iter().map(|(k, v)| (k.as_str(), v))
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
        self.apart.extend(other.apart.iter().cloned());
        for (k, v) in &other.packages {
            self.packages.entry(k.clone()).or_insert_with(|| v.clone());
        }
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
        let packages = self
            .packages
            .iter()
            .map(|(p, info)| (p.clone(), info.label.clone()))
            .collect();
        ContentManifest {
            salt,
            files,
            packages,
        }
    }

    /// Copies of the text files of this set as it is trusted, to keep beside
    /// [`Self::manifest`] (see [`crate::content_diff`]): each text file
    /// within the caps whose bytes still hash as recorded, in key order
    /// until [`COPY_TOTAL_CAP`] is reached; the others say why they have
    /// none. A file that changed since it was hashed is left out: its text
    /// is not what is trusted.
    pub fn copies(&self) -> ContentCopies {
        let mut out = ContentCopies::default();
        let mut total = 0u64;
        for (key, state) in &self.entries {
            let (FileState::File { sha256, bytes }, Some(path)) = (state, self.paths.get(key))
            else {
                continue;
            };
            if self.apart.contains(key) {
                continue;
            }
            let in_package =
                package_prefix(self.packages.keys().map(String::as_str), key).is_some();
            let kept = if in_package {
                KeptText::NotKept {
                    why: NotKept::Package,
                }
            } else if *bytes > COPY_FILE_CAP {
                KeptText::NotKept {
                    why: NotKept::Large,
                }
            } else if total + bytes > COPY_TOTAL_CAP {
                KeptText::NotKept {
                    why: NotKept::OverTotal,
                }
            } else {
                match crate::content_diff::read_text(path, sha256) {
                    Ok(text) => {
                        total += text.len() as u64;
                        KeptText::Text { text }
                    }
                    Err(Some(why)) => KeptText::NotKept { why },
                    Err(None) => continue,
                }
            };
            out.files.insert(key.clone(), kept);
        }
        out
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
    ///
    /// An installed package is one row, not a row per file: `package
    /// name@version — N files, X KB` in the list, and in the changes a row
    /// per changed package (before the other changed files) naming its
    /// changed files.
    pub fn prompt_entries(&self, what: &str, trusted: Option<&ContentManifest>) -> Vec<String> {
        if self.is_empty() {
            return Vec::new();
        }
        let shown = |s: &str| crate::trust::visible(s);
        let mut out = Vec::new();
        let mut changed_packages: BTreeSet<String> = BTreeSet::new();
        if let Some(t) = trusted.filter(|t| t.digest() != self.digest()) {
            let changes = self.changes_since(t);
            if !changes.is_empty() {
                // Packages as they are now, and as they were for files no
                // longer there.
                let mut labels: BTreeMap<&str, &str> = t
                    .packages
                    .iter()
                    .map(|(p, l)| (p.as_str(), l.as_str()))
                    .collect();
                for (p, info) in &self.packages {
                    labels.insert(p, &info.label);
                }
                let mut by_package: BTreeMap<(&str, &str), Vec<&FileChange>> = BTreeMap::new();
                let mut loose = Vec::new();
                for c in &changes {
                    match package_prefix(labels.keys().copied(), &c.path) {
                        Some(p) => by_package.entry((labels[p], p)).or_default().push(c),
                        None => loose.push(c),
                    }
                }
                let mut entry = format!(
                    "{}{CHANGED_MARK}{}):",
                    shown(what),
                    plural(changes.len(), "file")
                );
                for ((label, prefix), list) in &by_package {
                    changed_packages.insert((*prefix).to_owned());
                    entry.push_str(&format!(
                        "\n    package {}: {} changed",
                        shown(label),
                        plural(list.len(), "file")
                    ));
                    for c in list.iter().take(PACKAGE_CHANGES_SHOWN) {
                        let mut inside = (*c).clone();
                        inside.path = c.path[prefix.len()..].to_owned();
                        entry.push_str("\n      ");
                        entry.push_str(&shown(&inside.describe()));
                    }
                    if list.len() > PACKAGE_CHANGES_SHOWN {
                        entry.push_str(&format!(
                            "\n      … and {} more",
                            list.len() - PACKAGE_CHANGES_SHOWN
                        ));
                    }
                }
                for c in loose {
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
            let in_package =
                package_prefix(self.packages.keys().map(String::as_str), key).is_some();
            if in_package && matches!(state, FileState::File { .. }) {
                continue;
            }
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
        let mut rows: Vec<(bool, &str, &PackageInfo)> = self
            .packages
            .iter()
            .map(|(p, info)| (!changed_packages.contains(p), info.label.as_str(), info))
            .collect();
        rows.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        for (unchanged, _, info) in rows {
            entry.push_str(&format!(
                "\n    package {} — {}, {}{}",
                shown(&info.label),
                plural(info.files, "file"),
                size_text(info.bytes),
                if unchanged { "" } else { " (changed)" }
            ));
        }
        out.push(entry);
        if let Some(r) = &self.refusal {
            out.push(format!("{} cannot be trusted: {}", shown(what), shown(r)));
        }
        out
    }

    /// [`Self::prompt_entries`] as data a structured prompt draws: the
    /// changed files (against `trusted`, packages grouped; each changed file
    /// outside a package with its line diff, from the decision's `copies`
    /// when it kept them), every covered file outside a package with its
    /// state, a row per package, and why the set cannot be trusted. Texts
    /// are raw (the renderer makes control characters visible). `None` when
    /// it covers nothing.
    pub fn summary(
        &self,
        what: &str,
        part_of_trust: bool,
        trusted: Option<&ContentManifest>,
        copies: Option<&ContentCopies>,
    ) -> Option<FilesSummary> {
        if self.is_empty() {
            return None;
        }
        let mut out = FilesSummary {
            what: what.to_owned(),
            part_of_trust,
            total: self.entries.len(),
            changes: Vec::new(),
            files: Vec::new(),
            packages: Vec::new(),
            refusal: self.refusal.clone(),
        };
        let mut changed_packages: BTreeSet<String> = BTreeSet::new();
        if let Some(t) = trusted.filter(|t| t.digest() != self.digest()) {
            let changes = self.changes_since(t);
            let mut labels: BTreeMap<&str, &str> = t
                .packages
                .iter()
                .map(|(p, l)| (p.as_str(), l.as_str()))
                .collect();
            for (p, info) in &self.packages {
                labels.insert(p, &info.label);
            }
            let mut by_package: BTreeMap<(&str, &str), Vec<&FileChange>> = BTreeMap::new();
            let mut loose = Vec::new();
            for c in &changes {
                match package_prefix(labels.keys().copied(), &c.path) {
                    Some(p) => by_package.entry((labels[p], p)).or_default().push(c),
                    None => loose.push(c),
                }
            }
            for ((label, prefix), list) in &by_package {
                changed_packages.insert((*prefix).to_owned());
                let mut lines: Vec<String> = list
                    .iter()
                    .take(PACKAGE_CHANGES_SHOWN)
                    .map(|c| {
                        let mut inside = (*c).clone();
                        inside.path = c.path[prefix.len()..].to_owned();
                        inside.describe()
                    })
                    .collect();
                if list.len() > PACKAGE_CHANGES_SHOWN {
                    lines.push(format!("… and {} more", list.len() - PACKAGE_CHANGES_SHOWN));
                }
                out.changes.push(ChangedFiles {
                    text: format!("package {label}: {} changed", plural(list.len(), "file")),
                    files: lines,
                    diff: None,
                    change: None,
                });
            }
            let mut budget = PROMPT_DIFF_LINES;
            for c in loose {
                let now = match (self.entries.get(&c.path), self.paths.get(&c.path)) {
                    (Some(state), Some(path)) => Some((state, path.as_path())),
                    _ => None,
                };
                // A dependency file's lines are shown, masked, by its own
                // prompt entry, never here.
                let diff = if self.apart.contains(&c.path) {
                    None
                } else {
                    crate::content_diff::file_diff(
                        &c.path,
                        t.files.get(&c.path),
                        now,
                        &t.salt,
                        copies,
                        &mut budget,
                    )
                };
                out.changes.push(ChangedFiles {
                    text: c.describe(),
                    change: Some(c.clone()),
                    files: Vec::new(),
                    diff,
                });
            }
        }
        for (key, state) in &self.entries {
            let in_package =
                package_prefix(self.packages.keys().map(String::as_str), key).is_some();
            if in_package && matches!(state, FileState::File { .. }) {
                continue;
            }
            let note = match state {
                FileState::File { .. } => String::new(),
                FileState::Missing => " (missing)".to_owned(),
                FileState::Outside { .. } => " (leads outside the folder: not covered)".to_owned(),
                FileState::NotCovered { reason } => format!(" (not covered: {reason})"),
            };
            out.files.push(format!("{key}{note}"));
        }
        let mut rows: Vec<(bool, &str, &PackageInfo)> = self
            .packages
            .iter()
            .map(|(p, info)| (!changed_packages.contains(p), info.label.as_str(), info))
            .collect();
        rows.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        for (unchanged, _, info) in rows {
            out.packages.push(format!(
                "package {} — {}, {}{}",
                info.label,
                plural(info.files, "file"),
                size_text(info.bytes),
                if unchanged { "" } else { " (changed)" }
            ));
        }
        Some(out)
    }
}

/// One group of covered files as a structured trust prompt shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesSummary {
    /// Whose files they are ("Files the commands run").
    pub what: String,
    /// Part of what is trusted (a change asks again), or only listed (the
    /// files clicked buttons run: a confirm says when one changed).
    pub part_of_trust: bool,
    /// How many paths it covers.
    pub total: usize,
    /// What changed since it was last trusted, changed packages first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ChangedFiles>,
    /// The covered paths outside installed packages, each with its state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// One row per installed package.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// Why this set cannot be trusted, if it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// One "changed since trusted" row: a file (`scripts/up.js: changed (+1
/// −0 lines)`), or a package with its changed files under it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFiles {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// The file's line changes, for a "Show changes" under its row (a
    /// changed file outside an installed package).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<FileDiff>,
    /// The change as data, for a changed file outside an installed package
    /// (`None` for a package's row): its path as the file list keys it, so
    /// a prompt draws one line per changed path, and the kind of change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<FileChange>,
}

impl FilesSummary {
    /// Paths listed for information only, outside the trust.
    pub fn listed(what: &str, files: Vec<String>) -> FilesSummary {
        FilesSummary {
            what: what.to_owned(),
            part_of_trust: false,
            total: files.len(),
            changes: Vec::new(),
            files,
            packages: Vec::new(),
            refusal: None,
        }
    }
}

/// The longest of `prefixes` that `key` starts with: the package a file
/// belongs to (a package nested in another's `node_modules` is its own).
fn package_prefix<'a>(prefixes: impl Iterator<Item = &'a str>, key: &str) -> Option<&'a str> {
    prefixes
        .filter(|p| key.starts_with(p))
        .max_by_key(|p| p.len())
}

/// How many changed files of one package a prompt names before it says
/// how many more there are.
const PACKAGE_CHANGES_SHOWN: usize = 20;

/// `12 KB`, `3.4 MB`: a size as a prompt shows it.
pub fn size_text(bytes: u64) -> String {
    const KB: u64 = 1024;
    if bytes < KB * KB {
        format!("{} KB", bytes.div_ceil(KB))
    } else {
        format!("{:.1} MB", bytes as f64 / (KB * KB) as f64)
    }
}

/// A bare specifier's package to find, and who wants it.
struct Wanted {
    name: String,
    /// The folder to look from: the importing file's, or the depending
    /// package's.
    from: PathBuf,
    /// The package that depends on it, by label (none for an import).
    by: Option<String>,
    /// Whether it must be there (an import, a `dependencies` entry) or may
    /// be missing (an optional or peer dependency).
    required: bool,
}

/// A package found, with its files listed but not yet read.
struct FoundPackage {
    prefix: String,
    label: String,
    dirs: Vec<PathBuf>,
    listing: PackageListing,
}

/// The files of one package's folder.
#[derive(Default)]
struct PackageListing {
    /// Key, real path and length of each file.
    files: Vec<(String, PathBuf, u64)>,
    /// Links that lead out of the package, by key, with where they lead.
    outside: Vec<(String, String)>,
    bytes: u64,
    /// More files than one set may cover.
    over: bool,
    error: Option<String>,
}

/// Every file under a package's real folder `top`, keyed `<prefix><path
/// under it>`, without its nested `node_modules` (other packages) and
/// `.git`; a link leading out of the package is listed as outside, never
/// followed. Stops listing past [`FILES_CAP`].
fn list_package(top: &Path, prefix: &str) -> PackageListing {
    let mut out = PackageListing::default();
    let mut seen: BTreeSet<PathBuf> = BTreeSet::new();
    let mut todo: Vec<(PathBuf, String)> = vec![(top.to_path_buf(), String::new())];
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
                out.error = Some(format!("{}: {e}", folder.display()));
                return out;
            }
        };
        names.sort();
        for (name, path) in names {
            let key_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            let target = if meta.file_type().is_symlink() {
                match real(&path) {
                    Some(t) if t.starts_with(top) => t,
                    other => {
                        let shown = other
                            .map(|t| t.display().to_string())
                            .or_else(|| {
                                std::fs::read_link(&path)
                                    .ok()
                                    .map(|t| t.display().to_string())
                            })
                            .unwrap_or_default();
                        out.outside.push((format!("{prefix}{key_rel}"), shown));
                        continue;
                    }
                }
            } else {
                path.clone()
            };
            if target.is_dir() {
                if SKIPPED_DIRS.contains(&name.as_str()) {
                    continue;
                }
                todo.push((target, key_rel));
            } else if let Some(m) = std::fs::metadata(&target).ok().filter(|m| m.is_file()) {
                if out.files.len() >= FILES_CAP {
                    out.over = true;
                    return out;
                }
                out.bytes += m.len();
                out.files
                    .push((format!("{prefix}{key_rel}"), target, m.len()));
            }
        }
    }
    out
}

/// Whether `name` is a package name a bare specifier can give: one plain
/// segment, or `@scope/name`.
fn valid_package_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    let plain = |p: &str| !p.is_empty() && p != "." && p != ".." && !p.contains(['\\', ':', '\0']);
    match parts.as_slice() {
        [one] => plain(one) && !one.starts_with('@'),
        [scope, one] => {
            scope.len() > 1 && scope.starts_with('@') && plain(&scope[1..]) && plain(one)
        }
        _ => false,
    }
}

/// The folder of package `name` as Node finds it from a file in `from`:
/// `node_modules/<name>` in `from`, then in each folder above it, skipping
/// a folder that is itself named `node_modules` (Node never looks in
/// `node_modules/node_modules`). The first one there wins, so a package's
/// own nested copy comes before one higher up. As found, links unresolved.
pub fn find_package(from: &Path, name: &str) -> Option<PathBuf> {
    if !valid_package_name(name) {
        return None;
    }
    let mut dir = Some(from);
    while let Some(d) = dir {
        if d.file_name().is_none_or(|n| n != "node_modules") {
            let mut candidate = d.join("node_modules");
            for part in name.split('/') {
                candidate.push(part);
            }
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
        dir = d.parent();
    }
    None
}

/// What a package's `package.json` says about it.
#[derive(Default)]
struct PackageJson {
    readable: bool,
    name: Option<String>,
    version: Option<String>,
    /// Each package it depends on, and whether it must be there.
    deps: Vec<(String, bool)>,
}

/// A package's name, version and what it depends on. A package without a
/// `package.json` depends on nothing; one that cannot be read or parsed
/// says so (`readable` false).
fn read_package_json(path: &Path) -> PackageJson {
    if !path.exists() {
        return PackageJson {
            readable: true,
            ..Default::default()
        };
    }
    let readable = std::fs::metadata(path).is_ok_and(|m| m.len() <= PACKAGE_JSON_CAP);
    let Some(json) = readable
        .then(|| std::fs::read(path).ok())
        .flatten()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .filter(serde_json::Value::is_object)
    else {
        return PackageJson::default();
    };
    let text = |k: &str| {
        json.get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let names = |k: &str| -> Vec<String> {
        json.get(k)
            .and_then(|v| v.as_object())
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let optional: BTreeSet<String> = names("optionalDependencies")
        .into_iter()
        .chain(names("peerDependencies"))
        .collect();
    let mut deps: BTreeMap<String, bool> = BTreeMap::new();
    for name in &optional {
        deps.insert(name.clone(), false);
    }
    for name in names("dependencies") {
        // npm lists an optional dependency under both keys.
        let required = !optional.contains(&name);
        deps.insert(name, required);
    }
    PackageJson {
        readable: true,
        name: text("name"),
        version: text("version"),
        deps: deps.into_iter().collect(),
    }
}

/// How the files a scan reaches are keyed, and which of them count as
/// inside: the script's own folder (`tree`, keyed by `tree_prefix`) and the
/// folder the definition belongs to (`root`).
struct Scope {
    tree_prefix: String,
    tree_real: Option<PathBuf>,
    root_shown: String,
    root_real: Option<PathBuf>,
}

impl Scope {
    fn key_of(&self, p: &Path) -> String {
        if let Some(rel) = self.tree_real.as_deref().and_then(|t| rel_key(t, p)) {
            return format!("{}{rel}", self.tree_prefix);
        }
        if let Some(rel) = self.root_real.as_deref().and_then(|r| rel_key(r, p)) {
            return format!("{}{}{rel}", self.root_shown, std::path::MAIN_SEPARATOR);
        }
        p.display().to_string()
    }

    fn inside(&self, p: &Path) -> bool {
        self.tree_real.as_deref().is_some_and(|t| p.starts_with(t))
            || self.root_real.as_deref().is_some_and(|r| p.starts_with(r))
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
            .map(|line| line_hash(salt, line.strip_suffix(b"\r").unwrap_or(line)))
            .collect(),
    )
}

/// The salted hash of one line (without its line break).
pub(crate) fn line_hash(salt: &str, line: &[u8]) -> u64 {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b"\0");
    h.update(line);
    let d = h.finalize();
    u64::from_le_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]])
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
    /// The installed packages it covered, by the key prefix of their files,
    /// with their `name@version`, so a later prompt can group a package's
    /// changed files under it. Explains only, like the rest.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub packages: BTreeMap<String, String>,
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

    /// A word shaped like a Windows-style switch is told apart; a word with
    /// a separator or a dot after its `/` is not switch-shaped.
    #[test]
    fn a_windows_switch_is_not_read_as_a_file() {
        for w in ["/c", "/C", "/k", "/q", "/d", "/s", "/?", "/x:value", "/ve:"] {
            assert!(is_switch(w), "{w}");
        }
        for w in [
            "/",
            "/./x",
            "//x",
            "/x.sh",
            "/x.",
            "/scripts/x",
            "/x\\y",
            "/c:a/b",
            "/x:v.txt",
            "/1",
            "/a1",
            "c",
            "x.ps1",
            "./x",
            "scripts/x.cmd",
            "-c",
        ] {
            assert!(!is_switch(w), "{w}");
        }
        let words: Vec<String> = ["cmd", "/c", "/k", "/x:value", "scripts\\x.cmd", "/s"]
            .map(str::to_owned)
            .to_vec();
        let pairs = |xs: &[(&str, bool)]| -> Vec<(String, bool)> {
            xs.iter().map(|(w, s)| (w.to_string(), *s)).collect()
        };
        assert_eq!(
            candidates(&words),
            pairs(&[
                ("cmd", false),
                ("/c", true),
                ("/k", true),
                ("/x:value", true),
                ("scripts\\x.cmd", false),
                ("/s", true),
            ])
        );
        // Inside a shell line passed as one word too: the whole word starts
        // with a switch, so it is switch-shaped as well.
        assert_eq!(
            candidates(&["cmd".to_owned(), "/d /c x.cmd".to_owned()]),
            pairs(&[
                ("cmd", false),
                ("/d /c x.cmd", true),
                ("/d", true),
                ("/c", true),
                ("x.cmd", false),
            ])
        );
    }

    /// A switch-shaped word is a file of the folder when it names one (on
    /// Windows `/evil` in a project at the top of a drive is that drive's
    /// `evil`): it is covered exactly as any other word, present or
    /// missing. Only one that names nothing inside the folder is left out.
    /// The path it leads to is given straight to the step that records it,
    /// since no test can make a project at the top of a drive.
    #[test]
    fn a_switch_shaped_word_naming_a_file_in_the_folder_is_covered_and_one_outside_is_not_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("drive");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("evil"), "run me\n").unwrap();
        fs::write(tmp.path().join("outside"), "x\n").unwrap();
        let root_real = real(&root).unwrap();
        let record = |full: &Path, switch: bool| {
            let mut s = ContentSet::new();
            s.add_resolved(&root_real, &root, full, false, "/evil", false, switch);
            s
        };
        // Inside, present: hashed by its bytes, the same as a plain word.
        let inside = record(&root.join("evil"), true);
        let e: Vec<_> = inside.entries().collect();
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0].0, "evil");
        assert!(matches!(e[0].1, FileState::File { .. }), "{e:?}");
        assert_eq!(inside.digest(), record(&root.join("evil"), false).digest());
        fs::write(root.join("evil"), "changed\n").unwrap();
        assert_ne!(record(&root.join("evil"), true).digest(), inside.digest());
        // Inside, missing: recorded as missing, the same as a plain word.
        let missing = record(&root.join("gone"), true);
        assert_eq!(
            missing.entries().collect::<Vec<_>>(),
            [("gone", &FileState::Missing)]
        );
        assert_eq!(missing.digest(), record(&root.join("gone"), false).digest());
        // Outside, present or not: a switch, not listed. A plain word there
        // is listed as leading outside.
        for full in [tmp.path().join("outside"), tmp.path().join("nothing")] {
            assert!(record(&full, true).is_empty(), "{}", full.display());
            assert!(
                matches!(
                    record(&full, false).entries().next(),
                    Some((_, FileState::Outside { .. }))
                ),
                "{}",
                full.display()
            );
        }
    }

    /// Leaving switches out changes no covered file: what is a file inside
    /// the folder stays covered by its bytes, beside any switch.
    #[test]
    fn a_switch_is_never_listed_and_a_file_inside_the_folder_stays_covered() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(root.join("scripts/x.cmd"), "echo x\n").unwrap();
        fs::write(root.join("x.ps1"), "Write-Host x\n").unwrap();
        fs::write(root.join("x"), "x\n").unwrap();
        let s = set_of(root, "cmd /d /c scripts/x.cmd /k /x:value");
        let keys: Vec<&str> = s.entries().map(|(k, _)| k).collect();
        assert_eq!(keys, ["scripts/x.cmd"]);
        assert!(matches!(
            s.entries().next().unwrap().1,
            FileState::File { .. }
        ));
        let listed = s.summary("x", true, None, None).unwrap().files;
        assert_eq!(listed, ["scripts/x.cmd"]);
        for line in ["pwsh -File x.ps1", "sh ./x"] {
            let s = set_of(root, line);
            assert_eq!(s.len(), 1, "{line}");
            assert!(
                matches!(s.entries().next().unwrap().1, FileState::File { .. }),
                "{line}"
            );
        }
        // A path that starts with `/` and then a dot or a separator is a path.
        #[cfg(unix)]
        {
            for abs in [
                format!("/.{}/x.ps1", root.display()),
                format!("/{}/x.ps1", root.display()),
            ] {
                let s = set_of(root, &format!("pwsh -File {abs}"));
                let e: Vec<_> = s.entries().collect();
                assert_eq!(e.len(), 1, "{abs}");
                assert_eq!(e[0].0, "x.ps1", "{abs}");
                assert!(matches!(e[0].1, FileState::File { .. }), "{abs}");
            }
        }
    }

    /// The digest a trust hash takes of a command with an in-folder script
    /// is the one of the script alone: a switch beside it adds nothing, and
    /// the script's bytes still decide it.
    #[test]
    fn a_switch_beside_an_in_folder_script_leaves_the_trusted_digest_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(root.join("scripts/x.cmd"), "echo x\n").unwrap();
        let with = set_of(root, "cmd /c scripts/x.cmd").digest();
        assert_eq!(with, set_of(root, "cmd scripts/x.cmd").digest());
        let mut alone = ContentSet::new();
        alone.insert_file(
            "scripts/x.cmd".to_owned(),
            &real(&root.join("scripts/x.cmd")).unwrap(),
        );
        assert_eq!(with, alone.digest());
        fs::write(root.join("scripts/x.cmd"), "echo y\n").unwrap();
        assert_ne!(set_of(root, "cmd /c scripts/x.cmd").digest(), with);
    }

    /// A file the commands no longer name is one change, carrying its path
    /// as the file list keys it, so a prompt draws it once.
    #[test]
    fn a_file_no_longer_named_is_one_change_carrying_its_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(root.join("scripts/a.js"), "a\n").unwrap();
        fs::write(root.join("scripts/b.js"), "b\n").unwrap();
        let trusted = set_of(root, "node scripts/a.js scripts/b.js").manifest();
        let now = set_of(root, "node scripts/a.js");
        let summary = now.summary("x", true, Some(&trusted), None).unwrap();
        assert_eq!(summary.changes.len(), 1, "{:?}", summary.changes);
        let change = summary.changes[0].change.as_ref().unwrap();
        assert_eq!(change.path, "scripts/b.js");
        assert_eq!(change.kind, ChangeKind::NoLongerNamed);
        assert_eq!(summary.changes[0].text, "scripts/b.js: no longer named");
        assert_eq!(summary.files, ["scripts/a.js"]);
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
        // program; a package that is not installed is listed as not
        // covered.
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

    /// Write `files` (path under `root`, text) into place.
    fn write_all(root: &Path, files: &[(&str, &str)]) {
        for (rel, text) in files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
    }

    /// A package is found as Node finds it: `node_modules/<name>` in the
    /// importing file's folder, then in each folder above, the nearest
    /// first, never inside a folder named `node_modules` itself; scoped
    /// names are two folders deep; what is not a package name is not
    /// looked for.
    #[test]
    fn a_package_is_found_from_the_importer_the_way_node_finds_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in [
            "node_modules/a",
            "node_modules/@s/b",
            "node_modules/x/node_modules/a",
            "src/deep/er/here",
            "src/node_modules/a",
            "node_modules/@s/node_modules/c",
        ] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let found = |from: &str, name: &str| {
            find_package(&root.join(from), name).map(|p| {
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
        };
        // From a deep importer, the walk up finds the nearest copy.
        assert_eq!(
            found("src/deep/er/here", "a").as_deref(),
            Some("src/node_modules/a")
        );
        assert_eq!(found("lib", "a").as_deref(), Some("node_modules/a"));
        // A package's own nested copy comes before the one higher up.
        assert_eq!(
            found("node_modules/x", "a").as_deref(),
            Some("node_modules/x/node_modules/a")
        );
        // Scoped: two folders deep.
        assert_eq!(
            found("src/deep", "@s/b").as_deref(),
            Some("node_modules/@s/b")
        );
        assert_eq!(found("src", "@s").as_deref(), None);
        // Never `node_modules/node_modules`, even from inside one.
        fs::create_dir_all(root.join("node_modules/node_modules/z")).unwrap();
        assert_eq!(found("node_modules/a", "z"), None);
        assert_eq!(found("src", "missing"), None);
        for bad in ["..", "../x", "a/b", "@s/../x", "", "@/x", "c:x"] {
            assert_eq!(found("src", bad), None, "{bad}");
        }
    }

    /// A project whose script imports installed packages every way Node
    /// can load them.
    fn package_project(root: &Path) -> PathBuf {
        write_all(
            root,
            &[
                (
                    "src/main.mjs",
                    "import { esm } from \"esm-pkg\";\nimport { t } from '@scope/tool/sub.js';\n\
                     const c = require(\"cjs-pkg\");\nimport fs from 'node:fs';\n",
                ),
                (
                    "node_modules/esm-pkg/package.json",
                    r#"{"name":"esm-pkg","version":"1.0.0","type":"module","exports":"./index.js"}"#,
                ),
                (
                    "node_modules/esm-pkg/index.js",
                    "const p = 'inner';\nexport const esm = (await import('./parts/' + p + '.js')).v;\n",
                ),
                ("node_modules/esm-pkg/parts/inner.js", "export const v = 1;\n"),
                (
                    "node_modules/@scope/tool/package.json",
                    r#"{"name":"@scope/tool","version":"2.0.0"}"#,
                ),
                ("node_modules/@scope/tool/sub.js", "exports.t = 1;\n"),
                (
                    "node_modules/cjs-pkg/package.json",
                    r#"{"name":"cjs-pkg","version":"3.1.0","dependencies":{"dep-a":"1","gone":"1"},
                       "optionalDependencies":{"maybe":"1"},"peerDependencies":{"peer":"1"}}"#,
                ),
                ("node_modules/cjs-pkg/index.js", "module.exports = require('dep-a');\n"),
                (
                    "node_modules/cjs-pkg/node_modules/dep-a/package.json",
                    r#"{"name":"dep-a","version":"1.2.0","dependencies":{"dep-b":"1"}}"#,
                ),
                (
                    "node_modules/cjs-pkg/node_modules/dep-a/index.js",
                    "module.exports = 1;\n",
                ),
                (
                    "node_modules/dep-b/package.json",
                    r#"{"name":"dep-b","version":"0.1.0"}"#,
                ),
                ("node_modules/dep-b/index.js", "module.exports = 2;\n"),
                (
                    "node_modules/dep-a/package.json",
                    r#"{"name":"dep-a","version":"0.9.0"}"#,
                ),
                ("node_modules/dep-a/index.js", "module.exports = 0;\n"),
                (
                    "node_modules/unreached/package.json",
                    r#"{"name":"unreached","version":"1.0.0"}"#,
                ),
                ("node_modules/unreached/index.js", "module.exports = 3;\n"),
            ],
        );
        root.join("src/main.mjs")
    }

    /// Each installed package a script reaches is covered by every file in
    /// its folder (also files only a computed path inside it loads), apart
    /// from its own nested packages, which are reached in turn through what
    /// it depends on, found from its own folder. A missing required
    /// dependency is listed as not covered, a missing optional or peer one
    /// is skipped, and a package nothing reaches is not covered at all.
    #[test]
    fn an_imported_package_is_covered_by_every_file_in_its_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let script = package_project(root);
        let s = launch_set(root, &script);
        let keys: Vec<String> = s
            .entries()
            .filter(|(_, v)| matches!(v, FileState::File { .. }))
            .map(|(k, _)| k.replace('\\', "/"))
            .collect();
        let has = |tail: &str| keys.iter().any(|k| k.ends_with(tail));
        for f in [
            "node_modules/esm-pkg/package.json",
            "node_modules/esm-pkg/index.js",
            "node_modules/esm-pkg/parts/inner.js",
            "node_modules/@scope/tool/sub.js",
            "node_modules/@scope/tool/package.json",
            "node_modules/cjs-pkg/index.js",
            "node_modules/cjs-pkg/node_modules/dep-a/index.js",
            "node_modules/dep-b/index.js",
        ] {
            assert!(has(f), "{f}: {keys:?}");
        }
        // The nearer copy of dep-a is the one covered; nothing reaches the
        // other, or the unreached package.
        assert!(
            !keys
                .iter()
                .any(|k| k.ends_with("node_modules/dep-a/index.js") && !k.contains("cjs-pkg")),
            "{keys:?}"
        );
        assert!(!has("unreached/index.js"), "{keys:?}");
        let e: BTreeMap<&str, &FileState> = s.entries().collect();
        assert!(
            matches!(
                e.get("package gone (a dependency of cjs-pkg@3.1.0)"),
                Some(FileState::NotCovered { reason }) if reason.contains("not installed")
            ),
            "{e:?}"
        );
        assert!(
            !e.keys().any(|k| k.contains("maybe") || k.contains("peer")),
            "{e:?}"
        );
        let labels: Vec<&str> = s.packages().map(|(_, p)| p.label.as_str()).collect();
        let mut sorted = labels.clone();
        sorted.sort();
        assert_eq!(
            sorted,
            [
                "@scope/tool@2.0.0",
                "cjs-pkg@3.1.0",
                "dep-a@1.2.0",
                "dep-b@0.1.0",
                "esm-pkg@1.0.0"
            ]
        );
        assert!(s.refusal().is_none());
        // The load-time list holds every package file by its real path.
        assert!(s
            .covered_files()
            .any(|(p, _)| p.ends_with("parts/inner.js") || p.ends_with("parts\\inner.js")));

        // The prompt shows each package as one row, not a row per file.
        let listed = s.prompt_entries("x", None).join("\n");
        assert!(
            listed.contains("package esm-pkg@1.0.0 — 3 files, 1 KB"),
            "{listed}"
        );
        assert!(!listed.contains("parts/inner.js"), "{listed}");

        // A file deep in a package changes: new content, and the prompt
        // names the package first and the file under it.
        let trusted = s.manifest();
        let before = s.digest();
        fs::write(
            root.join("node_modules/esm-pkg/parts/inner.js"),
            "export const v = 2;\n",
        )
        .unwrap();
        fs::write(root.join("src/main.mjs"), {
            let mut t = fs::read_to_string(&script).unwrap();
            t.push_str("// note\n");
            t
        })
        .unwrap();
        let now = launch_set(root, &script);
        assert_ne!(now.digest(), before);
        let entries = now.prompt_entries("x", Some(&trusted));
        let changed = &entries[0];
        let lines: Vec<&str> = changed.lines().collect();
        assert!(
            lines[0].contains("changed since trusted (2 files)"),
            "{changed}"
        );
        assert_eq!(
            lines[1], "    package esm-pkg@1.0.0: 1 file changed",
            "{changed}"
        );
        assert_eq!(
            lines[2], "      parts/inner.js: changed (+1 −1 lines)",
            "{changed}"
        );
        assert!(
            lines[3].ends_with("main.mjs: changed (+1 −0 lines)"),
            "{changed}"
        );
        assert!(
            entries[1].contains("package esm-pkg@1.0.0 — 3 files, 1 KB (changed)"),
            "{}",
            entries[1]
        );
        // An unreached package changing changes nothing.
        let now_digest = now.digest();
        fs::write(root.join("node_modules/unreached/index.js"), "x").unwrap();
        assert_eq!(launch_set(root, &script).digest(), now_digest);
        // Installing a missing dependency is new content.
        write_all(root, &[("node_modules/gone/index.js", "1")]);
        assert_ne!(launch_set(root, &script).digest(), now_digest);
    }

    /// A package reached through a link is covered by its real folder when
    /// that lies inside (a store under `node_modules`), and not covered when
    /// it lies outside: listed, with where it is.
    #[cfg(unix)]
    #[test]
    fn a_linked_package_is_covered_only_when_its_real_folder_is_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        write_all(
            &root,
            &[
                ("src/main.mjs", "import 'stored';\nimport 'far';\n"),
                (
                    "node_modules/.store/stored@1.0.0/node_modules/stored/package.json",
                    r#"{"name":"stored","version":"1.0.0","dependencies":{"helper":"1"}}"#,
                ),
                (
                    "node_modules/.store/stored@1.0.0/node_modules/stored/index.js",
                    "require('helper');\n",
                ),
                (
                    "node_modules/.store/helper@1.0.0/node_modules/helper/index.js",
                    "1",
                ),
            ],
        );
        write_all(tmp.path(), &[("elsewhere/far/index.js", "1")]);
        let link = |target: &Path, at: &Path| {
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(target, at).unwrap();
        };
        link(
            &root.join("node_modules/.store/stored@1.0.0/node_modules/stored"),
            &root.join("node_modules/stored"),
        );
        // The store's layout: a dependency sits beside the package.
        link(
            &root.join("node_modules/.store/helper@1.0.0/node_modules/helper"),
            &root.join("node_modules/.store/stored@1.0.0/node_modules/helper"),
        );
        link(
            &tmp.path().join("elsewhere/far"),
            &root.join("node_modules/far"),
        );
        let s = launch_set(&root, &root.join("src/main.mjs"));
        let e: BTreeMap<&str, &FileState> = s.entries().collect();
        assert!(
            e.keys()
                .any(|k| k.ends_with(".store/stored@1.0.0/node_modules/stored/index.js")),
            "{e:?}"
        );
        assert!(
            e.keys()
                .any(|k| k.ends_with(".store/helper@1.0.0/node_modules/helper/index.js")),
            "{e:?}"
        );
        assert!(
            matches!(
                e.get("package far"),
                Some(FileState::NotCovered { reason }) if reason.contains("installed outside the folder")
            ),
            "{e:?}"
        );
        assert!(!e.keys().any(|k| k.contains("elsewhere")), "{e:?}");
        let stored = s
            .packages()
            .find(|(_, p)| p.label == "stored@1.0.0")
            .unwrap()
            .1;
        assert_eq!(stored.dirs.len(), 2, "{stored:?}");
    }

    /// Package files count against the caps: past them the set is refused,
    /// naming the largest packages, and nothing is silently left out.
    #[test]
    fn installed_packages_past_the_cap_are_refused_naming_the_largest() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_all(
            root,
            &[
                ("src/main.mjs", "import 'big';\nimport 'small';\n"),
                (
                    "node_modules/big/package.json",
                    r#"{"name":"big","version":"9.0.0"}"#,
                ),
                (
                    "node_modules/small/package.json",
                    r#"{"name":"small","version":"1.0.0"}"#,
                ),
            ],
        );
        for i in 0..FILES_CAP {
            fs::write(root.join(format!("node_modules/big/f{i}.js")), "x").unwrap();
        }
        let s = launch_set(root, &root.join("src/main.mjs"));
        let why = s.refusal().expect("over the cap");
        assert!(why.contains("over the cap"), "{why}");
        assert!(why.contains("the largest: big@9.0.0"), "{why}");
        assert!(why.contains("small@1.0.0"), "{why}");
        // Under the cap, the same packages are covered.
        for i in 10..FILES_CAP {
            fs::remove_file(root.join(format!("node_modules/big/f{i}.js"))).unwrap();
        }
        assert!(launch_set(root, &root.join("src/main.mjs"))
            .refusal()
            .is_none());
    }

    /// For a set that already covers the folder, only the packages are
    /// added: the script's own imports are read, not listed again.
    #[test]
    fn a_whole_folder_set_gains_only_the_packages_its_script_reaches() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let script = package_project(root);
        fs::write(
            root.join("src/main.mjs"),
            "import './helper.mjs';\nawait import(name);\n",
        )
        .unwrap();
        fs::write(root.join("src/helper.mjs"), "import 'esm-pkg';\n").unwrap();
        let prefix = format!("{}{}", root.display(), std::path::MAIN_SEPARATOR);
        let mut s = ContentSet::new();
        s.add_folder(&prefix, root);
        let folder_only = s.clone();
        s.add_script_packages(root, &script, &prefix, root);
        let added: Vec<&str> = s
            .entries()
            .map(|(k, _)| k)
            .filter(|k| !folder_only.entries().any(|(f, _)| f == *k))
            .collect();
        assert!(!added.is_empty());
        assert!(
            added.iter().all(|k| k.contains("node_modules")),
            "{added:?}"
        );
        assert_eq!(
            s.packages()
                .map(|(_, p)| p.label.as_str())
                .collect::<Vec<_>>(),
            ["esm-pkg@1.0.0"]
        );
    }
}

#[cfg(test)]
mod build_output_tests {
    use super::*;
    use std::fs;

    fn folder_set(root: &Path) -> ContentSet {
        let mut s = ContentSet::new();
        s.add_folder("p:", root);
        s
    }

    #[test]
    fn a_whole_folder_skips_cargo_build_output_beside_its_cargo_toml_and_lists_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::write(root.join("target/debug/app"), "binary").unwrap();
        // A crate of a workspace with its own output folder.
        fs::create_dir_all(root.join("crates/lib/target")).unwrap();
        fs::write(root.join("crates/lib/Cargo.toml"), "[package]\n").unwrap();
        fs::write(root.join("crates/lib/target/out"), "x").unwrap();

        let s = folder_set(root);
        let keys: Vec<&str> = s.entries().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            ["p:Cargo.toml", "p:crates/lib/Cargo.toml", "p:src/main.rs"]
        );
        let skipped: Vec<&str> = s.build_output().map(|(k, _)| k).collect();
        assert_eq!(skipped, ["p:crates/lib/target", "p:target"]);

        // A build writing more output is not a change of what is trusted.
        fs::write(root.join("target/debug/app"), "rebuilt").unwrap();
        fs::write(root.join("target/debug/more"), "y").unwrap();
        let again = folder_set(root);
        assert_eq!(again.digest(), s.digest());
        assert_eq!(again, s);
        // Editing the source is.
        fs::write(root.join("src/main.rs"), "fn main() { run() }\n").unwrap();
        assert_ne!(folder_set(root).digest(), s.digest());
    }

    /// The negative control: only `target` beside a `Cargo.toml` is build
    /// output. One anywhere else is hashed like any folder, and so is
    /// `target` under a tree walk (a script's own folder).
    #[test]
    fn a_target_folder_not_beside_a_cargo_toml_is_still_hashed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/run.sh"), "echo hi").unwrap();
        fs::create_dir_all(root.join("docs/target")).unwrap();
        fs::write(root.join("docs/target/page.md"), "x").unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::write(root.join("dist/index.js"), "x").unwrap();
        fs::write(root.join("package.json"), r#"{"scripts":{"build":"tsc"}}"#).unwrap();
        let s = folder_set(root);
        let keys: Vec<&str> = s.entries().map(|(k, _)| k).collect();
        assert!(keys.contains(&"p:target/run.sh"), "{keys:?}");
        assert!(keys.contains(&"p:docs/target/page.md"), "{keys:?}");
        assert!(
            keys.contains(&"p:dist/index.js"),
            "dist is what a script often runs"
        );
        assert_eq!(s.build_output().count(), 0);
        let before = s.digest();
        fs::write(root.join("target/run.sh"), "echo changed").unwrap();
        assert_ne!(folder_set(root).digest(), before);

        fs::write(root.join("Cargo.toml"), "[package]\n").unwrap();
        let mut tree = ContentSet::new();
        tree.add_tree("t:", root);
        assert!(tree.entries().any(|(k, _)| k == "t:target/run.sh"));
        assert_eq!(tree.build_output().count(), 0);
    }

    #[test]
    fn a_folder_over_the_cap_names_the_folders_that_made_it_large() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("assets")).unwrap();
        for i in 0..=FILES_CAP {
            fs::write(root.join("assets").join(format!("f{i}")), "").unwrap();
        }
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.rs"), "x").unwrap();
        let s = folder_set(root);
        let why = s.refusal().expect("over the cap");
        assert!(why.contains("over the cap"), "{why}");
        assert!(why.contains("assets/ ("), "{why}");
    }
}
