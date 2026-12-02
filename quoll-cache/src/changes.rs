//! The values that the loads of one key keep, and their failures, for what follows them.
//!
//! The table tells each follower the key's state, under its lock, as it changes (see [`crate::table::Told`]). Each
//! follower decides on its side what that state tells it, from what it gave last: the user's `PartialEq` and `Clone`
//! run there, in the follower's task, out of every lock.

use std::fmt;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;

use tokio::sync::watch;

use crate::Error;
use crate::table::{Kept, Told};
use crate::worker::{discard, dropped};

/// The values that the loads of one key keep, from [`Cache::changes`](crate::Cache::changes), and their failures.
///
/// The first [`next`](Changes::next) gives the state as it is: the value kept, or the error of the last load when it
/// failed after it. Then come each value that differs from the one before it, by `PartialEq`, the first failure of a
/// row of failures, and the first success after it, even with the same value.
///
/// While a `Changes` of a key lives, the key is reloaded as a [warm](crate::Policy::warm) one is, at 9/10 of its
/// `fresh`. Once the last one is dropped, it goes back to its policy. Each [`next`](Changes::next) is a call of the
/// key: a `Changes` made where no Tokio runtime runs, or left on a runtime that stopped, starts the key's reloads at
/// its next `next`, even one that waits. While it follows a key, a value usable for no time is kept for it, and a read
/// still waits for a load.
///
/// It gives the latest state: a value or a failure that came and went while nothing waited is not seen. Each `Changes`
/// compares, in its own task, the value it is told with the one it gave last: one `PartialEq` per follower and per
/// change. A followed key is evicted as any other, and its `Changes` then ends.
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
    /// Dropped first, in [`Drop`], where the user's `Drop` of the last value it holds is caught: the key's drop then
    /// counts the followers left. `None` only as it drops.
    told: Option<watch::Receiver<Told<V>>>,
    key: Box<dyn Followed>,
    /// What this follower gave last.
    seen: Seen<V>,
    same: fn(&V, &V) -> bool,
}

/// The key a [`Changes`] follows, as the follower reaches it: a call of the key, and its drop, which tells the table
/// that the key has one follower less.
pub(crate) trait Followed: Send + Sync {
    /// A call of the key: its worker starts when it has work and none, as at the key's next call.
    fn call(&self);
}

/// What a follower gave last.
enum Seen<V> {
    Nothing,
    Value(Arc<Kept<V>>),
    Failure,
}

impl<V> Changes<V> {
    pub(crate) fn new(
        told: watch::Receiver<Told<V>>,
        key: Box<dyn Followed>,
        same: fn(&V, &V) -> bool,
    ) -> Self {
        Self {
            told: Some(told),
            key,
            seen: Seen::Nothing,
            same,
        }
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
            let told = self
                .told
                .as_mut()
                .expect("the receiver, until the follower drops");

            // The value invalidated, evicted, or its cache dropped: the last state is no longer the key's, and a new
            // entry of the key is not this follower's to call.
            if told.has_changed().is_err() {
                return None;
            }

            // A call of the key at each pass: a follower made where no runtime ran, or whose key's runtime stopped
            // while it waited, gives the key a worker here.
            self.key.call();

            let told = self
                .told
                .as_mut()
                .expect("the receiver, until the follower drops");

            // The `Arc`s taken out of the channel's lock, then the user's `PartialEq` and `Clone` run out of it.
            let state = told.borrow_and_update().clone();

            if let Some(told) = self.tell(state) {
                return Some(told);
            }

            let told = self
                .told
                .as_mut()
                .expect("the receiver, until the follower drops");

            told.changed().await.ok()?;
        }
    }

    /// What `state` tells this follower, from what it gave last: nothing when it gave that state already.
    fn tell(&mut self, mut state: Told<V>) -> Option<Result<V, Error>> {
        let (kept, failure) = (state.kept.take(), state.failure.take());

        if let Some(error) = failure {
            if matches!(self.seen, Seen::Failure) {
                // Once a load replaced them, these clones may be the last: each `Drop` of the user's caught on its own,
                // as two panics at once would abort.
                dropped(kept);
                dropped(error);
                return None;
            }

            dropped(mem::replace(&mut self.seen, Seen::Failure));
            dropped(kept);
            return Some(Err(error));
        }

        let kept = kept?;
        let told = match &self.seen {
            Seen::Value(last) => {
                !Arc::ptr_eq(last, &kept) && differ(self.same, &last.value, &kept.value)
            }
            // The first state, or the first success after a failure, even with the same value.
            Seen::Nothing | Seen::Failure => true,
        };
        let value = told.then(|| kept.value.clone());

        // The value it replaces may be the last of its `Arc`s: the user's `Drop`, caught.
        dropped(mem::replace(&mut self.seen, Seen::Value(kept)));
        value.map(Ok)
    }
}

/// Whether `before` and `after` differ, by the user's `PartialEq`. A panic in it is caught, and counts as a change.
fn differ<V>(same: fn(&V, &V) -> bool, before: &V, after: &V) -> bool {
    panic::catch_unwind(AssertUnwindSafe(|| !same(before, after))).unwrap_or_else(|payload| {
        discard(payload);
        tracing::warn!("the comparison of two cached values panicked");
        true
    })
}

impl<V> Drop for Changes<V> {
    fn drop(&mut self) {
        // The value it gave last, and the state the channel holds once its entry is gone, may hold the last of their
        // `Arc`s: each `Drop` of the user's caught on its own.
        dropped(self.told.take());
        dropped(mem::replace(&mut self.seen, Seen::Nothing));
    }
}

impl<V> fmt::Debug for Changes<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changes").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tokio::time::Instant;

    use super::*;
    use crate::Policy;

    /// A key that does nothing when it is called.
    struct Nowhere;

    impl Followed for Nowhere {
        fn call(&self) {}
    }

    /// Panics as it is dropped, once `breaks` is set.
    #[derive(Debug, Clone)]
    struct Fragile(Arc<AtomicBool>);

    impl Drop for Fragile {
        fn drop(&mut self) {
            assert!(!self.0.swap(false, Ordering::SeqCst), "the Drop panicked");
        }
    }

    impl fmt::Display for Fragile {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("fragile")
        }
    }

    impl std::error::Error for Fragile {}

    #[test]
    fn a_failure_told_already_drops_the_last_clones_of_the_state_with_their_panic_caught() {
        let (value, error) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let (_sender, receiver) = watch::channel(Told {
            kept: None,
            failure: None,
        });
        let mut changes = Changes::new(receiver, Box::new(Nowhere), |_: &Fragile, _| true);

        changes.seen = Seen::Failure;
        // The only clones of the state: a load replaced it in the channel meanwhile.
        let state = Told {
            kept: Some(Arc::new(Kept::new(
                Fragile(Arc::clone(&value)),
                Instant::now(),
                Policy::fresh(Duration::from_secs(60)),
            ))),
            failure: Some(Error::failed(Box::new(Fragile(Arc::clone(&error))))),
        };

        value.store(true, Ordering::SeqCst);
        error.store(true, Ordering::SeqCst);
        assert!(changes.tell(state).is_none(), "told already");
        assert!(!value.load(Ordering::SeqCst), "the value dropped");
        assert!(!error.load(Ordering::SeqCst), "the error dropped");
    }
}
