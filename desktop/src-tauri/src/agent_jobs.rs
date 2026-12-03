//! Which stack jobs an agent may ask the app to run.
//!
//! Building and deploying are stack jobs (`rebuild <component>`, `restart`,
//! `logs`, `test`), each declared to run in a **container** (a snapshot of
//! the worktree loaded read-only, an output volume, no secrets, limited
//! network; see [`crate::stack_jobs`]) or on the **host**. A host job builds agent-written code as the person: build
//! scripts, build targets, Dockerfiles and test runners all run with the
//! person's authority. So:
//!
//! - an agent may ask for a container job of its own project's instance
//!   freely;
//! - whether it may ask for host jobs at all is a setting, "container jobs
//!   only" (the default) or "host jobs with approval". Changing it takes the
//!   person's key, and the stored setting counts only with the person's
//!   signed grant for exactly that value: a hand-edited record widens
//!   nothing;
//! - with "host jobs with approval", each host job needs the person's key
//!   over the job and the hash of its inputs, kept as a signed grant until
//!   the inputs change;
//! - a job of another project's instance is refused whatever it is.
//!
//! The person's own clicks are not asked here.

use person_gate::grant::ActionKind;
use serde::{Deserialize, Serialize};
use stack_core::gate_store::{GateProject, Scope};

use crate::caller::Caller;
use crate::touch_gate::Action;

/// The record the setting is kept in (app-private gate storage).
pub const RECORD: &str = "agent-jobs";
/// What the setting's grant is for.
pub const TARGET: &str = "agent-jobs";
/// How a refusal starts.
pub const REFUSAL_LEAD: &str = "job refused:";

/// Which jobs agents may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JobsPolicy {
    #[default]
    ContainerOnly,
    HostWithApproval,
}

impl JobsPolicy {
    pub fn hash(self) -> String {
        crate::touch_gate::content_hash(&("agent-jobs", self))
    }

    fn words(self) -> &'static str {
        match self {
            JobsPolicy::ContainerOnly => "container jobs only",
            JobsPolicy::HostWithApproval => "host jobs with approval",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    policy: JobsPolicy,
}

/// Whether the person's signed grant covers `(kind, target, hash)`.
pub type Granted<'a> = &'a dyn Fn(ActionKind, &str, &str) -> bool;

/// The setting as stored (an unreadable record reads as the default).
pub fn stored(store: &GateProject) -> JobsPolicy {
    store
        .read::<Stored>(Scope::Project, RECORD)
        .ok()
        .flatten()
        .map(|s| s.policy)
        .unwrap_or_default()
}

/// The setting that counts: the default always; anything wider only with
/// the person's signed grant for exactly that value.
pub fn effective(stored: JobsPolicy, granted: Granted<'_>) -> JobsPolicy {
    match stored {
        JobsPolicy::ContainerOnly => JobsPolicy::ContainerOnly,
        p => {
            if granted(ActionKind::AgentJobs, TARGET, &p.hash()) {
                p
            } else {
                JobsPolicy::ContainerOnly
            }
        }
    }
}

/// Change the setting: the person's key first (`require` raises the
/// gate's request), then the record.
pub fn set(
    store: &GateProject,
    require: &dyn Fn(&Action<'_>) -> Result<(), String>,
    policy: JobsPolicy,
) -> Result<(), String> {
    require(&Action {
        kind: ActionKind::AgentJobs,
        target: TARGET,
        content_hash: &policy.hash(),
        description: &format!("Agents may ask for: {}", policy.words()),
    })?;
    store
        .write(Scope::Project, RECORD, &Stored { policy })
        .map_err(|e| e.to_string())
}

/// Where a job declares it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunsOn {
    Container,
    Host,
}

/// A job someone asked for.
#[derive(Debug, Clone)]
pub struct JobAsk<'a> {
    /// The project whose instance the job belongs to.
    pub project_id: u32,
    pub job: &'a str,
    pub runs_on: RunsOn,
    /// The hash of the job's inputs (the definition and the files it
    /// builds from).
    pub inputs_hash: &'a str,
}

/// What happens to a job someone asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Run,
    /// Waits for the person's key over this target and hash.
    Approve {
        target: String,
        content_hash: String,
        description: String,
    },
    Refused(String),
}

/// What the person's approval of a host job is kept under.
pub fn host_job_target(project_id: u32, job: &str) -> String {
    format!("project {project_id}: {job}")
}

/// Judge `ask` from `caller` under the effective `policy`.
pub fn decide(
    caller: &Caller,
    ask: &JobAsk<'_>,
    policy: JobsPolicy,
    granted: Granted<'_>,
) -> Verdict {
    let Some(grant) = caller.grant() else {
        return Verdict::Run;
    };
    if grant.project_id != Some(ask.project_id) {
        return Verdict::Refused(format!(
            "{REFUSAL_LEAD} an agent asks only for jobs of its own project's instance"
        ));
    }
    match (ask.runs_on, policy) {
        (RunsOn::Container, _) => Verdict::Run,
        (RunsOn::Host, JobsPolicy::ContainerOnly) => Verdict::Refused(format!(
            "{REFUSAL_LEAD} agents may ask for container jobs only (Settings > Agents); \
             `{}` runs on the host",
            ask.job
        )),
        (RunsOn::Host, JobsPolicy::HostWithApproval) => {
            let target = host_job_target(ask.project_id, ask.job);
            if granted(ActionKind::HostJob, &target, ask.inputs_hash) {
                Verdict::Run
            } else {
                Verdict::Approve {
                    description: format!(
                        "An agent asks to run `{}` on this computer, building what it changed",
                        ask.job
                    ),
                    target,
                    content_hash: ask.inputs_hash.to_owned(),
                }
            }
        }
    }
}

/// Settings ▸ Agents: the setting as stored and whether it counts.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDto {
    pub policy: JobsPolicy,
    pub effective: JobsPolicy,
}

fn app_store() -> Result<GateProject, String> {
    stack_core::gate_store::GateStore::installed()
        .map(|s| s.app())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn agent_jobs_policy() -> Result<PolicyDto, String> {
    let store = app_store()?;
    let policy = stored(&store);
    Ok(PolicyDto {
        policy,
        effective: effective(policy, &crate::touch_gate::granted),
    })
}

#[tauri::command]
pub fn set_agent_jobs_policy(
    window: tauri::Window,
    policy: JobsPolicy,
) -> Result<PolicyDto, String> {
    crate::sources::main_window_only(&window)?;
    let store = app_store()?;
    set(&store, &crate::touch_gate::require, policy)?;
    agent_jobs_policy()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caller::AgentGrant;

    fn agent(project: u32) -> Caller {
        Caller::Agent(AgentGrant {
            process_id: 7,
            project_id: Some(project),
            parent_process_id: None,
            tool: Some(1),
            created_ms: 0,
            boundary: Default::default(),
        })
    }

    fn ask(runs_on: RunsOn, project_id: u32) -> JobAsk<'static> {
        JobAsk {
            project_id,
            job: "rebuild web",
            runs_on,
            inputs_hash: "h1",
        }
    }

    #[test]
    fn a_host_job_from_an_agent_is_refused_without_the_setting() {
        let none = |_: ActionKind, _: &str, _: &str| false;
        let v = decide(
            &agent(1),
            &ask(RunsOn::Host, 1),
            JobsPolicy::ContainerOnly,
            &none,
        );
        assert!(
            matches!(v, Verdict::Refused(ref w) if w.contains("container jobs only")),
            "{v:?}"
        );
        // Negative controls: a container job runs; the person's own host
        // job runs.
        assert_eq!(
            decide(
                &agent(1),
                &ask(RunsOn::Container, 1),
                JobsPolicy::ContainerOnly,
                &none
            ),
            Verdict::Run
        );
        assert_eq!(
            decide(
                &Caller::Person,
                &ask(RunsOn::Host, 1),
                JobsPolicy::ContainerOnly,
                &none
            ),
            Verdict::Run
        );
    }

    #[test]
    fn with_the_setting_a_host_job_waits_for_the_key_over_its_inputs() {
        let none = |_: ActionKind, _: &str, _: &str| false;
        let v = decide(
            &agent(1),
            &ask(RunsOn::Host, 1),
            JobsPolicy::HostWithApproval,
            &none,
        );
        let Verdict::Approve {
            target,
            content_hash,
            ..
        } = v
        else {
            panic!("{v:?}")
        };
        assert_eq!(target, "project 1: rebuild web");
        assert_eq!(content_hash, "h1");
        // Approved for these inputs: runs; the inputs change: asks again.
        let approved = |k: ActionKind, t: &str, h: &str| {
            k == ActionKind::HostJob && t == "project 1: rebuild web" && h == "h1"
        };
        assert_eq!(
            decide(
                &agent(1),
                &ask(RunsOn::Host, 1),
                JobsPolicy::HostWithApproval,
                &approved
            ),
            Verdict::Run
        );
        let mut changed = ask(RunsOn::Host, 1);
        changed.inputs_hash = "h2";
        assert!(matches!(
            decide(&agent(1), &changed, JobsPolicy::HostWithApproval, &approved),
            Verdict::Approve { .. }
        ));
    }

    #[test]
    fn a_job_outside_the_agents_own_project_is_refused() {
        let all = |_: ActionKind, _: &str, _: &str| true;
        for runs_on in [RunsOn::Container, RunsOn::Host] {
            let v = decide(
                &agent(1),
                &ask(runs_on, 2),
                JobsPolicy::HostWithApproval,
                &all,
            );
            assert!(
                matches!(v, Verdict::Refused(ref w) if w.contains("own project")),
                "{v:?}"
            );
        }
    }

    #[test]
    fn a_stored_wider_setting_counts_only_with_the_persons_grant() {
        let none = |_: ActionKind, _: &str, _: &str| false;
        assert_eq!(
            effective(JobsPolicy::HostWithApproval, &none),
            JobsPolicy::ContainerOnly
        );
        let wrong = |k: ActionKind, t: &str, h: &str| {
            k == ActionKind::AgentJobs && t == TARGET && h == JobsPolicy::ContainerOnly.hash()
        };
        assert_eq!(
            effective(JobsPolicy::HostWithApproval, &wrong),
            JobsPolicy::ContainerOnly
        );
        let right = |k: ActionKind, t: &str, h: &str| {
            k == ActionKind::AgentJobs && t == TARGET && h == JobsPolicy::HostWithApproval.hash()
        };
        assert_eq!(
            effective(JobsPolicy::HostWithApproval, &right),
            JobsPolicy::HostWithApproval
        );
        assert_eq!(
            effective(JobsPolicy::ContainerOnly, &none),
            JobsPolicy::ContainerOnly
        );
    }
}
