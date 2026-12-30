//! Pull requests, read-only: a page with the pull request's facts, its
//! files and diffs, its review threads and its checks, for GitHub (and
//! Enterprise Server) and Azure DevOps.
//!
//! - [`hosts`]: the forge hosts the person signs in to, pull request
//!   addresses.
//! - [`secret`]: sign-in tokens (a command-line login or a personal access
//!   token in the OS keychain), kept in this process only.
//! - [`client`]: requests to a forge's API, to its configured host only.
//! - [`github`], [`ado`]: the adapters behind [`forge::Forge`].
//! - [`cache`]: diffs from git objects fetched into an app-owned bare
//!   repository, with nothing from the pull request ever run.
//! - [`session`]: an open pull request, as the window's commands answer it.

pub mod ado;
pub mod cache;
pub mod client;
pub mod forge;
pub mod github;
pub mod hosts;
pub mod model;
pub mod secret;
pub mod session;
