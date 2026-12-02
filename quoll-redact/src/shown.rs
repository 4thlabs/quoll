//! A copy of the messages of an error and of its sources, each one stripped.

use std::error::Error as StdError;
use std::fmt;

/// The messages of an error and of its sources, copied: the source of each is the next. It keeps the text of each
/// message, not its type.
#[derive(Debug)]
pub(crate) struct Shown {
    message: String,
    source: Option<Box<Shown>>,
}

impl Shown {
    /// The chain of `messages`, the first one shown, each one's source the next.
    pub(crate) fn chain(messages: Vec<String>) -> Option<Self> {
        messages.into_iter().rev().fold(None, |source, message| {
            Some(Self {
                message,
                source: source.map(Box::new),
            })
        })
    }
}

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for Shown {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static))
    }
}
