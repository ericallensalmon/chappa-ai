//! Contained agents.
//!
//! A contained agent tool runs its CLI in a rootless Linux container, one
//! per spawn. What the container gets is decided here, in one place:
//!
//! - **files**: the agent's own worktree, read-write, and nothing else of
//!   the person's: no home folder, no app config or data, no other project,
//!   no cloud CLI config, never a container-engine socket ([`plan`]);
//! - **the app**: the control surface and the credential broker through
//!   per-agent Unix sockets in the container, which answer only the agent's
//!   own scoped token (the app serves them);
//! - **the network**: an internal network with no route out. A gateway
//!   container on it is the only peer: it forwards the stack instance's
//!   published ports (a list the app keeps current) and an egress proxy
//!   that reaches only the model API and package registries. Every
//!   connection it takes goes to the app's side ([`host`]), which decides.
//!   A model server on the person's own network that the person approved
//!   for the tool is one exact `host:port`, reached only by its name
//!   inside ([`models`]);
//! - **outside services**: same-name stand-ins for the broker's declared
//!   CLI programs, an HTTP stand-in per service and a git credential
//!   helper, all asking the broker with the agent's token ([`standins`]).
//!
//! Stack jobs run here too ([`job`], [`jobrun`], [`tarball`]): a
//! component's build, run or test job in a container of its own, from a
//! snapshot loaded read-only into a fresh volume, under its caps and
//! network, with its reports and artifacts read back as plain files. A
//! `registries` job reaches package registries through a gateway like an
//! agent's, and its private feeds through the app ([`feeds`]).
//!
//! On a Linux host the app's sockets are mounted in. Where podman runs its
//! containers in a machine VM (Windows), the gateway reaches the app over
//! one TCP link per agent and serves the agent's sockets itself
//! ([`host`], [`machine`]).

pub mod engine;
pub mod feeds;
pub mod host;
pub mod job;
pub mod jobrun;
pub mod machine;
pub mod models;
pub mod pipe;
pub mod plan;
pub mod standins;
pub mod tarball;

#[cfg(unix)]
pub mod gateway;
