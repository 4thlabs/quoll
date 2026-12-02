//! The worker of a key: the one task that acts on its entry, while it has something to do.
//!
//! A key has at most one worker. It runs the loads one after the other, the load asked for first, then the end of a
//! window, then a warm reload. Between them it sleeps until the next deadline, and it exits when the key has nothing
//! left to do. There is no other task. An idle key costs none, and a warm or followed key one that sleeps.
//!
//! The table decides each step, under the lock. The user's code runs out of it, and a panic in it is caught: the
//! key's `Clone`, the loader and the expiry in one `catch_unwind`, and what comes after a load in another, the
//! `Display` of its error, the `PartialEq` of what follows the changes and the `Drop` of the values. The worker finds
//! its entry by the key's stored hash and as the same `Arc`, with no `Hash` or `Eq` of the user's. It then goes on to
//! the key's next load. As the loads of a key run in turn, a key's values are kept and told in the order its loads start.
//!
//! A worker runs on the runtime it was spawned on until it exits. Its future owns one [`Guard`]. Dropped before its
//! end, whatever the cause (its runtime stops, before or after it started, or a panic of the crate's own), the guard
//! clears the worker's record, and ends the running load and the load asked for. The key keeps its value, and its
//! next call starts a new worker. The guard never spawns.

use std::any::Any;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Weak};

use futures_util::FutureExt;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::Error;
use crate::family::Inner;
use crate::table::{Ends, Failure, Finished, Kept, Outcome, Step, Tell};

/// A worker to spawn once the lock is released. It owns its guard from the moment its record is written: dropped
/// unspawned, by a panic before the lock is released, it clears the record. A runtime that is gone drops its future
/// at once, in the caller's thread, and its guard takes the lock.
#[must_use = "a worker runs once it is spawned"]
pub(crate) struct Spawn<K, V> {
    handle: Handle,
    guard: Guard<K, V>,
    wake: Arc<Notify>,
}

/// What clears a worker's record when the worker is dropped before its end, spawned or not, whatever the reason.
struct Guard<K, V> {
    inner: Weak<Inner<K, V>>,
    /// The key as its entry stores it, found again by its stored hash and as the same `Arc`, with no user code. Taken
    /// as the guard drops, where its `Drop`, the user's, is caught.
    key: Option<Arc<K>>,
    hash: u64,
    id: u64,
    /// Whether the worker ran to its end: then there is nothing to clear.
    ended: bool,
}

impl<K, V> Spawn<K, V> {
    pub(crate) fn new(
        handle: Handle,
        inner: &Arc<Inner<K, V>>,
        key: Arc<K>,
        hash: u64,
        id: u64,
        wake: Arc<Notify>,
    ) -> Self {
        let guard = Guard {
            inner: Arc::downgrade(inner),
            key: Some(key),
            hash,
            id,
            ended: false,
        };

        Self {
            handle,
            guard,
            wake,
        }
    }

    /// Spawns the worker. Its task holds no `Arc` of the cache while it sleeps or loads: the cache dropped ends it.
    pub(crate) fn spawn(self)
    where
        K: Clone + Send + Sync + 'static,
        V: Clone + Send + Sync + 'static,
    {
        let Self {
            handle,
            guard,
            wake,
        } = self;

        // A runtime that stops drops the worker at once, here: its guard ends the key's loads.
        drop(handle.spawn(work(guard, wake)));
    }
}

async fn work<K, V>(mut guard: Guard<K, V>, wake: Arc<Notify>)
where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    steps(&guard, &wake).await;
    guard.ended = true;
}

/// The steps of a worker, until its key has nothing left to do, is no longer its own, or its cache is dropped.
async fn steps<K, V>(guard: &Guard<K, V>, wake: &Notify)
where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    loop {
        let Some(inner) = guard.inner.upgrade() else {
            return;
        };
        let mut removed = Vec::new();
        let step = inner
            .lock()
            .step(guard.hash, guard.key(), guard.id, &mut removed);

        dropped(removed);

        match step {
            Step::Exit => return,
            Step::Sleep(until) => {
                drop(inner);
                // Woken early by a change that is due sooner, or by its entry dropped.
                let _ = tokio::time::timeout_at(until, wake.notified()).await;
            }
            Step::Load { id, ends } => {
                drop(inner);
                load(guard, id, ends).await;
            }
        }
    }
}

/// One load: the loader awaited and the policy chosen, a panic of either caught, then the value kept, given to the
/// readers, and told.
async fn load<K, V>(guard: &Guard<K, V>, id: u64, ends: Ends<V>)
where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    let Some(inner) = guard.inner.upgrade() else {
        return;
    };
    let (loader, chooser) = (Arc::clone(&inner.loader), Arc::clone(&inner.chooser));

    drop(inner);

    let key = &**guard.key();
    let attempt = AssertUnwindSafe(async {
        let value = loader(key.clone()).await?;
        let policy = chooser(key, &value);

        Ok((value, policy))
    });
    let loaded = attempt.catch_unwind().await.unwrap_or_else(|payload| {
        discard(payload);
        Err(Error::panicked())
    });
    let now = Instant::now();
    let outcome = loaded.map(|(value, policy)| Arc::new(Kept::new(id, value, now, policy)));
    let finished = match guard.inner.upgrade() {
        Some(inner) => inner
            .lock()
            .finish(guard.hash, guard.key(), id, outcome.clone(), now),
        None => Finished::orphan(),
    };

    // From here on, the code that runs is the user's: `Display`, `PartialEq`, `Drop`. A panic in it is caught, so that
    // the worker goes on to the key's next load.
    let tail = AssertUnwindSafe(|| deliver(finished, id, outcome, ends));

    if let Err(payload) = panic::catch_unwind(tail) {
        discard(payload);
        tracing::warn!("the end of a cached value's load panicked");
    }
}

/// Gives the outcome of the load `id` to its readers and to what follows the changes.
fn deliver<V>(finished: Finished<V>, id: u64, outcome: Outcome<V>, ends: Ends<V>) {
    dropped((finished.replaced, finished.replaced_failure));

    if let Err(error) = &outcome
        && ends.receiver_count() == 0
    {
        // No reader waits for it: a stale reload, a warm one, a window's, or a refresh nobody awaits. An orphan's key
        // waits for nothing: the field is left out.
        let retry_in = finished.retry_in.map(tracing::field::debug);

        // With its sources, as the load gave it: the app's writer scrubs what the logs show of it.
        tracing::warn!(
            error = error as &dyn std::error::Error,
            retry_in,
            "a cached value failed to load, and no reader waited for it"
        );
    }

    // The readers have their answer before the user's `PartialEq` runs for what follows the changes.
    ends.send_replace(Some(outcome.clone()));

    let Some(tell) = finished.tell else {
        return;
    };

    match outcome {
        Ok(kept) => tell_value(&tell, kept),
        Err(error) => tell_failure(&tell, Failure { id, error }),
    }
}

/// Tells the value a load kept, when it differs from the one told before it, or when it is the first success after a
/// failure, even with the same value.
fn tell_value<V>(tell: &Tell<V>, kept: Arc<Kept<V>>) {
    // What the value replaces, the user's `Drop` of the value and of the error, is dropped out of the channel's lock.
    let mut before = (None, None);

    tell.told.send_if_modified(|told| {
        // A later load was told first: this one is older.
        let later = |id| id > kept.id;

        if told.kept.as_ref().is_some_and(|last| later(last.id))
            || told
                .failure
                .as_ref()
                .is_some_and(|failure| later(failure.id))
        {
            return false;
        }

        before.1 = told.failure.take();

        let recovered = before.1.is_some();

        if let Some(last) = &told.kept
            && !recovered
            && !differ(tell.same, &last.value, &kept.value)
        {
            return false;
        }

        before.0 = told.kept.replace(kept);
        true
    });
    dropped(before);
}

/// Tells the first failure of a row. The failures after it are kept for what starts to follow the changes, and not
/// told.
fn tell_failure<V>(tell: &Tell<V>, failure: Failure) {
    let id = failure.id;
    // The error replaced, or this one when it is older, is dropped out of the channel's lock.
    let mut before = Some(failure);

    tell.told.send_if_modified(|told| {
        if told.kept.as_ref().is_some_and(|last| last.id > id)
            || told.failure.as_ref().is_some_and(|last| last.id > id)
        {
            return false;
        }

        let first = told.failure.is_none();

        before = mem::replace(&mut told.failure, before.take());
        first
    });
    dropped(before);
}

/// Drops `value`, which holds the user's values, out of every lock. Their `Drop` may panic: it is caught and logged,
/// so that a worker keeps running, and a call that evicts or invalidates keys returns.
pub(crate) fn dropped<T>(value: T) {
    if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| drop(value))) {
        discard(payload);
        tracing::warn!("the drop of a cached key or value panicked");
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

/// Drops the payload of a panic caught. Its `Drop`, the user's, may panic too: that second payload is leaked, never
/// dropped, so that nothing panics out of the catch. Only a payload whose `Drop` panics leaks.
fn discard(payload: Box<dyn Any + Send>) {
    if let Err(again) = panic::catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        mem::forget(again);
    }
}

impl<K, V> Guard<K, V> {
    fn key(&self) -> &Arc<K> {
        self.key.as_ref().expect("the key, until its guard drops")
    }
}

impl<K, V> Drop for Guard<K, V> {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };

        if !self.ended
            && let Some(inner) = self.inner.upgrade()
        {
            // Taken out of the lock first, so that its awaiters are told out of it, and what it held dropped there.
            let mut removed = Vec::new();
            let next = inner.lock().forget(self.hash, &key, self.id, &mut removed);

            dropped((next, removed));
        }

        // The last `Arc` of a key removed from its table may be this one.
        dropped(key);
    }
}
