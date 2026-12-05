//! The state of a shard's keys: one table per shard of a family, under its own lock, and the only place a key's state
//! lives.
//!
//! An [`Entry`] holds all of a key's state: the kept value, the running load, the load asked for (`next`), the end of
//! a `refresh_after` window, what follows the changes, and the record of its worker. A window and a warm reload are
//! deadlines in the entry, not tasks. What a key does next is decided here, under the lock: membership, loading and
//! eviction are never decided apart.
//!
//! The entry's worker acts on it (see [`crate::worker`]). A key has a worker only while it has something to do. An
//! entry dropped, by an invalidation, an eviction or its cache, wakes its worker, which then finds the entry gone and
//! exits. An invalidation while a load runs, with a load asked for, or of a followed key, moves the worker and the
//! followers to the key's new entry instead: the key's next load starts once the running one ends, so that a key has
//! one load at a time.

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

/// The longest wait after failed loads, unless `retry` is longer: a source down for an hour is tried again within 10
/// minutes of its return, whatever the policy. It caps the waits of failures alone, not a value's reloads.
pub(crate) const LONGEST: Duration = Duration::from_secs(600);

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

/// The load a read gave for the load it asks: its own input, held by that load alone.
pub(crate) type Own<V> = futures_util::future::BoxFuture<'static, Result<V, Error>>;

/// A load asked for: where it sends its outcome, and the read's own load when a read asked it.
pub(crate) struct Asked<V> {
    pub(crate) ends: Ends<V>,
    pub(crate) own: Option<Own<V>>,
}

impl<V> Asked<V> {
    fn new(own: Option<Own<V>>) -> Self {
        Self {
            ends: watch::Sender::new(None),
            own,
        }
    }
}

/// The end of a load, which its readers wait for.
pub(crate) type Done<V> = watch::Receiver<Option<Outcome<V>>>;

/// The state of a key as what follows its changes sees it: the value served when it was written, which is the value
/// kept unless it expired while the key fails, and the error of the last load when it failed. Never written but by
/// [`Entry::publish`], from the entry, under the table's lock: it is the entry's state, not a copy that each path
/// updates.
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

/// What the last follower of a key takes out, to be dropped out of the lock: the sender of its state, and the value of
/// a key of a cache of capacity zero.
pub(crate) type Left<V> = (Option<watch::Sender<Told<V>>>, Option<Arc<Kept<V>>>);

/// The table of a shard: its keys, least recently read first. A followed key is pinned out of that order: the bound
/// counts the keys that nobody follows, and an eviction never looks at a followed one.
pub(crate) struct Table<K, V> {
    entries: Keys<K, Entry<V>>,
    /// The keys nobody follows that it holds at most, but for those whose load runs or is about to start.
    capacity: usize,
    /// The ids of the loads and of the workers, unique in the shard, which a key never leaves: an orphan's ids never
    /// match a new entry's.
    ids: u64,
    /// The entries in the order whose load runs: a followed one is not counted. When every entry of the order but a
    /// new one loads, an eviction has nothing to look for, and when every entry but the one whose load ended loads, it
    /// has that one alone: a burst of loads past the bound does not scan the table for each new key, nor as each load
    /// ends.
    loads: usize,
}

/// All the state of one key.
pub(crate) struct Entry<V> {
    kept: Option<Arc<Kept<V>>>,
    /// The policy of no value that the entry's own last load asked, when it failed: with no value kept, a warm one is
    /// a standing demand, as the policy of a value kept is. The entry's, as `kept` is: an invalidation and an eviction
    /// drop it, an orphan never writes it, and a success ends it.
    cold: Option<Policy>,
    /// When the last load ended, whatever it gave: the loads with no reader start from it. The key's, which an
    /// invalidation keeps.
    tried: Option<Instant>,
    /// The wait after the last load, when it failed: the policy's `retry`, doubled at each failure in a row, up to
    /// `fresh` or [`LONGEST`], whichever is shorter, and never under `retry`. With no value kept, the policy is the
    /// one of no value. The key's, which an invalidation keeps and only a success ends.
    failed: Option<Duration>,
    loading: Option<Loading<V>>,
    /// The load asked for, by a refresh or a read, which the worker starts once it is free.
    next: Option<Asked<V>>,
    /// The end of a `refresh_after` window.
    window: Option<Instant>,
    worker: Option<Worker>,
    /// Its worker still runs the load of the entry an invalidation removed. Until that load ends, the entry is not
    /// evicted: a new entry of its key would start a second load beside it.
    orphan_runs: bool,
    /// The state told to what follows the changes, while something does, or until the table sees the last follower
    /// go.
    told: Option<watch::Sender<Told<V>>>,
    /// The error of the last load, when it failed, with or without a value kept.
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
    /// Until when it waits, asleep or during a load: `None` with no deadline, in a load or once made or roused.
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
    /// A follower: a key made is pinned at once, out of the order, so that it evicts nothing.
    Follow,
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
    Load {
        id: u64,
        ends: Ends<V>,
        own: Option<Own<V>>,
        /// What the load waits on beside its end, until its first wake: the expiry of a followed failing key's value,
        /// or nothing.
        until: Option<Instant>,
    },
    /// Sleeps until then, or until it is woken.
    Sleep(Instant),
    /// Exits: its key has nothing left to do, or is no longer its own.
    Exit,
}

/// What a load replaced: the value, the error and the state told before, whose `Drop`, the user's, runs out of the
/// lock. In a cache of capacity zero, the value is the load's own, which it does not keep.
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
    /// The end of a load whose key, or whose cache, is gone: it changes nothing.
    pub(crate) fn gone() -> Self {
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

    /// Whether a read at `now` gets this value at once: fresh or stale (Usable, in the model).
    pub(crate) fn usable(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < self.policy.usable_for()
    }

    /// When a read stops getting this value at once, `None` when never.
    pub(crate) fn usable_until(&self) -> Option<Instant> {
        after(self.at, self.policy.usable_for())
    }
}

impl<V> Entry<V> {
    fn new() -> Self {
        Self {
            kept: None,
            cold: None,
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
    pub(crate) fn read(
        &mut self,
        now: Instant,
        runtime: bool,
        own: &mut Option<Own<V>>,
    ) -> Found<V> {
        let Some(kept) = self.kept.clone() else {
            return self.join(runtime, own);
        };
        let age = now.saturating_duration_since(kept.at);

        if age < kept.policy.fresh_for() {
            return Found::Ready(kept);
        }

        if kept.usable(now) {
            // A running load reloads it already. After a failure, the reload waits.
            if self.loading.is_none() && self.reload_due().is_some_and(|due| due <= now) {
                self.next.get_or_insert_with(|| Asked::new(own.take()));
            }

            return Found::Ready(kept);
        }

        self.join(runtime, own)
    }

    /// Asks for a load, which starts once the running one ends, and gives its end.
    pub(crate) fn refresh(&mut self) -> Done<V> {
        self.ask(&mut None)
    }

    /// Asks for a load, with the read's own load when no other was asked, and gives its end.
    fn ask(&mut self, own: &mut Option<Own<V>>) -> Done<V> {
        self.next
            .get_or_insert_with(|| Asked::new(own.take()))
            .ends
            .subscribe()
    }

    /// Asks for a load at `end`, unless a window already waits: then this call joins it.
    pub(crate) fn refresh_after(&mut self, end: Instant) {
        self.window.get_or_insert(end);
    }

    /// A follower of the key's state, from the state as it is.
    fn follow(&mut self, now: Instant) -> watch::Receiver<Told<V>> {
        if self.told.is_none() {
            self.told = Some(watch::Sender::new(self.state(now)));
        }

        self.told.as_ref().expect("made above").subscribe()
    }

    /// The state as what follows the changes sees it at `now`: the value a read is served, and the failure.
    fn state(&self, now: Instant) -> Told<V> {
        let failing = self.failure.is_some();

        Told {
            kept: self
                .kept
                .clone()
                .filter(|kept| !failing || kept.usable(now)),
            failure: self.failure.clone(),
        }
    }

    /// Tells the entry's state at `now` to what follows its changes: the one place the state told is written, called
    /// after each change of its value or its failure, and by the worker at each of its wakes. The followers wake when
    /// the value served is another one, or none, the expiry of a failing key's value included, or when a failure starts
    /// or ends. Called again with nothing changed, it wakes no one. No user code runs here: the state replaced is given
    /// back, to be dropped out of the lock.
    fn publish(&self, now: Instant) -> Option<Told<V>> {
        let told = self.told.as_ref()?;
        let mut state = Some(self.state(now));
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
        let runs = self.runs();
        let Some(worker) = &mut self.worker else {
            return false;
        };

        let sooner = match worker.until {
            Some(until) => due.is_none_or(|due| due < until),
            // A load that waits with no deadline: an expiry to tell during it.
            None => due.is_some() && runs,
        };

        if sooner {
            worker.until = None;
            worker.wake.notify_one();
        }

        true
    }

    /// The end of the running load, else of the load asked for, which this read asks for when no other did.
    fn join(&mut self, runtime: bool, own: &mut Option<Own<V>>) -> Found<V> {
        if let Some(loading) = &self.loading {
            return Found::Wait(loading.done.clone());
        }

        // With no worker and no runtime, nothing would run the load.
        if !runtime && self.worker.is_none() {
            return Found::NoRuntime;
        }

        Found::Wait(self.ask(own))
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
    /// failed, and never sooner than [`WARM_FLOOR`] after it, a wait of zero included. A followed value fresh for no
    /// time is reloaded only while it is failing. A key with no value, followed or whose own last load failed by a
    /// warm policy of no value, is loaded `now` when no load of its entry ended yet, else at the end of its wait, never
    /// sooner than the floor.
    fn warm_due(&self, now: Instant) -> Option<Instant> {
        // A follower or a warm policy is a standing demand for the value: a key with no value loads until it keeps one.
        let Some(kept) = self.kept.as_ref() else {
            if !self.is_followed() && !self.cold.is_some_and(|cold| cold.is_warm()) {
                return None;
            }

            let Some(tried) = self.tried else {
                return Some(now);
            };

            // A century or more, or past the end of the clock: never due.
            return after(tried, self.failed.unwrap_or_default().max(WARM_FLOOR));
        };
        let fresh = kept.policy.fresh_for();

        if !kept.policy.is_warm() && !self.is_followed() {
            return None;
        }

        let wait = match self.failed {
            Some(wait) => wait,
            // A `fresh` of zero is never warm: such a value has no time to be reloaded ahead in. A followed one that is
            // failing still retries, as a follower is a standing demand for a value that loads.
            None if fresh.is_zero() => return None,
            None => fresh - fresh / 10,
        };

        // Never sooner than the floor after the last load: a tiny `fresh` would load back to back with no reader.
        // A century or more, or past the end of the clock: never due.
        after(self.tried?, wait.max(WARM_FLOOR))
    }

    /// Whether a `Changes` follows the key: then it is reloaded as a warm key is, and pinned out of the order, until
    /// the table sees the last one go. Written under the lock alone, by [`Table::follow`] and [`Table::unfollow`], so
    /// that the pin and the count of the loads agree with it.
    fn is_followed(&self) -> bool {
        self.told.is_some()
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

    /// When the value of a followed, failing key stops being served: its followers are then told the failure.
    fn expires(&self, now: Instant) -> Option<Instant> {
        if !self.is_followed() || self.failure.is_none() {
            return None;
        }

        self.kept
            .as_ref()?
            .usable_until()
            .filter(|expires| *expires > now)
    }

    /// When the key's worker wakes: what is due, or the expiry its followers are told. While a load runs, the expiry
    /// alone: the next load waits for its end.
    fn until(&self, now: Instant) -> Option<Instant> {
        if self.runs() {
            return self.expires(now);
        }

        [self.due(now), self.expires(now)]
            .into_iter()
            .flatten()
            .min()
    }

    /// Whether the entry's worker runs a load: the entry's own, or its orphan's.
    fn runs(&self) -> bool {
        self.loading.is_some() || self.orphan_runs
    }

    /// When the key has something to do: now for a load asked for, else the window's end or the warm reload.
    fn due(&self, now: Instant) -> Option<Instant> {
        if self.next.is_some() {
            return Some(now);
        }

        [self.window, self.warm_due(now)]
            .into_iter()
            .flatten()
            .min()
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
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: Keys::new(),
            capacity,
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
    /// read past the capacity. A key made takes `key`; one found leaves it to the caller, to drop out of the lock.
    pub(crate) fn entry(
        &mut self,
        hash: u64,
        key: &mut Option<K>,
        touch: Touch,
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
            (Some(at), Touch::Follow | Touch::Other) => Some(at),
            (None, Touch::ReadFound) => None,
            (None, Touch::Follow) => {
                let key = Arc::new(key.take().expect("a key to store"));
                let at = self.entries.insert(hash, key, Entry::new());

                self.entries.pin(at);
                Some(at)
            }
            (None, Touch::Read | Touch::Other) => {
                let key = Arc::new(key.take().expect("a key to store"));
                let at = self.entries.insert(hash, key, Entry::new());

                self.evict(Some(at), None, dropped);
                Some(at)
            }
        }
    }

    pub(crate) fn get_mut(&mut self, at: At) -> &mut Entry<V> {
        self.entries.get_mut(at)
    }

    /// A follower of the entry at `at`, found or made by [`Touch::Follow`]: the key is pinned out of the order, and its
    /// load, when one runs, no longer counted among the order's.
    pub(crate) fn follow(&mut self, at: At) -> watch::Receiver<Told<V>> {
        let followed = self.entries.get_mut(at).follow(Instant::now());

        if !self.entries.is_pinned(at) {
            if self.entries.get(at).loading.is_some() {
                self.loads -= 1;
            }

            self.entries.pin(at);
        }

        followed
    }

    /// Evicts the keys least recently read past the capacity, but `new`, the key just made, and the keys whose load
    /// runs or is about to start: their readers and a new read would get two loads. Run as a key is made, with `new`,
    /// as each load ends, with `ended`, the key whose load it was, and as a key's last follower goes, so that the table
    /// is past its bound only by the keys that load, the followed keys and the key just made. The followed keys are
    /// out of the order: neither the bound nor the walk counts them.
    fn evict(&mut self, new: Option<At>, ended: Option<At>, dropped: &mut Vec<Removed<K, V>>) {
        if self.entries.ordered() <= self.capacity {
            return;
        }

        let idle = self.entries.ordered() - self.loads - usize::from(new.is_some());

        debug_assert!(
            idle > 1
                || self.loads
                    == self
                        .entries
                        .oldest_first()
                        .filter(|&at| self.entries.get(at).loading.is_some())
                        .count(),
            "the count of the loads that run"
        );

        // Every entry but `new` loads: none can be evicted, and a burst of new keys does not scan the table for each.
        if idle == 0 {
            return;
        }

        // Every entry but `ended` loads: it is the one to look at, and the loads of a burst, as each ends, do not scan
        // the table for it. A followed `ended` is out of the order: the idle entry is another one.
        if let Some(ended) = ended
            && idle == 1
            && !self.entries.is_pinned(ended)
        {
            if self.evictable(ended) {
                dropped.push(self.entries.remove(ended));
            }

            return;
        }

        while self.entries.ordered() > self.capacity {
            let oldest = self
                .entries
                .oldest_first()
                .find(|&at| Some(at) != new && self.evictable(at));
            let Some(oldest) = oldest else { break };

            dropped.push(self.entries.remove(oldest));
        }
    }

    /// Whether the entry at `at`, in the order, may be evicted: no load runs on it, its orphan's included, and no load
    /// is asked of a worker. A load asked for with no worker waits for a runtime: evicted, it ends for whoever awaits
    /// it. A followed key is out of the order, and stays, as its followers' demand for its value.
    fn evictable(&self, at: At) -> bool {
        let entry = self.entries.get(at);

        debug_assert!(!entry.is_followed(), "a followed key is out of the order");

        entry.loading.is_none()
            && !entry.orphan_runs
            && (entry.next.is_none() || entry.worker.is_none())
    }

    /// Removes the entry at `at`, for an invalidation: its value, its window and its warm reloads go to `dropped`. Its
    /// running load becomes an orphan, which answers its readers and keeps nothing, but whose end and failure are the
    /// key's. A load asked for still runs: it is the first load of the key's new entry, which keeps it. What follows
    /// its changes stays with the new entry, told the state with no value, and a followed key with no value reloads.
    /// The key keeps its failure, when its last load ended and its wait: they are the key's, not its value's, so that
    /// its reload waits the floor after its last load, or its wait when it is failing. While the orphan runs, the key's
    /// new entry keeps its worker, so that a load asked for after the invalidation starts once the orphan ends, and so
    /// that the orphan finds the entry whose history it writes. The state told before goes to `told`, to be dropped
    /// out of the lock.
    pub(crate) fn remove(
        &mut self,
        at: At,
        inner: &Arc<Inner<K, V>>,
        dropped: &mut Vec<Removed<K, V>>,
        told: &mut Vec<Told<V>>,
        spawns: &mut Vec<Spawn<K, V>>,
    ) {
        // In place: the key keeps its place among the keys read, as an invalidation is not a read.
        let entry = self.entries.get_mut(at);
        let mut removed = std::mem::replace(entry, Entry::new());
        let loaded = removed.loading.take().is_some();

        if loaded && !self.entries.is_pinned(at) {
            self.loads -= 1;
        }

        let runs = loaded || removed.orphan_runs;
        let orphan_runs = runs && removed.worker.is_some();
        let (_, key) = self.entries.key(at);
        let key = Arc::clone(key);

        if removed.next.is_some() || orphan_runs || removed.is_followed() {
            let entry = self.entries.get_mut(at);

            entry.next = removed.next.take();
            entry.worker = removed.worker.take();
            entry.orphan_runs = orphan_runs;
            // The key's own: its wait and its floor go on, and only a success ends them. The entry's own go: its value,
            // and the demand of its policy of no value.
            entry.tried = removed.tried;
            entry.failed = removed.failed;
            entry.failure = removed.failure.take();
            entry.told = removed.told.take();
            told.extend(entry.publish(Instant::now()));
            spawns.extend(self.settle(at, inner));
        } else {
            dropped.push(self.entries.remove(at));
        }

        dropped.push((key, removed));
    }

    /// Every key, followed or not, for an invalidation of them all.
    pub(crate) fn all(&self) -> Vec<At> {
        self.entries.all().collect()
    }

    /// The keys as they are stored, for an invalidation that chooses among them out of the lock.
    pub(crate) fn keys(&self) -> Vec<(u64, Arc<K>)> {
        self.entries
            .all()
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
        let due = entry.until(now);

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
    /// policy, and back in the order as the key read last. In a cache of capacity zero, it gives up its value. Its
    /// worker, which slept until a follower's warm reload, wakes to decide again, and an entry left with nothing is
    /// removed. A table past its bound then evicts: the key counts toward it again. It spawns nothing: it runs as a
    /// follower drops. What it takes out is given back, to be dropped out of the lock.
    ///
    /// A follower dropped while its thread unwinds removes nothing, evicts nothing and gives up no value: the `Drop` of
    /// a value or of an error would run there, where one that panics aborts. The next new key or the next end of a load
    /// evicts then, the next load of the key drops its value, and its worker removes an entry left with nothing. A key
    /// with no worker, made where no runtime runs, keeps its entry, empty or with its value in a cache of capacity zero,
    /// until an eviction picks it: back in the order as the key read last, it counts toward the bound.
    pub(crate) fn unfollow(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        dropped: &mut Vec<Removed<K, V>>,
    ) -> Left<V> {
        let Some(at) = self.entries.find_same(hash, key) else {
            return (None, None);
        };
        let entry = self.entries.get_mut(at);
        let told = entry.told.take_if(|told| told.receiver_count() == 0);
        let last = told.is_some();
        let unwinding = std::thread::panicking();
        let kept = (last && self.capacity == 0 && !unwinding)
            .then(|| entry.kept.take())
            .flatten();
        let due = entry.until(Instant::now());

        entry.rouse(due);

        if last {
            if entry.loading.is_some() {
                self.loads += 1;
            }

            self.entries.unpin(at);
        }

        // Neither leaves nor evicts while the thread unwinds: what they take out would drop there.
        if unwinding {
            return (told, kept);
        }

        self.leave(at, dropped);

        if last {
            self.evict(None, None, dropped);
        }

        (told, kept)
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
        // The worker is free: the load it ran has ended. The end of an orphan's load leaves the entry one that the
        // capacity may evict, as the end of any load does.
        if mem::take(&mut self.entries.get_mut(at).orphan_runs) {
            self.evict(None, Some(at), dropped);

            if self.entries.find_same(hash, key) != Some(at) {
                return Step::Exit;
            }
        }

        let id = self.ids;
        let entry = self.entries.get_mut(at);

        // A worker that wakes past the expiry of a failing key's value, at it or late, tells it first. The state it
        // replaced holds the entry's own value and error: no user code runs as it drops.
        drop(entry.publish(now));

        let asked = if let Some(next) = entry.next.take() {
            // A window that has ended is this load too: its events came before it starts.
            if entry.window.is_some_and(|end| end <= now) {
                entry.window = None;
            }

            Some(next)
        } else if entry.window.is_some_and(|end| end <= now) {
            entry.window = None;
            Some(Asked::new(None))
        } else if entry.warm_due(now).is_some_and(|due| due <= now) {
            Some(Asked::new(None))
        } else {
            None
        };

        if let Some(Asked { ends, own }) = asked {
            self.ids += 1;
            entry.loading = Some(Loading {
                id,
                done: ends.subscribe(),
            });

            // What the load waits on beside its end: the expiry of a followed failing key's value, or nothing.
            let until = entry.until(now);

            if let Some(own) = &mut entry.worker {
                own.until = until;
            }

            if !self.entries.is_pinned(at) {
                self.loads += 1;
            }

            return Step::Load {
                id,
                ends,
                own,
                until,
            };
        }

        match entry.until(now) {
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

    /// A wake of the worker `worker` of `key` while its load runs: the state told at `now`, then what the load waits on
    /// beside its end, recorded for [`Entry::rouse`]: the expiry of a followed failing key's value, or nothing. The
    /// state replaced holds the entry's own value and error: no user code runs as it drops.
    pub(crate) fn waits(&mut self, hash: u64, key: &Arc<K>, worker: u64) -> Option<Instant> {
        let now = Instant::now();
        let at = self.own(hash, key, worker)?;
        let entry = self.entries.get_mut(at);

        drop(entry.publish(now));

        let until = entry.until(now);

        if let Some(own) = &mut entry.worker {
            own.until = until;
        }

        until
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

    /// Keeps what the load `load` of `key`, run by `worker`, gave, when it is still the entry's load: invalidated while
    /// it ran, it is an orphan, which keeps nothing but writes the key's history. Then the table past its bound evicts,
    /// this key among the others, and the state of the key, when it stays, is told to what follows its changes. `cold`
    /// is the policy of no value, asked after each failed load.
    #[expect(
        clippy::too_many_arguments,
        reason = "the load's key, its worker, its id and what it gave, each read once by its one caller"
    )]
    pub(crate) fn finish(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        worker: u64,
        load: u64,
        outcome: Outcome<V>,
        cold: Option<Policy>,
        now: Instant,
        dropped: &mut Vec<Removed<K, V>>,
    ) -> Finished<V> {
        let found = self.entries.find_same(hash, key).filter(|&at| {
            self.entries
                .get(at)
                .loading
                .as_ref()
                .is_some_and(|loading| loading.id == load)
        });
        let Some(at) = found else {
            return self.orphaned(hash, key, worker, outcome, cold, now);
        };
        let entry = self.entries.get_mut(at);

        // Found by its load: it ends here.
        entry.loading = None;
        entry.tried = Some(now);

        if !self.entries.is_pinned(at) {
            self.loads -= 1;
        }

        let entry = self.entries.get_mut(at);

        let failed = outcome.is_err();
        let replaced = match outcome {
            // Every value is kept, one usable for no time as an expired one: a read loads again. A cache of capacity
            // zero keeps a followed key's, as the bound counts the keys nobody follows.
            Ok(kept) if self.capacity > 0 || entry.is_followed() => {
                entry.failed = None;
                entry.cold = None;
                (entry.kept.replace(kept), entry.failure.take())
            }
            // A cache of capacity zero keeps no other value, even for a key that stays past the bound for the load
            // asked of it: its readers have their answer, and the next read sees no value. The value before goes too,
            // one that a follower dropped while its thread unwound left. `kept` is the load's own, whose outcome its
            // worker still holds: this handle is not the last, and no user code runs as it goes.
            Ok(kept) => {
                entry.failed = None;
                entry.cold = None;
                drop(kept);
                (entry.kept.take(), entry.failure.take())
            }
            // Nothing is kept of a failed load: the value before it stays, and the next load with no reader waits. In
            // a cache of capacity zero, a key nobody follows keeps none.
            Err(error) => {
                let cold =
                    cold.expect("the worker asks the policy of no value after each failed load");
                let failure = Self::failed(entry, error, cold);

                // The entry's own load: its demand, which an orphan's failure never writes.
                entry.cold = Some(cold);

                let before = (self.capacity == 0 && !entry.is_followed())
                    .then(|| entry.kept.take())
                    .flatten();

                (before, failure)
            }
        };

        self.evict(None, Some(at), dropped);

        // Evicted: nothing followed the key, and nothing is told.
        let Some(entry) = self
            .entries
            .find_same(hash, key)
            .map(|at| self.entries.get(at))
        else {
            return Finished {
                replaced: (replaced.0, replaced.1, None),
                retry_in: None,
            };
        };
        // After a failure, the deadline the key's worker sleeps until: a load the engine starts on its own. A load that
        // only a read starts is not one.
        let retry_in = failed
            .then(|| entry.due(now))
            .flatten()
            .map(|due| due.saturating_duration_since(now));

        Finished {
            replaced: (replaced.0, replaced.1, entry.publish(now)),
            retry_in,
        }
    }

    /// The end of an orphan, the load of a value invalidated while it ran, found by its worker: the key's entry keeps
    /// that worker until the orphan ends. It keeps nothing, but its end and its failure are the key's, as any load's:
    /// the floor after the last load and the wait hold however often the key is invalidated, and a success ends the
    /// wait. Its worker evicts at its next step, as the orphan's end leaves the entry evictable.
    fn orphaned(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        worker: u64,
        outcome: Outcome<V>,
        cold: Option<Policy>,
        now: Instant,
    ) -> Finished<V> {
        let Some(at) = self
            .own(hash, key, worker)
            .filter(|&at| self.entries.get(at).orphan_runs)
        else {
            return Finished::gone();
        };
        let entry = self.entries.get_mut(at);

        entry.tried = Some(now);

        let failed = outcome.is_err();
        let (kept, failure) = match outcome {
            // The load's own value, given back to be dropped out of the lock.
            Ok(kept) => {
                entry.failed = None;
                (Some(kept), entry.failure.take())
            }
            Err(error) => {
                let cold =
                    cold.expect("the worker asks the policy of no value after each failed load");

                (None, Self::failed(entry, error, cold))
            }
        };
        let retry_in = failed
            .then(|| entry.due(now))
            .flatten()
            .map(|due| due.saturating_duration_since(now));

        Finished {
            replaced: (kept, failure, entry.publish(now)),
            retry_in,
        }
    }

    /// The end of a load of `entry` that failed with `error`: the key is failing, its error replaced and given back.
    /// Its wait, the key's own, doubles from the wait before it, by the policy of the value kept, else by `cold`, the
    /// policy of no value, so that one rule holds whatever the key's state and its followers.
    fn failed(entry: &mut Entry<V>, error: Error, cold: Policy) -> Option<Error> {
        let policy = entry.kept.as_ref().map_or(cold, |kept| kept.policy);

        entry.failed = Some(policy.retry_after(entry.failed));
        entry.failure.replace(error)
    }

    /// Clears the worker `worker` of `key`, dropped before its end: by its runtime, which stops, or by a panic. The key
    /// keeps its value, its window and its followers, and with any of them its wait and the demand of its policy of no
    /// value: a key left with none of them is removed. Its next call starts a worker. The load it ran and the
    /// load asked for end with it: they are given back, to be dropped out of the lock. When its runtime `stopped`,
    /// and not by a panic, the followers that wait are woken, to give the key a worker on their own runtime.
    pub(crate) fn forget(
        &mut self,
        hash: u64,
        key: &Arc<K>,
        worker: u64,
        stopped: bool,
        dropped: &mut Vec<Removed<K, V>>,
    ) -> Option<Asked<V>> {
        let at = self.own(hash, key, worker)?;
        let entry = self.entries.get_mut(at);

        entry.worker = None;
        entry.orphan_runs = false;

        if entry.loading.take().is_some() && !self.entries.is_pinned(at) {
            self.loads -= 1;
        }

        let entry = self.entries.get_mut(at);
        let next = entry.next.take();

        // A follower that waits wakes and calls the key, which gives it a worker on the follower's runtime: its warm
        // reloads go on with no other call.
        if stopped && let Some(told) = &entry.told {
            told.send_modify(|_| ());
        }

        self.leave(at, dropped);

        // Its load ended with its worker: the table past its bound evicts. Not after a panic: the guard runs as the
        // worker unwinds, where a `Drop` of an evicted key that panics would abort. The next new key or the next end
        // of a load evicts then.
        if stopped {
            self.evict(None, None, dropped);
        }

        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Model: Never.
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
