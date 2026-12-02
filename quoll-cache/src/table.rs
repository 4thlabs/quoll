//! The state of a cache's keys: one table, under the family's one lock, and the only place a key's state lives.
//!
//! An [`Entry`] holds all of a key's state: the kept value, the running load, the load asked for (`next`), the end of
//! a `refresh_after` window, what follows the changes, and the record of its worker. A window and a warm reload are
//! deadlines in the entry, not tasks. What a key does next is decided here, under the lock: membership, loading and
//! eviction are never decided apart.
//!
//! The entry's worker acts on it (see [`crate::worker`]). A key has a worker only while it has something to do. An
//! entry dropped, by an invalidation, an eviction or its cache, wakes its worker, which then finds the entry gone and
//! exits. An invalidation while a load runs, or with a load asked for, moves the worker to the key's new entry instead:
//! the key's next load starts once the running one ends, so that a key has one load at a time.

use std::hash::Hash;
use std::num::NonZeroUsize;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use lru::LruCache;
use tokio::runtime::Handle;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::family::Inner;
use crate::worker::Spawn;
use crate::{Error, Policy};

/// A value a load kept, shared by the readers, the entry and what follows the changes: the user's `Clone` of the
/// value runs in each reader, out of every lock.
pub(crate) struct Kept<V> {
    /// The id of the load that kept it, in the order the loads of the cache start.
    pub(crate) id: u64,
    pub(crate) value: V,
    /// When its load ended: its freshness counts from then.
    at: Instant,
    policy: Policy,
}

/// What a load gave: its value, or its error, a panic caught.
pub(crate) type Outcome<V> = Result<Arc<Kept<V>>, Error>;

/// Where a load sends its outcome, for its readers.
pub(crate) type Ends<V> = watch::Sender<Option<Outcome<V>>>;

/// The end of a load, which its readers wait for.
pub(crate) type Done<V> = watch::Receiver<Option<Outcome<V>>>;

/// The values told to what follows the changes.
pub(crate) type Told<V> = Option<Arc<Kept<V>>>;

/// Waits for the load of `done` to end, and gives what it gave.
pub(crate) async fn outcome<V: Clone>(mut done: Done<V>) -> Result<V, Error> {
    let ended = match done.wait_for(Option::is_some).await {
        Ok(ended) => ended.clone().expect("waited for an outcome"),
        // A worker sends the outcome of each load it starts, a panic caught: only one dropped before its end, with
        // its runtime or its cache, does not.
        Err(_) => return Err(Error::dropped()),
    };

    ended.map(|kept| kept.value.clone())
}

/// What follows the changes of a value: the last value told, and how two values compare.
pub(crate) struct Tell<V> {
    pub(crate) told: watch::Sender<Told<V>>,
    pub(crate) same: fn(&V, &V) -> bool,
}

/// The table of a family: its keys, least recently read first.
pub(crate) struct Table<K, V> {
    entries: LruCache<K, Entry<V>>,
    /// The ids of the loads and of the workers, unique in the cache: an orphan's ids never match a new entry's.
    ids: u64,
}

/// All the state of one key.
pub(crate) struct Entry<V> {
    kept: Option<Arc<Kept<V>>>,
    /// When the last load ended, whatever it gave: the loads with no reader start from it.
    tried: Option<Instant>,
    /// The wait after the last load, when it failed: the policy's `retry`, doubled at each failure in a row, up to
    /// `fresh`.
    failed: Option<Duration>,
    loading: Option<Loading<V>>,
    /// The load asked for, by a refresh or a read, which the worker starts once it is free.
    next: Option<Ends<V>>,
    /// The end of a `refresh_after` window.
    window: Option<Instant>,
    worker: Option<Worker>,
    /// Its worker still runs the load of the entry an invalidation removed. Until that load ends, the entry is not
    /// evicted: a new entry of its key would start a second load beside it.
    orphan_runs: bool,
    tell: Option<Arc<Tell<V>>>,
}

/// The load that runs.
struct Loading<V> {
    id: u64,
    done: Done<V>,
}

/// The record of a key's worker.
struct Worker {
    id: u64,
    wake: Arc<Notify>,
    /// Until when it sleeps, while it does.
    until: Option<Instant>,
}

/// Whether finding an entry counts as a read of its key, which keeps it from eviction, and whether a key with no
/// entry gets one.
#[derive(Clone, Copy)]
pub(crate) enum Touch {
    Read,
    /// A read that makes no entry: from a thread with no runtime, a new key would need a load that nothing runs, and
    /// its entry could evict a key that is read.
    ReadFound,
    Other,
}

/// What a read finds.
pub(crate) enum Found<V> {
    /// A value to give at once.
    Ready(Arc<Kept<V>>),
    /// A load to wait for.
    Wait(Done<V>),
    /// A load is needed, and no runtime runs here to start it: the read asked for nothing.
    NoRuntime,
}

/// What a worker does next.
pub(crate) enum Step<V> {
    /// Runs the load `id`, which sends its outcome to `ends`.
    Load { id: u64, ends: Ends<V> },
    /// Sleeps until then, or until it is woken.
    Sleep(Instant),
    /// Exits: its key has nothing left to do, or is no longer its own.
    Exit,
}

/// What the end of a load gives back out of the lock.
pub(crate) struct Finished<V> {
    /// What follows the changes, to tell the value kept.
    pub(crate) tell: Option<Arc<Tell<V>>>,
    /// The value replaced, which the user's `Drop` drops out of the lock.
    pub(crate) replaced: Option<Arc<Kept<V>>>,
    /// The wait before a load with no reader, after a failed load of a key that keeps a value.
    pub(crate) retry_in: Option<Duration>,
}

impl<V> Finished<V> {
    /// The end of a load that is no longer the key's: it changes nothing.
    pub(crate) fn orphan() -> Self {
        Self {
            tell: None,
            replaced: None,
            retry_in: None,
        }
    }
}

impl<V> Kept<V> {
    pub(crate) fn new(id: u64, value: V, at: Instant, policy: Policy) -> Self {
        Self {
            id,
            value,
            at,
            policy,
        }
    }
}

impl<V> Entry<V> {
    fn new() -> Self {
        Self {
            kept: None,
            tried: None,
            failed: None,
            loading: None,
            next: None,
            window: None,
            worker: None,
            orphan_runs: false,
            tell: None,
        }
    }

    /// The value at once while it is fresh or stale, a stale one asking for a reload, else the load to wait for.
    pub(crate) fn read(&mut self, now: Instant, runtime: bool) -> Found<V> {
        let Some(kept) = self.kept.clone() else {
            return self.join(runtime);
        };
        let age = now.saturating_duration_since(kept.at);

        if age < kept.policy.fresh_for() {
            return Found::Ready(kept);
        }

        if age < kept.policy.usable_for() {
            // A running load reloads it already. After a failure, the reload waits.
            if self.loading.is_none() && self.reload_due().is_some_and(|due| due <= now) {
                self.next.get_or_insert_with(|| watch::Sender::new(None));
            }

            return Found::Ready(kept);
        }

        self.join(runtime)
    }

    /// Asks for a load, which starts once the running one ends, and gives its end.
    pub(crate) fn refresh(&mut self) -> Done<V> {
        self.next
            .get_or_insert_with(|| watch::Sender::new(None))
            .subscribe()
    }

    /// Asks for a load at `end`, unless a window already waits: then this call joins it.
    pub(crate) fn refresh_after(&mut self, end: Instant) {
        self.window.get_or_insert(end);
    }

    /// What follows the values the loads keep from now on, starting from the value kept.
    pub(crate) fn changes(&mut self) -> watch::Receiver<Told<V>>
    where
        V: PartialEq,
    {
        let kept = self.kept.clone();

        self.tell
            .get_or_insert_with(|| {
                Arc::new(Tell {
                    told: watch::Sender::new(kept),
                    same: V::eq,
                })
            })
            .told
            .subscribe()
    }

    /// The end of the running load, else of the load asked for, which this read asks for when no other did.
    fn join(&mut self, runtime: bool) -> Found<V> {
        if let Some(loading) = &self.loading {
            return Found::Wait(loading.done.clone());
        }

        // With no worker and no runtime, nothing would run the load.
        if !runtime && self.worker.is_none() {
            return Found::NoRuntime;
        }

        Found::Wait(self.refresh())
    }

    /// When a load with no reader may start: `fresh` after the last load ended, or its wait when it failed. `None`
    /// when it is past the end of the clock, and never due.
    fn reload_due(&self) -> Option<Instant> {
        let kept = self.kept.as_ref()?;

        // Past the end of the clock: never due.
        self.tried?
            .checked_add(self.failed.unwrap_or(kept.policy.fresh_for()))
    }

    /// When a warm value is reloaded: at 9/10 of `fresh` after the last load ended, so that a load that ends within
    /// the last tenth leaves no reader waiting, or at the end of its wait when it failed. A wait of zero would loop on
    /// a source that fails: the reload then waits as after a success.
    fn warm_due(&self) -> Option<Instant> {
        let kept = self.kept.as_ref().filter(|kept| kept.policy.is_warm())?;
        let fresh = kept.policy.fresh_for();
        let wait = match self.failed {
            Some(wait) if !wait.is_zero() => wait,
            _ => fresh - fresh / 10,
        };

        // Past the end of the clock: never due.
        self.tried?.checked_add(wait)
    }

    /// Whether the entry holds nothing: no value, no load, no worker, no window and nothing that follows its changes.
    fn is_empty(&self) -> bool {
        self.kept.is_none()
            && self.loading.is_none()
            && self.next.is_none()
            && self.window.is_none()
            && self.worker.is_none()
            && self.tell.is_none()
    }

    /// When the next load with no reader may start: the warm reload of a warm value, else the reload of a stale read,
    /// which comes no sooner than the value is stale. `None` when no such load follows: the value is not read stale,
    /// or it is past its stale window by then, and its next read waits for its load.
    fn alone_due(&self) -> Option<Instant> {
        let kept = self.kept.as_ref()?;

        if kept.policy.is_warm() {
            return self.warm_due();
        }

        let stale = kept.at.checked_add(kept.policy.fresh_for())?;
        let due = self.reload_due()?.max(stale);

        // Past the end of the clock, the stale window never ends.
        match kept.at.checked_add(kept.policy.usable_for()) {
            Some(end) if due >= end => None,
            _ => Some(due),
        }
    }

    /// When the key has something to do: now for a load asked for, else the window's end or the warm reload.
    fn due(&self, now: Instant) -> Option<Instant> {
        if self.next.is_some() {
            return Some(now);
        }

        [self.window, self.warm_due()].into_iter().flatten().min()
    }
}

impl<V> Drop for Entry<V> {
    fn drop(&mut self) {
        // Out of its table: its worker, if it sleeps, wakes to find it gone, and exits now rather than at its deadline.
        if let Some(worker) = &self.worker {
            worker.wake.notify_one();
        }
    }
}

impl<K, V> Table<K, V>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub(crate) fn new() -> Self {
        Self {
            entries: LruCache::unbounded(),
            ids: 0,
        }
    }

    /// The entry of `key`, made when it has none but for [`Touch::ReadFound`], which may evict the keys least recently
    /// read past `capacity`: they go to `dropped`, for the caller to drop out of the lock.
    pub(crate) fn entry(
        &mut self,
        key: &K,
        touch: Touch,
        capacity: NonZeroUsize,
        dropped: &mut Vec<Entry<V>>,
    ) -> Option<&mut Entry<V>> {
        let found = match touch {
            Touch::Read | Touch::ReadFound => self.entries.get(key).is_some(),
            Touch::Other => self.entries.contains(key),
        };

        if !found {
            if let Touch::ReadFound = touch {
                return None;
            }

            self.entries.put(key.clone(), Entry::new());
            self.evict(key, capacity, dropped);
        }

        self.entries.peek_mut(key)
    }

    /// Evicts the keys least recently read past `capacity`, but `new` and the keys whose load runs or is about to:
    /// their readers and a new read would get two loads. Past the bound while every older key loads, the table holds
    /// more keys until the next one comes.
    fn evict(&mut self, new: &K, capacity: NonZeroUsize, dropped: &mut Vec<Entry<V>>) {
        while self.entries.len() > capacity.get() {
            // The iterator goes from the key read last to the key read first. A load asked for with no worker waits for
            // a runtime: evicted, it ends for whoever awaits it.
            let oldest = self
                .entries
                .iter()
                .rev()
                .find(|(key, entry)| {
                    *key != new
                        && entry.loading.is_none()
                        && !entry.orphan_runs
                        && (entry.next.is_none() || entry.worker.is_none())
                })
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };

            dropped.extend(self.entries.pop(&oldest));
        }
    }

    /// Removes `key`, for an invalidation: its value, its window, its warm reloads and what follows its changes go to
    /// `dropped`. Its running load becomes an orphan, which answers its readers and keeps nothing. A load asked for
    /// still runs: it is the first load of the key's new entry, which keeps it. While the orphan runs, the key's new
    /// entry keeps its worker, so that a load asked for after the invalidation starts once the orphan ends.
    pub(crate) fn remove(
        &mut self,
        key: &K,
        inner: &Arc<Inner<K, V>>,
        dropped: &mut Vec<Entry<V>>,
        spawns: &mut Vec<Spawn<K, V>>,
    ) {
        // In place: the key keeps its place among the keys read, as an invalidation is not a read.
        let Some(entry) = self.entries.peek_mut(key) else {
            return;
        };
        let mut removed = std::mem::replace(entry, Entry::new());

        // The orphan's readers hold their own receivers: the entry's is not one, so that a failure no reader waits
        // for is still logged. An entry invalidated again before its worker's orphan ended still has it running.
        let runs = removed.loading.take().is_some() || removed.orphan_runs;
        let orphan_runs = runs && removed.worker.is_some();

        if removed.next.is_some() || orphan_runs {
            // The key's worker goes with its running load and with the load asked for: it runs the next load once
            // its orphan ends, on its runtime, whether or not this call has one. It removes the entry when it leaves
            // it with nothing.
            entry.next = removed.next.take();
            entry.worker = removed.worker.take();
            entry.orphan_runs = orphan_runs;

            // The key's `Clone` is the user's code: when it panics, the entry goes, and the readers of its load get
            // an error rather than wait for the key's next call.
            match panic::catch_unwind(AssertUnwindSafe(|| self.settle(key, inner))) {
                Ok(spawn) => spawns.extend(spawn),
                Err(panic) => {
                    dropped.push(removed);
                    dropped.extend(self.entries.pop(key));
                    panic::resume_unwind(panic);
                }
            }
        } else {
            self.entries.pop(key);
        }

        dropped.push(removed);
    }

    /// The keys, for an invalidation that chooses among them.
    pub(crate) fn keys(&self) -> Vec<K> {
        self.entries.iter().map(|(key, _)| key.clone()).collect()
    }

    /// Gives `key` a worker when it has something to do and none, or wakes its worker when it sleeps past what is now
    /// due. The one place a worker is made: it is spawned once the lock is released.
    pub(crate) fn settle(&mut self, key: &K, inner: &Arc<Inner<K, V>>) -> Option<Spawn<K, V>> {
        let now = Instant::now();
        let entry = self.entries.peek_mut(key)?;
        let due = entry.due(now)?;

        if let Some(worker) = &mut entry.worker {
            if worker.until.is_some_and(|until| due < until) {
                worker.until = None;
                worker.wake.notify_one();
            }

            return None;
        }

        // With no runtime here, the work waits in the entry for the key's next call.
        let handle = Handle::try_current().ok()?;
        // The key's `Clone` is the user's code: a panic in it leaves no worker record without its task.
        let key = key.clone();
        let id = self.ids;
        let wake = Arc::new(Notify::new());

        self.ids += 1;
        entry.worker = Some(Worker {
            id,
            wake: Arc::clone(&wake),
            until: None,
        });

        Some(Spawn::new(handle, inner, key, id, wake))
    }

    /// What the worker `worker` of `key` does next.
    pub(crate) fn step(&mut self, key: &K, worker: u64) -> Step<V> {
        let now = Instant::now();
        let Some(entry) = self
            .entries
            .peek_mut(key)
            .filter(|entry| entry.worker.as_ref().is_some_and(|own| own.id == worker))
        else {
            // Invalidated or evicted: an orphan.
            return Step::Exit;
        };

        // The worker is free: the load it ran has ended.
        entry.orphan_runs = false;

        let ends = if let Some(next) = entry.next.take() {
            // A window that has ended is this load too: its events came before it starts.
            if entry.window.is_some_and(|end| end <= now) {
                entry.window = None;
            }

            Some(next)
        } else if entry.window.is_some_and(|end| end <= now) {
            entry.window = None;
            Some(watch::Sender::new(None))
        } else if entry.warm_due().is_some_and(|due| due <= now) {
            Some(watch::Sender::new(None))
        } else {
            None
        };

        if let Some(ends) = ends {
            let id = self.ids;

            self.ids += 1;
            entry.loading = Some(Loading {
                id,
                done: ends.subscribe(),
            });

            return Step::Load { id, ends };
        }

        match entry.due(now) {
            Some(until) => {
                if let Some(own) = &mut entry.worker {
                    own.until = Some(until);
                }

                Step::Sleep(until)
            }
            None => {
                entry.worker = None;
                self.leave(key);
                Step::Exit
            }
        }
    }

    /// Removes the entry of `key` when its worker leaves it with nothing: no value, no load asked for, no window and
    /// nothing that follows its changes. Kept, it would count toward the bound, and evict keys that hold values.
    fn leave(&mut self, key: &K) {
        if self.entries.peek(key).is_some_and(Entry::is_empty) {
            // Nothing of the user's: it is dropped under the lock.
            self.entries.pop(key);
        }
    }

    /// Keeps what the load `load` of `key` gave, when it is still the entry's load: invalidated or evicted while it
    /// ran, it keeps nothing.
    pub(crate) fn finish(
        &mut self,
        key: &K,
        load: u64,
        kept: Option<Arc<Kept<V>>>,
        now: Instant,
    ) -> Finished<V> {
        let entry = self.entries.peek_mut(key).filter(|entry| {
            entry
                .loading
                .as_ref()
                .is_some_and(|loading| loading.id == load)
        });
        let Some(entry) = entry else {
            return Finished::orphan();
        };

        entry.loading = None;
        entry.tried = Some(now);

        // Nothing is kept of a failed load: the value before it stays, and the next load with no reader waits. With no
        // value kept, no load has a reader to lack: nothing retries.
        let Some(kept) = kept else {
            entry.failed = entry
                .kept
                .as_ref()
                .map(|kept| kept.policy.retry_after(entry.failed));

            // From the deadline the engine waits for, so that the log says what it does.
            let retry_in = entry
                .alone_due()
                .map(|due| due.saturating_duration_since(now));

            return Finished {
                retry_in,
                ..Finished::orphan()
            };
        };

        entry.failed = None;

        // A value read for no time at all is not kept: only the readers of its load share it.
        if kept.policy.usable_for().is_zero() {
            return Finished {
                replaced: entry.kept.take(),
                ..Finished::orphan()
            };
        }

        Finished {
            replaced: entry.kept.replace(kept),
            tell: entry.tell.clone(),
            retry_in: None,
        }
    }

    /// Clears the worker `worker` of `key`, dropped before its end: by its runtime, which stops, or by a panic. The key
    /// keeps its value, its window and its warm policy, and its next call starts a worker. The load it ran and the
    /// load asked for end with it: they are given back, to be dropped out of the lock.
    pub(crate) fn forget(&mut self, key: &K, worker: u64) -> Option<Ends<V>> {
        let entry = self
            .entries
            .peek_mut(key)
            .filter(|entry| entry.worker.as_ref().is_some_and(|own| own.id == worker))?;

        entry.worker = None;
        entry.loading = None;
        entry.orphan_runs = false;

        let next = entry.next.take();

        self.leave(key);
        next
    }
}
