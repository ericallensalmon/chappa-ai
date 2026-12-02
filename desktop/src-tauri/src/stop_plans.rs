//! How long each kind of clean stop gives a program to stop on its own.
//!
//! Three kinds, each with its own setting (Settings ▸ Terminal ▸ Stopping
//! programs): a command's Stop, a stack job's pane, and the run a restart
//! (a file change, an auto-restart) replaces. A command can name its own
//! period in `chappa.yml` (`stop_grace`), and a job runner can name one for
//! the job it hands the app; either replaces the setting for that program.
//! 0 stops at once, with no Ctrl+C. Force stop always skips what is left.
//!
//! Every value is clamped to [`STOP_GRACE_S_RANGE`] here, whatever it came
//! from: the stored settings, a hand-edited store, or a source's answer.

use std::time::Duration;

use project_model::settings::{Settings, STOP_GRACE_S_RANGE};
use term_core::stop::Plan;

/// `seconds` as a grace period, never longer than the allowed maximum.
pub fn grace(seconds: u32) -> Duration {
    Duration::from_secs(u64::from(seconds.min(STOP_GRACE_S_RANGE.1)))
}

/// A command's Stop: interrupt, then (on Unix) terminate and hang up at a
/// third and two thirds of the period, and kill at its end.
pub fn command_stop(settings: &Settings, own: Option<u32>) -> Plan {
    Plan::graceful(grace(own.unwrap_or(settings.command_stop_grace_s)))
}

/// The run a restart replaces: Ctrl+C, then the kill at the end of the
/// period. A command's own `stop_grace` counts here too: it is the same
/// program cleaning up the same way.
pub fn restart(settings: &Settings, own: Option<u32>) -> Plan {
    Plan::interrupt_then_kill(grace(own.unwrap_or(settings.restart_stop_grace_s)))
}

/// A job's pane: Ctrl+C, which a job runner takes as its own cancel (it
/// stops the running step with everything that step started), then the
/// kill at the end of the period. No terminate in between: it would end the
/// runner half-way through that cancel.
pub fn job(settings: &Settings, own: Option<u32>) -> Plan {
    Plan::interrupt_then_kill(grace(own.unwrap_or(settings.job_stop_grace_s)))
}

/// Longest a start waits for a stop of the same command to end: the longest
/// grace period, the kill and its settling, with room to spare.
pub const STOP_WAIT: Duration = Duration::from_secs(STOP_GRACE_S_RANGE.1 as u64 + 15);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_takes_its_setting_unless_the_program_names_its_own() {
        let settings = Settings::default();
        assert_eq!(
            command_stop(&settings, None).kill_after,
            Duration::from_secs(3)
        );
        assert_eq!(job(&settings, None).kill_after, Duration::from_secs(10));
        assert_eq!(restart(&settings, None).kill_after, Duration::from_secs(1));
        assert_eq!(
            command_stop(&settings, Some(7)).kill_after,
            Duration::from_secs(7)
        );
        assert_eq!(job(&settings, Some(0)).kill_after, Duration::ZERO);
        assert_eq!(
            restart(&settings, Some(5)).kill_after,
            Duration::from_secs(5)
        );
        // A job's pane and a restart get no signal between Ctrl+C and the kill.
        assert!(job(&settings, None).steps.is_empty());
        assert!(restart(&settings, None).steps.is_empty());
    }

    #[test]
    fn a_value_past_the_maximum_is_held_to_it() {
        let settings = Settings {
            command_stop_grace_s: 3_600,
            ..Settings::default()
        };
        assert_eq!(
            command_stop(&settings, None).kill_after,
            Duration::from_secs(60)
        );
        assert_eq!(
            job(&settings, Some(u32::MAX)).kill_after,
            Duration::from_secs(60)
        );
        assert!(STOP_WAIT > grace(u32::MAX) + Duration::from_secs(5));
    }
}
