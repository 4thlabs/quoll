//! The values that the reads of one key are served, and their failures, for what follows them.
//!
//! The table tells each follower the key's state, under its lock, as it changes (see [`crate::table::Told`]). Each
//! follower decides on its side what that state tells it, from what it gave last: the user's `PartialEq` and `Clone`
//! run there, in the follower's task, out of every lock. The value served expires on its own while the key fails: the
//! follower wakes for it, in its own task, and the table knows nothing of it.

use std::fmt;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;

use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::Error;
use crate::table::{Kept, Told};

/// The values that the reads of one key are served, from [`Cache::changes`](crate::Cache::changes), and their
/// failures.
///
/// A follower is told what a read gets. The first [`next`](Changes::next) gives the value a read is served, or the
/// error of the last load when a read would get it: the key fails with no value, or with a value that expired. Then
/// come each value served that differs from the one before it, by `PartialEq`, the failure once no value is served,
/// and the first value after it, even an equal one. A failure while a value is served is no change: the cache logs
/// it at `WARN`. A failing key's value that expires is told as the failure, at its expiry.
///
/// A `Changes` is a standing demand for its key's value. While one lives, the key is reloaded as a
/// [warm](crate::Policy::warm) one is, at 9/10 of its `fresh`, and a value fresh for no time only while it is failing.
/// A key with no value loads at once when none of its loads has ended, else 100 ms or more after its last load, and
/// after a failure at the end of its wait, from the policy that the [`Expiry`](crate::Expiry) gives with no value. A
/// followed key is never evicted, and an invalidated one reloads 100 ms or more after its last load. Once the last
/// `Changes` is dropped, the key goes back to its policy. Each [`next`](Changes::next) is a call of the key: a
/// `Changes` made where no Tokio runtime runs, or left on a runtime that stopped, starts the key's loads at its next
/// `next`, even one that waits.
///
/// It gives the latest state, as rule F of
/// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model) says: a value or a failure that came
/// and went while nothing waited is not seen. Each `Changes` compares, in its own task, the value it is told with the
/// one it gave last: one `PartialEq` per follower and per change. It ends once its cache is dropped.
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
///                 Err(error) => println!("no containers to serve: {error}"),
///             }
///         }
///     });
/// }
/// # let _ = follow;
/// ```
pub struct Changes<V> {
    /// Dropped before `key`, as fields drop in their order: the key's drop then counts the followers left.
    told: watch::Receiver<Told<V>>,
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
            told,
            key,
            seen: Seen::Nothing,
            same,
        }
    }
}

impl<V: Clone> Changes<V> {
    /// What a read gets, as it is at the first call, then at its next change: the value a read is served, which
    /// differs from the one before it or comes after a failure, or the failure once no value is served. `None` once
    /// the cache is dropped.
    ///
    /// # Errors
    ///
    /// `Some(Err(error))` with the error of the last load, when a read would get it: the key fails with no value, or
    /// with a value that expired. It comes once per row of failures, and at the expiry of the value while the key
    /// fails. A failure while a value is served gives nothing.
    pub async fn next(&mut self) -> Option<Result<V, Error>> {
        loop {
            // Its cache dropped: the key's entry, which held what this follower is told, is gone.
            if self.told.has_changed().is_err() {
                return None;
            }

            // A call of the key at each pass: a follower made where no runtime ran, or whose key's runtime stopped
            // while it waited, gives the key a worker here.
            self.key.call();

            // The `Arc`s taken out of the channel's lock, then the user's `PartialEq` and `Clone` run out of it.
            let Told { kept, failure } = self.told.borrow_and_update().clone();
            let failing = failure.is_some();
            // The value kept, unless it expired while the key fails: a read then gets the failure.
            let served = kept.filter(|kept| !failing || kept.usable(Instant::now()));
            // Off a runtime there is no timer to wake at the expiry, which the next pass then tells.
            let expires = served
                .as_ref()
                .filter(|_| failing && Handle::try_current().is_ok())
                .and_then(|kept| kept.usable_until());

            if let Some(told) = self.tell(served, failure) {
                return Some(told);
            }

            // The next change, or the expiry of a failing key's value, which no change of the table tells.
            match expires {
                Some(expires) => {
                    if let Ok(changed) = tokio::time::timeout_at(expires, self.told.changed()).await
                    {
                        changed.ok()?;
                    }
                }
                None => self.told.changed().await.ok()?,
            }
        }
    }

    /// What the value served, or the failure with none, tells this follower, from what it gave last: nothing when it
    /// gave that already.
    fn tell(
        &mut self,
        served: Option<Arc<Kept<V>>>,
        failure: Option<Error>,
    ) -> Option<Result<V, Error>> {
        // No value served and no failure: a read waits for a load, and the follower for its end.
        let Some(served) = served else {
            let error = failure?;

            if matches!(self.seen, Seen::Failure) {
                return None;
            }

            self.seen = Seen::Failure;
            return Some(Err(error));
        };
        let told = match &self.seen {
            Seen::Value(last) => {
                !Arc::ptr_eq(last, &served) && differ(self.same, &last.value, &served.value)
            }
            // The first state, or the first value served after a failure, even an equal one.
            Seen::Nothing | Seen::Failure => true,
        };
        let value = told.then(|| served.value.clone());

        self.seen = Seen::Value(served);
        value.map(Ok)
    }
}

/// Whether `before` and `after` differ, by the user's `PartialEq`. A panic in it is caught, and counts as a change.
fn differ<V>(same: fn(&V, &V) -> bool, before: &V, after: &V) -> bool {
    panic::catch_unwind(AssertUnwindSafe(|| !same(before, after))).unwrap_or_else(|_| {
        tracing::warn!("the comparison of two cached values panicked");
        true
    })
}

impl<V> fmt::Debug for Changes<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changes").finish_non_exhaustive()
    }
}
