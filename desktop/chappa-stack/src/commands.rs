//! Project commands (`chappa.yml` `processes:`) as the process driver's
//! [`CommandLookup`].
//!
//! A component with `command: web-dev` names a project command; this is
//! where that name becomes argv. The project file is read with the same
//! parser the app uses, so a command means exactly what it means there:
//! a list runs its first word with the rest as arguments, a string runs
//! through the platform shell (`cmd /C` on Windows, `sh -c` elsewhere),
//! `working_dir` must stay inside the project, and `env` is added.
//!
//! The served folder may hold a project's `chappa.yml`, the workspace
//! file `chappa.workspace.yml`, both, or neither (stacks alone in
//! `chappa.stack.yml`). Commands are read from both files, the project's
//! winning on a shared name: the same rule the trusted definition hash is
//! computed by ([`stack_core::trust::project_processes`]), so a command
//! runs only as it was trusted.

use indexmap::IndexMap;
use std::path::Path;

use project_model::yml::{CommandLine, ProcessDef, ProjectYml, MAX_YML_BYTES};
use stack_core::definition::WORKSPACE_FILE_NAME;
use stack_core::process::{CommandLookup, CommandSpec};

/// The project's commands, read once.
#[derive(Debug, Clone, Default)]
pub struct ProjectCommands {
    commands: IndexMap<String, CommandSpec>,
    /// Commands that could not be used, with the reason (a `working_dir`
    /// outside the project, a blank command).
    pub problems: Vec<String>,
}

impl ProjectCommands {
    /// Read the commands of `project_dir`: its `chappa.workspace.yml`, then
    /// its `chappa.yml` over it. A folder with neither has no commands (its
    /// stacks may still be in `chappa.stack.yml`); a file that does not
    /// parse is an error.
    pub fn load(project_dir: &Path) -> Result<ProjectCommands, String> {
        let mut defs = IndexMap::new();
        let workspace = project_dir.join(WORKSPACE_FILE_NAME);
        if workspace.exists() {
            defs = read_workspace_file(&workspace)?.processes;
        }
        if project_dir
            .join(project_model::yml::CHAPPA_YML_NAME)
            .exists()
        {
            defs.extend(ProjectYml::load_result(project_dir)?.processes);
        }
        Ok(Self::from_defs(&defs, project_dir))
    }

    pub fn from_yml(yml: &ProjectYml, project_dir: &Path) -> ProjectCommands {
        Self::from_defs(&yml.processes, project_dir)
    }

    fn from_defs(defs: &IndexMap<String, ProcessDef>, project_dir: &Path) -> ProjectCommands {
        let mut out = ProjectCommands::default();
        for (name, def) in defs {
            if def.command.is_blank() {
                out.problems.push(format!("command `{name}` is blank"));
                continue;
            }
            let working_dir = match def.resolve_working_dir(project_dir) {
                Ok(dir) => dir,
                Err(e) => {
                    out.problems.push(format!("command `{name}`: {e}"));
                    continue;
                }
            };
            out.commands.insert(
                name.clone(),
                CommandSpec {
                    argv: argv_of(&def.command),
                    working_dir,
                    env: def.env.clone(),
                },
            );
        }
        out
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.commands.keys()
    }
}

impl CommandLookup for ProjectCommands {
    fn command(&self, name: &str) -> Option<CommandSpec> {
        self.commands.get(name).cloned()
    }
}

/// The workspace file's definitions, under the size cap project files have.
fn read_workspace_file(path: &Path) -> Result<ProjectYml, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() as usize > MAX_YML_BYTES {
        return Err(format!("{} exceeds {MAX_YML_BYTES} bytes", path.display()));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    ProjectYml::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// argv for a command line: the list as is, a string through the shell.
pub fn argv_of(command: &CommandLine) -> Vec<String> {
    match command {
        CommandLine::Argv(words) => words.clone(),
        CommandLine::Shell(line) => {
            if cfg!(windows) {
                vec!["cmd".into(), "/C".into(), line.clone()]
            } else {
                vec!["sh".into(), "-c".into(), line.clone()]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_stay_argv_and_strings_go_through_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("web")).unwrap();
        let text = r#"
processes:
  web-dev:
    command: [npm, run, dev]
    working_dir: web
    env: { NODE_ENV: development }
  build:
    command: "make all"
  escape:
    command: [ls]
    working_dir: ../elsewhere
"#;
        let yml = ProjectYml::parse(text).unwrap();
        let c = ProjectCommands::from_yml(&yml, dir.path());
        let web = c.command("web-dev").unwrap();
        assert_eq!(web.argv, ["npm", "run", "dev"]);
        assert!(web.working_dir.unwrap().ends_with("web"));
        assert_eq!(web.env["NODE_ENV"], "development");
        let build = c.command("build").unwrap();
        assert_eq!(build.argv.last().unwrap(), "make all");
        assert_eq!(build.argv.len(), 3);
        assert!(c.command("escape").is_none());
        assert_eq!(c.problems.len(), 1, "{:?}", c.problems);
        assert!(c.command("nope").is_none());
    }

    #[test]
    fn a_folder_serves_the_workspace_files_commands_and_the_project_wins_a_shared_name() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        // Stacks alone: no commands, no error.
        std::fs::write(d.join("chappa.stack.yml"), "stacks: {}\n").unwrap();
        assert_eq!(ProjectCommands::load(d).unwrap().names().count(), 0);
        std::fs::write(
            d.join(WORKSPACE_FILE_NAME),
            "processes:\n  feed:\n    command: [node, feed.mjs]\n  web:\n    command: [ws-web]\n",
        )
        .unwrap();
        let c = ProjectCommands::load(d).unwrap();
        assert_eq!(c.command("feed").unwrap().argv, ["node", "feed.mjs"]);
        assert_eq!(c.command("web").unwrap().argv, ["ws-web"]);
        std::fs::write(
            d.join("chappa.yml"),
            "processes:\n  web:\n    command: [project-web]\n",
        )
        .unwrap();
        let c = ProjectCommands::load(d).unwrap();
        assert_eq!(c.command("web").unwrap().argv, ["project-web"]);
        assert_eq!(c.command("feed").unwrap().argv, ["node", "feed.mjs"]);
        std::fs::write(d.join(WORKSPACE_FILE_NAME), "processes: [\n").unwrap();
        assert!(ProjectCommands::load(d).is_err());
    }
}
