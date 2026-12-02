//! Why a cached value could not be read.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use quoll_redact::Shown;

/// Why a load gave no value: the loader's own error, a panic, or its load dropped before its end, with its runtime, its
/// cache, or its key evicted while it waited for a runtime. Every reader of that load gets a clone of it.
///
/// It shows as the loader's error, keeps its [`source`](StdError::source), and gives it back by
/// [`downcast_ref`](Error::downcast_ref).
///
/// With the feature `reqwest`, or quoll's `client`, the URL of each reqwest error in it shows without its
/// credentials, its query, where a query scheme sends its key, and its fragment: in its text, its sources, the `WARN`
/// of a failure no reader waits for, and quoll's log of a 502. A reqwest error given by the loader, alone or as the
/// error of a reqwest-middleware chain, is stripped in place, and [`downcast_ref`](Error::downcast_ref) gives it so.
/// One among the sources of an error type of the app's own is behind `&`: the error then shows a copy of the
/// messages, and its sources are that copy's.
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
    /// The loader's error, and what it shows when a URL among its sources was stripped from a copy of its messages.
    Failed(Box<dyn StdError + Send + Sync>, Option<Shown>),
    Panicked,
    /// The load was dropped before it ended: with its runtime, its cache, or its key evicted while it waited.
    Dropped,
}

impl Error {
    /// The loader's error, its URLs stripped as it is made: every reader and every log of it shares one stripped
    /// error.
    pub(crate) fn failed(mut error: Box<dyn StdError + Send + Sync>) -> Self {
        quoll_redact::strip_urls(&mut *error);

        let shown = quoll_redact::shown(&*error);

        Self {
            inner: Arc::new(Inner::Failed(error, shown)),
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

    /// The loader's error, when it is a `T`.
    #[must_use]
    pub fn downcast_ref<T: StdError + 'static>(&self) -> Option<&T> {
        match &*self.inner {
            Inner::Failed(error, _) => error.downcast_ref(),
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
            Inner::Failed(_, Some(shown)) => fmt::Display::fmt(shown, f),
            Inner::Failed(error, None) => fmt::Display::fmt(error, f),
            Inner::Panicked => f.write_str("the load of a cached value panicked"),
            Inner::Dropped => f.write_str("the load of a cached value was dropped before it ended"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.inner {
            Inner::Failed(_, Some(shown)) => fmt::Debug::fmt(shown, f),
            Inner::Failed(error, None) => fmt::Debug::fmt(error, f),
            Inner::Panicked => f.write_str("Panicked"),
            Inner::Dropped => f.write_str("Dropped"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match &*self.inner {
            Inner::Failed(_, Some(shown)) => shown.source(),
            Inner::Failed(error, None) => error.source(),
            Inner::Panicked | Inner::Dropped => None,
        }
    }
}
