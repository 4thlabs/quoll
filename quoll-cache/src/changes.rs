//! The values that the loads of one key keep, for what follows them.

use std::fmt;

use tokio::sync::watch;

/// The values that the loads of one key keep, from [`Cache::changes`](crate::Cache::changes): each one that differs
/// from the one before it, by `PartialEq`.
///
/// It gives the latest value: one that came and went while nothing waited is not seen.
///
/// ```
/// use quoll_cache::Cache;
///
/// fn follow(containers: &Cache<Vec<String>>) {
///     let mut changes = containers.changes();
///
///     tokio::spawn(async move {
///         while let Some(names) = changes.next().await {
///             println!("the containers changed: {names:?}");
///         }
///     });
/// }
/// # let _ = follow;
/// ```
pub struct Changes<V> {
    told: watch::Receiver<Option<V>>,
}

impl<V> Changes<V> {
    pub(crate) fn new(told: watch::Receiver<Option<V>>) -> Self {
        Self { told }
    }
}

impl<V: Clone> Changes<V> {
    /// The next value that differs from the one before it, or `None` once the value is gone: the cache dropped, or
    /// the value invalidated or evicted.
    pub async fn next(&mut self) -> Option<V> {
        loop {
            self.told.changed().await.ok()?;

            if let Some(value) = self.told.borrow_and_update().clone() {
                return Some(value);
            }
        }
    }
}

impl<V> fmt::Debug for Changes<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changes").finish_non_exhaustive()
    }
}
