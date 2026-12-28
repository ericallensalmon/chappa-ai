//! How a launched source is held to what the person trusted.
//!
//! A source's trust covers files by their bytes (see [`super::LaunchContent`]),
//! but a text scan cannot see every file a program loads or reads: a worker
//! started from a computed URL, a child process, a data file outside the
//! folder, an import whose name is computed when it runs. So a launched
//! source is held one of two ways, and its trust prompt says which:
//!
//! - **Enforced by Node** ([`Hold::Enforced`]): a source whose program is
//!   Node with the permission model and load hooks runs under
//!   `--permission`, may read only inside its project or workspace folder
//!   (and its script's folder), may not start programs, worker threads or
//!   native add-ons unless its definition declares the need, may write only
//!   where it declares, and loads every module through an app-shipped hook
//!   ([`HOOK`]) that refuses a module which is not one of the trusted files
//!   or changed since. What it cannot read it cannot run, and what it loads
//!   is checked when it loads, whatever the scan saw.
//! - **Trusted by its whole folder** ([`Hold::WholeFolder`]): anything the
//!   app cannot hold that way (another language, a Node without the
//!   permission model, a command line through the shell, a source that
//!   declares it starts programs or loads add-ons) is trusted by every file
//!   of its project or workspace folder, so any change there asks again.
//!
//! A source may declare a smaller trust folder (`root:`, checked by
//! [`trust_folder`]): a whole-folder trust then covers that folder instead,
//! and an enforced source may read only inside it.
//!
//! The app's own stack runner is the one exception ([`Hold::Runner`]): what
//! it runs on its own is held by its stack definition's trust, by content.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The module every enforced Node source loads first (see the module docs).
pub const HOOK: &str = include_str!("guard_hook.mjs");

/// Longest a Node version check may take before the program is taken as
/// unable to hold a source.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the probe prints first when the program can enforce, followed by
/// its version.
const PROBE_MARK: &str = "chappa-source-guard ";

/// The probe: the permission model is on and keeps reads, children and
/// workers out by default, and synchronous load hooks exist (they cover
/// `require` and run in the loading thread).
const PROBE_JS: &str = "const m=require('node:module');\
if(typeof m.registerHooks!=='function'||typeof m.syncBuiltinESMExports!=='function'||!process.permission\
||process.permission.has('child')||process.permission.has('worker')\
||process.permission.has('fs.read',process.execPath)||process.permission.has('fs.write',process.execPath))\
process.exit(3);\
console.log('chappa-source-guard '+process.version);";

/// One thing a source declares it needs that an enforced source otherwise
/// may not do.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Need {
    /// Start other programs. Node cannot hold what they do, so such a
    /// source is trusted by its whole folder.
    ChildProcess,
    /// Start worker threads (each loads through the same check).
    Worker,
    /// Load native add-ons. Like a program, out of Node's reach: whole
    /// folder.
    Addons,
    /// Write under this path, relative to the project or workspace folder.
    FsWrite(String),
    /// Read this one file outside the folder (`~/…` or an absolute path): a
    /// settings file with a credential, which has no place in a project.
    /// The app starts the source only while the file is readable by the
    /// person alone ([`settings_file`]).
    FsRead(String),
    /// Call this credential broker service (by its name) through the app:
    /// the app adds the service's token on its own side, so the source
    /// never holds it ([`broker::source_link`]). Not a capability Node
    /// holds: every source may declare it.
    Service(String),
}

impl Need {
    /// As written in the definition and shown in the prompt.
    pub fn text(&self) -> String {
        match self {
            Need::ChildProcess => "child_process".to_owned(),
            Need::Worker => "worker".to_owned(),
            Need::Addons => "addons".to_owned(),
            Need::FsWrite(p) => format!("fs_write:{p}"),
            Need::FsRead(p) => format!("fs_read:{p}"),
            Need::Service(name) => format!("service:{name}"),
        }
    }
}

/// The needs a definition's `source: {needs: [...]}` declares, sorted and
/// without repeats. An unknown word is refused, so a misspelt need is never
/// quietly dropped.
pub fn parse_needs(words: &[String]) -> Result<Vec<Need>, String> {
    let mut out = Vec::new();
    for word in words {
        out.push(parse_need(word.trim())?);
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn parse_need(word: &str) -> Result<Need, String> {
    match word {
        "child_process" => return Ok(Need::ChildProcess),
        "worker" => return Ok(Need::Worker),
        "addons" => return Ok(Need::Addons),
        _ => {}
    }
    if let Some(rel) = word.strip_prefix("fs_write:") {
        let rel = rel.trim().replace('\\', "/");
        let rel = rel.trim_end_matches('/');
        let p = Path::new(rel);
        let plain = !rel.is_empty()
            && !p.is_absolute()
            && !rel.starts_with('/')
            && !rel.contains(':')
            && p.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !plain {
            return Err(format!(
                "`fs_write:{rel}` must name a path inside the folder, without `..`"
            ));
        }
        return Ok(Need::FsWrite(rel.to_owned()));
    }
    if let Some(file) = word.strip_prefix("fs_read:") {
        let file = file.trim();
        let at_home = file.strip_prefix("~/");
        let p = Path::new(at_home.unwrap_or(file));
        // `*` would be a pattern to Node, letting in more than one file.
        let plain = !file.contains(['*', '\0', '\n', '\r'])
            && !file.ends_with(['/', '\\'])
            && p.is_absolute() != at_home.is_some()
            && !p
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir));
        if !plain {
            return Err(format!(
                "`fs_read:{file}` must name one file, as `~/…` in your home folder or by its full \
                 path, without `..` or `*`"
            ));
        }
        return Ok(Need::FsRead(file.to_owned()));
    }
    if let Some(name) = word.strip_prefix("service:") {
        let name = name.trim();
        if !broker::policy::valid_service_name(name) {
            return Err(format!(
                "`service:{name}` must name a credential broker service: lowercase letters, \
                 digits, `-` and `_`"
            ));
        }
        return Ok(Need::Service(name.to_owned()));
    }
    Err(format!(
        "unknown need `{word}`: a source can declare child_process, worker, addons, \
         fs_write:<path inside the folder>, fs_read:<one file outside it> or \
         service:<a credential broker service>"
    ))
}

/// The file a declared `fs_read:` (`written`) names, checked just before the
/// launch: it exists, is a file and not a link, is not one of the app's own
/// (`app_dir`: its tokens and stores), and only the person can read it. A
/// credential other users can read may already be theirs, so the source is
/// not started until that is put right.
pub fn settings_file(
    written: &str,
    home: Option<&Path>,
    app_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let path = match written.strip_prefix("~/") {
        Some(rest) => home
            .ok_or_else(|| format!("`{written}`: there is no home folder"))?
            .join(rest),
        None => PathBuf::from(written),
    };
    let meta = std::fs::symlink_metadata(&path)
        .map_err(|_| format!("the settings file {written} does not exist; make it first"))?;
    if is_link(&meta) || !meta.is_file() {
        return Err(format!("`{written}` is not a plain file"));
    }
    let real = std::fs::canonicalize(&path).map_err(|e| format!("`{written}`: {e}"))?;
    let app_real = app_dir.and_then(|d| std::fs::canonicalize(d).ok());
    if app_real.is_some_and(|d| real.starts_with(d)) {
        return Err(format!("`{written}` is one of the app's own files"));
    }
    match stack_core::owner_only::is_owner_only(&path) {
        Ok(true) => Ok(path),
        Ok(false) => Err(format!(
            "other users can read the settings file {written}; make it yours alone ({}) and \
             replace the credential in it",
            if cfg!(windows) {
                "icacls <file> /inheritance:r /grant:r \"%USERNAME%:F\""
            } else {
                "chmod 600"
            }
        )),
        Err(e) => Err(format!("who can read {written} could not be checked: {e}")),
    }
}

/// A source's declared trust folder (`root:` in its `source:` options),
/// checked: what a whole-folder trust covers instead of the whole project or
/// workspace folder, and the only folder an enforced source may read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustFolder {
    /// As shown: the path under the project or workspace folder, `/`
    /// separated, without `.` parts or a trailing separator.
    pub rel: String,
    /// The folder joined onto the project or workspace folder as given
    /// (the spelling the folder walk and the watcher see).
    pub path: PathBuf,
    /// The folder by its real path.
    pub real: PathBuf,
}

/// Check a declared `root:` (`written`) against the project or workspace
/// folder `base` and the source's script (`script`, the file its command
/// runs). The folder must lie inside `base` with no `..`, no absolute or
/// drive path, and no link or junction anywhere on the way down (a link
/// can point out now or later, and a trust folder reached through one would
/// cover files that are not where the definition says); by its real path it
/// must still be inside `base`; and the script, by its real path, must be
/// inside it. Anything that cannot be checked is refused with the reason,
/// never widened to the whole folder.
pub fn trust_folder(
    base: &Path,
    written: &str,
    script: Option<&Path>,
) -> Result<TrustFolder, String> {
    let shown = written.trim();
    let text = shown.replace('\\', "/");
    let text = text.trim_end_matches('/');
    if text.is_empty() {
        return Err("`root` is empty; leave it out to trust the whole folder".to_owned());
    }
    if text.starts_with('/') || text.contains(':') || Path::new(text).is_absolute() {
        return Err(format!(
            "`root: {shown}` must be a folder inside the project folder, written relative to it"
        ));
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                return Err(format!(
                    "`root: {shown}` leads out of the project folder through `..`"
                ))
            }
            name => parts.push(name),
        }
    }
    if parts.is_empty() {
        return Err(format!(
            "`root: {shown}` names the project folder itself; leave it out to trust the whole folder"
        ));
    }
    let rel = parts.join("/");
    let mut path = base.to_path_buf();
    for part in &parts {
        path.push(part);
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|_| format!("`root: {rel}` does not exist in the project folder"))?;
        if is_link(&meta) {
            return Err(format!(
                "`root: {rel}` goes through a link ({}); name the folder itself",
                plain_path(&path)
            ));
        }
        if !meta.is_dir() {
            return Err(format!("`root: {rel}` is not a folder"));
        }
    }
    let base_real = std::fs::canonicalize(base)
        .map_err(|e| format!("`root: {rel}` cannot be checked: the project folder: {e}"))?;
    let real = std::fs::canonicalize(&path)
        .map_err(|e| format!("`root: {rel}` cannot be checked: {e}"))?;
    if real == base_real || !real.starts_with(&base_real) {
        return Err(format!(
            "`root: {rel}` leads out of the project folder (to {})",
            plain_path(&real)
        ));
    }
    let Some(script) = script else {
        return Err(format!(
            "`root: {rel}` must hold the source's script, and its command names no script file"
        ));
    };
    let script_real = std::fs::canonicalize(script)
        .map_err(|e| format!("`root: {rel}` cannot be checked: its script: {e}"))?;
    if !script_real.starts_with(&real) {
        return Err(format!(
            "`root: {rel}` does not hold the source's script ({})",
            plain_path(&script_real)
        ));
    }
    Ok(TrustFolder { rel, path, real })
}

/// A link of any kind: a symbolic link, or on Windows any reparse point (a
/// junction, a mount point), whatever the standard check calls it.
fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// How a launched source is held (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    Enforced(NodePlan),
    WholeFolder { why: String },
    Runner,
}

/// An enforced Node launch: everything the guarded command line is built
/// from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodePlan {
    /// The Node program, resolved.
    pub program: PathBuf,
    /// What it said its version is.
    pub version: String,
    /// The script by its real path, and the words after it.
    pub script_word: String,
    pub rest: Vec<String>,
    /// Folders it may read: the project or workspace folder, and the
    /// script's own folder when that lies outside it.
    pub reads: Vec<PathBuf>,
}

impl Hold {
    /// What goes into the trust hash: the way it is held, and with which
    /// Node.
    pub fn tag(&self) -> String {
        match self {
            Hold::Enforced(plan) => format!("node-permission {}", plan.version),
            Hold::WholeFolder { .. } => "whole-folder".to_owned(),
            Hold::Runner => "stack-runner".to_owned(),
        }
    }

    pub fn is_whole_folder(&self) -> bool {
        matches!(self, Hold::WholeFolder { .. })
    }
}

/// Whether a shell line can be run as its words with no shell in between:
/// nothing in it means anything to `sh` or `cmd` (no quotes, variables,
/// globs, redirections, pipes or chaining).
pub fn plain_shell_line(line: &str) -> bool {
    line.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || c == ' '
            || c == '\t'
            || "-_./=:@+,".contains(c)
            || (cfg!(windows) && c == '\\')
    })
}

/// Whether `path` is a native add-on (`.node`), which an enforced source
/// never loads.
pub fn is_native_addon(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("node"))
}

/// Whether `program` (resolved) is Node itself.
pub fn is_node(program: &Path) -> bool {
    let stem = program
        .file_stem()
        .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("node"));
    let ext = program
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    if cfg!(windows) {
        stem && ext.as_deref() == Some("exe")
    } else {
        stem && ext.is_none()
    }
}

/// The version of Node at `program` when it can hold a source (the
/// permission model and synchronous load hooks), else `None`. Asked once per
/// program path, length and modification time for the life of the app.
pub fn node_guard_version(program: &Path) -> Option<String> {
    type Key = (PathBuf, u64, Option<std::time::SystemTime>);
    static SEEN: OnceLock<Mutex<BTreeMap<Key, Option<String>>>> = OnceLock::new();
    let meta = std::fs::metadata(program).ok()?;
    let key: Key = (program.to_path_buf(), meta.len(), meta.modified().ok());
    let seen = SEEN.get_or_init(Default::default);
    if let Some(v) = seen.lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
        return v.clone();
    }
    let version = probe(program);
    seen.lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, version.clone());
    version
}

fn probe(program: &Path) -> Option<String> {
    let mut cmd = Command::new(program);
    let mut child = stack_core::child_env::no_window(&mut cmd)
        .args(["--permission", "-e", PROBE_JS])
        .env_remove("NODE_OPTIONS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut out = String::new();
    use std::io::Read;
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let version = out.lines().next()?.strip_prefix(PROBE_MARK)?.trim();
    let shaped = version.starts_with('v')
        && version.len() <= 32
        && version[1..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    shaped.then(|| version.to_owned())
}

/// `path` as Node and a file URL take it: on Windows without the `\\?\`
/// prefix a canonical path carries.
pub fn plain_path(path: &Path) -> String {
    let s = path.display().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    s.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(s)
}

/// Percent-encode every byte outside `keep`.
fn encode(s: &str, keep: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || keep.as_bytes().contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A `file:` URL for an absolute path, every byte that could be read as
/// something else percent-encoded (spaces too, so it fits NODE_OPTIONS
/// unquoted).
pub fn file_url(path: &Path) -> String {
    let plain = plain_path(path).replace('\\', "/");
    if let Some(unc) = plain.strip_prefix("//") {
        return format!("file://{}", encode(unc, "-._~/"));
    }
    let lead = if plain.starts_with('/') { "" } else { "/" };
    format!("file://{lead}{}", encode(&plain, "-._~/:"))
}

/// The guard's files in the app's folder `dir`: the hook (named by its
/// content, written once, read-only) and, per source `key`, the list of the
/// files it was trusted with by their hashes (rewritten each launch).
/// Answers the hook's URL with the list named in it, and both paths (for
/// the read permission).
pub fn write_files(
    dir: &Path,
    key: &str,
    files: &[(String, String)],
) -> Result<(String, PathBuf, PathBuf), String> {
    let fail =
        |what: &str, e: std::io::Error| format!("cannot write the source guard's {what}: {e}");
    std::fs::create_dir_all(dir).map_err(|e| fail("folder", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    // By its real path, like the script: Node resolves the hook's URL
    // through every folder above it, which must stay inside what it may
    // read (an app folder reached through a link).
    let dir = &std::fs::canonicalize(dir).map_err(|e| fail("folder", e))?;
    let digest = project_model::hash::content_hash(HOOK.as_bytes());
    let hook = dir.join(format!("hook-{}.mjs", &digest[..16]));
    if std::fs::read(&hook).ok().as_deref() != Some(HOOK.as_bytes()) {
        write_read_only(&hook, HOOK.as_bytes()).map_err(|e| fail("hook", e))?;
    }
    let map: serde_json::Map<String, serde_json::Value> = files
        .iter()
        .map(|(p, h)| (p.clone(), serde_json::Value::String(h.clone())))
        .collect();
    let body = serde_json::to_vec(&serde_json::json!({ "files": map }))
        .map_err(|e| format!("cannot write the source guard's list: {e}"))?;
    let name = project_model::hash::content_hash(key.as_bytes());
    let list = dir.join(format!("modules-{}.json", &name[..32]));
    write_read_only(&list, &body).map_err(|e| fail("list", e))?;
    let url = format!(
        "{}?list={}",
        file_url(&hook),
        encode(&plain_path(&list), "-._~")
    );
    Ok((url, hook, list))
}

/// Replace `path` with `bytes`, read-only: written beside it and renamed
/// over it, so a launch never sees half a file. Writers of one file take
/// turns (the temp's name is fixed), a brief Windows hold on the file is
/// waited out, and a failed write leaves no temp behind.
fn write_read_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    let _turn = stack_core::atomic_file::lock_path(path);
    let remove_tmp = || {
        if let Ok(meta) = std::fs::metadata(&tmp) {
            let mut perm = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = std::fs::set_permissions(&tmp, perm);
            let _ = std::fs::remove_file(&tmp);
        }
    };
    remove_tmp();
    let result = (|| {
        std::fs::write(&tmp, bytes)?;
        let mut perm = std::fs::metadata(&tmp)?.permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&tmp, perm)?;
        if cfg!(windows) && path.exists() {
            // Windows will not rename over a read-only file.
            let mut old = std::fs::metadata(path)?.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            old.set_readonly(false);
            std::fs::set_permissions(path, old)?;
        }
        stack_core::atomic_file::rename_over(&tmp, path)
    })();
    if result.is_err() {
        remove_tmp();
    }
    result
}

/// A launch as the spawn takes it: program, arguments, extra environment.
pub type GuardedCommand = (String, Vec<String>, Vec<(String, String)>);

/// The enforced command line: the program, then the permission flags, then
/// the script and its words. The hook travels in NODE_OPTIONS (returned
/// with the environment), where a worker thread inherits it even when it
/// is started with options of its own. `settings_files` are the files its
/// `fs_read:` needs name, each checked by [`settings_file`].
pub fn node_command(
    plan: &NodePlan,
    root: &Path,
    needs: &[Need],
    settings_files: &[PathBuf],
    hook_url: &str,
    hook: &Path,
    list: &Path,
) -> Result<GuardedCommand, String> {
    let mut args = vec!["--permission".to_owned()];
    for dir in &plan.reads {
        args.push(format!("--allow-fs-read={}", plain_path(dir)));
    }
    args.push(format!("--allow-fs-read={}", plain_path(hook)));
    args.push(format!("--allow-fs-read={}", plain_path(list)));
    for file in settings_files {
        args.push(format!("--allow-fs-read={}", plain_path(file)));
        let real = std::fs::canonicalize(file).map_err(|e| e.to_string())?;
        if plain_path(&real) != plain_path(file) {
            args.push(format!("--allow-fs-read={}", plain_path(&real)));
        }
    }
    for need in needs {
        match need {
            // Checked and handed over by the caller, above.
            Need::FsRead(_) => {}
            // Reached over the app's own link, not a permission.
            Need::Service(_) => {}
            Need::Worker => args.push("--allow-worker".to_owned()),
            Need::FsWrite(rel) => {
                let target = root.join(rel);
                if !target.exists() {
                    std::fs::create_dir_all(&target).map_err(|e| {
                        format!("cannot make the folder `{rel}` the source declares it writes: {e}")
                    })?;
                }
                let real = std::fs::canonicalize(&target).map_err(|e| e.to_string())?;
                let root_real = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
                if !real.starts_with(&root_real) {
                    return Err(format!(
                        "`fs_write:{rel}` leads outside the folder; nothing was started"
                    ));
                }
                args.push(format!("--allow-fs-write={}", plain_path(&real)));
                if target.is_absolute() && target != real {
                    args.push(format!("--allow-fs-write={}", plain_path(&target)));
                }
            }
            // A source declaring these is never enforced.
            Need::ChildProcess | Need::Addons => {}
        }
    }
    args.push(plan.script_word.clone());
    args.extend(plan.rest.iter().cloned());
    let env = vec![("NODE_OPTIONS".to_owned(), format!("--import={hook_url}"))];
    Ok((plain_path(&plan.program), args, env))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn declared_needs_are_read_strictly() {
        assert_eq!(parse_needs(&[]).unwrap(), []);
        assert_eq!(
            parse_needs(&words(&[
                "worker",
                "child_process",
                "worker",
                "fs_write:out/cache/"
            ]))
            .unwrap(),
            [
                Need::ChildProcess,
                Need::Worker,
                Need::FsWrite("out/cache".into())
            ]
        );
        for bad in [
            "network",
            "fs_write:../x",
            "fs_write:a/../../x",
            "fs_write:/etc",
            "fs_write:C:/x",
            "fs_write:",
            "Worker",
        ] {
            assert!(parse_needs(&words(&[bad])).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_service_need_names_one_broker_service() {
        assert_eq!(
            parse_needs(&words(&["service:forge", "service:forge", "worker"])).unwrap(),
            [Need::Worker, Need::Service("forge".into())]
        );
        assert_eq!(Need::Service("forge".into()).text(), "service:forge");
        for bad in [
            "service:",
            "service:Forge",
            "service:a b",
            "service:../x",
            "service:*",
        ] {
            assert!(parse_needs(&words(&[bad])).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_settings_file_need_names_exactly_one_file() {
        assert_eq!(
            parse_needs(&words(&["fs_read:~/.config/chappa/forgejo.json"])).unwrap(),
            [Need::FsRead("~/.config/chappa/forgejo.json".into())]
        );
        let full = if cfg!(windows) {
            "C:/x/s.json"
        } else {
            "/x/s.json"
        };
        assert!(parse_needs(&[format!("fs_read:{full}")]).is_ok());
        for bad in [
            "fs_read:",
            "fs_read:~",
            "fs_read:~/",
            "fs_read:~/x/",
            "fs_read:~/../other/s.json",
            "fs_read:~/x/*",
            "fs_read:s.json",
            "fs_read:../s.json",
        ] {
            assert!(parse_needs(&words(&[bad])).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_line_with_nothing_for_a_shell_runs_without_one() {
        assert!(plain_shell_line("node sources/x/index.mjs --project ."));
        for line in [
            "node a.mjs && rm -rf x",
            "node a.mjs | tee log",
            "node $SCRIPT",
            "node %SCRIPT%",
            "node 'a b.mjs'",
            "node a.mjs > out",
            "node a.mjs; x",
            "node `x`",
            "node *.mjs",
        ] {
            assert!(!plain_shell_line(line), "{line}");
        }
    }

    #[test]
    fn file_urls_encode_everything_that_could_split_them() {
        assert_eq!(
            file_url(Path::new("/home/a b/x+y?.mjs")),
            "file:///home/a%20b/x%2By%3F.mjs"
        );
        assert_eq!(
            file_url(Path::new(r"\\?\C:\Users\A B\hook.mjs")),
            "file:///C:/Users/A%20B/hook.mjs"
        );
        assert_eq!(
            file_url(Path::new(r"\\?\UNC\srv\share\h.mjs")),
            "file://srv/share/h.mjs"
        );
    }

    #[test]
    fn node_is_recognised_by_its_name_only() {
        if cfg!(windows) {
            assert!(is_node(Path::new(r"C:\n\node.exe")));
            assert!(!is_node(Path::new(r"C:\n\node.cmd")));
        } else {
            assert!(is_node(Path::new("/usr/bin/node")));
            assert!(!is_node(Path::new("/usr/bin/node.sh")));
        }
        assert!(!is_node(Path::new("/usr/bin/python3")));
        assert!(!is_node(Path::new("/usr/bin/nodejs-wrapper")));
    }
}
