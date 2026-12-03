//! Running the engine's command lines (create the network, start the
//! gateway, clean up).

use std::process::{Command, Stdio};

/// Runs one engine command line (without the program name).
pub trait Engine: Send + Sync {
    fn run(&self, args: &[String]) -> Result<String, String>;
}

/// The engine program on this machine.
pub struct Cli {
    pub program: String,
}

impl Engine for Cli {
    fn run(&self, args: &[String]) -> Result<String, String> {
        let out = Command::new(&self.program)
            .args(args)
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

/// Create the network and start the gateway; on a failure, undo what was
/// done before reporting it.
pub fn start(engine: &dyn Engine, plan: &crate::plan::Plan) -> Result<(), String> {
    engine.run(&plan.create_network)?;
    if let Err(e) = engine.run(&plan.start_gateway) {
        cleanup(engine, plan);
        return Err(e);
    }
    Ok(())
}

/// Every cleanup step, each tried whatever the others did.
pub fn cleanup(engine: &dyn Engine, plan: &crate::plan::Plan) {
    for step in &plan.cleanup {
        let _ = engine.run(step);
    }
}
