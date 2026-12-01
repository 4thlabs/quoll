//! The worker of a key: the one task that acts on its entry, while it has something to do.
//!
//! A key has at most one worker. It runs the loads one after the other, the load asked for first, then the end of a
//! window, then a warm reload. Between them it sleeps until the next deadline, and it exits when the key has nothing
//! left to do. There is no other task. An idle key costs none, and a warm key one that sleeps.
//!
//! The table decides each step, under the lock. The loader and the expiry are the user's code, and run out of it,
//! where a panic is caught. So do the tells to what follows the changes, whose comparison is the user's code too, and
//! the `Drop` of a value replaced, where a panic is caught as well.
//! As the loads of a key run in turn, a key's values are kept and told in the order its loads start.
//!
//! A worker's future owns one [`Guard`]. Dropped before its end, with its runtime, the guard clears the worker's
//! record and its load. The key's next call then starts a new worker. The guard never spawns.

use std::hash::Hash;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Weak};

use futures_util::FutureExt;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::Error;
use crate::family::Inner;
use crate::table::{Ends, Finished, Kept, Step};

/// A worker to spawn once the lock is released. A runtime that is gone drops its future at once, in the caller's
/// thread, and its guard takes the lock.
#[must_use = "a worker runs once it is spawned"]
pub(crate) struct Spawn<K, V> {
    handle: Handle,
    inner: Weak<Inner<K, V>>,
    key: K,
    id: u64,
    wake: Arc<Notify>,
}

/// What clears a worker's record when its future is dropped before its end, whatever the reason.
struct Guard<K, V>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    inner: Weak<Inner<K, V>>,
    key: K,
    id: u64,
}

impl<K, V> Spawn<K, V>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub(crate) fn new(
        handle: Handle,
        inner: &Arc<Inner<K, V>>,
        key: K,
        id: u64,
        wake: Arc<Notify>,
    ) -> Self {
        Self {
            handle,
            inner: Arc::downgrade(inner),
            key,
            id,
            wake,
        }
    }

    /// Spawns the worker. Its task holds no `Arc` of the cache while it sleeps or loads: the cache dropped ends it.
    pub(crate) fn spawn(self) {
        let guard = Guard {
            inner: self.inner,
            key: self.key,
            id: self.id,
        };

        drop(self.handle.spawn(work(guard, self.wake)));
    }
}

async fn work<K, V>(guard: Guard<K, V>, wake: Arc<Notify>)
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    loop {
        let Some(inner) = guard.inner.upgrade() else {
            return;
        };
        let step = inner.lock().step(&guard.key, guard.id);

        match step {
            Step::Exit => return,
            Step::Sleep(until) => {
                drop(inner);
                // Woken early by a change that is due sooner, or by its entry dropped.
                let _ = tokio::time::timeout_at(until, wake.notified()).await;
            }
            Step::Load { id, ends } => {
                drop(inner);
                load(&guard, id, ends).await;
            }
        }
    }
}

/// One load: the loader awaited and the policy chosen, a panic of either caught, then the value kept, given to the
/// readers, and told.
async fn load<K, V>(guard: &Guard<K, V>, id: u64, ends: Ends<V>)
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    let Some(inner) = guard.inner.upgrade() else {
        return;
    };
    let (loader, chooser) = (Arc::clone(&inner.loader), Arc::clone(&inner.chooser));

    drop(inner);

    let key = &guard.key;
    let attempt = AssertUnwindSafe(async {
        let value = loader(key.clone()).await?;
        let policy = chooser(key, &value);

        Ok((value, policy))
    });
    let loaded = attempt
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err(Error::panicked()));
    let now = Instant::now();
    let outcome = loaded.map(|(value, policy)| Arc::new(Kept::new(id, value, now, policy)));
    let kept = outcome.as_ref().ok().cloned();
    let finished = match guard.inner.upgrade() {
        Some(inner) => inner.lock().finish(key, id, kept.clone(), now),
        None => Finished {
            tell: None,
            replaced: None,
        },
    };

    dropped(finished.replaced);

    if let Err(error) = &outcome
        && ends.receiver_count() == 0
    {
        // No reader waits for it: a stale reload, a warm one, a window's, or a refresh nobody awaits.
        tracing::warn!(%error, "a cached value failed to load, and no reader waited for it");
    }

    // The readers have their answer before the user's `PartialEq` runs for what follows the changes.
    ends.send_replace(Some(outcome));

    let (Some(tell), Some(kept)) = (finished.tell, kept) else {
        return;
    };

    let mut before = None;

    tell.told.send_if_modified(|told| match told {
        // A later load told its value first: this one is older.
        Some(last) if last.id > kept.id => false,
        Some(last) if !differ(tell.same, &last.value, &kept.value) => false,
        _ => {
            before = told.replace(kept);
            true
        }
    });
    dropped(before);
}

/// Drops `value`, out of every lock. The user's `Drop` of a value may panic: it is caught, so that the key keeps its
/// worker.
fn dropped<V>(value: Option<Arc<Kept<V>>>) {
    if panic::catch_unwind(AssertUnwindSafe(|| drop(value))).is_err() {
        tracing::warn!("the drop of a cached value panicked");
    }
}

/// Whether `before` and `after` differ, by the user's `PartialEq`. A panic in it is caught, and counts as a change.
fn differ<V>(same: fn(&V, &V) -> bool, before: &V, after: &V) -> bool {
    panic::catch_unwind(AssertUnwindSafe(|| !same(before, after))).unwrap_or_else(|_| {
        tracing::warn!("the comparison of two cached values panicked");
        true
    })
}

impl<K, V> Drop for Guard<K, V>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        // Taken out of the lock first, so that its awaiters are told out of it.
        let next = inner.lock().forget(&self.key, self.id);

        drop(next);
    }
}
