//! Why a cached value could not be read.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use quoll_redact::Redacted;

/// Why a load gave no value: the loader's own error, a panic, or its load dropped before its end, with its runtime, its
/// cache, or its key evicted while it waited for a runtime. Every reader of that load gets a clone of it.
///
/// It shows as the loader's error, keeps its [`source`](StdError::source), and gives it back by
/// [`downcast_ref`](Error::downcast_ref).
///
/// Each URL written in the loader's error or in its sources shows without its credentials, its query, where a query
/// scheme sends its key, and its fragment, whatever the error's type, and a `Bearer` token as `Bearer [redacted]`: in
/// its text, its sources, its `Debug`, the `WARN` of a failure no reader waits for, and quoll's log of a 502. The
/// error then shows a copy of the messages, which keeps their text but not their types.
/// [`downcast_ref`](Error::downcast_ref) gives the loader's error as it was, its text not stripped: a reqwest error's
/// `url()` keeps its query. A load that wants that query in its logs logs it itself, before it returns the error.
///
/// ```
/// use quoll_cache::Cache;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let config: Cache<String> = Cache::builder()
///     .build(|(), _| async { Err::<String, _>(std::io::Error::other("no config file")) });
/// let error = config.get().await.unwrap_err();
///
/// assert_eq!(error.to_string(), "no config file");
/// assert!(error.downcast_ref::<std::io::Error>().is_some());
/// assert!(!error.is_panic());
/// # }
/// ```
#[derive(Clone)]
pub struct Error {
    inner: Arc<Inner>,
}

enum Inner {
    /// The loader's error, with a stripped copy of its messages.
    Failed(Redacted),
    Panicked,
    /// The load was dropped before it ended: with its runtime, its cache, or its key evicted while it waited.
    Dropped,
}

impl Error {
    /// The loader's error, its text stripped as it is made: every reader and every log of it shares one copy.
    pub(crate) fn failed(error: Box<dyn StdError + Send + Sync>) -> Self {
        Self {
            inner: Arc::new(Inner::Failed(Redacted::new(error))),
        }
    }

    pub(crate) fn panicked() -> Self {
        Self {
            inner: Arc::new(Inner::Panicked),
        }
    }

    pub(crate) fn dropped() -> Self {
        Self {
            inner: Arc::new(Inner::Dropped),
        }
    }

    /// The loader's error, when it is a `T`, as the loader gave it: its text is not stripped.
    #[must_use]
    pub fn downcast_ref<T: StdError + 'static>(&self) -> Option<&T> {
        match &*self.inner {
            Inner::Failed(error) => error.get_ref().downcast_ref(),
            Inner::Panicked | Inner::Dropped => None,
        }
    }

    /// Whether the load panicked. The value kept before it stays, and the next read loads again.
    #[must_use]
    pub fn is_panic(&self) -> bool {
        matches!(*self.inner, Inner::Panicked)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.inner {
            Inner::Failed(error) => fmt::Display::fmt(error, f),
            Inner::Panicked => f.write_str("the load of a cached value panicked"),
            Inner::Dropped => f.write_str("the load of a cached value was dropped before it ended"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.inner {
            Inner::Failed(error) => fmt::Debug::fmt(error, f),
            Inner::Panicked => f.write_str("Panicked"),
            Inner::Dropped => f.write_str("Dropped"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match &*self.inner {
            Inner::Failed(error) => error.source(),
            Inner::Panicked | Inner::Dropped => None,
        }
    }
}
