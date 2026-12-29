//! Approvals, signed by a registered key over their own hash.
//!
//! Every gated action is approved as a [`Grant`]: what (the action kind),
//! on what (the target), exactly which content (its hash), for how long.
//! The authenticator signs the grant's hash, so the assertion is bound to
//! that one approval: replayed for anything else it does not verify. A
//! decision the app keeps (a trusted project, an acknowledged finding, a
//! tool's argument list) is kept as the signed grant itself, re-verified on
//! every use; there is no plain allow flag to hand-write, and a grant with
//! an edited target or hash no longer matches its signature.

use serde::{Deserialize, Serialize};

use crate::authenticator::Assertion;
use crate::state::VerifiedState;
use crate::verify::Asserted;
use crate::{tagged_hash, GateError};

/// What a grant allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionKind {
    /// Trust a project's definitions (its chappa.yml, stacks, scan config).
    TrustProject,
    /// Trust a source's manifest.
    TrustSource,
    /// Acknowledge secret-scan findings.
    AckSecretScan,
    /// Acknowledge a data-safety finding.
    AckDataSafety,
    /// Remove data volumes, restore a saved state over data.
    DestructiveStack,
    /// Let agents pass a tool more arguments than before.
    ToolArgs,
    /// Change this gate: keys, settings, off.
    ChangeGate,
    /// A workflow move only a person may make: leaving a state only a
    /// person may leave, entering one a person must approve, approving or
    /// sending back a waiting move.
    PersonMove,
    /// One call through the credential broker that a rule says waits for
    /// the person.
    BrokerCall,
    /// Let the credential broker allow more than the project's policy: an
    /// "always allow" override, a service of the person's own, asking about
    /// calls the policy does not name.
    BrokerLoosen,
    /// Let agents ask for stack jobs that run on the host (building
    /// agent-written code as the person), each with the person's approval.
    AgentJobs,
    /// One host job an agent asked for, over the hash of its inputs.
    HostJob,
    /// Let stack jobs read these host folders (read-only).
    JobMounts,
    /// Let stack jobs on the registries network reach these hosts.
    JobRegistries,
    /// Let one contained agent tool reach these model servers on the
    /// person's network (each an exact address and port).
    ModelEndpoints,
    /// Add, replace or remove a credential the credential broker holds
    /// (a GitHub App's private key).
    BrokerCredential,
    /// Commit an agent's worktree and push it, as the person, over the
    /// hash of exactly the reviewed change, message, branch and remote.
    PushReview,
    /// One run of a custom stack action an agent asked for (one whose
    /// definition lets agents ask), over exactly that call.
    AgentStackAction,
    /// Trust what agents started in a folder run on their own: the hooks,
    /// servers, tasks and rules its agent and editor settings hold, and the
    /// files those name.
    TrustAgentFiles,
    /// Let a kind of agent file change through without asking (an
    /// exception to the agent files trust). Turning one off needs nothing.
    AgentFilesSettings,
    /// Send changes to this model endpoint for an advisory review (its
    /// address and model): the diffs the person is asked about leave the
    /// computer for it.
    ReviewerEndpoint,
    /// Ask the change reviewer to look for something other than the shipped
    /// policy, over exactly the person's text: a weaker policy flags less.
    ReviewerPolicy,
    /// Save the agent tools an agent proposed, over exactly the page the
    /// person read.
    AgentToolProposal,
    /// Open a source's plain http links to one exact host and port on the
    /// person's own network: whoever is on that network can read or change
    /// what is shown.
    LanLinks,
    /// Let one credential broker service send its token over plain http to
    /// one exact host and port on the person's own network: whoever is on
    /// that network can read the token and change the replies.
    BrokerPlainHttp,
    /// Register the app's MCP server with an agent CLI the person starts
    /// outside the app, over exactly the commands that do it: its sessions
    /// then act as the person.
    McpRegistration,
    /// Let an automation start automation runs, over exactly its
    /// definition, the agent tools its roles resolve to and the commands it
    /// runs: any change asks again.
    AutomationActivate,
    /// Let an automation post without asking, over exactly its publishing
    /// configuration, forge, repository pattern, branch prefix and the
    /// write operations it may use.
    AutomationAutoPost,
    /// Register a delegate (another runner that automation steps can be
    /// handed to), over exactly its commands and status mapping.
    DelegateRegister,
}

impl ActionKind {
    pub const ALL: [ActionKind; 29] = [
        ActionKind::TrustProject,
        ActionKind::TrustSource,
        ActionKind::AckSecretScan,
        ActionKind::AckDataSafety,
        ActionKind::DestructiveStack,
        ActionKind::ToolArgs,
        ActionKind::ChangeGate,
        ActionKind::PersonMove,
        ActionKind::BrokerCall,
        ActionKind::BrokerLoosen,
        ActionKind::AgentJobs,
        ActionKind::HostJob,
        ActionKind::JobMounts,
        ActionKind::JobRegistries,
        ActionKind::ModelEndpoints,
        ActionKind::BrokerCredential,
        ActionKind::PushReview,
        ActionKind::AgentStackAction,
        ActionKind::TrustAgentFiles,
        ActionKind::AgentFilesSettings,
        ActionKind::ReviewerEndpoint,
        ActionKind::ReviewerPolicy,
        ActionKind::AgentToolProposal,
        ActionKind::LanLinks,
        ActionKind::BrokerPlainHttp,
        ActionKind::McpRegistration,
        ActionKind::AutomationActivate,
        ActionKind::AutomationAutoPost,
        ActionKind::DelegateRegister,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ActionKind::TrustProject => "trust-project",
            ActionKind::TrustSource => "trust-source",
            ActionKind::AckSecretScan => "ack-secret-scan",
            ActionKind::AckDataSafety => "ack-data-safety",
            ActionKind::DestructiveStack => "destructive-stack",
            ActionKind::ToolArgs => "tool-args",
            ActionKind::ChangeGate => "change-gate",
            ActionKind::PersonMove => "person-move",
            ActionKind::BrokerCall => "broker-call",
            ActionKind::BrokerLoosen => "broker-loosen",
            ActionKind::AgentJobs => "agent-jobs",
            ActionKind::HostJob => "host-job",
            ActionKind::JobMounts => "job-mounts",
            ActionKind::JobRegistries => "job-registries",
            ActionKind::ModelEndpoints => "model-endpoints",
            ActionKind::BrokerCredential => "broker-credential",
            ActionKind::PushReview => "push-review",
            ActionKind::AgentStackAction => "agent-stack-action",
            ActionKind::TrustAgentFiles => "trust-agent-files",
            ActionKind::AgentFilesSettings => "agent-files-settings",
            ActionKind::ReviewerEndpoint => "reviewer-endpoint",
            ActionKind::ReviewerPolicy => "reviewer-policy",
            ActionKind::AgentToolProposal => "agent-tool-proposal",
            ActionKind::LanLinks => "lan-links",
            ActionKind::BrokerPlainHttp => "broker-plain-http",
            ActionKind::McpRegistration => "mcp-registration",
            ActionKind::AutomationActivate => "automation-activate",
            ActionKind::AutomationAutoPost => "automation-auto-post",
            ActionKind::DelegateRegister => "delegate-register",
        }
    }

    /// Whether approving this weakens a protection: it lets agents or jobs
    /// reach further than before (more outside services, more tool
    /// arguments, host jobs, host folders, registries, model servers), sends
    /// the person's changes somewhere new (a reviewer endpoint), replaces
    /// what the change reviewer looks for (its policy), opens unencrypted
    /// links to a server on the person's network, sends a service's token
    /// unencrypted to one, lets an automation run, post on its own or hand
    /// steps to a delegate, or changes the gate itself (keys, settings, off). These need the key's
    /// PIN or fingerprint as well as a touch. Everything else is an
    /// everyday approval of one thing the person is looking at (trusting
    /// content they reviewed, acknowledging a finding, one call, one job,
    /// one move, one destructive stack action, one reviewed push of an
    /// agent's work), which a touch approves.
    ///
    /// An exhaustive match, so a new kind cannot be added without deciding.
    pub fn is_security_change(self) -> bool {
        match self {
            ActionKind::TrustProject
            | ActionKind::TrustSource
            | ActionKind::AckSecretScan
            | ActionKind::AckDataSafety
            | ActionKind::DestructiveStack
            | ActionKind::PersonMove
            | ActionKind::BrokerCall
            | ActionKind::HostJob
            | ActionKind::PushReview
            | ActionKind::AgentStackAction
            | ActionKind::TrustAgentFiles => false,
            ActionKind::ToolArgs
            | ActionKind::ChangeGate
            | ActionKind::BrokerLoosen
            | ActionKind::AgentJobs
            | ActionKind::JobMounts
            | ActionKind::JobRegistries
            | ActionKind::ModelEndpoints
            | ActionKind::BrokerCredential
            | ActionKind::AgentFilesSettings
            | ActionKind::ReviewerEndpoint
            | ActionKind::ReviewerPolicy
            | ActionKind::AgentToolProposal
            | ActionKind::LanLinks
            | ActionKind::BrokerPlainHttp
            | ActionKind::McpRegistration
            | ActionKind::AutomationActivate
            | ActionKind::AutomationAutoPost
            | ActionKind::DelegateRegister => true,
        }
    }

    /// What the person is asked to approve, in words.
    pub fn verb(self) -> &'static str {
        match self {
            ActionKind::TrustProject => "Trust this project's definitions",
            ActionKind::TrustSource => "Trust this source",
            ActionKind::AckSecretScan => "Acknowledge these secret-scan findings",
            ActionKind::AckDataSafety => "Acknowledge this data-safety finding",
            ActionKind::DestructiveStack => "Run a destructive stack action",
            ActionKind::ToolArgs => "Let agents pass this tool more arguments",
            ActionKind::ChangeGate => "Change the security key gate",
            ActionKind::PersonMove => "Make a workflow move only a person may make",
            ActionKind::BrokerCall => "Approve a call to an outside service",
            ActionKind::BrokerLoosen => "Let agents reach more outside services without asking",
            ActionKind::AgentJobs => "Change which stack jobs agents may ask for",
            ActionKind::HostJob => "Run a job an agent asked for on this computer",
            ActionKind::JobMounts => "Change which host folders stack jobs may read",
            ActionKind::JobRegistries => "Change which package registries stack jobs may reach",
            ActionKind::ModelEndpoints => {
                "Let this agent tool reach a model server on your network"
            }
            ActionKind::BrokerCredential => "Change a credential the credential broker holds",
            ActionKind::PushReview => "Commit and push an agent's work as you",
            ActionKind::AgentStackAction => "Run a stack action an agent asked for",
            ActionKind::TrustAgentFiles => "Trust what agents started in this folder run",
            ActionKind::AgentFilesSettings => {
                "Let a kind of agent file change start agents without asking"
            }
            ActionKind::ReviewerEndpoint => "Send changes for review to this model endpoint",
            ActionKind::ReviewerPolicy => "Use your own policy for the change reviewer",
            ActionKind::AgentToolProposal => "Save these proposed agent tools",
            ActionKind::LanLinks => "Open unencrypted links to a server on your network",
            ActionKind::BrokerPlainHttp => {
                "Send a service's token unencrypted to a server on your network"
            }
            ActionKind::McpRegistration => "Let sessions outside the app act as you in it",
            ActionKind::AutomationActivate => "Let this automation start automation runs",
            ActionKind::AutomationAutoPost => "Let this automation post without asking you",
            ActionKind::DelegateRegister => "Register this delegate and the commands it runs",
        }
    }
}

/// One approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Grant {
    pub kind: ActionKind,
    /// What it applies to (a project's folder, a source's key, a tool).
    pub target: String,
    /// Exactly which content (a trust hash, a finding's line hash, an
    /// argument list's hash, a plan's fingerprint).
    pub content_hash: String,
    /// `once` for an action that runs now; `kept` for a decision the app
    /// keeps.
    pub scope: String,
    /// Seconds since the epoch after which it no longer counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry: Option<u64>,
    pub created: u64,
    /// Random, so two approvals of the same thing are two challenges.
    pub nonce: String,
}

pub const SCOPE_ONCE: &str = "once";
pub const SCOPE_KEPT: &str = "kept";

impl Grant {
    pub fn new(
        kind: ActionKind,
        target: &str,
        content_hash: &str,
        scope: &str,
        expiry: Option<u64>,
    ) -> Result<Grant, GateError> {
        Ok(Grant {
            kind,
            target: target.to_owned(),
            content_hash: content_hash.to_owned(),
            scope: scope.to_owned(),
            expiry,
            created: crate::now_secs(),
            nonce: crate::hex(&crate::random_bytes()?),
        })
    }

    /// The challenge an authenticator signs to approve this grant.
    pub fn challenge(&self) -> [u8; 32] {
        let json = serde_json::to_vec(self).expect("a grant serializes");
        tagged_hash("grant", &[&json])
    }

    /// Whether it is the approval for exactly this.
    pub fn covers(&self, kind: ActionKind, target: &str, content_hash: &str) -> bool {
        self.kind == kind && self.target == target && self.content_hash == content_hash
    }
}

/// A grant and the assertion over its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct SignedGrant {
    pub grant: Grant,
    pub assertion: Assertion,
}

/// Verify a signed grant against the gate's current keys: signed by a key
/// still registered (and of an accepted kind), over this grant's own hash,
/// not expired at `now`, with user verification when its kind or the
/// gate's PIN setting asks for it ([`VerifiedState::verification_for`]).
pub fn verify_grant(
    state: &VerifiedState,
    sg: &SignedGrant,
    now: u64,
) -> Result<Asserted, GateError> {
    if sg.grant.expiry.is_some_and(|e| now > e) {
        return Err(GateError::refused("the approval has expired"));
    }
    state.verify_assertion(
        &sg.assertion,
        &sg.grant.challenge(),
        0,
        state.verification_for(sg.grant.kind),
    )
}
