//! With no reqwest, no error holds a URL to strip: each one shows as it is.

use std::error::Error as StdError;

use crate::Shown;

/// Strips nothing: with no reqwest, no error holds a URL.
pub fn strip_urls(_: &mut (dyn StdError + Send + Sync + 'static)) {}

/// `None`: with no reqwest, `error` shows as it is.
#[must_use]
pub fn shown(_: &(dyn StdError + 'static)) -> Option<Shown> {
    None
}
