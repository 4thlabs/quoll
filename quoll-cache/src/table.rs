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

use std::mem;
use std::sync::Arc;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::family::Inner;
use crate::keys::{At, Keys};
use crate::worker::Spawn;
use crate::{Error, Policy};

/// A value a load kept, shared by the readers, the entry and what follows the changes: the user's `Clone` of the
/// value runs in each reader, out of every lock.
pub(crate) struct Kept<V> {
    pub(crate) value: V,
    /// When its load ended: its freshness counts from then.
    at: Instant,
    policy: Policy,
}

/// A wait this long or longer never ends: tokio's timer adds a millisecond to each deadline, which the end of the clock
/// cannot hold. A century, as Caffeine bounds its expiry at 146 years.
const NEVER: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

/// The shortest wait of a warm reload after a load ends: a tiny `fresh` reloads 10 times a second at most, and a
/// `fresh` of 112 ms or more is not changed.
const WARM_FLOOR: Duration = Duration::from_millis(100);

/// `wait` after `at`, or `None` when it never comes.
pub(crate) fn after(at: Instant, wait: Duration) -> Option<Instant> {
    if wait >= NEVER {
        return None;
    }

    at.checked_add(wait)
}

/// What a load gave: its value, or its error, a panic caught.
pub(crate) type Outcome<V> = Result<Arc<Kept<V>>, Error>;

/// Where a load sends its outcome, for its readers.
pub(crate) type Ends<V> = watch::Sender<Option<Outcome<V>>>;

/// The end of a load, which its readers wait for.
pub(crate) type Done<V> = watch::Receiver<Option<Outcome<V>>>;

/// The state of a key as what follows its changes sees it: the value kept, and the error of the last load when it
/// failed after it. Never written but by [`Entry::publish`], from the entry, under the table's lock: it is the entry's
/// state, not a copy that each path updates.
pub(crate) struct Told<V> {
    pub(crate) kept: Option<Arc<Kept<V>>>,
    pub(crate) failure: Option<Error>,
}

// By hand: a derive would ask for `V: Clone`, and the clone shares the value's `Arc`.
impl<V> Clone for Told<V> {
    fn clone(&self) -> Self {
        Self {
            kept: self.kept.clone(),
            failure: self.failure.clone(),
        }
    }
}

impl<V> Drop for Told<V> {
    fn drop(&mut self) {
        // The value and the error may each be the last of their `Arc`s, wherever a state is dropped: each `Drop` of the
        // user's caught on its own, as two panics at once would abort.
        crate::worker::dropped(self.kept.take());
        crate::worker::dropped(self.failure.take());
    }
}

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

/// The table of a family: its keys, least recently read first.
pub(crate) struct Table<K, V> {
    entries: Keys<K, Entry<V>>,
    /// The ids of the loads and of the workers, unique in the cache: an orphan's ids never match a new entry's.
    ids: u64,
    /// The entries whose load runs. When every entry but a new one loads, an eviction has nothing to look for, and a
    /// burst of new keys past the bound does not scan the table for each one.
    loads: usize,
}

/// All the state of one key.
pub(crate) struct Entry<V> {
    kept: Option<Arc<Kept<V>>>,
    /// When the last load ended, whatever it gave: the loads with no reader start from it.
    tried: Option<Instant>,
    /// The wait after the last load, when it failed: the policy's `retry`, doubled at each failure in a row, up to
    /// `fresh`, or `retry` when `fresh` is shorter.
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
    /// The state told to what follows the changes, while something does, or until the table sees the last follower
    /// go.
    told: Option<watch::Sender<Told<V>>>,
    /// The error of the last load, when it failed after the value kept.
    failure: Option<Error>,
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

/// What the last follower's drop takes out of an entry: the state told, and a value usable for no time, kept for
/// the followers alone, with its failure.
pub(crate) type Unfollowed<V> = (
    Option<watch::Sender<Told<V>>>,
    (Option<Arc<Kept<V>>>, Option<Error>),
);

/// What a load replaced: the value, the error and the state told before, whose `Drop`, the user's, runs out of the
/// lock.
pub(crate) type Replaced<V> = (Option<Arc<Kept<V>>>, Option<Error>, Option<Told<V>>);

/// What the end of a load gives back out of the lock. Nothing in it is left to do for the entry: what follows the
/// changes was told under the lock.
pub(crate) struct Finished<V> {
    pub(crate) replaced: Replaced<V>,
    /// After a failed load, the wait until the load the key's worker starts on its own: its warm reload, the end of a
    /// window, or a refresh asked while the load ran. `None` when only a read loads it again.
    pub(crate) retry_in: Option<Duration>,
}

impl<V> Finished<V> {
    /// The end of a load that is no longer the key's: it changes nothing.
    pub(crate) fn orphan() -> Self {
        Self {
            replaced: (None, None, None),
            retry_in: None,
        }
    }
}

impl<V> Kept<V> {
    pub(crate) fn new(value: V, at: Instant, policy: Policy) -> Self {
        Self { value, at, policy }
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
            told: None,
            failure: None,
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

    /// A follower of the key's state, from the state as it is.
    pub(crate) fn follow(&mut self) -> watch::Receiver<Told<V>> {
        if self.told.is_none() {
            self.told = Some(watch::Sender::new(self.state()));
        }

        self.told.as_ref().expect("made above").subscribe()
    }

    /// The state as what follows the changes sees it.
    fn state(&self) -> Told<V> {
        Told {
            kept: self.kept.clone(),
            failure: self.failure.clone(),
        }
    }

    /// Tells the entry's state to what follows its changes, after each change of its value or its failure: the one
    /// place the state told is written. The followers wake when the value kept is another one, or when a failure
    /// starts or ends. A failure after a failure only replaces the error a new follower is told first. No user code
    /// runs here: the state replaced is given back, to be dropped out of the lock.
    fn publish(&self) -> Option<Told<V>> {
        let told = self.told.as_ref()?;
        let mut state = Some(self.state());
        let mut before = None;

        told.send_if_modified(|told| {
            let state = state.take().expect("called once");
            let another = match (&told.kept, &state.kept) {
                (Some(before), Some(now)) => !Arc::ptr_eq(before, now),
                (before, now) => before.is_some() != now.is_some(),
            };
            let moved = another || told.failure.is_some() != state.failure.is_some();

            before = Some(mem::replace(told, state));
            moved
        });
        before
    }

    /// Wakes the worker when it sleeps past what is due, or for what is no longer due, so that it decides again: a
    /// change that makes a key due sooner, or that ends what it waited for. Whether the key has a worker.
    fn rouse(&mut self, due: Option<Instant>) -> bool {
        let Some(worker) = &mut self.worker else {
            return false;
        };

        if worker
            .until
            .is_some_and(|until| due.is_none_or(|due| due < until))
        {
            worker.until = None;
            worker.wake.notify_one();
        }

        true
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
    /// when that is a century or more, or past the end of the clock, and never due.
    fn reload_due(&self) -> Option<Instant> {
        let kept = self.kept.as_ref()?;

        // A century or more, or past the end of the clock: never due.
        after(self.tried?, self.failed.unwrap_or(kept.policy.fresh_for()))
    }

    /// When a warm value, or one that a `Changes` follows, is reloaded: at 9/10 of `fresh` after the last load ended,
    /// so that a load that ends within the last tenth leaves no reader waiting, or at the end of its wait when it
    /// failed, and never sooner than [`WARM_FLOOR`] after it. A wait of zero would loop on a source that fails: the
    /// reload then waits as after a success.
    fn warm_due(&self) -> Option<Instant> {
        let kept = self.kept.as_ref()?;
        let fresh = kept.policy.fresh_for();

        // A `fresh` of zero is never warm: such a value has no time to be reloaded ahead in.
        if !kept.policy.is_warm() && (fresh.is_zero() || !self.is_followed()) {
            return None;
        }

        let wait = match self.failed {
            Some(wait) if !wait.is_zero() => wait,
            _ => fresh - fresh / 10,
        };

        // Never sooner than the floor after the last load: a tiny `fresh` would load back to back with no reader.
        // A century or more, or past the end of the clock: never due.
        after(self.tried?, wait.max(WARM_FLOOR))
    }

    /// Whether a `Changes` follows the key: then it is reloaded as a warm key is, until the last one is dropped.
    fn is_followed(&self) -> bool {
        self.told
            .as_ref()
            .is_some_and(|told| told.receiver_count() > 0)
    }

    /// Whether the entry holds nothing: no value, no load, no worker, no window and nothing that follows its changes.
    fn is_empty(&self) -> bool {
        self.kept.is_none()
            && self.loading.is_none()
            && self.next.is_none()
            && self.window.is_none()
            && self.worker.is_none()
            && self.told.is_none()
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

/// What a change takes out of the table: a key and its entry, which the caller drops once the lock is released, where
/// the user's `Drop` may run.
pub(crate) type Removed<K, V> = (Arc<K>, Entry<V>);

// No bound on `K` or `V`: no code of the user's can run here but the `Eq` of [`Table::find`] and [`Table::entry`],
// which runs before their call changes anything. What leaves the table goes to `dropped`, never dropped here.
impl<K, V> Table<K, V> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Keys::new(),
            ids: 0,
            loads: 0,
        }
    }

    /// The entry of the key equal to `key`, by the user's `Eq`, which changes nothing.
    pub(crate) fn find(&self, hash: u64, key: &K) -> Option<At>
    where
        K: Eq,
    {
        self.entries.find(hash, key)
    }

    /// The entry of `key`, made when it has none but for [`Touch::ReadFound`], which may evict the keys least recently
    /// read past `capacity`. A key made takes `key`; one found leaves it to the caller, to drop out of the lock.
    pub(crate) fn entry(
        &mut self,
        hash: u64,
        key: &mut Option<K>,
        touch: Touch,
        capacity: usize,
        dropped: &mut Vec<Removed<K, V>>,
    ) -> Option<At>
    where
        K: Eq,
    {
        // The user's `Eq`, before any change.
        let found = self
            .entries
            .find(hash, key.as_ref().expect("a key to find"));

        match (found, touch) {
            (Some(at), Touch::Read | Touch::ReadFound) => {
                self.entries.touch(at);
                Some(at)
            }
            (Some(at), Touch::Other) => Some(at),
            (None, Touch::ReadFound) => None,
            (None, Touch::Read | Touch::Other) => {
                let key = Arc::new(key.take().expect("a key to store"));
                let at = self.entries.insert(hash, key, Entry::new());

                self.evict(at, capacity, dropped);
                Some(at)
            }
        }
    }

    pub(crate) fn get_mut(&mut self, at: At) -> &mut Entry<V> {
        self.entries.get_mut(at)
    }

    /// Evicts the keys least recently read past `capacity`, but `new` and the keys whose load runs or is about to:
    /// their readers and a new read would get two loads. Past the bound while every older key loads, the table holds
    /// more keys until the next one comes.
    fn evict(&mut self, new: At, capacity: usize, dropped: &mut Vec<Removed<K, V>>) {
        // Every entry but `new` loads: none can be evicted.
        if self.entries.len() <= self.loads + 1 {
            debug_assert_eq!(
                self.loads,
                self.entries
                    .oldest_first()
                    .filter(|&at| self.entries.get(at).loading.is_some())
                    .count(),
                "the count of the loads that run"
            );
            return;
        }

        while self.entries.len() > capacity {
            // A load asked for with no worker waits for a runtime: evicted, it ends for whoever awaits it.
            let oldest = self.entries.oldest_first().find(|&at| {
                let entry = self.entries.get(at);

                at != new
                    && entry.loading.is_none()
                    && !entry.orphan_runs
                    && (entry.next.is_none() || entry.worker.is_none())
            });
            let Some(oldest) = oldest else { break };

            dropped.push(self.entries.remove(oldest));
        }
    }

    /// Removes the entry at `at`, for an invalidation: its value, its window, its warm reloads and what follows its
    /// changes go to `dropped`. Its running load becomes an orphan, which answers its readers and keeps nothing. A
    /// load asked for still runs: it is the first load of the key's new entry, which keeps it. While the orphan runs,
    /// the key's new entry keeps its worker, so that a load asked for after the invalidation starts once the orphan
    /// ends.
    pub(crate) fn remove(
        &mut self,
        at: At,
        inner: &Arc<Inner<K, V>>,
        dropped: &mut Vec<Removed<K, V>>,
        spawns: &mut Vec<Spawn<K, V>>,
    ) {
        // In place: the key keeps its place among the keys read, as an invalidation is not a read.
        let entry = self.entries.get_mut(at);
        let mut removed = std::mem::replace(entry, Entry::new());
        let loaded = removed.loading.take().is_some();

        if loaded {
            self.loads -= 1;
        }

        let runs = loaded || removed.orphan_runs;
        let orphan_runs = runs && removed.worker.is_some();
        let (_, key) = self.entries.key(at);
        let key = Arc::clone(key);

        if removed.next.is_some() || orphan_runs {
            let entry = self.entries.get_mut(at);

            entry.next = removed.next.take();
            entry.worker = removed.worker.take();
            entry.orphan_runs = orphan_runs;
            spawns.extend(self.settle(at, inner));
        } else {
            dropped.push(self.entries.remove(at));
        }

        dropped.push((key, removed));
    }

    /// Every key, for an invalidation of them all.
    pub(crate) fn all(&self) -> Vec<At> {
        self.entries.oldest_first().collect()
    }

    /// The keys as they are stored, for an invalidation that chooses among them out of the lock.
    pub(crate) fn keys(&self) -> Vec<(u64, Arc<K>)> {
        self.entries
            .oldest_first()
            .map(|at| {
                let (hash, key) = self.entries.key(at);

                (hash, Arc::clone(key))
            })
            .collect()
    }

    /// The key at `at` as it is stored, with its hash.
    pub(crate) fn stored(&self, at: At) -> (u64, Arc<K>) {
        let (hash, key) = self.entries.key(at);

        (hash, Arc::clone(key))
    }

    /// The entry of `key`, the same `Arc`, found with no user code.
    pub(crate) fn find_same(&self, hash: u64, key: &Arc<K>) -> Option<At> {
        self.entries.find_same(hash, key)
    }

    /// Gives the key at `at` a worker when it has something to do and none, or wakes its worker when it sleeps past
    /// what is now due. The one place a worker is made: it is spawned once the lock is released.
    pub(crate) fn settle(&mut self, at: At, inner: &Arc<Inner<K, V>>) -> Option<Spawn<K, V>> {
        let now = Instant::now();
        let id = self.ids;
        let (hash, key) = self.entries.key(at);
        let key = Arc::clone(key);
        let entry = self.entries.get_mut(at);
        let due = entry.due(now);

        if entry.rouse(due) {
            return None;
        }

        due?;

        // With no runtime here, the work waits in the entry for the key's next call.
        let handle = Handle::try_current().ok()?;
        let wake = Arc::new(Notify::new());

        entry.worker = Some(Worker {
            id,
            wake: Arc::clone(&wake),
            until: None,
        });
        self.ids += 1;

        Some(Spawn::new(handle, inner, key, hash, id, wake))
    }

    /// Counts what follows the changes of `key`, one of whose followers went: with none left, the key goes back to its
    /// policy, and a value usable for no time, kept for the followers alone, goes with its failure. Its worker, which
    /// slept until a follower's warm reload, wakes to decide again, and an entry left with nothing is removed. It
    /// spawns nothing: it runs as a follower drops. What it takes out is given back, to be dropped out of the lock.
    pub(crate) fn unfollow(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        dropped: &mut Vec<Removed<K, V>>,
    ) -> Option<Unfollowed<V>> {
        let at = self.entries.find_same(hash, key)?;
        let entry = self.entries.get_mut(at);
        let told = entry.told.take_if(|told| told.receiver_count() == 0);
        let unkept = if told.is_some()
            && entry
                .kept
                .as_ref()
                .is_some_and(|kept| kept.policy.usable_for().is_zero())
        {
            (entry.kept.take(), entry.failure.take())
        } else {
            (None, None)
        };
        let due = entry.due(Instant::now());

        entry.rouse(due);
        self.leave(at, dropped);
        Some((told, unkept))
    }

    /// What the worker `worker` of `key` does next.
    pub(crate) fn step(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        worker: u64,
        dropped: &mut Vec<Removed<K, V>>,
    ) -> Step<V> {
        let now = Instant::now();
        let Some(at) = self.own(hash, key, worker) else {
            // Invalidated or evicted: an orphan.
            return Step::Exit;
        };
        let id = self.ids;
        let entry = self.entries.get_mut(at);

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
            self.ids += 1;
            self.loads += 1;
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
                self.leave(at, dropped);
                Step::Exit
            }
        }
    }

    /// The entry of `key` while `worker` is its worker.
    fn own(&self, hash: u64, key: &Arc<K>, worker: u64) -> Option<At> {
        self.entries.find_same(hash, key).filter(|&at| {
            let entry = self.entries.get(at);

            entry.worker.as_ref().is_some_and(|own| own.id == worker)
        })
    }

    /// Removes the entry at `at` when its worker leaves it with nothing: no value, no load asked for, no window and
    /// nothing that follows its changes. Kept, it would count toward the bound, and evict keys that hold values.
    fn leave(&mut self, at: At, dropped: &mut Vec<Removed<K, V>>) {
        if self.entries.get(at).is_empty() {
            dropped.push(self.entries.remove(at));
        }
    }

    /// Keeps what the load `load` of `key` gave, when it is still the entry's load: invalidated or evicted while it
    /// ran, it keeps nothing.
    pub(crate) fn finish(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        load: u64,
        outcome: Outcome<V>,
        now: Instant,
    ) -> Finished<V> {
        let found = self.entries.find_same(hash, key).filter(|&at| {
            self.entries
                .get(at)
                .loading
                .as_ref()
                .is_some_and(|loading| loading.id == load)
        });
        let Some(at) = found else {
            return Finished::orphan();
        };
        let entry = self.entries.get_mut(at);

        // Found by its load: it ends here.
        entry.loading = None;
        self.loads -= 1;
        entry.tried = Some(now);

        // Nothing is kept of a failed load: the value before it stays, and the next load with no reader waits. With no
        // value kept, no load has a reader to lack: nothing retries, and nothing is told.
        let kept = match outcome {
            Ok(kept) => kept,
            Err(error) => return Self::failed(entry, error, now),
        };

        entry.failed = None;

        let failure = entry.failure.take();
        // A value read for no time at all is not kept: only the readers of its load share it. While a `Changes`
        // follows the key, it is kept for its followers, who are told it, and a read still waits for a load.
        let replaced = if kept.policy.usable_for().is_zero() && !entry.is_followed() {
            entry.kept.take()
        } else {
            entry.kept.replace(kept)
        };

        Finished {
            replaced: (replaced, failure, entry.publish()),
            retry_in: None,
        }
    }

    /// The end of the load `load` of `entry`, which failed with `error`.
    fn failed(entry: &mut Entry<V>, error: Error, now: Instant) -> Finished<V> {
        let failure = entry
            .kept
            .is_some()
            .then(|| entry.failure.replace(error))
            .flatten();

        entry.failed = entry
            .kept
            .as_ref()
            .map(|kept| kept.policy.retry_after(entry.failed));

        // The deadline the key's worker sleeps until: a load the engine starts on its own. A load that only a read
        // starts is not one.
        let retry_in = entry.due(now).map(|due| due.saturating_duration_since(now));

        Finished {
            retry_in,
            replaced: (None, failure, entry.publish()),
        }
    }

    /// Clears the worker `worker` of `key`, dropped before its end: by its runtime, which stops, or by a panic. The key
    /// keeps its value, its window and its warm policy, and its next call starts a worker. The load it ran and the
    /// load asked for end with it: they are given back, to be dropped out of the lock. When its runtime `stopped`,
    /// and not by a panic, the followers that wait are woken, to give the key a worker on their own runtime.
    pub(crate) fn forget(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        worker: u64,
        stopped: bool,
        dropped: &mut Vec<Removed<K, V>>,
    ) -> Option<Ends<V>> {
        let at = self.own(hash, key, worker)?;
        let entry = self.entries.get_mut(at);

        entry.worker = None;
        entry.orphan_runs = false;

        if entry.loading.take().is_some() {
            self.loads -= 1;
        }

        let next = entry.next.take();

        // A follower that waits wakes and calls the key, which gives it a worker on the follower's runtime: its warm
        // reloads go on with no other call.
        if stopped && let Some(told) = &entry.told {
            told.send_modify(|_| ());
        }

        self.leave(at, dropped);
        next
    }
}

impl<K, V> Drop for Table<K, V> {
    fn drop(&mut self) {
        // The last handle of the cache dropped, in a caller or a worker: each key and value dropped on its own, its
        // `Drop` caught, so that one that panics leaves the others dropped and their readers answered.
        for removed in self.entries.drain() {
            crate::worker::dropped(removed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_of_a_century_or_more_never_comes() {
        let now = Instant::now();

        assert_eq!(
            after(now, NEVER - Duration::from_nanos(1)),
            now.checked_add(NEVER - Duration::from_nanos(1))
        );
        assert!(after(now, NEVER - Duration::from_nanos(1)).is_some());
        assert_eq!(after(now, NEVER), None);
        assert_eq!(after(now, Duration::MAX), None);
        assert_eq!(after(now, Duration::ZERO), Some(now));
    }
}
