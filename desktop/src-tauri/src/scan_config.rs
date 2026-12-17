//! The project's own gitleaks config (`chappa.yml` `secretScan.config`, and
//! the same key in the shared workspace file) as part of that file's trust,
//! and which config the app's pre-agent scan and the stack runners use.
//!
//! Where each applies: a project's config is used by the project's
//! pre-agent scans and by the stack runner the project starts; the
//! workspace file's by the stack runner the workspace file starts, so for
//! the worktrees of the workspace's stacks. Both are layered on the
//! built-in rules and the Settings config (see stack-core's
//! `safety::secrets::config::compose`).
//!
//! The file sits in the tree it configures the scan of, so it is trusted
//! like a command (see stack-core's `safety::secrets::config` for the rules
//! and the order):
//!
//! - its content hash joins the project's trust hash
//!   ([`crate::stack_trust::project_trust_hash`]), so a changed file lapses
//!   trust exactly as a changed command does;
//! - the trust prompt shows it ([`ScanConfigSource::prompt_entry`]): what
//!   it skips entirely (allowlisted `paths`), any rule it fails, and its
//!   text, or what changed since it was last trusted;
//! - while the project is trusted and the file passes the rules, the gates
//!   get it pinned at its hash ([`ScanConfigSource::pinned`]) and re-check
//!   that hash before every scan; otherwise they use the Settings config or
//!   the built-in default and show a banner asking to review it.
//!
//! A Settings ▸ Security config inside an open project folder is refused
//! ([`settings_config`]): it would be a file of a scanned tree configuring
//! its own scan without the trust prompt. The project's own config is the
//! way to keep one in the tree.

use std::path::{Path, PathBuf};

use crate::trust_prompt::{NoteFile, PromptNote};
use project_model::settings::Settings;
use project_model::yml::ProjectYml;
use stack_core::safety::secrets::config::{
    path_problem, read, resolve_in_project, settings_path_refusal, ConfigFacts, ProjectScanConfig,
};

/// The config a project's `chappa.yml` names, as read now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanConfigSource {
    /// As written in `chappa.yml`.
    pub rel: String,
    /// Inside the project; `Err` when the path is refused.
    pub path: Result<PathBuf, String>,
    /// Its text, content hash and what the rules say; `Err` when it cannot
    /// be read.
    pub read: Result<(String, String, Result<ConfigFacts, String>), String>,
}

impl ScanConfigSource {
    /// The config `yml` names for the project at `root`; `None` when it
    /// names none.
    pub fn of(root: &Path, yml: &ProjectYml) -> Option<ScanConfigSource> {
        let rel = yml
            .secret_scan
            .as_ref()?
            .config
            .as_deref()?
            .trim()
            .to_owned();
        let path = resolve_in_project(root, &rel);
        let read = match &path {
            Ok(p) => read(p),
            Err(e) => Err(e.clone()),
        };
        Some(ScanConfigSource { rel, path, read })
    }

    /// What goes into the trust hash: the path as written and the content
    /// hash (or a hash of why it could not be read), so editing either asks
    /// again.
    pub fn hash_part(&self) -> String {
        let content = match &self.read {
            Ok((_, hash, _)) => hash.clone(),
            Err(e) => format!(
                "unreadable:{}",
                project_model::hash::content_hash(e.as_bytes())
            ),
        };
        format!("{}\0{content}", self.rel)
    }

    /// Why the file is never used, whatever the trust: a refused path, a
    /// file that cannot be read, or one that fails the rules.
    pub fn problem(&self) -> Option<String> {
        if let Some(p) = path_problem(&self.rel) {
            return Some(p);
        }
        match &self.read {
            Err(e) => Some(e.clone()),
            Ok((_, _, Err(e))) => Some(e.clone()),
            Ok(_) => None,
        }
    }

    /// The text as read, when it could be.
    pub fn text(&self) -> Option<&str> {
        self.read.as_ref().ok().map(|(t, _, _)| t.as_str())
    }

    /// The config as the gates get it: pinned at its hash when the project
    /// is `trusted` and the file passes the rules, else named with why it
    /// is not used.
    pub fn pinned(&self, trusted: bool) -> ProjectScanConfig {
        let path = self
            .path
            .clone()
            .unwrap_or_else(|_| PathBuf::from(&self.rel));
        if let Some(p) = self.problem() {
            return ProjectScanConfig::NotUsed {
                path,
                reason: format!("is not used: {p}"),
            };
        }
        match (&self.read, trusted) {
            (Ok((_, hash, _)), true) => ProjectScanConfig::Trusted {
                path,
                hash: hash.clone(),
            },
            _ => ProjectScanConfig::NotUsed {
                path,
                reason: "is not trusted (it is new, or it changed since it was trusted)".into(),
            },
        }
    }

    /// The trust prompt's entry for a project's config (see
    /// [`prompt_entry_as`](Self::prompt_entry_as)).
    pub fn prompt_entry(&self, last_trusted: Option<&str>) -> PromptNote {
        self.prompt_entry_as(ConfigOwner::Project, last_trusted)
    }

    /// The trust prompt's entry: what the file is for (where it applies, by
    /// `owner`), any rule it fails and the files it skips entirely as its
    /// text; then the file's own text apart, in full, or the lines that
    /// changed since `last_trusted` (the text when the file naming it was
    /// last trusted). A plain note (`warn` unset): the caller decides how
    /// loudly a config that will not be used is shown.
    pub fn prompt_entry_as(&self, owner: ConfigOwner, last_trusted: Option<&str>) -> PromptNote {
        let mut out = vec![format!(
            "secretScan.config: {} (a gitleaks config, added to the built-in rules: {}, and it can let findings through)",
            self.rel,
            owner.uses()
        )];
        if let Some(p) = self.problem() {
            out.push(format!(
                "    ✗ it will not be used: {p}; scans use the Settings config or the built-in rules"
            ));
        }
        if let Ok((_, _, Ok(facts))) = &self.read {
            out.extend(facts.prompt_lines().into_iter().map(|l| format!("    {l}")));
        }
        PromptNote {
            warn: false,
            text: out.join("\n"),
            file: self.text().map(|text| NoteFile::of(text, last_trusted)),
        }
    }
}

/// Whose file names a config: it decides where the config applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigOwner {
    /// A project's `chappa.yml`.
    Project,
    /// The shared workspace file.
    Workspace,
}

impl ConfigOwner {
    /// Where the config applies, as the trust prompt says it.
    pub fn uses(self) -> &'static str {
        match self {
            ConfigOwner::Project => "every secret scan of this project uses it",
            ConfigOwner::Workspace => {
                "the stack runner this workspace file starts uses it for every secret scan of its stacks' worktrees (a project's own config still applies to the scans of that project's folder)"
            }
        }
    }
}

/// The record name of the workspace file's config text as last trusted,
/// kept in the workspace file's folder's store so the next prompt can show
/// what changed. It decides nothing.
pub const WORKSPACE_TRUSTED_RECORD: &str = "workspace-scan-config-trust";

/// Keep `text` (the config as just trusted; `None` when the file names
/// none) under `record` in `folder`'s store. Best effort.
pub fn keep_trusted_text(folder: &Path, record: &str, text: Option<&str>) {
    use stack_core::gate_store::{for_dir, Scope};
    if let Err(e) = for_dir(folder).and_then(|g| g.write(Scope::Project, record, &text)) {
        log::warn!(
            "{}: the trusted scan config's record was not kept: {e}",
            folder.display()
        );
    }
}

/// The config text kept under `record` in `folder`'s store, if any.
pub fn kept_trusted_text(folder: &Path, record: &str) -> Option<String> {
    use stack_core::gate_store::{for_dir, Scope};
    for_dir(folder)
        .ok()?
        .read::<Option<String>>(Scope::Project, record)
        .ok()
        .flatten()
        .flatten()
}

/// The Settings ▸ Security config the scans may use: the one set, unless it
/// lies inside one of the open project folders `roots` (refused: logged,
/// and treated as not set, so the built-in default applies).
pub fn settings_config<'a>(
    settings: &Settings,
    roots: impl IntoIterator<Item = &'a Path>,
) -> Option<PathBuf> {
    let set = settings.secret_scan_config.trim();
    if set.is_empty() {
        return None;
    }
    let path = PathBuf::from(set);
    match settings_path_refusal(&path, roots) {
        Some(why) => {
            log::warn!("[secret-scan] Settings ▸ Security: {why}; it is not used");
            None
        }
        None => Some(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trust_prompt::NoteFileKind;
    use stack_core::content_diff::LineKind;

    const CONFIG: &str = "[extend]\nuseDefault = true\ndisabledRules = [\"generic-api-key\"]\n\n[allowlist]\npaths = ['''^samples/''']\n";

    fn project(config: Option<&str>, yml_extra: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("p");
        std::fs::create_dir_all(root.join("tools")).unwrap();
        if let Some(c) = config {
            std::fs::write(root.join("tools").join("gitleaks.toml"), c).unwrap();
        }
        std::fs::write(
            root.join("chappa.yml"),
            format!("processes:\n  web:\n    command: npm run dev\n{yml_extra}"),
        )
        .unwrap();
        (tmp, root)
    }

    fn source(root: &Path) -> Option<ScanConfigSource> {
        ScanConfigSource::of(root, &ProjectYml::load_result(root).unwrap())
    }

    /// The lines of a note's file, kind and text, in order.
    fn file_lines(note: &PromptNote) -> Vec<(LineKind, String)> {
        note.file
            .as_ref()
            .unwrap()
            .diff
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter().map(|l| (l.kind, l.text.clone())))
            .collect()
    }

    #[test]
    fn the_prompt_shows_the_file_what_it_skips_and_then_what_changed() {
        let (_t, root) = project(Some(CONFIG), "secretScan:\n  config: tools/gitleaks.toml\n");
        let s = source(&root).unwrap();
        assert_eq!(s.problem(), None);
        let first = s.prompt_entry(None);
        let head = &first.text;
        assert!(
            head.contains("secretScan.config: tools/gitleaks.toml"),
            "{head}"
        );
        assert!(
            head.contains("turns off these rules: generic-api-key"),
            "{head}"
        );
        assert!(
            head.contains("skips these files entirely: ^samples/"),
            "{head}"
        );
        // The file's text is apart from the explanation: never trusted
        // before, so every line of it is new.
        assert!(!head.contains("useDefault = true"), "{head}");
        assert_eq!(first.file.as_ref().unwrap().kind, NoteFileKind::New);
        let lines = file_lines(&first);
        assert_eq!(lines.len(), CONFIG.lines().count());
        assert!(lines.iter().all(|(k, _)| *k == LineKind::Added));
        assert_eq!(lines[1].1, "useDefault = true");
        assert!(first.plain().contains("new — not trusted before"));
        // Trusted and unchanged: still shown in full, as it is.
        let same = s.prompt_entry(Some(CONFIG));
        assert_eq!(same.file.as_ref().unwrap().kind, NoteFileKind::Same);
        assert_eq!(
            file_lines(&same),
            lines
                .iter()
                .map(|(_, t)| (LineKind::Context, t.clone()))
                .collect::<Vec<_>>()
        );
        // Edited: the same entry, the changed lines with their context.
        std::fs::write(
            root.join("tools").join("gitleaks.toml"),
            CONFIG.replace("^samples/", "^.*"),
        )
        .unwrap();
        let s = source(&root).unwrap();
        let again = s.prompt_entry(Some(CONFIG));
        assert!(
            again.text.contains("skips these files entirely: ^.*"),
            "{}",
            again.text
        );
        assert_eq!(again.file.as_ref().unwrap().kind, NoteFileKind::Changed);
        let changed: Vec<_> = file_lines(&again)
            .into_iter()
            .filter(|(k, _)| *k != LineKind::Context)
            .collect();
        assert_eq!(
            changed,
            [
                (LineKind::Removed, "paths = ['''^samples/''']".to_owned()),
                (LineKind::Added, "paths = ['''^.*''']".to_owned()),
            ]
        );
        let plain = again.plain();
        assert!(
            plain.contains("changed since it was last trusted:"),
            "{plain}"
        );
        assert!(plain.contains("- paths = ['''^samples/''']"), "{plain}");
        assert!(plain.contains("+ paths = ['''^.*''']"), "{plain}");
    }

    #[test]
    fn a_long_config_is_cut_to_the_lines_one_file_shows_and_the_rest_counted() {
        let long: String = std::iter::once("[extend]\nuseDefault = true\n".to_owned())
            .chain((0..500).map(|i| format!("# line {i}\n")))
            .collect();
        let (_t, root) = project(Some(&long), "secretScan:\n  config: tools/gitleaks.toml\n");
        let s = source(&root).unwrap();
        for last in [None, Some(long.as_str())] {
            let note = s.prompt_entry(last);
            let f = note.file.as_ref().unwrap();
            let shown = file_lines(&note).len();
            assert_eq!(shown, stack_core::content_diff::FILE_DIFF_LINES);
            assert_eq!(shown + f.diff.hidden, long.lines().count());
            assert!(f.diff.notes.is_empty(), "{:?}", f.diff.notes);
            assert!(note.plain().contains("… 102 more lines not shown"));
        }
    }

    #[test]
    fn a_config_that_cannot_be_read_carries_no_file_text() {
        let (_t, root) = project(None, "secretScan:\n  config: tools/gitleaks.toml\n");
        let s = source(&root).unwrap();
        let note = s.prompt_entry(None);
        assert!(note.file.is_none());
        assert!(note.text.contains("✗ it will not be used"), "{}", note.text);
    }

    #[test]
    fn a_file_that_breaks_a_rule_is_shown_as_an_error_and_never_pinned() {
        for (config, says) in [
            ("[allowlist]\npaths = ['''.*''']\n", "useDefault = true"),
            (
                "[extend]\nuseDefault = true\npath = \"more.toml\"\n",
                "`[extend] path` is refused",
            ),
        ] {
            let (_t, root) = project(Some(config), "secretScan:\n  config: tools/gitleaks.toml\n");
            let s = source(&root).unwrap();
            let entry = s.prompt_entry(None).text;
            assert!(entry.contains("✗ it will not be used"), "{entry}");
            assert!(entry.contains(says), "{entry}");
            assert!(
                matches!(s.pinned(true), ProjectScanConfig::NotUsed { reason, .. } if reason.contains(says))
            );
        }
        for bad in ["../outside.toml", "/etc/gitleaks.toml"] {
            let (_t, root) = project(Some(CONFIG), &format!("secretScan:\n  config: {bad}\n"));
            let s = source(&root).unwrap();
            assert!(s.problem().is_some(), "{bad}");
            assert!(matches!(s.pinned(true), ProjectScanConfig::NotUsed { .. }));
        }
        let (_t, root) = project(None, "");
        assert_eq!(source(&root), None);
    }

    #[test]
    fn a_trusted_valid_file_is_pinned_at_its_hash_and_an_untrusted_one_is_not() {
        let (_t, root) = project(Some(CONFIG), "secretScan:\n  config: tools/gitleaks.toml\n");
        let s = source(&root).unwrap();
        let want = stack_core::safety::secrets::config::content_hash(CONFIG.as_bytes());
        match s.pinned(true) {
            ProjectScanConfig::Trusted { path, hash } => {
                assert_eq!(hash, want);
                assert!(path.ends_with(Path::new("tools").join("gitleaks.toml")));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            s.pinned(false),
            ProjectScanConfig::NotUsed { reason, .. } if reason.contains("not trusted")
        ));
    }

    #[test]
    fn a_settings_config_inside_an_open_project_is_not_used() {
        let (_t, root) = project(Some(CONFIG), "");
        let mut settings = Settings {
            secret_scan_config: root
                .join("tools")
                .join("gitleaks.toml")
                .display()
                .to_string(),
            ..Settings::default()
        };
        assert_eq!(settings_config(&settings, [root.as_path()]), None);
        assert_eq!(
            settings_config(&settings, std::iter::empty()),
            Some(root.join("tools").join("gitleaks.toml"))
        );
        settings.secret_scan_config = "  ".into();
        assert_eq!(settings_config(&settings, [root.as_path()]), None);
    }
}
