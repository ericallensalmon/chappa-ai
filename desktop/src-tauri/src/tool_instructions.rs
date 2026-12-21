//! A tool's own standing instructions (its role prompt), handed to its CLI
//! at every launch, a resume included, in the way that CLI supports:
//!
//! - Claude Code: `--append-system-prompt-file <file>`, added to its own
//!   system prompt. For a tool that runs as another account the text goes
//!   on the command line instead (`--append-system-prompt`), since that
//!   account cannot read the app's folders;
//! - Codex: `-c developer_instructions="<text>"` (it has no option that adds
//!   a file; `model_instructions_file` would replace its own);
//! - opencode: the file's path in `instructions`, through the inline config
//!   variable `OPENCODE_CONFIG_CONTENT`;
//! - Copilot: the file's folder in `COPILOT_CUSTOM_INSTRUCTIONS_DIRS`;
//! - any tool whose arguments name [`FILE_SLOT`] or [`TEXT_SLOT`]: the path
//!   or the text goes there and nowhere else.
//!
//! Everything else has no way the app knows, and says so: instructions that
//! would never reach the agent are refused when the tool is saved, not
//! dropped at launch.
//!
//! The file is made for each launch and owner-only: in the app's own data
//! folder for a tool on this computer (never in the project), in the
//! read-only folder the app mounts into a contained agent, and in the
//! container's temporary folder for a docker-exec tool, where the launch
//! wrapper writes it from a variable. A path is safe through a `.cmd` shim
//! and has no length limit; text on a command line is checked for both and
//! refused with the reason when it would not arrive whole.

use std::path::Path;

use crate::agent_tools::{AgentTool, Runtime, ToolType};

/// In a tool's arguments: replaced by the instructions themselves.
pub const TEXT_SLOT: &str = "{instructions}";
/// In a tool's arguments: replaced by the path of a file holding them.
pub const FILE_SLOT: &str = "{instructions_file}";
/// The longest instructions. A variable on Windows holds 32,767 characters.
pub const MAX_BYTES: usize = 24 * 1024;
/// The file's name in its folder: the one Copilot looks for.
pub const FILE_NAME: &str = "AGENTS.md";
/// The ending of a launch's own folder.
pub const FOLDER_SUFFIX: &str = ".instructions";
/// Carries the text into a docker-exec tool's container, where the launch
/// wrapper writes the file and drops the variable.
pub const PLACE_ENV: &str = "CHAPPA_AI_INSTRUCTIONS";
/// opencode's inline config variable.
const OPENCODE_CONFIG: &str = "OPENCODE_CONFIG_CONTENT";
/// Copilot's list of extra instruction folders.
const COPILOT_DIRS: &str = "COPILOT_CUSTOM_INSTRUCTIONS_DIRS";
/// How a refusal starts.
pub const REFUSAL_LEAD: &str = "the tool's instructions cannot be passed:";

/// How a tool's CLI is given its instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Where the tool's own arguments say.
    Slots,
    ClaudeFile,
    ClaudeText,
    CodexConfig,
    OpencodeConfig,
    CopilotFolder,
}

/// `text` as it is stored: line breaks as LF, nothing but blanks = none.
pub fn normalize(text: &str) -> String {
    if text.trim().is_empty() {
        return String::new();
    }
    text.replace("\r\n", "\n")
}

fn names_slot(args: &[String], slot: &str) -> bool {
    args.iter().any(|a| a.contains(slot))
}

/// How `tool` is given its instructions, or why it cannot be.
/// `as_account`: it runs as another account, which cannot read the file.
pub fn route(tool: &AgentTool, as_account: bool) -> Result<Route, String> {
    let no_file = |what: &str| {
        format!(
            "{REFUSAL_LEAD} {what}, which the account the tool runs as cannot read; \
             put {TEXT_SLOT} in the tool's arguments if the program takes the text there"
        )
    };
    if names_slot(&tool.args, FILE_SLOT) {
        return if as_account {
            Err(no_file("the arguments name a file in the app's folder"))
        } else {
            Ok(Route::Slots)
        };
    }
    if names_slot(&tool.args, TEXT_SLOT) {
        return Ok(Route::Slots);
    }
    let by_file = |r: Route| {
        if as_account {
            Err(no_file("this CLI reads them from a file"))
        } else {
            Ok(r)
        }
    };
    match tool.tool_type {
        ToolType::Claude if as_account => Ok(Route::ClaudeText),
        ToolType::Claude => Ok(Route::ClaudeFile),
        ToolType::Codex => Ok(Route::CodexConfig),
        ToolType::Opencode => by_file(Route::OpencodeConfig),
        ToolType::Copilot => by_file(Route::CopilotFolder),
        ToolType::Gemini | ToolType::Kimi | ToolType::Amp | ToolType::Custom => Err(format!(
            "{REFUSAL_LEAD} the app knows no option of {} that adds instructions; put \
             {FILE_SLOT} (a file's path) or {TEXT_SLOT} (the text) in the tool's arguments \
             where the program takes them",
            match tool.tool_type {
                ToolType::Custom => "a custom program".to_owned(),
                other => other.as_str().to_owned(),
            }
        )),
    }
}

/// The option among `args` (up to `--`) that already gives this CLI
/// instructions of the same kind: the CLI would keep one of the two.
fn conflicting_option(route: Route, args: &[String]) -> Option<&str> {
    let options = args.iter().take_while(|a| *a != "--");
    match route {
        Route::ClaudeFile | Route::ClaudeText => options.map(String::as_str).find(|a| {
            a.split('=').next().is_some_and(|flag| {
                flag == "--append-system-prompt" || flag == "--append-system-prompt-file"
            })
        }),
        Route::CodexConfig => options
            .map(String::as_str)
            .find(|a| a.contains("developer_instructions")),
        _ => None,
    }
}

fn conflict_refusal(option: &str) -> String {
    format!(
        "{REFUSAL_LEAD} the arguments already hold `{option}`, and the program would keep only \
         one of the two; move that text into the instructions"
    )
}

/// Whether `tool` can be saved with its instructions: short enough, no NUL
/// (no command line or variable can hold one), and a way to pass them.
pub fn check(tool: &AgentTool) -> Result<(), String> {
    if tool.instructions.is_empty() {
        return Ok(());
    }
    if tool.instructions.len() > MAX_BYTES {
        return Err(format!(
            "{REFUSAL_LEAD} they are {} bytes long, at most {MAX_BYTES} are passed",
            tool.instructions.len()
        ));
    }
    if tool.instructions.contains('\0') {
        return Err(format!("{REFUSAL_LEAD} they hold a NUL character"));
    }
    let route = route(tool, tool.run_as.is_some())?;
    match conflicting_option(route, &tool.args) {
        Some(option) => Err(conflict_refusal(option)),
        None => Ok(()),
    }
}

/// `text` as a one-line TOML string, quotes included: read back as exactly
/// the same text, line breaks and quotes too.
pub fn toml_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What Windows takes on one command line, less room for everything else on
/// it: cmd.exe (which runs a `.cmd` shim) and any other program.
const BATCH_LINE: usize = 7_000;
const WINDOWS_LINE: usize = 28_000;

/// Why `arg` would not reach `program` whole on a Windows command line,
/// `None` when it would.
pub fn text_refusal(arg: &str, program: &Path) -> Option<String> {
    let units = arg.encode_utf16().count();
    if term_core::pty::is_batch_file(program) {
        let why = match term_core::pty::batch_unsafe_char(arg) {
            Some('\n' | '\r') => "holds a line break".to_owned(),
            Some(c) => format!("holds {c:?}"),
            None if units > BATCH_LINE => "is too long".to_owned(),
            None => return None,
        };
        return Some(format!(
            "{REFUSAL_LEAD} this CLI takes them on its command line, which goes through the batch \
             file {} here, and the text {why}, which cmd.exe does not pass on; set the tool's \
             program to the CLI's own .exe",
            program.display()
        ));
    }
    (units > WINDOWS_LINE).then(|| {
        format!("{REFUSAL_LEAD} this CLI takes them on its command line, and the text is too long for one on Windows")
    })
}

/// Where a launch's instructions file is, as the agent sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub folder: String,
    pub file: String,
}

impl Place {
    /// `folder` on this computer.
    pub fn host(folder: &Path) -> Place {
        Place {
            folder: folder.display().to_string(),
            file: folder.join(FILE_NAME).display().to_string(),
        }
    }

    /// `folder` inside a container.
    pub fn container(folder: &str) -> Place {
        Place {
            folder: folder.to_owned(),
            file: format!("{folder}/{FILE_NAME}"),
        }
    }

    /// Where the file of spawn `uuid` of `tool` goes. `launch_dir`: the
    /// app's folder for launch files, needed on this computer only.
    pub fn of(tool: &AgentTool, uuid: &str, launch_dir: Option<&Path>) -> Result<Place, String> {
        match &tool.runtime {
            Runtime::Contained { .. } => Ok(Place::container(&format!(
                "{}/instructions",
                contain::plan::STANDIN_DIR
            ))),
            Runtime::DockerExec { .. } => Ok(Place::container(&docker_folder(uuid))),
            Runtime::Host => launch_dir
                .map(|d| Place::host(&d.join(format!("{uuid}{FOLDER_SUFFIX}"))))
                .ok_or_else(|| {
                    format!("{REFUSAL_LEAD} the app's own data folder is not known yet")
                }),
        }
    }
}

/// The folder inside a docker-exec tool's container for spawn `uuid`.
pub fn docker_folder(uuid: &str) -> String {
    format!("{}/{uuid}{FOLDER_SUFFIX}", crate::agents::PID_DIR)
}

/// What a launch adds for the tool's instructions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// The tool's arguments with the instructions in.
    pub args: Vec<String>,
    /// Variables set over the tool's own.
    pub env: Vec<(String, String)>,
    /// Whether the file must exist for the CLI to read.
    pub needs_file: bool,
    /// Whether the text itself is on the command line.
    pub text_on_line: bool,
}

/// How `tool`'s instructions reach its CLI at a launch, `None` when it has
/// none. `extra`: what the launch appends to the tool's arguments.
/// `env_of`: a variable's value as the launch would leave it. Pure.
pub fn deliver(
    tool: &AgentTool,
    extra: &[String],
    as_account: bool,
    place: &Place,
    env_of: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Delivery>, String> {
    let text = tool.instructions.as_str();
    if text.is_empty() {
        return Ok(None);
    }
    check(tool)?;
    let route = route(tool, as_account)?;
    let all: Vec<String> = tool.args.iter().chain(extra).cloned().collect();
    if let Some(option) = conflicting_option(route, &all) {
        return Err(conflict_refusal(option));
    }
    let front = |words: [String; 2]| [words.to_vec(), tool.args.clone()].concat();
    let mut out = Delivery {
        args: tool.args.clone(),
        env: Vec::new(),
        needs_file: true,
        text_on_line: false,
    };
    match route {
        Route::Slots => {
            out.needs_file = names_slot(&tool.args, FILE_SLOT);
            out.text_on_line = names_slot(&tool.args, TEXT_SLOT);
            // The path first: the text may itself name a slot.
            out.args = tool
                .args
                .iter()
                .map(|a| a.replace(FILE_SLOT, &place.file).replace(TEXT_SLOT, text))
                .collect();
        }
        Route::ClaudeFile => {
            out.args = front(["--append-system-prompt-file".into(), place.file.clone()]);
        }
        Route::ClaudeText => {
            out.needs_file = false;
            out.text_on_line = true;
            out.args = front(["--append-system-prompt".into(), text.to_owned()]);
        }
        Route::CodexConfig => {
            out.needs_file = false;
            out.text_on_line = true;
            out.args = front([
                "-c".into(),
                format!("developer_instructions={}", toml_string(text)),
            ]);
        }
        Route::OpencodeConfig => {
            let mut config = match env_of(OPENCODE_CONFIG).filter(|v| !v.trim().is_empty()) {
                Some(own) => serde_json::from_str::<serde_json::Value>(&own)
                    .ok()
                    .filter(serde_json::Value::is_object)
                    .ok_or_else(|| {
                        format!("{REFUSAL_LEAD} {OPENCODE_CONFIG} is already set to something that is not a JSON object")
                    })?,
                None => serde_json::json!({}),
            };
            let list = config
                .as_object_mut()
                .map(|o| {
                    o.entry("instructions")
                        .or_insert_with(|| serde_json::json!([]))
                })
                .and_then(|v| v.as_array_mut())
                .ok_or_else(|| {
                    format!("{REFUSAL_LEAD} `instructions` in {OPENCODE_CONFIG} is not a list")
                })?;
            list.push(serde_json::Value::String(place.file.clone()));
            out.env.push((OPENCODE_CONFIG.into(), config.to_string()));
        }
        Route::CopilotFolder => {
            if place.folder.contains(',') {
                return Err(format!(
                    "{REFUSAL_LEAD} the app's data folder has a comma in its path, which \
                     {COPILOT_DIRS} reads as two folders"
                ));
            }
            let dirs = match env_of(COPILOT_DIRS).filter(|v| !v.trim().is_empty()) {
                Some(own) => format!("{own},{}", place.folder),
                None => place.folder.clone(),
            };
            out.env.push((COPILOT_DIRS.into(), dirs));
        }
    }
    Ok(Some(out))
}

/// Write `text` as the owner-only instructions file in `folder`.
pub fn write_file(folder: &Path, text: &str) -> Result<(), String> {
    let failed = |e: String| format!("{REFUSAL_LEAD} {}: {e}", folder.display());
    project_model::atomic::ensure_private_dir(folder).map_err(failed)?;
    project_model::atomic::write_private_text_atomic(&folder.join(FILE_NAME), text, "launch.tmp")
        .map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "You review.\nSay \"no\" to 100% & <more> C:\\x ^!\n";

    fn tool(tool_type: ToolType, args: &[&str]) -> AgentTool {
        let mut t = AgentTool::template(tool_type);
        t.program = "cli".into();
        t.args = args.iter().map(|a| (*a).to_owned()).collect();
        t.instructions = TEXT.into();
        t
    }

    fn place() -> Place {
        Place::container("/data/u1.instructions")
    }

    fn go(t: &AgentTool, as_account: bool) -> Result<Option<Delivery>, String> {
        deliver(t, &[], as_account, &place(), &|_| None)
    }

    #[test]
    fn a_claude_tool_gets_its_instructions_by_file_never_on_the_command_line() {
        let d = go(&tool(ToolType::Claude, &["--model", "m"]), false)
            .unwrap()
            .unwrap();
        assert_eq!(
            d.args,
            [
                "--append-system-prompt-file",
                "/data/u1.instructions/AGENTS.md",
                "--model",
                "m"
            ]
        );
        assert!(d.needs_file && !d.text_on_line && d.env.is_empty());
        // The path is safe through a batch file, which the text is not.
        assert_eq!(text_refusal(&d.args[1], Path::new("claude.cmd")), None);
        assert!(text_refusal(TEXT, Path::new("claude.cmd")).is_some());
        // Another account cannot read the file: the text goes instead.
        let d = go(&tool(ToolType::Claude, &[]), true).unwrap().unwrap();
        assert_eq!(d.args, ["--append-system-prompt", TEXT]);
        assert!(!d.needs_file && d.text_on_line);
    }

    #[test]
    fn codex_reads_back_exactly_the_text_from_a_one_line_config_value() {
        let d = go(&tool(ToolType::Codex, &["-m", "x"]), false)
            .unwrap()
            .unwrap();
        assert_eq!(d.args[0], "-c");
        assert_eq!(
            d.args[1],
            "developer_instructions=\"You review.\\nSay \\\"no\\\" to 100% & <more> C:\\\\x ^!\\n\""
        );
        assert_eq!(&d.args[2..], ["-m", "x"]);
        assert!(d.text_on_line && !d.needs_file);
        assert_eq!(toml_string("a\u{1b}\tb"), "\"a\\u001B\\tb\"");
    }

    #[test]
    fn opencode_and_copilot_add_the_file_to_what_their_variable_already_holds() {
        let t = tool(ToolType::Opencode, &[]);
        let d = go(&t, false).unwrap().unwrap();
        assert_eq!(
            d.env,
            [(
                OPENCODE_CONFIG.to_owned(),
                r#"{"instructions":["/data/u1.instructions/AGENTS.md"]}"#.to_owned()
            )]
        );
        let own = |_: &str| Some(r#"{"model":"m","instructions":["a.md"]}"#.to_owned());
        let d = deliver(&t, &[], false, &place(), &own).unwrap().unwrap();
        let v: serde_json::Value = serde_json::from_str(&d.env[0].1).unwrap();
        assert_eq!(v["model"], "m");
        assert_eq!(
            v["instructions"],
            serde_json::json!(["a.md", "/data/u1.instructions/AGENTS.md"])
        );
        let bad = |_: &str| Some("not json".to_owned());
        assert!(deliver(&t, &[], false, &place(), &bad).is_err());

        let t = tool(ToolType::Copilot, &[]);
        let own = |_: &str| Some("/mine".to_owned());
        let d = deliver(&t, &[], false, &place(), &own).unwrap().unwrap();
        assert_eq!(d.env[0].1, "/mine,/data/u1.instructions");
        assert!(go(&t, true).is_err(), "another account cannot read it");
    }

    #[test]
    fn a_program_with_no_known_option_takes_them_only_where_its_arguments_say() {
        for kind in [
            ToolType::Custom,
            ToolType::Gemini,
            ToolType::Kimi,
            ToolType::Amp,
        ] {
            let err = check(&tool(kind, &["--x"])).unwrap_err();
            assert!(err.contains(FILE_SLOT), "{err}");
            assert!(go(&tool(kind, &["--x"]), false).is_err());
        }
        let d = go(
            &tool(ToolType::Custom, &["--role={instructions_file}", "-v"]),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(d.args, ["--role=/data/u1.instructions/AGENTS.md", "-v"]);
        assert!(d.needs_file && !d.text_on_line);
        let d = go(&tool(ToolType::Custom, &["--role", "{instructions}"]), true)
            .unwrap()
            .unwrap();
        assert_eq!(d.args, ["--role", TEXT]);
        assert!(!d.needs_file && d.text_on_line);
        // A known CLI follows its arguments too, instead of its own option.
        let d = go(
            &tool(
                ToolType::Claude,
                &["--system-prompt-file", "{instructions_file}"],
            ),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(d.args.len(), 2);
    }

    #[test]
    fn instructions_that_would_be_lost_are_refused() {
        let own = tool(ToolType::Claude, &["--append-system-prompt=x"]);
        assert!(check(&own).unwrap_err().contains("only one of the two"));
        // After `--` it is the prompt, not an option.
        assert!(check(&tool(ToolType::Claude, &["--", "--append-system-prompt"])).is_ok());
        let extra = ["--append-system-prompt".to_owned(), "x".to_owned()];
        let t = tool(ToolType::Claude, &[]);
        assert!(deliver(&t, &extra, false, &place(), &|_| None).is_err());
        assert!(check(&tool(ToolType::Codex, &["-c", "developer_instructions=x"])).is_err());

        let mut long = t.clone();
        long.instructions = "x".repeat(MAX_BYTES);
        assert!(check(&long).is_ok());
        long.instructions.push('x');
        assert!(check(&long).is_err());
        long.instructions = "a\0b".into();
        assert!(check(&long).is_err());
        // None at all: nothing to pass, whatever the program.
        let mut none = tool(ToolType::Custom, &["{instructions}"]);
        none.instructions.clear();
        assert!(check(&none).is_ok());
        assert_eq!(go(&none, false).unwrap(), None);
    }

    #[test]
    fn text_for_a_command_line_is_refused_when_windows_would_not_pass_it_whole() {
        let cmd = Path::new(r"C:\npm\codex.cmd");
        let exe = Path::new(r"C:\bin\codex.exe");
        assert!(text_refusal("a\nb", cmd).unwrap().contains("line break"));
        assert!(text_refusal("100%", cmd).is_some());
        assert!(text_refusal("plain words", cmd).is_none());
        assert!(text_refusal(&"x".repeat(BATCH_LINE + 1), cmd).is_some());
        assert!(text_refusal("a\nb \"100%\"", exe).is_none());
        assert!(text_refusal(&"x".repeat(WINDOWS_LINE + 1), exe).is_some());
    }

    #[test]
    fn stored_text_has_plain_line_breaks_and_blank_text_is_none() {
        assert_eq!(normalize("a\r\nb\n"), "a\nb\n");
        assert_eq!(normalize(" \r\n\t"), "");
    }
}
