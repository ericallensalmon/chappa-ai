//! Contained agents.
//!
//! A contained agent tool runs its CLI in a rootless Linux container, one
//! per spawn. What the container gets is decided here, in one place:
//!
//! - **files**: the agent's own worktree, read-write, and nothing else of
//!   the person's: no home folder, no app config or data, no other project,
//!   no cloud CLI config, never a container-engine socket ([`plan`]);
//! - **the app**: the control surface and the credential broker through
//!   per-agent Unix sockets mounted read-only into the container, which
//!   answer only the agent's own scoped token (the app serves them);
//! - **the network**: an internal network with no route out. A gateway
//!   container on it is the only peer: it forwards the stack instance's
//!   published ports (a list the app keeps current) and an egress proxy
//!   that reaches only the model API and package registries. The gateway
//!   itself has no network either: every connection it makes goes through
//!   one Unix socket to the app's side ([`host`]), which decides;
//! - **outside services**: same-name stand-ins for the broker's declared
//!   CLI programs, an HTTP stand-in per service and a git credential
//!   helper, all asking the broker with the agent's token ([`standins`]).

pub mod engine;
pub mod plan;
pub mod standins;

#[cfg(unix)]
pub mod gateway;
#[cfg(unix)]
pub mod host;
#[cfg(unix)]
pub mod pipe;
