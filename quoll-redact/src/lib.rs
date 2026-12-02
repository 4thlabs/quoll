//! What quoll and quoll-cache show of an error that comes from outside them: its text, each URL written in it with its
//! scheme, its host, its port and its path, never its credentials, its query, where a query scheme sends its key, nor
//! its fragment, and each `Bearer` token as `Bearer [redacted]`. One rule, in one crate, for every log of both.
//!
//! The rule reads the text of the error and of each of its sources, whatever their types: an error boxed by anyhow or
//! eyre, a `#[error(transparent)]` wrapper, an `io::Error::other` or a `String` are read as a reqwest error is. It has
//! no dependency. A secret written outside a URL, other than a `Bearer` token, stays as it is.
//!
//! The crate serves quoll and quoll-cache, which depend on it: its API follows theirs, with no promise of its own.
//! Users depend on quoll or quoll-cache, never on this crate.

mod redacted;
mod shown;
mod text;

pub use redacted::Redacted;
pub use text::stripped_text;
