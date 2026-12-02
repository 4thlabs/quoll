//! The worker of a key: the one task that acts on its entry, while it has something to do.
//!
//! A key has at most one worker. It runs the loads one after the other, the load asked for first, then the end of a
//! window, then a warm reload. Between them it sleeps until the next deadline, and it exits when the key has nothing
//! left to do. There is no other task. An idle key costs none, and a warm or followed key one that sleeps.
//!
//! The table decides each step, under the lock. The user's code runs out of it, and a panic in it is caught: the
//! key's `Clone`, the loader and the expiry in one `catch_unwind`, and what comes after a load in another, the `Drop`
//! of what it replaced and the `Display` of its error. What follows the changes is told by the table, under the lock,
//! as the load ends: what runs after the lock is the user's code alone, and nothing of the key's state waits for it.
//! The worker finds its entry by the key's stored hash and as the same `Arc`, with no `Hash` or `Eq` of the user's. It
//! then goes on to the key's next load. As the loads of a key run in turn, a key's values are kept and told in the
//! order its loads start.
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
use crate::table::{Ends, Finished, Kept, Outcome, Step};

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
    /// Whether the worker's own steps panicked, a runtime without timers among the causes, rather than its runtime
    /// dropping it: a worker that a follower starts would panic again.
    panicked: bool,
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
            panicked: false,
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
    let stepped = AssertUnwindSafe(steps(&guard, &wake)).catch_unwind().await;

    if let Err(payload) = stepped {
        // Marked by the worker itself, not by the thread's state: a runtime dropped while its thread unwinds from
        // another panic still stops its workers. The panic goes on to tokio, as it came.
        guard.panicked = true;
        panic::resume_unwind(payload);
    }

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

/// One load: the loader awaited and the policy chosen, a panic of either caught, then the value kept and told, and
/// given to the readers.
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
    let outcome = loaded.map(|(value, policy)| Arc::new(Kept::new(value, now, policy)));
    let finished = match guard.inner.upgrade() {
        Some(inner) => inner
            .lock()
            .finish(guard.hash, guard.key(), id, outcome.clone(), now),
        None => Finished::orphan(),
    };

    // No reader waits for it: a stale reload, a warm one, a window's, or a refresh nobody awaits. Counted before the
    // readers have their answer, after which they leave.
    let unread = ends.receiver_count() == 0;

    // The readers have their answer at once: no user code runs in it.
    ends.send_replace(Some(outcome.clone()));

    // From here on, the code that runs is the user's: `Drop`, `Display`. A panic in it is caught, so that the worker
    // goes on to the key's next load. Nothing after it is left to do.
    let tail = AssertUnwindSafe(|| deliver(finished, &outcome, unread));

    if let Err(payload) = panic::catch_unwind(tail) {
        discard(payload);
        tracing::warn!("the end of a cached value's load panicked");
    }
}

/// What comes after a load, its state told and its readers answered: the `Drop` of what it replaced, then the
/// `WARN` of a failure no reader waited for.
fn deliver<V>(finished: Finished<V>, outcome: &Outcome<V>, unread: bool) {
    // Each part on its own, as two panics at once would abort.
    let (value, error, told) = finished.replaced;

    dropped(value);
    dropped(error);
    dropped(told);

    if let Err(error) = outcome
        && unread
    {
        // An orphan's key waits for nothing: the field is left out.
        let retry_in = finished.retry_in.map(tracing::field::debug);

        // With its sources, as the load gave it: the app's writer scrubs what the logs show of it.
        tracing::warn!(
            error = error as &dyn std::error::Error,
            retry_in,
            "a cached value failed to load, and no reader waited for it"
        );
    }
}

/// Drops `value`, which holds the user's values, out of every lock. Their `Drop` may panic: it is caught and logged,
/// so that a worker keeps running, and a call that evicts or invalidates keys returns.
pub(crate) fn dropped<T>(value: T) {
    if let Err(payload) = panic::catch_unwind(AssertUnwindSafe(|| drop(value))) {
        discard(payload);
        tracing::warn!("the drop of a cached key or value panicked");
    }
}

/// Drops the payload of a panic caught. Its `Drop`, the user's, may panic too: that second payload is leaked, never
/// dropped, so that nothing panics out of the catch. Only a payload whose `Drop` panics leaks.
pub(crate) fn discard(payload: Box<dyn Any + Send>) {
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
            // Taken out of the lock first, so that its awaiters are told out of it, and what it held dropped there. A
            // worker that panics would panic again in the worker a follower starts: its followers are not woken.
            let stopped = !self.panicked;
            let mut removed = Vec::new();
            let next = inner
                .lock()
                .forget(self.hash, &key, self.id, stopped, &mut removed);

            dropped((next, removed));
        }

        // The last `Arc` of a key removed from its table may be this one.
        dropped(key);
    }
}
