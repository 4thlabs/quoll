//! The values that the loads of one key keep, and their failures, for what follows them.

use std::fmt;

use tokio::sync::watch;

use crate::Error;
use crate::table::Told;

/// The values that the loads of one key keep, from [`Cache::changes`](crate::Cache::changes), and their failures.
///
/// The first [`next`](Changes::next) gives the state as it is: the value kept, or the error of the last load when it
/// failed after it. Then come each value that differs from the one before it, by `PartialEq`, the first failure of a
/// row of failures, and the first success after it, even with the same value.
///
/// While a `Changes` of a key lives, the key is reloaded as a [warm](crate::Policy::warm) one is, at 9/10 of its
/// `fresh`. Once the last one is dropped, it goes back to its policy.
///
/// It gives the latest state: a value or a failure that came and went while nothing waited is not seen.
///
/// ```
/// use quoll_cache::Cache;
///
/// fn follow(containers: &Cache<Vec<String>>) {
///     let mut changes = containers.changes();
///
///     tokio::spawn(async move {
///         while let Some(change) = changes.next().await {
///             match change {
///                 Ok(names) => println!("the containers: {names:?}"),
///                 Err(error) => println!("the containers failed to load: {error}"),
///             }
///         }
///     });
/// }
/// # let _ = follow;
/// ```
pub struct Changes<V> {
    told: watch::Receiver<Told<V>>,
}

impl<V> Changes<V> {
    pub(crate) fn new(mut told: watch::Receiver<Told<V>>) -> Self {
        let known = {
            let now = told.borrow();

            now.kept.is_some() || now.failure.is_some()
        };

        // The first `next` gives the state as it is.
        if known {
            told.mark_changed();
        }

        Self { told }
    }
}

impl<V: Clone> Changes<V> {
    /// The state as it is at the first call, then the next change: a value that differs from the one before it, the
    /// first failure of a row, or the first success after it. `None` once the value is gone: the cache dropped, or
    /// the value invalidated or evicted.
    ///
    /// # Errors
    ///
    /// `Some(Err(error))` with the error of the last load, at the first call when that load failed after the value
    /// kept, and then at the first failure of each row of failures. The value kept stays, and the next success is
    /// told even when its value is equal.
    pub async fn next(&mut self) -> Option<Result<V, Error>> {
        loop {
            self.told.changed().await.ok()?;

            // The `Arc` taken out of the channel's lock, then the user's `Clone` run out of it.
            let told = self.told.borrow_and_update().clone();

            if let Some(failure) = told.failure {
                return Some(Err(failure.error));
            }

            if let Some(kept) = told.kept {
                return Some(Ok(kept.value.clone()));
            }
        }
    }
}

impl<V> fmt::Debug for Changes<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changes").finish_non_exhaustive()
    }
}
