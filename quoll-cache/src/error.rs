//! Why a cached value could not be read.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

/// Why a load gave no value: the loader's own error, or a panic. Every reader of that load gets a clone of it.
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

    /// The loader's error, when it is a `T`.
    pub fn downcast_ref<T: StdError + 'static>(&self) -> Option<&T> {
        match &*self.inner {
            Inner::Failed(error) => error.downcast_ref(),
            Inner::Panicked => None,
        }
    }

    /// Whether the load panicked. The value kept before it stays, and the next read loads again.
    pub fn is_panic(&self) -> bool {
        matches!(*self.inner, Inner::Panicked)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.inner {
            Inner::Failed(error) => error.fmt(f),
            Inner::Panicked => f.write_str("the load of a cached value panicked"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.inner {
            Inner::Failed(error) => error.fmt(f),
            Inner::Panicked => f.write_str("Panicked"),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match &*self.inner {
            Inner::Failed(error) => error.source(),
            Inner::Panicked => None,
        }
    }
}
