//! The worker of a key: the one task that acts on its entry, while it has something to do.
//!
//! A key has at most one worker. It runs the loads one after the other, the load asked for first, then the end of a
//! window, then a warm reload. Between them it sleeps until the next deadline, and it exits when the key has nothing
//! left to do. There is no other task. An idle key costs none, and a warm or followed key one that sleeps.
//!
//! The table decides each step, under the lock. The user's code runs out of it, and a panic in it is caught: the
//! key's `Clone`, the loader and the expiry in one `catch_unwind`, the expiry asked with no value after a failed load in
//! another, logged at `WARN`, and the `Display` of a failure logged in a third.
//! The `Drop` of what a load replaced runs out of the lock too, and is not caught: a `Drop` that panics is the app's
//! bug. It ends the worker as a panic does, and the key's work waits for the key's next call. What follows the
//! changes is told by the table, under the lock, as the load ends: what runs after the lock is the user's code alone,
//! and nothing of the key's state waits for it.
//! The worker finds its entry by the key's stored hash and as the same `Arc`, with no `Hash` or `Eq` of the user's. It
//! then goes on to the key's next load. As the loads of a key run in turn, a key's values are kept and told in the
//! order its loads start.
//!
//! A worker runs on the runtime it was spawned on until it exits. Its future owns one [`Guard`]. Dropped before its
//! end, whatever the cause (its runtime stops, before or after it started, or a panic of the crate's own), the guard
//! clears the worker's record, and ends the running load and the load asked for. The key keeps its value, and its
//! next call starts a new worker. The guard never spawns.

use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Weak};
use std::task::Poll;

use futures_util::FutureExt;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::family::Inner;
use crate::table::{Ends, Finished, Kept, Own, Step};
use crate::{Error, Policy};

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
    /// The key as its entry stores it, found again by its stored hash and as the same `Arc`, with no user code.
    key: Arc<K>,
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
            key,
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
            .lock(guard.hash)
            .step(guard.hash, &guard.key, guard.id, &mut removed);

        // Out of the lock.
        drop(removed);

        match step {
            Step::Exit => return,
            Step::Sleep(until) => {
                drop(inner);
                // Woken early by a change that is due sooner, or by its entry dropped.
                let _ = tokio::time::timeout_at(until, wake.notified()).await;
            }
            Step::Load {
                id,
                ends,
                own,
                until,
            } => {
                drop(inner);
                load(guard, wake, id, ends, own, until).await;
            }
        }
    }
}

/// One load: the loader awaited and the policy chosen, a panic of either caught, then the value kept and told, and
/// given to the readers.
async fn load<K, V>(
    guard: &Guard<K, V>,
    wake: &Notify,
    id: u64,
    ends: Ends<V>,
    own: Option<Own<V>>,
    mut until: Option<Instant>,
) where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    let Some(inner) = guard.inner.upgrade() else {
        return;
    };
    let (loader, chooser) = (Arc::clone(&inner.loader), Arc::clone(&inner.chooser));

    drop(inner);

    let key = &*guard.key;
    // A read's own load is its caller's code, and a `get_with` caller logs its own load's failures, a stale reload's
    // included, which no reader waits for: the cache logs only its own loader's.
    let theirs = own.is_some();
    let attempt = AssertUnwindSafe(async {
        // The read's own load, when a read asked it: else the cache's, given the key the entry holds.
        let value = match own {
            Some(own) => own.await?,
            None => loader(key.clone()).await?,
        };
        let policy = chooser(key, Some(&value));

        Ok((value, policy))
    });
    // The payload is dropped the plain way: a payload whose `Drop` panics is the app's bug, as any `Drop` that panics.
    let mut attempt = std::pin::pin!(attempt.catch_unwind());
    // While it runs, the worker waits as it sleeps: on the table's deadline, the expiry of a followed failing key's
    // value, and on a rouse, which a follower made during the load gives. At each wake it tells the state as it is,
    // and takes the deadline again. The first deadline is the one its step gave, under the same lock: a rouse since
    // then left its permit in `wake`. The load is polled first: a load that ends as the timer fires ends, and its end
    // tells the state.
    let caught = loop {
        // No timer when there is no deadline: a key nobody follows needs none, on a runtime without timers too.
        let mut sleep = until.map(|until| Box::pin(tokio::time::sleep_until(until)));
        let mut notified = std::pin::pin!(wake.notified());
        let woke = std::future::poll_fn(|cx| {
            if let Poll::Ready(caught) = attempt.as_mut().poll(cx) {
                return Poll::Ready(Some(caught));
            }

            let slept = sleep
                .as_mut()
                .is_some_and(|sleep| sleep.as_mut().poll(cx).is_ready());

            if slept || notified.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }

            Poll::Pending
        })
        .await;

        if let Some(caught) = woke {
            break caught;
        }

        until = match guard.inner.upgrade() {
            Some(inner) => inner
                .lock(guard.hash)
                .waits(guard.hash, &guard.key, guard.id),
            None => None,
        };
    };
    let loaded = caught.unwrap_or_else(|_| Err(Error::panicked()));
    // A key with no value that fails waits as its policy with no value says, which the `Expiry` gives out of the lock
    // after each failed load: the table knows, as the load ends, whether the key keeps a value, and a key that does
    // waits by its value's policy. An `Expiry` that panics there is logged, its readers keep the load's own error, and a
    // key with no value waits as a cache with no `expire_after` does: the log claims that alone.
    let cold = loaded.is_err().then(|| {
        panic::catch_unwind(AssertUnwindSafe(|| chooser(key, None))).unwrap_or_else(|_| {
            tracing::warn!(
                "the expiry of a key with no value panicked: a key with no value retries as with no expire_after"
            );
            Policy::FOREVER
        })
    });
    let now = Instant::now();
    let outcome = loaded.map(|(value, policy)| Arc::new(Kept::new(value, now, policy)));
    let mut removed = Vec::new();
    let finished = match guard.inner.upgrade() {
        Some(inner) => inner.lock(guard.hash).finish(
            guard.hash,
            &guard.key,
            guard.id,
            id,
            outcome.clone(),
            cold,
            now,
            &mut removed,
        ),
        None => Finished::gone(),
    };

    // No reader waits for it: a stale reload, a warm one, a window's, or a refresh nobody awaits. Counted before the
    // readers have their answer, after which they leave.
    let unread = ends.receiver_count() == 0;

    // The readers have their answer at once: no user code runs in it.
    ends.send_replace(Some(outcome.clone()));

    // From here on, the code that runs is the user's, out of the lock: the `Display` of its error, then the `Drop` of
    // what the load replaced and of the keys it evicted, which may panic: the failure is logged first.
    if let Err(error) = &outcome
        && unread
        && !theirs
    {
        warn(error, finished.retry_in);
    }

    drop((finished.replaced, removed));
}

/// Logs the failure of a load that no reader waited for. The `Display` of its error is the user's: a panic in it is
/// caught, so that the worker goes on to the key's next load.
fn warn(error: &Error, retry_in: Option<std::time::Duration>) {
    // A key gone, or a key that only a read loads again, waits for nothing: the field is left out.
    let retry_in = retry_in.map(tracing::field::debug);
    // With its sources, as the load gave it: the app's writer scrubs what the logs show of it.
    let log = || {
        tracing::warn!(
            error = error as &dyn std::error::Error,
            retry_in,
            "a cached value failed to load, and no reader waited for it"
        );
    };

    if panic::catch_unwind(AssertUnwindSafe(log)).is_err() {
        tracing::warn!("the log of a cached value's failure panicked");
    }
}

impl<K, V> Drop for Guard<K, V> {
    fn drop(&mut self) {
        if self.ended {
            return;
        }

        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        // Taken out of the lock first, so that its awaiters are told out of it, and what it held dropped there. A
        // worker that panics would panic again in the worker a follower starts: its followers are not woken.
        let stopped = !self.panicked;
        let mut removed = Vec::new();
        let next =
            inner
                .lock(self.hash)
                .forget(self.hash, &self.key, self.id, stopped, &mut removed);

        drop((next, removed));
    }
}
