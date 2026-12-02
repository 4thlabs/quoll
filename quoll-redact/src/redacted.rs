//! A foreign error as quoll and quoll-cache keep it: the one door through which an error of the app or of a client
//! enters their types, so that every reader and every log of it shows its text stripped.

use std::error::Error as StdError;
use std::fmt;

use crate::shown::Shown;
use crate::text::{shown, stripped_text};

/// An error kept by quoll or quoll-cache. Its message and its sources show each URL written in them without its
/// credentials, its query and its fragment, and each `Bearer` token replaced, and so does its `Debug`. The error
/// itself stays, as it was given, for a downcast.
pub struct Redacted {
    error: Box<dyn StdError + Send + Sync>,
    /// The messages of the error and of its sources, stripped: `None` when there was nothing to take out of them, and
    /// the error shows as it is.
    shown: Option<Shown>,
}

impl Redacted {
    /// Reads the messages of `error` and of each of its sources, and keeps a stripped copy of them when one held a URL
    /// or a token to take out.
    #[must_use]
    pub fn new(error: Box<dyn StdError + Send + Sync>) -> Self {
        let shown = shown(&*error);

        Self { error, shown }
    }

    /// The error as it was given, for a downcast to the caller's own type. Its text is not stripped: a reqwest error's
    /// `url()` keeps its query.
    #[must_use]
    pub fn get_ref(&self) -> &(dyn StdError + Send + Sync + 'static) {
        &*self.error
    }

    /// What every reader and every log sees: the copy when something was stripped from it, the error itself otherwise,
    /// whose sources a caller still downcasts.
    #[must_use]
    pub fn as_error(&self) -> &(dyn StdError + 'static) {
        match &self.shown {
            Some(shown) => shown,
            None => &*self.error,
        }
    }
}

impl fmt::Display for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_error(), f)
    }
}

impl fmt::Debug for Redacted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&stripped_text(&format!("{:?}", self.error)))
    }
}

impl StdError for Redacted {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.as_error().source()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An error of the app's, whose message holds a URL with its key, over a cause.
    #[derive(Debug)]
    struct Unreachable(std::io::Error);

    impl fmt::Display for Unreachable {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("GET https://sky.example/today?city=paris&key=s3cret failed")
        }
    }

    impl StdError for Unreachable {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            Some(&self.0)
        }
    }

    fn messages(error: &(dyn StdError + 'static)) -> Vec<String> {
        std::iter::successors(Some(error), |&level| level.source())
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn its_message_its_sources_and_its_debug_show_the_copy() {
        let cause = std::io::Error::other("refused by https://ana:pw@relay.example/in?token=t0k");
        let redacted = Redacted::new(Box::new(Unreachable(cause)));

        assert_eq!(
            messages(&redacted),
            [
                "GET https://sky.example/today failed",
                "refused by https://relay.example/in"
            ]
        );

        let debug = format!("{redacted:?}");

        assert!(debug.contains("Unreachable"), "{debug}");
        assert!(!debug.contains("t0k") && !debug.contains("pw@"), "{debug}");
    }

    #[test]
    fn a_downcast_gives_the_error_as_it_was_given() {
        let redacted = Redacted::new(Box::new(Unreachable(std::io::Error::other("refused"))));
        let given = redacted
            .get_ref()
            .downcast_ref::<Unreachable>()
            .expect("the app's type");

        assert!(given.to_string().contains("key=s3cret"));
    }

    #[test]
    fn an_error_with_nothing_to_strip_is_its_own_copy() {
        let redacted = Redacted::new(Box::new(std::io::Error::other("connection refused")));

        assert_eq!(redacted.to_string(), "connection refused");
        assert!(redacted.shown.is_none());
        assert!(redacted.source().is_none());
    }
}
