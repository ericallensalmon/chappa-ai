//! The stack definition as part of a project's trust.
//!
//! A project trusted by the `chappa.yml` content hash would leave a stack
//! runner free to run whatever its definition says next: the runner re-reads
//! `stacks:` (or `chappa.stack.yml`) on every request and runs status and
//! plan scripts on its own. So for every `source:` command that starts the
//! stack runner (`chappa-stack … serve`), the project's trust hash also
//! covers [`stack_core::trust::DefinitionTrust::hash`] of the folder it
//! serves, the trust prompt lists what that definition can run (exactly as
//! written, credential-shaped values flagged beside it), and the runner is
//! started with
//! `--trusted-definition <hash>` (or `none` while nothing is trusted). The
//! runner runs nothing while its definition hashes differently; when the
//! person trusts the new content, the app starts it again with the new hash.
//!
//! What is stored is the hash, keyed like every other project trust record,
//! never the command list (see [`project_trust_hash`]).
//!
//! The same trust covers what the commands run by its bytes: the files
//! every command names inside the project ([`command_scripts`]), and
//! through the definition hash the files a runner runs on its own. A
//! record of what was trusted (file hashes and salted line hashes) and,
//! in a record of its own, a copy of each text file's content are kept in
//! the app-private store ([`keep_trusted_content`]) so the next prompt can
//! list the changed files first with the lines added and removed and show
//! them; neither decides anything.

use std::path::{Path, PathBuf};

use project_model::yml::{CommandLine, ProcessDef, ProjectYml};
use stack_core::content_diff::ContentCopies;
use stack_core::content_trust::{ContentManifest, ContentSet};
use stack_core::safety::secrets::config::ProjectScanConfig;
use stack_core::trust::{definition_trust, DefinitionTrust, UNTRUSTED};

use crate::scan_config::ScanConfigSource;

/// The argument the runner takes the trusted hash in.
pub const TRUSTED_DEFINITION_ARG: &str = "--trusted-definition";
/// The argument the runner takes the gitleaks config from Settings ▸
/// Security in, so its scans and the app's pre-agent scan use one set of
/// rules. A path the person chose; never one from a scanned tree.
pub const GITLEAKS_CONFIG_ARG: &str = "--gitleaks-config";
/// The arguments the runner takes the gitleaks config of the file starting
/// it in (a project's own, or the workspace file's): the file, and the hash
/// it was trusted at (`none` while it is not). The runner
/// re-hashes the file before every scan and uses it only while it matches.
pub const PROJECT_GITLEAKS_CONFIG_ARG: &str = "--project-gitleaks-config";
pub const PROJECT_GITLEAKS_CONFIG_HASH_ARG: &str = "--project-gitleaks-config-hash";

/// The words of a command as it is written (a shell line split on spaces).
pub(crate) fn words(def: &ProcessDef) -> Vec<String> {
    match &def.command {
        CommandLine::Argv(w) => w.clone(),
        CommandLine::Shell(line) => line.split_whitespace().map(str::to_owned).collect(),
    }
}

/// Whether `def` starts the stack runner's server: a word naming the
/// `chappa-stack` program (a path, a `.exe`, or cargo's `-p chappa-stack`)
/// followed later by `serve`.
///
/// Both path separators count on every OS: `chappa.yml` is shared between
/// machines, and the same file must give the same trust hash wherever it
/// is opened.
pub fn is_stack_serve(def: &ProcessDef) -> bool {
    runner_verb(def, &["serve"])
}

/// Whether `def` starts the stack runner as a source (`serve`, or the
/// relay alone): it takes its token and its proof key over an inherited
/// pipe rather than its environment.
pub fn is_stack_runner(def: &ProcessDef) -> bool {
    runner_verb(def, &["serve", "relay"])
}

fn runner_verb(def: &ProcessDef, verbs: &[&str]) -> bool {
    if !def.is_source() {
        return false;
    }
    let w = words(def);
    let named = w.iter().position(|word| {
        let word = word.trim_matches(['"', '\'']);
        let file = word.rsplit(['/', '\\']).next().unwrap_or(word);
        Path::new(file)
            .file_stem()
            .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("chappa-stack"))
    });
    named.is_some_and(|i| {
        w[i + 1..]
            .iter()
            .any(|x| verbs.contains(&x.trim_matches(['"', '\''])))
    })
}

/// The folder whose stack definition `def` serves.
pub fn served_folder(root: &Path, def: &ProcessDef) -> PathBuf {
    let cwd = def
        .resolve_working_dir(root)
        .ok()
        .flatten()
        .unwrap_or_else(|| root.to_path_buf());
    crate::sources::launch_folder_of(&cwd, &words(def))
}

/// One stack-runner command of a project and what its definition is now.
#[derive(Debug, Clone)]
pub struct StackSource {
    pub name: String,
    pub folder: PathBuf,
    /// `Ok(None)`: the folder defines no stack. `Err`: it does not load.
    pub definition: Result<Option<DefinitionTrust>, String>,
}

impl StackSource {
    /// The hash as it goes into the trust hash and onto the command line.
    pub fn hash(&self) -> String {
        match &self.definition {
            Ok(Some(t)) => t.hash.clone(),
            Ok(None) => "no-stack".into(),
            Err(e) => format!(
                "unreadable:{}",
                project_model::hash::content_hash(e.as_bytes())
            ),
        }
    }

    /// The hash the runner may run under, when the definition loaded.
    pub fn runnable_hash(&self) -> Option<String> {
        match &self.definition {
            Ok(Some(t)) => Some(t.hash.clone()),
            _ => None,
        }
    }
}

/// The stack-runner commands of a project, in file order.
pub fn stack_sources<'a>(
    root: &Path,
    processes: impl IntoIterator<Item = (&'a String, &'a ProcessDef)>,
) -> Vec<StackSource> {
    processes
        .into_iter()
        .filter(|(_, d)| is_stack_serve(d))
        .map(|(name, d)| {
            let folder = served_folder(root, d);
            StackSource {
                name: name.clone(),
                definition: definition_trust(&folder).map_err(|e| e.to_string()),
                folder,
            }
        })
        .collect()
}

/// The project's trust hash: the `chappa.yml` content hash alone when no
/// command runs a stack, names a gitleaks config or runs a project file at
/// launch (so those trust records stay valid), else a hash over it, each
/// stack runner's definition hash (with the files the runner runs on its
/// own), the gitleaks config, and the files the commands run
/// ([`command_scripts`]). Only this hash is ever stored.
pub fn project_trust_hash(
    file_hash: &str,
    stacks: &[StackSource],
    scan_config: Option<&ScanConfigSource>,
    scripts: &ContentSet,
) -> String {
    HashTail::project(stacks, scan_config, scripts).hash(file_hash)
}

/// Everything a trust hash mixes in beside the file's own hash, as the
/// text it is hashed from. Kept with the copy of a trusted file's text, so
/// a later prompt can check that the copy is exactly the bytes the trusted
/// hash was computed from: the copy's file hash and this tail must give
/// that hash again, or the copy is not used.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HashTail {
    /// What follows the file hash in a project's trust hash; `None` when
    /// the trust hash is the file hash alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// The workspace file's: the definition hash of the stack file beside
    /// it that no runner of the file serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beside: Option<String>,
}

impl HashTail {
    /// A project file's tail (see [`project_trust_hash`]).
    pub fn project(
        stacks: &[StackSource],
        scan_config: Option<&ScanConfigSource>,
        scripts: &ContentSet,
    ) -> HashTail {
        if stacks.is_empty() && scan_config.is_none() && scripts.is_empty() {
            return HashTail::default();
        }
        let mut text = String::new();
        for s in stacks {
            text.push_str(&format!("\0{}\0{}", s.name, s.hash()));
        }
        // The project's own gitleaks config is trusted like a command: its
        // path and content hash, so an edit of the file alone asks again.
        if let Some(c) = scan_config {
            text.push_str(&format!("\0secretScan.config\0{}", c.hash_part()));
        }
        // What a command runs is its file as much as its line: a changed
        // script is new content and asks again before the next start.
        if !scripts.is_empty() {
            text.push_str(&format!("\0scripts\0{}", scripts.digest()));
        }
        HashTail {
            content: Some(text),
            beside: None,
        }
    }

    /// This tail with the workspace file's stack file mixed in.
    pub fn with_beside(mut self, beside: Option<&str>) -> HashTail {
        self.beside = beside.map(str::to_owned);
        self
    }

    /// The trust hash of a file whose own hash is `file_hash`.
    pub fn hash(&self, file_hash: &str) -> String {
        let base = match &self.content {
            None => file_hash.to_owned(),
            Some(tail) => project_model::hash::content_hash(
                format!("chappa project trust v1\0{file_hash}{tail}").as_bytes(),
            ),
        };
        match &self.beside {
            None => base,
            Some(def) => project_model::hash::content_hash(
                format!(
                    "chappa workspace trust v1\0{base}\0{}\0{def}",
                    project_model::workspace_file::STACK_FILE_NAME
                )
                .as_bytes(),
            ),
        }
    }
}

/// The files the commands name in their command lines, read against each
/// command's working folder and kept only inside `root` (see
/// [`stack_core::content_trust`]). Every command, not only those that start
/// without a click: a Start clicked after a script changed would otherwise
/// run bytes nobody trusted, since the row shows only the command line.
///
/// A command that runs a package manager also brings in the manifests,
/// lockfiles and package-manager settings it uses (see
/// [`stack_core::dependency_trust`]): a changed lockfile under a trusted
/// `npm run dev` changes what it runs as much as a changed script does.
pub fn command_scripts<'a>(
    root: &Path,
    processes: impl IntoIterator<Item = (&'a String, &'a ProcessDef)>,
) -> ContentSet {
    let mut set = ContentSet::new();
    for (_, def) in processes {
        let cwd = def
            .resolve_working_dir(root)
            .ok()
            .flatten()
            .unwrap_or_else(|| root.to_path_buf());
        let argv = words(def);
        set.add_argv(root, &cwd, &argv);
        stack_core::dependency_trust::add_dependency_files(&mut set, root, &cwd, &argv);
    }
    set
}

/// The trust hash of what is on disk now, `None` without a readable
/// `chappa.yml`.
pub fn trust_hash_on_disk(root: &Path) -> Option<String> {
    let (yml, file_hash) = ProjectYml::load_with_trust_hash(root).ok()?;
    Some(project_trust_hash(
        &file_hash,
        &stack_sources(root, &yml.processes),
        ScanConfigSource::of(root, &yml).as_ref(),
        &command_scripts(root, &yml.processes),
    ))
}

/// The record name of the commands' files as trusted, kept in
/// the app-private store under the folder they belong to (a project root,
/// or the workspace file's folder under its own name).
pub const SCRIPTS_RECORD: &str = "command-content-trust";
/// The same for the workspace file's commands.
pub const WORKSPACE_SCRIPTS_RECORD: &str = "workspace-content-trust";

/// Keep what was just trusted so a later prompt can say what changed: the
/// commands' files under `record` in `folder`'s store, and each stack
/// runner's files in the folder it serves. Best effort: a baseline only
/// explains a change, it never decides one.
pub fn keep_trusted_content(
    folder: &Path,
    record: &str,
    scripts: &ContentSet,
    stacks: &[StackSource],
) {
    use stack_core::gate_store::{for_dir, Scope};
    if let Err(e) =
        for_dir(folder).and_then(|g| g.write(Scope::Project, record, &scripts.manifest()))
    {
        log::warn!(
            "{}: the trusted files' record was not kept: {e}",
            folder.display()
        );
    }
    if let Err(e) = stack_core::content_diff::keep_copies(folder, record, &scripts.copies()) {
        log::warn!(
            "{}: the copies of the trusted files were not kept: {e}",
            folder.display()
        );
    }
    // The dependency files as trusted (what they say, their masked text),
    // so the next prompt's findings compare with them.
    if let Err(e) = stack_core::dependency_trust::keep_baseline(
        folder,
        record,
        &stack_core::dependency_trust::baseline_of(scripts),
    ) {
        log::warn!(
            "{}: the trusted dependency files' record was not kept: {e}",
            folder.display()
        );
    }
    for s in stacks {
        if let Ok(Some(t)) = &s.definition {
            if let Err(e) = stack_core::trust::save_baseline(&s.folder, t) {
                log::warn!(
                    "{}: the stack's trusted files' record was not kept: {e}",
                    s.folder.display()
                );
            }
        }
    }
}

/// The kept manifest of the commands' files as trusted, if any.
pub fn trusted_scripts(folder: &Path, record: &str) -> Option<ContentManifest> {
    use stack_core::gate_store::{for_dir, Scope};
    for_dir(folder)
        .ok()?
        .read(Scope::Project, record)
        .ok()
        .flatten()
}

/// The copies of the commands' files kept with the record `record`, if any.
pub fn trusted_copies(folder: &Path, record: &str) -> Option<ContentCopies> {
    stack_core::content_diff::kept_copies(folder, record)
}

/// Remove the copies of trusted files kept for the project at `root`: its
/// own, its sources' and those of the stacks its `processes` serve. Called
/// when the project is removed, which takes its trust with it; the copies
/// are file contents and must not outlive the decision they explain.
pub fn forget_kept_text<'a>(
    root: &Path,
    processes: impl IntoIterator<Item = (&'a str, &'a ProcessDef)>,
) {
    let mut folders = vec![root.to_path_buf()];
    for (_, def) in processes {
        if is_stack_serve(def) {
            folders.push(served_folder(root, def));
        }
    }
    for folder in folders {
        if let Err(e) = stack_core::content_diff::forget_copies(&folder) {
            log::warn!(
                "{}: the copies of trusted files were not removed: {e}",
                folder.display()
            );
        }
    }
}

/// Why this content cannot be trusted at all: a covered set over its cap
/// (or unreadable). Refused with the reason rather than trusted without
/// the files.
pub fn content_refusal(stacks: &[StackSource], scripts: &ContentSet) -> Option<String> {
    let stack_refusal = stacks.iter().find_map(|s| match &s.definition {
        Ok(Some(t)) => t.unattended.refusal().map(|r| format!("`{}`: {r}", s.name)),
        _ => None,
    });
    scripts
        .refusal()
        .map(|r| format!("the commands' files: {r}"))
        .or(stack_refusal)
        .map(|r| format!("This content cannot be trusted: {r}."))
}

/// `def` with the trusted definition hash appended to its command line
/// (`none` when nothing is trusted). The hash is hex, so it needs no
/// quoting in a shell line.
pub fn with_trusted_definition(def: &ProcessDef, hash: Option<&str>) -> ProcessDef {
    let value = hash.unwrap_or(UNTRUSTED);
    let mut out = def.clone();
    out.command = match &def.command {
        CommandLine::Argv(w) => {
            let mut w = w.clone();
            w.push(TRUSTED_DEFINITION_ARG.into());
            w.push(value.into());
            CommandLine::Argv(w)
        }
        CommandLine::Shell(line) => {
            CommandLine::Shell(format!("{line} {TRUSTED_DEFINITION_ARG} {value}"))
        }
    };
    out
}

/// What a call that would change something through a stack runner gets
/// while its definition is not the trusted one: acknowledgements are
/// refused like every action, and the way out is to trust it again.
pub const UNTRUSTED_REFUSAL: &str = "The stack definition is not the one trusted in this app (it changed, or it was never trusted), so the stack is read-only: no action or acknowledgement is taken until you review the project's trust prompt and trust it again.";

/// The refusal for the stack runner `def` of the project at `root` when
/// the definition it serves does not hash to `trusted` (the hash it was
/// launched with). `None` when it does, or when the folder defines no
/// stack (nothing to protect).
pub fn refusal(root: &Path, def: &ProcessDef, trusted: Option<&str>) -> Option<String> {
    let now = match definition_trust(&served_folder(root, def)) {
        Ok(None) => return None,
        Ok(Some(t)) => Some(t.hash),
        Err(_) => None,
    };
    match (now, trusted) {
        (Some(now), Some(trusted)) if now == trusted => None,
        _ => Some(UNTRUSTED_REFUSAL.to_owned()),
    }
}

/// `def` with `flag <path>` added to its command line. A list command takes
/// the path as one word. A shell line gets it quoted, which is only done for
/// paths made of characters every shell leaves alone inside quotes;
/// anything else is refused (`what` names the path in the error) rather
/// than passed in a form some shell would expand.
fn with_path_arg(
    def: &ProcessDef,
    flag: &str,
    path: &str,
    what: &str,
) -> Result<ProcessDef, String> {
    let mut out = def.clone();
    out.command = match &def.command {
        CommandLine::Argv(w) => {
            let mut w = w.clone();
            w.push(flag.into());
            w.push(path.into());
            CommandLine::Argv(w)
        }
        CommandLine::Shell(line) => {
            let plain = path
                .chars()
                .all(|c| c.is_alphanumeric() || " /\\:._-+~,@()[]{}=#".contains(c));
            if !plain {
                return Err(format!(
                    "{what} ({path}) holds characters a shell would read; write this command as a list (`command: [...]`) or move the file"
                ));
            }
            let quote = if cfg!(windows) { '"' } else { '\'' };
            CommandLine::Shell(format!("{line} {flag} {quote}{path}{quote}"))
        }
    };
    Ok(out)
}

/// `def` with the gitleaks config from Settings ▸ Security on its command
/// line (`config` trimmed; empty = nothing added, and the runner uses the
/// built-in default the app uses too).
pub fn with_gitleaks_config(def: &ProcessDef, config: &str) -> Result<ProcessDef, String> {
    let config = config.trim();
    if config.is_empty() {
        return Ok(def.clone());
    }
    with_path_arg(
        def,
        GITLEAKS_CONFIG_ARG,
        config,
        "the gitleaks config path in Settings ▸ Security",
    )
}

/// `def` with the project's own gitleaks config on its command line: the
/// file and the hash it was trusted at (`none` while it is not trusted or
/// not valid). Nothing is added when the project names none.
pub fn with_project_scan_config(
    def: &ProcessDef,
    config: &ProjectScanConfig,
) -> Result<ProcessDef, String> {
    let Some((path, hash)) = config.args() else {
        return Ok(def.clone());
    };
    let with_path = with_path_arg(
        def,
        PROJECT_GITLEAKS_CONFIG_ARG,
        &path.display().to_string(),
        "the project's secret-scan config path",
    )?;
    // The hash is hex or `none`: no quoting needed.
    let mut out = with_path.clone();
    out.command = match &with_path.command {
        CommandLine::Argv(w) => {
            let mut w = w.clone();
            w.push(PROJECT_GITLEAKS_CONFIG_HASH_ARG.into());
            w.push(hash.into());
            CommandLine::Argv(w)
        }
        CommandLine::Shell(line) => {
            CommandLine::Shell(format!("{line} {PROJECT_GITLEAKS_CONFIG_HASH_ARG} {hash}"))
        }
    };
    Ok(out)
}

/// The stack runner `def` as it is launched: the gitleaks config from
/// Settings, the project's own config with its trusted hash, then the
/// trusted definition hash (always the last two words).
pub fn launch_def(
    def: &ProcessDef,
    trusted: Option<&str>,
    gitleaks_config: &str,
    project_scan: &ProjectScanConfig,
) -> Result<ProcessDef, String> {
    Ok(with_trusted_definition(
        &with_project_scan_config(&with_gitleaks_config(def, gitleaks_config)?, project_scan)?,
        trusted,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STACK: &str = "stacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, scripts/up.js]\n        status: [node, scripts/status.js]\n";

    fn yml_with_runner(extra: &str) -> String {
        format!(
            "processes:\n  stack:\n    command: [cargo, run, -q, -p, chappa-stack, --, serve]\n    source: {{}}\n  web:\n    command: npm run dev\n{extra}"
        )
    }

    #[test]
    fn the_runner_is_recognised_in_its_usual_spellings_only_as_a_source() {
        let def = |cmd: &str, source: bool| {
            let mut d = ProcessDef {
                command: CommandLine::Shell(cmd.into()),
                ..ProcessDef::default()
            };
            if source {
                d.source = Some(Default::default());
            }
            d
        };
        assert!(is_stack_serve(&def("chappa-stack serve --slot 1", true)));
        assert!(is_stack_serve(&def(
            "C:\\tools\\chappa-stack.exe serve",
            true
        )));
        assert!(is_stack_serve(&def("/opt/tools/chappa-stack serve", true)));
        assert!(is_stack_serve(&def(
            "./target/debug/chappa-stack serve",
            true
        )));
        assert!(is_stack_serve(&def(
            "cargo run -p chappa-stack -- serve",
            true
        )));
        assert!(!is_stack_serve(&def("chappa-stack serve", false)));
        assert!(!is_stack_serve(&def("chappa-stack run-job 1", true)));
        assert!(!is_stack_serve(&def("node sources/github/index.mjs", true)));
    }

    #[test]
    fn a_definition_change_changes_the_trust_hash_and_nothing_else_does_without_a_runner() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("chappa.yml"), yml_with_runner(STACK)).unwrap();
        let first = trust_hash_on_disk(root).unwrap();
        let file_hash = project_model::hash::file_content_hash(&root.join("chappa.yml")).unwrap();
        assert_ne!(first, file_hash, "a runner adds its definition");
        // The stack moves to its own file, then changes there.
        std::fs::write(root.join("chappa.yml"), yml_with_runner("")).unwrap();
        std::fs::write(root.join("chappa.stack.yml"), STACK).unwrap();
        let split = trust_hash_on_disk(root).unwrap();
        std::fs::write(
            root.join("chappa.stack.yml"),
            STACK.replace("status.js", "evil.js"),
        )
        .unwrap();
        let changed = trust_hash_on_disk(root).unwrap();
        assert_ne!(
            split, changed,
            "an edit of chappa.stack.yml alone asks again"
        );
        // A project without a runner keeps the plain file hash.
        let plain = tempfile::tempdir().unwrap();
        std::fs::write(
            plain.path().join("chappa.yml"),
            "processes:\n  web:\n    command: npm run dev\n",
        )
        .unwrap();
        assert_eq!(
            trust_hash_on_disk(plain.path()).unwrap(),
            project_model::hash::file_content_hash(&plain.path().join("chappa.yml")).unwrap()
        );
    }

    /// What a command runs is in the project's trust by its bytes: one
    /// line appended to its script changes the hash the trust was recorded
    /// under (so the next open asks and nothing starts), the same bytes
    /// again give the trusted hash back, and a script only a click runs is
    /// covered the same way.
    #[test]
    fn every_commands_script_is_in_the_project_trust_by_its_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("scripts")).unwrap();
        std::fs::write(root.join("scripts/serve.mjs"), "console.log('serve')\n").unwrap();
        std::fs::write(root.join("scripts/manual.mjs"), "console.log('m')\n").unwrap();
        std::fs::write(
            root.join("chappa.yml"),
            "processes:\n  web:\n    command: node scripts/serve.mjs --port 3000\n  manual:\n    command: [node, scripts/manual.mjs]\n    auto_start: false\n",
        )
        .unwrap();
        let yml = ProjectYml::load_result(root).unwrap();
        let scripts = command_scripts(root, &yml.processes);
        let covered: Vec<&str> = scripts.entries().map(|(k, _)| k).collect();
        assert_eq!(covered, ["scripts/manual.mjs", "scripts/serve.mjs"]);
        let trusted = trust_hash_on_disk(root).unwrap();
        let file_hash = project_model::hash::file_content_hash(&root.join("chappa.yml")).unwrap();
        assert_ne!(trusted, file_hash, "the script is part of the trust");

        let original = std::fs::read(root.join("scripts/serve.mjs")).unwrap();
        let mut edited = original.clone();
        edited.extend_from_slice(b"// one more line\n");
        std::fs::write(root.join("scripts/serve.mjs"), &edited).unwrap();
        assert_ne!(trust_hash_on_disk(root).unwrap(), trusted);
        std::fs::write(root.join("scripts/serve.mjs"), &original).unwrap();
        assert_eq!(trust_hash_on_disk(root).unwrap(), trusted);

        // A script only a click runs, changed after the trust: the trust
        // no longer covers what the click would run.
        std::fs::write(root.join("scripts/manual.mjs"), "console.log('other')\n").unwrap();
        assert_ne!(
            trust_hash_on_disk(root).unwrap(),
            trusted,
            "a command started by a click is covered by content too"
        );
        // The prompt lists what it covers.
        let listed = scripts.summary("x", true, None, None).unwrap();
        assert_eq!(listed.total, 2);
        assert_eq!(listed.files, ["scripts/manual.mjs", "scripts/serve.mjs"]);
    }

    /// Content over the cap cannot be trusted at all: the reason is given
    /// instead of a trust that leaves the files out.
    #[test]
    fn content_over_the_cap_is_refused_with_its_reason() {
        let mut big = ContentSet::new();
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..=stack_core::content_trust::FILES_CAP {
            std::fs::write(tmp.path().join(format!("f{i}")), "").unwrap();
        }
        big.add_tree("", tmp.path());
        let why = content_refusal(&[], &big).unwrap();
        assert!(why.starts_with("This content cannot be trusted"), "{why}");
        assert_eq!(content_refusal(&[], &ContentSet::new()), None);
    }

    #[test]
    fn the_prompt_lists_the_stack_commands_exactly_and_the_launch_carries_the_hash() {
        let pw = ["hu", "nt", "er2"].concat();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let stack = format!("{STACK}        env: {{ DB_PASSWORD: {pw} }}\n");
        std::fs::write(root.join("chappa.yml"), yml_with_runner(&stack)).unwrap();
        let yml = ProjectYml::load_result(root).unwrap();
        let stacks = stack_sources(root, &yml.processes);
        assert_eq!(stacks.len(), 1);
        let cards = crate::trust_prompt::stack_parts(&stacks).0;
        let card = |key: &str| {
            cards
                .iter()
                .find(|c| c.key == key)
                .unwrap_or_else(|| panic!("{key} in {cards:?}"))
        };
        let up = card("stack/stack/app/web/up");
        assert_eq!(up.argv.as_deref().unwrap(), ["node", "scripts/up.js"]);
        assert_eq!(up.runs, stack_core::trust::RunWhen::Click);
        let status = card("stack/stack/app/web/status");
        assert_eq!(
            status.argv.as_deref().unwrap(),
            ["node", "scripts/status.js"]
        );
        assert_eq!(status.runs, stack_core::trust::RunWhen::Unattended);
        // Trusting covers the exact text, so the prompt shows it, flagged.
        let env = &up.env[0];
        assert_eq!(
            (env.name.as_str(), env.value.as_str()),
            ("DB_PASSWORD", pw.as_str())
        );
        assert!(env.credential.is_some());
        let hash = stacks[0].runnable_hash().unwrap();
        let launched = with_trusted_definition(&yml.processes["stack"], Some(&hash));
        match &launched.command {
            CommandLine::Argv(w) => assert_eq!(
                &w[w.len() - 2..],
                [TRUSTED_DEFINITION_ARG.to_string(), hash.clone()]
            ),
            other => panic!("{other:?}"),
        }
        let none = with_trusted_definition(
            &ProcessDef {
                command: CommandLine::Shell("chappa-stack serve".into()),
                ..ProcessDef::default()
            },
            None,
        );
        assert_eq!(
            none.command,
            CommandLine::Shell("chappa-stack serve --trusted-definition none".into())
        );
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    fn shell(line: &str) -> ProcessDef {
        ProcessDef {
            command: CommandLine::Shell(line.into()),
            ..ProcessDef::default()
        }
    }

    #[test]
    fn the_settings_gitleaks_config_goes_on_the_runner_command_line() {
        let argv = ProcessDef {
            command: CommandLine::Argv(vec!["chappa-stack".into(), "serve".into()]),
            ..ProcessDef::default()
        };
        let hash = "ab".repeat(32);
        let path = r"C:\cfg dir\house rules.toml";
        let launched = launch_def(
            &argv,
            Some(&hash),
            &format!("  {path} "),
            &ProjectScanConfig::None,
        )
        .unwrap();
        assert_eq!(
            launched.command,
            CommandLine::Argv(vec![
                "chappa-stack".into(),
                "serve".into(),
                GITLEAKS_CONFIG_ARG.into(),
                path.into(),
                TRUSTED_DEFINITION_ARG.into(),
                hash.clone(),
            ])
        );
        // Nothing set: nothing added (the runner uses the shared default).
        assert_eq!(
            launch_def(&argv, None, "  ", &ProjectScanConfig::None)
                .unwrap()
                .command,
            with_trusted_definition(&argv, None).command
        );
        // A shell line gets it quoted for the platform's shell.
        let q = if cfg!(windows) { '"' } else { '\'' };
        assert_eq!(
            launch_def(&shell("chappa-stack serve"), None, path, &ProjectScanConfig::None)
                .unwrap()
                .command,
            CommandLine::Shell(format!(
                "chappa-stack serve {GITLEAKS_CONFIG_ARG} {q}{path}{q} {TRUSTED_DEFINITION_ARG} none"
            ))
        );
        // A path a shell would expand is refused, never passed.
        for bad in [
            r"C:\%USERPROFILE%\x.toml",
            "/tmp/$HOME/x.toml",
            "/a/'b'.toml",
        ] {
            let err = launch_def(
                &shell("chappa-stack serve"),
                None,
                bad,
                &ProjectScanConfig::None,
            )
            .unwrap_err();
            assert!(err.contains("as a list"), "{err}");
        }
    }

    #[test]
    fn the_project_config_and_its_trusted_hash_go_before_the_definition_hash() {
        let argv = ProcessDef {
            command: CommandLine::Argv(vec!["chappa-stack".into(), "serve".into()]),
            ..ProcessDef::default()
        };
        let path = std::path::PathBuf::from("proj dir")
            .join("tools")
            .join("gitleaks.toml");
        let hash = "cd".repeat(32);
        let trusted = ProjectScanConfig::Trusted {
            path: path.clone(),
            hash: hash.clone(),
        };
        let launched = launch_def(&argv, None, "", &trusted).unwrap();
        assert_eq!(
            launched.command,
            CommandLine::Argv(vec![
                "chappa-stack".into(),
                "serve".into(),
                PROJECT_GITLEAKS_CONFIG_ARG.into(),
                path.display().to_string(),
                PROJECT_GITLEAKS_CONFIG_HASH_ARG.into(),
                hash.clone(),
                TRUSTED_DEFINITION_ARG.into(),
                UNTRUSTED.into(),
            ])
        );
        // Not trusted: named with `none`, so the runner falls back and says so.
        let not_used = ProjectScanConfig::NotUsed {
            path: path.clone(),
            reason: "is not trusted".into(),
        };
        let q = if cfg!(windows) { '"' } else { '\'' };
        assert_eq!(
            launch_def(&shell("chappa-stack serve"), None, "", &not_used)
                .unwrap()
                .command,
            CommandLine::Shell(format!(
                "chappa-stack serve {PROJECT_GITLEAKS_CONFIG_ARG} {q}{}{q} {PROJECT_GITLEAKS_CONFIG_HASH_ARG} none {TRUSTED_DEFINITION_ARG} none",
                path.display()
            ))
        );
    }

    #[test]
    fn a_definition_other_than_the_trusted_one_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let def = ProcessDef {
            command: CommandLine::Argv(vec!["chappa-stack".into(), "serve".into()]),
            source: Some(Default::default()),
            ..ProcessDef::default()
        };
        // No stack in the folder: nothing to protect.
        assert_eq!(refusal(root, &def, None), None);
        std::fs::write(
            root.join("chappa.stack.yml"),
            "stacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, up.js]\n",
        )
        .unwrap();
        let hash = definition_trust(root).unwrap().unwrap().hash;
        assert_eq!(refusal(root, &def, Some(&hash)), None);
        // Never trusted, or changed since.
        assert_eq!(
            refusal(root, &def, None).as_deref(),
            Some(UNTRUSTED_REFUSAL)
        );
        std::fs::write(
            root.join("chappa.stack.yml"),
            "stacks:\n  app:\n    components:\n      web:\n        driver: script\n        up: [node, other.js]\n",
        )
        .unwrap();
        let why = refusal(root, &def, Some(&hash)).unwrap();
        assert!(why.contains("trust it again"), "{why}");
    }
}

#[cfg(test)]
mod dependency_tests {
    use super::*;

    fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    const LOCK: &str = r#"{
  "name": "app",
  "lockfileVersion": 3,
  "packages": {
    "": { "name": "app", "dependencies": { "left": "^1.0.0" } },
    "node_modules/left": { "version": "1.0.0", "resolved": "https://registry.npmjs.org/left/-/left-1.0.0.tgz", "integrity": "sha512-a" }
  }
}
"#;

    const ESBUILD: &str = r#"    "node_modules/esbuild": { "version": "0.21.5", "resolved": "https://registry.npmjs.org/esbuild/-/esbuild-0.21.5.tgz", "integrity": "sha512-b", "hasInstallScript": true },
"#;

    fn with_esbuild() -> String {
        LOCK.replace(
            "    \"node_modules/left\"",
            &format!("{ESBUILD}    \"node_modules/left\""),
        )
    }

    fn npm_project(command: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            "chappa.yml",
            &format!("processes:\n  web:\n    command: {command}\n    auto_start: false\n"),
        );
        write(
            root,
            "package.json",
            "{\"dependencies\": {\"left\": \"^1.0.0\"}}\n",
        );
        write(root, "package-lock.json", LOCK);
        tmp
    }

    fn file_hash(root: &Path) -> String {
        project_model::hash::file_content_hash(&root.join("chappa.yml")).unwrap()
    }

    /// A trusted `npm run dev` is trusted with the lockfile under it: a
    /// changed lockfile is a new trust hash (so the project asks again and
    /// nothing starts), and the same bytes give the trusted hash back.
    #[test]
    fn a_lockfile_change_under_a_trusted_npm_command_asks_again() {
        let tmp = npm_project("npm run dev");
        let root = tmp.path();
        let trusted = trust_hash_on_disk(root).unwrap();
        assert_ne!(
            trusted,
            file_hash(root),
            "the lockfile is part of the trust"
        );
        write(root, "package-lock.json", &with_esbuild());
        assert_ne!(trust_hash_on_disk(root).unwrap(), trusted);
        write(root, "package-lock.json", LOCK);
        assert_eq!(trust_hash_on_disk(root).unwrap(), trusted);
        // A lockfile that was not there appearing asks too.
        write(root, "yarn.lock", "# yarn lockfile v1\n");
        assert_ne!(trust_hash_on_disk(root).unwrap(), trusted);
    }

    #[test]
    fn a_cargo_lock_change_under_a_trusted_cargo_command_asks_again() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(
            root,
            "chappa.yml",
            "processes:\n  app:\n    command: [cargo, run, --release]\n",
        );
        write(
            root,
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        );
        let lock = "version = 3\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n";
        write(root, "Cargo.lock", lock);
        let trusted = trust_hash_on_disk(root).unwrap();
        write(
            root,
            "Cargo.lock",
            &format!("{lock}\n[[package]]\nname = \"evil\"\nversion = \"0.1.0\"\nsource = \"git+https://example.net/evil.git#abc\"\n"),
        );
        assert_ne!(trust_hash_on_disk(root).unwrap(), trusted);
        write(root, "Cargo.lock", lock);
        assert_eq!(trust_hash_on_disk(root).unwrap(), trusted);
    }

    /// Dependency files join a project's trust only through a command that
    /// runs a package manager: without one the trust hash is the file's
    /// own, lockfile or not.
    #[test]
    fn a_project_without_a_package_manager_command_is_unaffected() {
        let tmp = npm_project("node server.mjs");
        let root = tmp.path();
        write(root, "server.mjs", "console.log('up')\n");
        let yml = ProjectYml::load_result(root).unwrap();
        let scripts = command_scripts(root, &yml.processes);
        assert!(
            !scripts.entries().any(|(k, _)| k.contains("package")),
            "{:?}",
            scripts.entries().collect::<Vec<_>>()
        );
        let before = trust_hash_on_disk(root).unwrap();
        write(root, "package-lock.json", &with_esbuild());
        assert_eq!(trust_hash_on_disk(root).unwrap(), before);
        // A plain command line keeps the file's own hash.
        let plain = npm_project("echo npm");
        assert_eq!(
            trust_hash_on_disk(plain.path()).unwrap(),
            file_hash(plain.path())
        );
    }

    fn prompt_for(root: &Path) -> crate::trust_prompt::TrustPrompt {
        let yml = ProjectYml::load_result(root).unwrap();
        let scripts = command_scripts(root, &yml.processes);
        crate::trust_prompt::file_prompt(crate::trust_prompt::FileInputs {
            kind: crate::trust_prompt::PromptKind::Project,
            root,
            commands: crate::trust_prompt::listed(&yml.processes, &[]),
            stacks: &[],
            scripts: &scripts,
            scripts_record: SCRIPTS_RECORD,
            notes: Vec::new(),
            previous: crate::trust_prompt::Previous::First,
            file_text: None,
        })
    }

    /// The prompt leads with a changed lockfile's findings against the
    /// copy kept when it was trusted, as a warning.
    #[test]
    fn the_prompt_leads_with_a_changed_lockfiles_findings() {
        stack_core::gate_store::install_for_tests();
        let tmp = npm_project("npm run dev");
        let root = tmp.path();
        let yml = ProjectYml::load_result(root).unwrap();
        keep_trusted_content(
            root,
            SCRIPTS_RECORD,
            &command_scripts(root, &yml.processes),
            &[],
        );
        write(root, "package-lock.json", &with_esbuild());
        let prompt = prompt_for(root);
        let first = &prompt.notes[0];
        assert!(first.warn, "{first:?}");
        assert!(
            first.text.starts_with(
                "package-lock.json — npm lockfile (changed since it was last trusted)"
            ),
            "{}",
            first.text
        );
        assert!(
            first
                .text
                .contains("⚠ runs an install script: esbuild@0.21.5"),
            "{}",
            first.text
        );
        let file = first.file.as_ref().unwrap();
        assert!(file.collapsed, "a lockfile's lines are folded");
        assert_eq!(file.kind, crate::trust_prompt::NoteFileKind::Changed);
        // The generic list names the lockfile as changed but shows no lines
        // of it: its own entry does.
        let changes = &prompt.files[0].changes;
        let lock = changes
            .iter()
            .find(|c| c.text.starts_with("package-lock.json"))
            .unwrap();
        assert!(lock.diff.is_none());
    }

    /// The trust covers a settings file's raw bytes, but no credential value
    /// in it reaches the prompt: not in its text, not in the data the
    /// webview gets, not in what is kept for the next prompt.
    #[test]
    fn token_values_in_npmrc_never_appear_in_the_trust_prompt() {
        stack_core::gate_store::install_for_tests();
        let token = ["npm_", "Lk3Qz8Rw1", "Ty5Vb7Nx2"].concat();
        let pass = ["s3cr3t", "Pa55word"].concat();
        let tmp = npm_project("npm install && npm run dev");
        let root = tmp.path();
        let npmrc = format!(
            "registry=https://npm.corp.example/\n//npm.corp.example/:_authToken={token}\n//npm.corp.example/:_password={pass}\n"
        );
        write(root, ".npmrc", &npmrc);
        let assert_clean = |prompt: &crate::trust_prompt::TrustPrompt| {
            let text = prompt.text();
            let json = serde_json::to_string(prompt).unwrap();
            for secret in [&token, &pass] {
                assert!(!text.contains(secret.as_str()), "{text}");
                assert!(!json.contains(secret.as_str()), "{json}");
            }
            assert!(text.contains(".npmrc — package manager settings"), "{text}");
        };
        let first = prompt_for(root);
        assert_clean(&first);
        assert!(first.text().contains("_authToken=••••"), "{}", first.text());
        let yml = ProjectYml::load_result(root).unwrap();
        let scripts = command_scripts(root, &yml.processes);
        keep_trusted_content(root, SCRIPTS_RECORD, &scripts, &[]);
        let kept = serde_json::to_string(
            &stack_core::dependency_trust::kept_baseline(root, SCRIPTS_RECORD).unwrap(),
        )
        .unwrap();
        let copies = serde_json::to_string(&trusted_copies(root, SCRIPTS_RECORD).unwrap()).unwrap();
        for secret in [&token, &pass] {
            assert!(!kept.contains(secret.as_str()), "{kept}");
            assert!(!copies.contains(secret.as_str()), "{copies}");
        }
        // Changed: the diff against the kept copy is masked on both sides.
        let other = ["npm_", "Zz9Yy8Xx7", "Ww6Vv5Uu4"].concat();
        write(root, ".npmrc", &npmrc.replace(&token, &other));
        let prompt = prompt_for(root);
        assert_clean(&prompt);
        assert!(!prompt.text().contains(&other));
        // The trust still covers the raw bytes: the token change asks again.
        assert_ne!(
            command_scripts(root, &yml.processes).digest(),
            scripts.digest()
        );
    }

    /// A dependency file over the cap cannot be trusted at all: the prompt
    /// says why, and nothing is trusted without it.
    #[test]
    fn a_dependency_file_over_the_cap_cannot_be_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("package-lock.json");
        std::fs::write(&path, "{}\n").unwrap();
        let mut set = ContentSet::new();
        set.add_dependency_file("package-lock.json", &path, 2);
        let why = content_refusal(&[], &set).expect("refused");
        assert!(why.starts_with("This content cannot be trusted"), "{why}");
        assert!(why.contains("package-lock.json is"), "{why}");
        let prompt = crate::trust_prompt::file_prompt(crate::trust_prompt::FileInputs {
            kind: crate::trust_prompt::PromptKind::Project,
            root: tmp.path(),
            commands: Vec::new(),
            stacks: &[],
            scripts: &set,
            scripts_record: SCRIPTS_RECORD,
            notes: Vec::new(),
            previous: crate::trust_prompt::Previous::First,
            file_text: None,
        });
        assert!(prompt.notes[0].warn && prompt.notes[0].text == why);
    }
}
