//! What quoll and quoll-cache show of the URL of a reqwest error: its scheme, its host, its port and its path, never
//! its credentials, its query, where a query scheme sends its key, nor its fragment. One rule, in one crate, for every
//! log of both.
//!
//! The crate serves quoll and quoll-cache, which depend on it: its API follows theirs, with no promise of its own.
//! Users depend on quoll or quoll-cache, never on this crate.
//!
//! Without a feature, it strips nothing and has no dependency: an error shows as it is. `reqwest` reaches the errors
//! of reqwest, and `reqwest-middleware` those of a middleware chain too.

mod shown;
#[cfg(not(feature = "reqwest"))]
mod untouched;
#[cfg(feature = "reqwest")]
mod urls;

pub use shown::Shown;
#[cfg(not(feature = "reqwest"))]
pub use untouched::{shown, strip_urls};
#[cfg(feature = "reqwest")]
pub use urls::{redacted, shown, strip_url, strip_urls};
