//! Running the engine's command lines (create the networks, start the
//! gateway, clean up).

use std::process::{Command, Stdio};

/// Runs one engine command line (without the program name).
pub trait Engine: Send + Sync {
    fn run(&self, args: &[String]) -> Result<String, String>;
}

/// The engine program on this machine.
#[derive(Default)]
pub struct Cli {
    pub program: String,
    /// Variables the engine client gets on top of the app's own: values
    /// passed into a container by name (`-e NAME`) are read from here.
    pub env: Vec<(String, String)>,
}

impl Cli {
    pub fn new(program: &str) -> Cli {
        Cli {
            program: program.to_owned(),
            env: Vec::new(),
        }
    }
}

/// A command for the engine program, without a console window of its own
/// on Windows (the app is a windowed program).
pub fn command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

impl Engine for Cli {
    fn run(&self, args: &[String]) -> Result<String, String> {
        let out = command(&self.program)
            .args(args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{} could not start: {e}", self.program))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        } else {
            Err(format!(
                "{} {} failed: {}",
                self.program,
                args.first().map(String::as_str).unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}

/// Create the networks and start the gateway; on a failure, undo what was
/// done before reporting it.
pub fn start(engine: &dyn Engine, plan: &crate::plan::Plan) -> Result<(), String> {
    engine.run(&plan.create_network)?;
    let rest = plan
        .create_uplink
        .iter()
        .chain(std::iter::once(&plan.start_gateway))
        // The model servers' relays, if the person approved any.
        .chain(plan.start_models.iter());
    for step in rest {
        if let Err(e) = engine.run(step) {
            cleanup(engine, plan);
            return Err(e);
        }
    }
    Ok(())
}

/// Every cleanup step, each tried whatever the others did.
pub fn cleanup(engine: &dyn Engine, plan: &crate::plan::Plan) {
    for step in &plan.cleanup {
        let _ = engine.run(step);
    }
}
