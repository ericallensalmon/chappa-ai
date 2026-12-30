//! YAML for every file the app and the runner read or write: `chappa.yml`,
//! the stack document, data-safety rules, the broker section, compose base
//! files and lockfiles.
//!
//! Every parse goes through here, so the strictness and the resource limits
//! are decided once:
//!
//! - **Scalars resolve by the YAML 1.2 core schema.** `yes`/`no`/`on`/`off`
//!   are strings, never booleans; `0755`, `1_000` and `0X1F` stay strings in
//!   an untyped value; a plain `null`, `~` or empty value read into a string
//!   field is that text. A typed field still takes its type from the field
//!   (`port: 8080` reads into a string field as `"8080"`).
//! - **Duplicate keys are refused**, also in maps the model keeps as a
//!   passthrough, so a file cannot say two things and have the reader pick
//!   one silently.
//! - **Application tags (`!thing`) are refused** in the app's own files:
//!   nothing reads them, and a write-back would drop them. Third-party
//!   formats (compose files, lockfiles) may carry them; there the tag is
//!   ignored and the value read as written.
//! - **Merge keys (`<<:`)** are applied in compose files, the way the engine
//!   applies them, and are an ordinary key everywhere else.
//! - **Untrusted input is bounded**: nesting depth, alias expansion, the
//!   number of nodes and documents and the total scalar bytes all have caps
//!   ([`Limits`]), so a small file cannot expand into a large one.
//!
//! [`Value`] is the untyped tree: the passthrough of keys a model does not
//! know, and the documents read by hand. Maps keep their order.

mod value;

pub use value::{Mapping, Number, Value};

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fmt;

/// A YAML read or write error, as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl Error {
    fn new(m: impl fmt::Display) -> Self {
        Error(m.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl serde::de::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Error::new(msg)
    }
}

impl serde::ser::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Error::new(msg)
    }
}

/// The resource caps every parse runs under. Public so the tests (and a
/// reader of an error) can name them.
pub struct Limits;

impl Limits {
    /// Deepest nesting of sequences and maps a document may have. Reading
    /// recurses once per level, and a debug build spends tens of KiB of
    /// stack on each: the cap keeps the deepest accepted document well
    /// inside a worker thread's stack. Real files nest a handful of levels.
    pub const MAX_DEPTH: usize = 32;
    /// Events replayed by alias expansion, over the whole document: what
    /// stops a few lines of nested aliases from expanding exponentially.
    pub const MAX_ALIAS_REPLAY: usize = 100_000;
    /// Alias uses in one document.
    pub const MAX_ALIASES: usize = 10_000;
    /// Parser events (and nodes) in one of the app's own files or a
    /// compose file. A file under the 1 MiB caps stays well inside it.
    pub const MAX_EVENTS: usize = 1_000_000;
    /// Parser events (and nodes) in a lockfile, which may be up to 16 MiB.
    pub const MAX_LOCKFILE_EVENTS: usize = 32_000_000;
    /// Total bytes of scalar text in one document.
    pub const MAX_SCALAR_BYTES: usize = 64 * 1024 * 1024;
    /// `<<:` merge entries applied in one compose file.
    pub const MAX_MERGE_KEYS: usize = 10_000;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Profile {
    /// The app's own files.
    Own,
    /// A compose file: merge keys apply, application tags are ignored.
    Compose,
    /// A lockfile: larger, application tags are ignored.
    Lockfile,
}

fn options(profile: Profile) -> serde_saphyr::Options {
    let mut o = serde_saphyr::Options::default();
    o.strict_booleans = true;
    o.null_as_string = true;
    o.leading_zero_numbers_as_strings = true;
    o.allow_numeric_underscores = false;
    o.lowercase_radix_prefixes_only = true;
    o.legacy_octal_numbers = false;
    o.non_finite_float_policy = serde_saphyr::NonFiniteFloatPolicy::PassThrough;
    o.duplicate_keys = serde_saphyr::DuplicateKeyPolicy::Error;
    o.with_snippet = false;
    o.reject_unsupported_tags = profile == Profile::Own;
    o.merge_keys = if profile == Profile::Compose {
        serde_saphyr::MergeKeyPolicy::Merge
    } else {
        serde_saphyr::MergeKeyPolicy::AsOrdinary
    };
    o.alias_limits.max_total_replayed_events = Limits::MAX_ALIAS_REPLAY;
    let mut b = serde_saphyr::Budget::default();
    b.max_depth = Limits::MAX_DEPTH;
    b.max_aliases = Limits::MAX_ALIASES;
    b.max_total_scalar_bytes = Limits::MAX_SCALAR_BYTES;
    b.max_merge_keys = Limits::MAX_MERGE_KEYS;
    let events = if profile == Profile::Lockfile {
        Limits::MAX_LOCKFILE_EVENTS
    } else {
        Limits::MAX_EVENTS
    };
    b.max_events = events;
    b.max_nodes = events;
    o.budget = Some(b);
    o
}

fn parse<T: DeserializeOwned>(text: &str, profile: Profile) -> Result<T, Error> {
    serde_saphyr::from_str_with_options(text, options(profile)).map_err(Error::new)
}

/// Parse one of the app's own files (or a part of one) into `T`.
pub fn from_str<T: DeserializeOwned>(text: &str) -> Result<T, Error> {
    parse(text, Profile::Own)
}

/// Parse a compose file into `T`: `<<:` merge keys are applied, as the
/// engine applies them, and application tags (`!reset`, `!override`) are
/// ignored.
pub fn from_compose_str<T: DeserializeOwned>(text: &str) -> Result<T, Error> {
    parse(text, Profile::Compose)
}

/// Parse a lockfile into `T`, under the larger node cap a lockfile needs.
pub fn from_lockfile_str<T: DeserializeOwned>(text: &str) -> Result<T, Error> {
    parse(text, Profile::Lockfile)
}

/// Read a `T` out of an untyped value. Like the parse, but types are not
/// guessed from text: a number does not read into a string field.
pub fn from_value<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde::Deserialize::deserialize(value)
}

/// Write `value` as a YAML document. Long lines are never folded, so a
/// written command reads back as the same text.
pub fn to_string<T: Serialize>(value: &T) -> Result<String, Error> {
    let mut o = serde_saphyr::SerializerOptions::default();
    o.folded_wrap_chars = usize::MAX;
    serde_saphyr::to_string_with_options(value, o).map_err(Error::new)
}

#[cfg(test)]
mod tests;
