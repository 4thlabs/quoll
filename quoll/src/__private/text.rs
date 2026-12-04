//! One value as one piece of text, the way a path parameter, a header and each value of a joined list are, written by
//! the client and read by the server: every integer, a float, a `bool`, a `char`, a string or a unit variant.

mod read;

#[cfg(any(feature = "server", feature = "client"))]
pub(crate) mod write;

pub(crate) use read::{TextError, from_text};
