//! The credential broker.
//!
//! Agents and scripts reach outside services (a devops service, an issue
//! tracker, a git forge, a metrics service, or any service a person
//! declares) only through an allowlist the team and each person control,
//! and the credentials never enter the agent's world: tokens stay in the
//! OS keychain and go only to the service's declared host; CLI logins stay
//! in the broker's own profile folders.
//!
//! - [`pattern`], [`call`], [`policy`]: what a rule matches and how a
//!   project file declares services and rules.
//! - [`builtin`]: the locked denials (credential-printing calls).
//! - [`decide`]: which layer decides and how a call reads.
//! - [`catalog`]: the app's descriptions and the starter baseline.
//! - [`http`], [`cli`], [`secrets`]: the transports and the keychain.
//! - [`audit`]: the audit log.
//! - [`engine`]: the broker itself: calls, the waiting list, the person's
//!   layer.
//! - [`githubapp`]: a GitHub App as a service's credential (installation
//!   tokens minted per call).
//! - [`feed`]: package feeds for stack jobs, streamed through the app with
//!   the service's token added on the app's side.
//! - [`source_link`]: a source's calls to the services it declares, sent
//!   through the app with the service's token added on the app's side.

pub mod audit;
pub mod builtin;
pub mod call;
pub mod catalog;
pub mod cli;
pub mod decide;
pub mod engine;
pub mod feed;
pub mod githubapp;
pub mod http;
pub mod pattern;
pub mod policy;
pub mod secrets;
pub mod source_link;
