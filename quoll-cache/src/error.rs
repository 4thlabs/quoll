//! Why a cached value could not be read.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

/// Why a load gave no value: the loader's own error, a panic, its load dropped before its end, with its runtime, its
/// cache, or its key evicted while it waited for a runtime, or no Tokio runtime to start it in. Every reader of a load
/// gets a clone of its error. A read that found no runtime started no load, and gets an error of its own.
///
/// It shows as the loader's error, keeps its [`source`](StdError::source), and gives it back by
/// [`downcast_ref`](Error::downcast_ref).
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
    Failed(Box<dyn StdError + Send + Sync>),
    Panicked,
    /// The load was dropped before it ended: with its runtime, its cache, or its key evicted while it waited.
    Dropped,
    /// A read had to start a load where no Tokio runtime runs.
    NoRuntime,
}

impl Error {
    pub(crate) fn failed(error: Box<dyn StdError + Send + Sync>) -> Self {
        Self {
            inner: Arc::new(Inner::Failed(error)),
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

    pub(crate) fn no_runtime() -> Self {
        Self {
            inner: Arc::new(Inner::NoRuntime),
        }
    }

    /// The loader's error, when it is a `T`.
    #[must_use]
    pub fn downcast_ref<T: StdError + 'static>(&self) -> Option<&T> {
        match &*self.inner {
            Inner::Failed(error) => error.downcast_ref(),
            Inner::Panicked | Inner::Dropped | Inner::NoRuntime => None,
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
            Inner::Failed(error) => error.fmt(f),
            Inner::Panicked => f.write_str("the load of a cached value panicked"),
            Inner::Dropped => f.write_str("the load of a cached value was dropped before it ended"),
            Inner::NoRuntime => {
                f.write_str("a cached value must load within a Tokio runtime, and none runs here")
            }
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.inner {
            Inner::Failed(error) => error.fmt(f),
            Inner::Panicked => f.write_str("Panicked"),
            Inner::Dropped => f.write_str("Dropped"),
            Inner::NoRuntime => f.write_str("NoRuntime"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match &*self.inner {
            Inner::Failed(error) => error.source(),
            Inner::Panicked | Inner::Dropped | Inner::NoRuntime => None,
        }
    }
}
