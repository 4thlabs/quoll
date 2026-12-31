//! The model of `docs/cache.md`, checked: random sequences of calls and events run on a real cache, on paused time,
//! in a `current_thread` runtime, and after each step the cache is compared with a reference model of each key's
//! state. The comparison covers the loads it started and runs (holds 1 and 8), what each reader got (holds 2), what
//! each follower was told (rule F, holds 3), and how many worker tasks are alive (holds 5). The capacity (holds 6
//! and 7) shows through the keys that load again. The model checks holds 7 on itself. A follower never ends here: its
//! key is never evicted nor removed while it follows, and the cache is not dropped.
//!
//! The loads are the test's: each one waits for the test to end it, with a value, an error, an error whose `Display`
//! panics, or a panic. A load never ended is a load that stalls. The steps are the calls `get`, `get_with`, whose own
//! load is tagged with its reader, `refresh` (awaited or not, on or off a runtime), `refresh_after`, `changes` (polled
//! at once or one step later), a `Changes` dropped, `invalidate` and `invalidate_all`, and the events: a load's end,
//! time advanced, and a refresh from a second runtime that nothing drives, which then stops. The model also checks
//! whose load each load is, a read's own or the cache's, and how many own loads are alive.
//!
//! The seed is fixed: `MODEL_SEED`, 167 by default. `MODEL_CASES` sets the number of cases, 2 000 by default: a run
//! of 20 000 cases or more, with other seeds, is a command for a release:
//!
//! ```text
//! MODEL_CASES=20000 MODEL_SEED=9 cargo test --release -p quoll-cache --test model
//! ```
//!
//! Not covered: a cache dropped (row 13), tags and predicates (row 12 as `invalidate`), the `WARN` and its
//! `retry_in`, `Hash`, `Eq` and `Clone` that panic, several runtimes driven at once, and real threads.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use proptest::prelude::*;
use proptest::strategy::Union;
use proptest::test_runner::{Config, RngSeed};
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};
use quoll_cache::{Cache, Expiry, Policy};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const KEYS: u8 = 3;
const NEVER: Duration = Duration::from_secs(100 * 365 * 24 * 3600);
const FLOOR: Duration = Duration::from_millis(100);
const RETRY: Duration = Duration::from_secs(2);

// The inputs.

/// A policy as the model reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rules {
    fresh: Duration,
    stale: Duration,
    warm: bool,
    retry: Duration,
}

const fn rules(fresh: Duration, stale: Duration, warm: bool, retry: Duration) -> Rules {
    // `warm()` on a `fresh` of zero is not warm.
    Rules {
        fresh,
        stale,
        warm: warm && !fresh.is_zero(),
        retry,
    }
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

const fn millis(n: u64) -> Duration {
    Duration::from_millis(n)
}

const ZERO: Duration = Duration::ZERO;

/// The longest wait after failed loads, unless `retry` is longer.
const LONGEST: Duration = secs(600);

/// The policies a load gives its value, by index.
const POLICIES: [Rules; 10] = [
    rules(secs(10), ZERO, false, RETRY),
    rules(secs(10), secs(20), false, RETRY),
    rules(secs(10), ZERO, true, RETRY),
    rules(ZERO, ZERO, false, RETRY),
    rules(ZERO, secs(5), false, RETRY),
    rules(secs(1), ZERO, true, ZERO),
    rules(secs(10), secs(20), false, secs(1)),
    rules(Duration::MAX, ZERO, false, RETRY),
    rules(millis(50), ZERO, true, RETRY),
    rules(secs(10), Duration::MAX, true, RETRY),
];

/// The policy of each key with no value, by index into `POLICIES`: a wait capped at `fresh`, a wait of zero, and a
/// wait capped at `LONGEST` alone.
const COLD: [usize; KEYS as usize] = [0, 5, 7];

const ADVANCES: [Duration; 11] = [
    millis(1),
    millis(50),
    millis(100),
    millis(900),
    secs(1),
    secs(2),
    secs(5),
    secs(9),
    secs(10),
    secs(30),
    secs(3600),
];

const WINDOWS: [Duration; 5] = [ZERO, millis(1), millis(250), secs(5), NEVER];

impl Rules {
    fn quoll(self) -> Policy {
        let policy = Policy::fresh(self.fresh)
            .stale(self.stale)
            .retry(self.retry);

        if self.warm { policy.warm() } else { policy }
    }

    fn usable(self) -> Duration {
        self.fresh.saturating_add(self.stale)
    }

    /// Wait: `retry`, doubled at each failure in a row, up to `fresh` or `LONGEST`, whichever is shorter, and never
    /// under `retry`.
    fn retry_after(self, before: Option<Duration>) -> Duration {
        before
            .map_or(self.retry, |wait| wait.saturating_mul(2))
            .min(self.fresh.min(LONGEST))
            .max(self.retry)
    }

    /// The longest wait after failed loads.
    fn longest(self) -> Duration {
        self.fresh.min(LONGEST).max(self.retry)
    }
}

fn after(at: Duration, wait: Duration) -> Option<Duration> {
    if wait >= NEVER {
        None
    } else {
        at.checked_add(wait)
    }
}

/// How a load ends.
#[derive(Clone, Copy, Debug)]
enum End {
    Ok {
        content: u8,
        policy: u8,
    },
    Err,
    /// An error whose `Display` panics: only a `WARN` shows it.
    ErrBadDisplay,
    Panic,
}

#[derive(Clone, Debug)]
enum Op {
    Get(u8),
    /// A `get_with`, whose own load is tagged with its reader.
    GetWith(u8),
    Refresh {
        key: u8,
        awaited: bool,
        off: bool,
    },
    RefreshAfter {
        key: u8,
        window: u8,
    },
    /// `lazy`: the follower's first `next()` comes after the next step.
    Follow {
        key: u8,
        off: bool,
        lazy: bool,
    },
    Unfollow(usize),
    /// A refresh from a second runtime, which nothing drives: the worker it starts there never runs.
    RefreshOnB(u8),
    /// That runtime stops, and drops the workers it holds.
    StopB,
    Invalidate(u8),
    InvalidateAll,
    End {
        key: u8,
        end: End,
    },
    Advance(u8),
}

// The reference model.

/// What a reader got, by the model's load ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Got {
    Val(u64),
    Failed,
    Panicked,
    Dropped,
    NoRuntime,
    Other,
}

/// What a follower was told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Told {
    Val(u64),
    Err(Got),
    End,
}

#[derive(Clone, Copy, Debug)]
struct Kept {
    load: u64,
    content: u8,
    policy: Rules,
    at: Duration,
}

#[derive(Clone, Debug, PartialEq)]
enum Seen {
    Nothing,
    Value(u64, u8),
    Failure,
}

#[derive(Clone, Debug)]
struct Follower {
    key: u8,
    log: Vec<Told>,
    alive: bool,
    seen: Seen,
}

#[derive(Clone, Debug, Default)]
struct Entry {
    kept: Option<Kept>,
    /// The policy of no value of the entry's own last load, when it failed: not the key's history, so an invalidation
    /// drops it and an orphan never writes it.
    cold: Option<Rules>,
    tried: Option<Duration>,
    failed: Option<Duration>,
    /// The error of the last load, when it failed, with or without a value kept.
    failure: Option<Got>,
    /// The policy that gave `failed`.
    wait_by: Option<Rules>,
    loading: Option<u64>,
    /// The load asked for, and the readers that wait for it.
    asked: Option<Vec<usize>>,
    /// The reader whose own load the asked load runs, when a `get_with` asked it.
    asked_by: Option<usize>,
    window: Option<Duration>,
    worker: bool,
    /// Its worker was spawned on the runtime that nothing drives.
    on_b: bool,
    orphan_runs: bool,
    followers: Vec<usize>,
}

#[derive(Clone, Debug)]
struct Load {
    key: u8,
    awaiters: Vec<usize>,
    /// The reader whose own load this is, else the cache's.
    by: Option<usize>,
}

#[derive(Clone, Debug)]
struct Model {
    now: Duration,
    cap: usize,
    /// The keys, least recently read first.
    order: Vec<u8>,
    entries: BTreeMap<u8, Entry>,
    loads: BTreeMap<u64, Load>,
    next_load: u64,
    started: [u32; KEYS as usize],
    readers: Vec<Option<Got>>,
    followers: Vec<Follower>,
    /// The keys a follower called since the last settle.
    calls: Vec<u8>,
    /// The followers whose first `next()` comes after the next step.
    lazy: Vec<usize>,
    earlier: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Rt {
    Off,
    Main,
    B,
}

#[derive(Clone, Copy, PartialEq)]
enum Touch {
    Read,
    /// A follower: the key made is followed at once, and evicts nothing.
    Follow,
    Other,
}

impl Model {
    fn new(cap: usize) -> Self {
        Self {
            now: ZERO,
            cap,
            order: Vec::new(),
            entries: BTreeMap::new(),
            loads: BTreeMap::new(),
            next_load: 0,
            started: [0; KEYS as usize],
            readers: Vec::new(),
            followers: Vec::new(),
            calls: Vec::new(),
            lazy: Vec::new(),
            earlier: Vec::new(),
        }
    }

    fn followed(&self, entry: &Entry) -> bool {
        entry.followers.iter().any(|&f| self.followers[f].alive)
    }

    fn reload_due(entry: &Entry) -> Option<Duration> {
        let kept = entry.kept?;

        after(entry.tried?, entry.failed.unwrap_or(kept.policy.fresh))
    }

    fn warm_due(&self, entry: &Entry) -> Option<Duration> {
        // Warm, Reload time: a key with no value, followed or whose own last load failed by a warm policy of no value,
        // loads now when no load of its entry ended, else at the end of its wait, never under 100 ms.
        let Some(kept) = entry.kept else {
            if !self.followed(entry) && !entry.cold.is_some_and(|cold| cold.warm) {
                return None;
            }

            let Some(tried) = entry.tried else {
                return Some(self.now);
            };

            return after(tried, entry.failed.unwrap_or_default().max(FLOOR));
        };
        let fresh = kept.policy.fresh;
        // Warm: a followed value fresh for no time is warm while it is failing alone.
        let warm = kept.policy.warm
            || (self.followed(entry) && (!fresh.is_zero() || entry.failed.is_some()));

        if !warm {
            return None;
        }

        // Reload time: 9/10 of `fresh`, or the wait when failing, and never under 100 ms.
        let wait = entry.failed.unwrap_or(fresh - fresh / 10);

        after(entry.tried?, wait.max(FLOOR))
    }

    fn due(&self, entry: &Entry) -> Option<Duration> {
        if entry.asked.is_some() {
            return Some(self.now);
        }

        [entry.window, self.warm_due(entry)]
            .into_iter()
            .flatten()
            .min()
    }

    fn is_empty(&self, entry: &Entry) -> bool {
        entry.kept.is_none()
            && entry.loading.is_none()
            && entry.asked.is_none()
            && entry.window.is_none()
            && !entry.worker
            && !self.followed(entry)
    }

    /// The keys that the capacity counts: those nobody follows.
    fn unfollowed(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| !self.followed(entry))
            .count()
    }

    /// Evictable: no running load, no orphan, no asked load whose worker exists, and no follower.
    fn evictable(&self, entry: &Entry) -> bool {
        entry.loading.is_none()
            && !entry.orphan_runs
            && (entry.asked.is_none() || !entry.worker)
            && !self.followed(entry)
    }

    fn remove_entry(&mut self, k: u8) -> Entry {
        self.order.retain(|&o| o != k);
        self.entries.remove(&k).expect("an entry")
    }

    fn evicted(&mut self, k: u8) {
        let entry = self.remove_entry(k);

        // The asked load goes, a read's own load with it. No follower is alive: a followed key is not evictable.
        for r in entry.asked.unwrap_or_default() {
            self.readers[r] = Some(Got::Dropped);
        }
    }

    fn entry_for(&mut self, k: u8, touch: Touch) {
        if self.entries.contains_key(&k) {
            if touch == Touch::Read {
                self.order.retain(|&o| o != k);
                self.order.push(k);
            }

            return;
        }

        self.entries.insert(k, Entry::default());
        self.order.push(k);

        if touch != Touch::Follow {
            self.evict(Some(k));
        }
    }

    /// Row 19: past the capacity, which counts the keys nobody follows, the oldest evictable key goes, but `new`, the
    /// key just made.
    fn evict(&mut self, new: Option<u8>) {
        while self.unfollowed() > self.cap {
            let oldest = self
                .order
                .iter()
                .copied()
                .find(|&k| Some(k) != new && self.evictable(&self.entries[&k]));
            let Some(oldest) = oldest else { break };

            self.evicted(oldest);
        }
    }

    /// Wait, after each step: a key is failing exactly while it has a wait, which is never under the `retry` of the
    /// policy that gave it, nor over the longest wait of that policy. The cache's loads follow these waits, which the
    /// loads started check at each step.
    fn waits(&self) {
        for (k, entry) in &self.entries {
            assert_eq!(
                entry.failed.is_some(),
                entry.failure.is_some(),
                "key {k}: a wait exactly while failing"
            );

            if let (Some(wait), Some(policy)) = (entry.failed, entry.wait_by) {
                assert!(
                    policy.retry <= wait && wait <= policy.longest(),
                    "key {k}: a wait of {wait:?} for {policy:?}"
                );
            }
        }
    }

    /// Holds 7: past the capacity, every key nobody follows loads or is about to, but the one made last.
    fn bounded(&self) {
        let evictable = self
            .entries
            .values()
            .filter(|entry| self.evictable(entry))
            .count();

        assert!(
            self.unfollowed() <= self.cap || evictable <= 1,
            "the model holds {} keys nobody follows past a capacity of {}, {evictable} of them evictable",
            self.unfollowed(),
            self.cap
        );
    }

    fn settle(&mut self, k: u8, rt: Rt) {
        let Some(entry) = self.entries.get(&k) else {
            return;
        };

        if !entry.worker && rt != Rt::Off && self.due(entry).is_some() {
            let entry = self.entries.get_mut(&k).expect("found");

            entry.worker = true;
            entry.on_b = rt == Rt::B;
        }
    }

    fn start(&mut self, k: u8, awaiters: Vec<usize>, by: Option<usize>) {
        let id = self.next_load;

        self.next_load += 1;
        self.loads.insert(
            id,
            Load {
                key: k,
                awaiters,
                by,
            },
        );
        self.entries.get_mut(&k).expect("an entry").loading = Some(id);
        self.started[k as usize] += 1;
    }

    /// Each free worker takes its step.
    fn pump(&mut self) {
        loop {
            let keys: Vec<u8> = self.entries.keys().copied().collect();

            for k in keys {
                let entry = &self.entries[&k];

                if !entry.worker || entry.on_b || entry.loading.is_some() || entry.orphan_runs {
                    continue;
                }

                let now = self.now;
                let warm = self.warm_due(entry);
                let due = self.due(entry);
                let entry = self.entries.get_mut(&k).expect("found");

                // Row 14: the asked load runs the read's own load when a `get_with` asked it, else the cache's.
                if let Some(asked) = entry.asked.take() {
                    let by = entry.asked_by.take();

                    if entry.window.is_some_and(|end| end <= now) {
                        entry.window = None;
                    }

                    self.start(k, asked, by);
                } else if entry.window.is_some_and(|end| end <= now) {
                    entry.window = None;
                    self.start(k, Vec::new(), None);
                } else if warm.is_some_and(|due| due <= now) {
                    self.start(k, Vec::new(), None);
                } else if due.is_none() {
                    entry.worker = false;

                    if self.is_empty(&self.entries[&k]) {
                        self.remove_entry(k);
                    }
                }
            }

            // Each follower told something calls its key again, from its next `next()`.
            if self.calls.is_empty() {
                return;
            }

            for k in std::mem::take(&mut self.calls) {
                self.settle(k, Rt::Main);
            }
        }
    }

    /// Rule F: what the state tells follower `f`. It is told the value a read is served: the value kept, unless it
    /// expired while the key fails. It is told the failure only when no value is served.
    fn tell(&mut self, f: usize, kept: Option<Kept>, failure: Option<Got>) {
        let now = self.now;
        let served = kept
            .filter(|kept| failure.is_none() || now.saturating_sub(kept.at) < kept.policy.usable());
        let follower = &mut self.followers[f];

        let Some(kept) = served else {
            if let Some(error) = failure
                && follower.seen != Seen::Failure
            {
                follower.seen = Seen::Failure;
                follower.log.push(Told::Err(error));
                self.calls.push(follower.key);
            }

            return;
        };
        let told = match follower.seen {
            Seen::Value(load, content) => load != kept.load && content != kept.content,
            Seen::Nothing | Seen::Failure => true,
        };

        follower.seen = Seen::Value(kept.load, kept.content);

        if told {
            follower.log.push(Told::Val(kept.load));
            self.calls.push(follower.key);
        }
    }

    /// Rule F on key `k`'s state as it is, for each of its followers.
    fn tell_all(&mut self, k: u8) {
        let Some(entry) = self.entries.get(&k) else {
            return;
        };
        let (kept, failure) = (entry.kept, entry.failure);

        for f in self.alive_followers(entry) {
            self.tell(f, kept, failure);
        }
    }

    fn alive_followers(&self, entry: &Entry) -> Vec<usize> {
        entry
            .followers
            .iter()
            .copied()
            .filter(|&f| self.followers[f].alive)
            .collect()
    }

    fn apply(&mut self, op: &Op) {
        // The followers made at the step before take their first `next()` after this one.
        self.earlier = std::mem::take(&mut self.lazy);
        self.step(op);
        self.pump();

        for f in std::mem::take(&mut self.earlier) {
            self.first_next(f);
        }

        self.pump();
        self.bounded();
    }

    fn step(&mut self, op: &Op) {
        match *op {
            Op::Get(k) => self.get(k, false),
            Op::GetWith(k) => self.get(k, true),
            Op::Refresh { key, awaited, off } => {
                self.entry_for(key, Touch::Other);

                let r = awaited.then(|| {
                    self.readers.push(None);
                    self.readers.len() - 1
                });
                let asked = self
                    .entries
                    .get_mut(&key)
                    .expect("made")
                    .asked
                    .get_or_insert_default();

                asked.extend(r);
                self.settle(key, if off { Rt::Off } else { Rt::Main });
            }
            Op::RefreshAfter { key, window } => {
                let window = WINDOWS[window as usize];

                if window >= NEVER {
                    return;
                }

                self.entry_for(key, Touch::Other);

                let end = self.now + window;

                self.entries
                    .get_mut(&key)
                    .expect("made")
                    .window
                    .get_or_insert(end);
                self.settle(key, Rt::Main);
            }
            Op::Follow { key, off, lazy } => {
                self.entry_for(key, Touch::Follow);

                let f = self.followers.len();

                self.followers.push(Follower {
                    key,
                    log: Vec::new(),
                    alive: true,
                    seen: Seen::Nothing,
                });

                self.entries.get_mut(&key).expect("made").followers.push(f);
                self.settle(key, if off { Rt::Off } else { Rt::Main });

                if lazy {
                    self.lazy.push(f);
                    return;
                }

                self.first_next(f);
            }
            Op::RefreshOnB(key) => {
                self.entry_for(key, Touch::Other);
                self.entries
                    .get_mut(&key)
                    .expect("made")
                    .asked
                    .get_or_insert_default();
                self.settle(key, Rt::B);
            }
            Op::StopB => {
                let keys: Vec<u8> = self
                    .entries
                    .iter()
                    .filter(|(_, entry)| entry.on_b)
                    .map(|(&k, _)| k)
                    .collect();

                for k in keys {
                    let entry = self.entries.get_mut(&k).expect("found");

                    entry.worker = false;
                    entry.on_b = false;
                    entry.orphan_runs = false;

                    entry.asked_by = None;

                    for r in entry.asked.take().unwrap_or_default() {
                        self.readers[r] = Some(Got::Dropped);
                    }

                    let entry = &self.entries[&k];

                    if self.is_empty(entry) {
                        self.remove_entry(k);
                    } else if self.followed(entry) {
                        // A follower that waits in `next()` wakes, is told the state as it is, and calls its key again.
                        self.tell_all(k);
                        self.settle(k, Rt::Main);
                    }

                    // Row 20: its load ended with its worker, and the capacity evicts.
                    self.evict(None);
                }
            }
            Op::Unfollow(f) => {
                let follower = &mut self.followers[f];

                follower.alive = false;

                self.lazy.retain(|&l| l != f);
                self.earlier.retain(|&l| l != f);

                // Row 11: with its last follower gone, the key counts toward the capacity again, as the key read last,
                // and gives up its value in a cache of capacity zero; an entry left with nothing goes; then row 19.
                let k = follower.key;
                let last = !self.followed(&self.entries[&k]);

                if last {
                    self.order.retain(|&o| o != k);
                    self.order.push(k);

                    if self.cap == 0 {
                        self.entries.get_mut(&k).expect("followed").kept = None;
                    }
                }

                let entry = &self.entries[&k];

                if !entry.worker && self.is_empty(entry) {
                    self.remove_entry(k);
                }

                if last {
                    self.evict(None);
                }
            }
            Op::Invalidate(k) => self.invalidate(k),
            Op::InvalidateAll => {
                for k in self.order.clone() {
                    self.invalidate(k);
                }
            }
            Op::End { key, end } => self.end(key, end),
            Op::Advance(i) => {
                self.now += ADVANCES[i as usize];

                // Rule F, row 22: a failing key's value that expires leaves its followers no value served, only the
                // failure. The key's worker tells it: a worker on runtime B, which nothing drives, does not run, and
                // the expiry waits for that runtime, as the key's loads do. Its followers are told once it stops.
                let keys: Vec<u8> = self
                    .entries
                    .iter()
                    .filter(|(_, entry)| !entry.on_b)
                    .map(|(&k, _)| k)
                    .collect();

                for k in keys {
                    self.tell_all(k);
                }
            }
        }
    }

    /// The first `next()` of follower `f`: a call of its key, then the state as it is.
    fn first_next(&mut self, f: usize) {
        if !self.followers[f].alive {
            return;
        }

        let key = self.followers[f].key;

        self.settle(key, Rt::Main);

        let entry = &self.entries[&key];
        let (kept, failure) = (entry.kept, entry.failure);

        self.tell(f, kept, failure);
    }

    /// Rows 1 to 4. `with`: a `get_with`, whose own load is the load it asks, else dropped unpolled.
    fn get(&mut self, k: u8, with: bool) {
        self.entry_for(k, Touch::Read);

        let r = self.readers.len();
        let now = self.now;

        self.readers.push(None);

        let entry = self.entries.get_mut(&k).expect("made");

        if let Some(kept) = entry.kept {
            let age = now.saturating_sub(kept.at);

            if age < kept.policy.fresh {
                self.readers[r] = Some(Got::Val(kept.load));
                self.settle(k, Rt::Main);
                return;
            }

            if age < kept.policy.usable() {
                if entry.loading.is_none()
                    && entry.asked.is_none()
                    && Self::reload_due(entry).is_some_and(|due| due <= now)
                {
                    entry.asked = Some(Vec::new());
                    entry.asked_by = with.then_some(r);
                }

                self.readers[r] = Some(Got::Val(kept.load));
                self.settle(k, Rt::Main);
                return;
            }
        }

        match (entry.loading, &mut entry.asked) {
            (Some(id), _) => self.loads.get_mut(&id).expect("runs").awaiters.push(r),
            (None, Some(asked)) => asked.push(r),
            (None, None) => {
                entry.asked = Some(vec![r]);
                entry.asked_by = with.then_some(r);
            }
        }

        self.settle(k, Rt::Main);
    }

    /// Row 12: the asked load, the worker, the followers, the failure, the wait and when the last load ended stay, the
    /// followers told no value; a followed key reloads (Reload time).
    fn invalidate(&mut self, k: u8) {
        let Some(old) = self.entries.get_mut(&k).map(std::mem::take) else {
            return;
        };
        let runs = old.loading.is_some() || old.orphan_runs;
        let orphan_runs = runs && old.worker;
        let followed = self.followed(&old);

        if old.asked.is_some() || orphan_runs || followed {
            let entry = self.entries.get_mut(&k).expect("in place");

            entry.asked = old.asked;
            entry.asked_by = old.asked_by;
            entry.worker = old.worker;
            entry.on_b = old.on_b;
            entry.orphan_runs = orphan_runs;
            entry.followers = old.followers;
            // The key's own: its wait and its floor go on, and only a success ends them.
            entry.tried = old.tried;
            entry.failed = old.failed;
            entry.failure = old.failure;
            entry.wait_by = old.wait_by;
            self.settle(k, Rt::Main);
            // Rule F: no value is served; a failing key tells its failure.
            self.tell_all(k);
        } else {
            self.remove_entry(k);
        }
    }

    fn end(&mut self, k: u8, end: End) {
        let id = *self
            .loads
            .iter()
            .find(|(_, load)| load.key == k)
            .expect("a load of the key runs")
            .0;
        let load = self.loads.remove(&id).expect("found");
        let got = match end {
            End::Ok { .. } => Got::Val(id),
            End::Err | End::ErrBadDisplay => Got::Failed,
            End::Panic => Got::Panicked,
        };

        for r in load.awaiters {
            self.readers[r] = Some(got);
        }

        let current = self
            .entries
            .get(&k)
            .is_some_and(|entry| entry.loading == Some(id));

        let now = self.now;

        if !current {
            // Row 18: an orphan answers its readers and keeps nothing, but its end and its failure are the key's, as
            // any load's. The key's worker is free again, and the entry one the capacity may evict.
            let Some(entry) = self.entries.get_mut(&k) else {
                return;
            };
            let told = match end {
                End::Ok { .. } => {
                    entry.failed = None;
                    entry.wait_by = None;
                    entry.failure.take().is_some()
                }
                End::Err | End::ErrBadDisplay | End::Panic => Self::fail(entry, k, got),
            };

            entry.orphan_runs = false;
            entry.tried = Some(now);
            self.evict(None);

            if told {
                self.tell_all(k);
            }

            return;
        }

        let entry = self.entries.get_mut(&k).expect("found");

        entry.loading = None;
        entry.tried = Some(now);

        let followed = entry.followers.iter().any(|&f| self.followers[f].alive);
        let entry = self.entries.get_mut(&k).expect("found");

        // Rows 15 to 17: every value is kept; a failure keeps nothing, and the key is failing, its wait from the
        // policy of its value, else from the policy of no value.
        let told = match end {
            End::Ok { content, policy } => {
                entry.failed = None;
                entry.failure = None;
                entry.wait_by = None;
                entry.cold = None;
                // Kept: a cache of capacity zero keeps a followed key's value alone, even for a key past the bound for
                // its asked load.
                entry.kept = (self.cap > 0 || followed).then_some(Kept {
                    load: id,
                    content,
                    policy: POLICIES[policy as usize],
                    at: now,
                });
                true
            }
            // The entry's own load: its demand, which an orphan's failure never writes.
            End::Err | End::ErrBadDisplay | End::Panic => {
                entry.cold = Some(POLICIES[COLD[k as usize]]);
                Self::fail(entry, k, got)
            }
        };

        // Row 19: the capacity, at the end of each load. A key evicted tells its followers nothing more.
        self.evict(None);

        if told {
            self.tell_all(k);
        }
    }

    /// A failed load of `k`: the key is failing, its wait from the policy of the value kept, else from the policy of
    /// no value, whatever follows the key. Whether it is the first failure of a row, which the followers are told.
    fn fail(entry: &mut Entry, k: u8, got: Got) -> bool {
        let policy = entry
            .kept
            .map_or(POLICIES[COLD[k as usize]], |kept| kept.policy);

        entry.failed = Some(policy.retry_after(entry.failed));
        entry.wait_by = Some(policy);
        entry.failure.replace(got).is_none()
    }

    fn running(&self, k: u8) -> usize {
        self.loads.values().filter(|load| load.key == k).count()
    }

    /// The reader of each load running, by key: the reader whose own load it is, else `None`.
    fn running_by(&self, k: u8) -> Option<Option<usize>> {
        self.loads
            .values()
            .find(|load| load.key == k)
            .map(|load| load.by)
    }

    /// The reads' own loads alive: asked, or running, an orphan among them. Every other was dropped.
    fn own_loads(&self) -> usize {
        let asked = self
            .entries
            .values()
            .filter(|entry| entry.asked_by.is_some())
            .count();
        let running = self.loads.values().filter(|load| load.by.is_some()).count();

        asked + running
    }

    fn workers(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.worker && !entry.on_b)
            .count()
    }
}

// The machine.

struct Reference;

impl ReferenceStateMachine for Reference {
    type State = Model;
    type Transition = Op;

    fn init_state() -> BoxedStrategy<Model> {
        // A capacity of 1 024 runs every row but 19 on 16 shards: the model's keys never fill it.
        prop_oneof![
            3 => Just(1usize),
            3 => Just(2usize),
            3 => Just(16usize),
            2 => Just(1024usize),
            1 => Just(0usize),
        ]
        .prop_map(Model::new)
        .boxed()
    }

    fn transitions(state: &Model) -> BoxedStrategy<Op> {
        let key = 0..KEYS;
        let off = prop::bool::weighted(0.2);
        let end = prop_oneof![
            6 => (0..3u8, 0..POLICIES.len() as u8).prop_map(|(content, policy)| End::Ok { content, policy }),
            2 => Just(End::Err),
            1 => Just(End::ErrBadDisplay),
            1 => Just(End::Panic),
        ];
        let mut ops: Vec<(u32, BoxedStrategy<Op>)> = vec![
            (3, key.clone().prop_map(Op::Get).boxed()),
            (2, key.clone().prop_map(Op::GetWith).boxed()),
            (
                2,
                (key.clone(), any::<bool>(), off)
                    .prop_map(|(key, awaited, off)| Op::Refresh { key, awaited, off })
                    .boxed(),
            ),
            (
                1,
                (key.clone(), 0..WINDOWS.len() as u8)
                    .prop_map(|(key, window)| Op::RefreshAfter { key, window })
                    .boxed(),
            ),
            (
                1,
                (key.clone(), off, prop::bool::weighted(0.3))
                    .prop_map(|(key, off, lazy)| Op::Follow { key, off, lazy })
                    .boxed(),
            ),
            (1, Just(Op::StopB).boxed()),
            (1, key.clone().prop_map(Op::Invalidate).boxed()),
            (1, Just(Op::InvalidateAll).boxed()),
            (3, (0..ADVANCES.len() as u8).prop_map(Op::Advance).boxed()),
        ];
        let free: Vec<u8> = (0..KEYS)
            .filter(|&k| Self::preconditions(state, &Op::RefreshOnB(k)))
            .collect();

        if !free.is_empty() {
            ops.push((
                1,
                prop::sample::select(free).prop_map(Op::RefreshOnB).boxed(),
            ));
        }

        let running: Vec<u8> = (0..KEYS).filter(|&k| state.running(k) > 0).collect();

        if !running.is_empty() {
            ops.push((
                6,
                (prop::sample::select(running), end)
                    .prop_map(|(key, end)| Op::End { key, end })
                    .boxed(),
            ));
        }

        let alive: Vec<usize> = (0..state.followers.len())
            .filter(|&f| state.followers[f].alive)
            .collect();

        if !alive.is_empty() {
            ops.push((
                1,
                prop::sample::select(alive).prop_map(Op::Unfollow).boxed(),
            ));
        }

        Union::new_weighted(ops).boxed()
    }

    fn preconditions(state: &Model, op: &Op) -> bool {
        match *op {
            Op::End { key, .. } => state.running(key) > 0,
            Op::Unfollow(f) => state.followers.get(f).is_some_and(|f| f.alive),
            // One worker at most on the runtime that stops: as it stops, the order in which tokio drops two workers
            // would choose which key the capacity evicts.
            Op::RefreshOnB(key) => {
                !state.entries.get(&key).is_some_and(|entry| entry.worker)
                    && !state.entries.values().any(|entry| entry.on_b)
            }
            // Off a runtime, `Instant::now()` is the real clock, not the paused one: such a refresh would wake a
            // sleeping worker by a time the runtime has not reached. Only a key with no worker on the runtime.
            Op::Refresh { key, off: true, .. } => !state
                .entries
                .get(&key)
                .is_some_and(|entry| entry.worker && !entry.on_b),
            _ => true,
        }
    }

    fn apply(mut state: Model, op: &Op) -> Model {
        state.apply(op);
        state
    }
}

/// The value of a load: its id, and a content that its `PartialEq` compares alone.
#[derive(Clone, Debug)]
struct Val {
    id: u64,
    content: u8,
    policy: u8,
}

impl PartialEq for Val {
    fn eq(&self, other: &Self) -> bool {
        self.content == other.content
    }
}

struct ByValue;

impl Expiry<Val, u8> for ByValue {
    fn policy(&self, key: &u8, value: Option<&Val>) -> Policy {
        match value {
            Some(value) => POLICIES[value.policy as usize].quoll(),
            None => POLICIES[COLD[*key as usize]].quoll(),
        }
    }
}

#[derive(Debug)]
struct LoadError {
    bad_display: bool,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.bad_display {
            panic!("quoll-model: a display that panics");
        }

        f.write_str("the load failed")
    }
}

impl std::error::Error for LoadError {}

struct Running {
    key: u8,
    id: u64,
    /// The reader whose own load this is, else `None`: the cache's.
    by: Option<usize>,
    end: Option<oneshot::Sender<End>>,
}

#[derive(Default)]
struct Registry {
    next: u64,
    loads: Vec<Running>,
    /// The reads' own loads alive, polled or not.
    own: usize,
}

/// A read's own load, alive until it is dropped.
struct Own(Shared<Registry>);

impl Own {
    fn new(registry: &Shared<Registry>) -> Self {
        registry.lock().unwrap().own += 1;
        Self(Arc::clone(registry))
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        self.0.lock().unwrap().own -= 1;
    }
}

/// A load: it registers once polled, then waits for the test to end it.
async fn loading(registry: Shared<Registry>, key: u8, by: Option<usize>) -> Result<Val, LoadError> {
    let (id, ended) = {
        let mut registry = registry.lock().unwrap();
        let (end, ended) = oneshot::channel();

        registry.next += 1;

        let id = registry.next;

        registry.loads.push(Running {
            key,
            id,
            by,
            end: Some(end),
        });
        (id, ended)
    };

    match ended.await {
        Ok(End::Ok { content, policy }) => Ok(Val {
            id,
            content,
            policy,
        }),
        Ok(End::Err) => Err(LoadError { bad_display: false }),
        Ok(End::ErrBadDisplay) => Err(LoadError { bad_display: true }),
        Ok(End::Panic) => panic!("quoll-model: the load panics"),
        // A load the test never ends stalls.
        Err(_) => std::future::pending().await,
    }
}

type Shared<T> = Arc<Mutex<T>>;

/// What a follower was told, and the task that polls it, once it does.
type Polled = (Shared<Vec<Told>>, Option<JoinHandle<()>>);

struct Sut {
    runtime: tokio::runtime::Runtime,
    cache: Cache<Val, u8>,
    registry: Shared<Registry>,
    readers: Vec<(Shared<Option<Got>>, JoinHandle<()>)>,
    followers: Vec<Polled>,
    /// The followers not polled yet, polled after the next step.
    pending: Vec<(usize, quoll_cache::Changes<Val>)>,
    earlier: Vec<(usize, quoll_cache::Changes<Val>)>,
    /// A second runtime, which nothing drives.
    b: Option<tokio::runtime::Runtime>,
    /// The model's load ids, bound to the cache's as they start.
    bound: Mutex<BTreeMap<u64, u64>>,
}

fn kind(error: &quoll_cache::Error) -> Got {
    if error.is_panic() {
        Got::Panicked
    } else if error.downcast_ref::<LoadError>().is_some() {
        Got::Failed
    } else {
        let text = error.to_string();

        if text.contains("dropped") {
            Got::Dropped
        } else if text.contains("runtime") {
            Got::NoRuntime
        } else {
            Got::Other
        }
    }
}

fn off_runtime<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| scope.spawn(f).join().expect("no panic off the runtime"))
}

fn undriven() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}

async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

impl Sut {
    fn reader(
        &mut self,
        future: impl Future<Output = Result<Val, quoll_cache::Error>> + Send + 'static,
    ) {
        let slot = Arc::new(Mutex::new(None));
        let into = Arc::clone(&slot);
        let task = self.runtime.spawn(async move {
            let got = match future.await {
                Ok(value) => Got::Val(value.id),
                Err(error) => kind(&error),
            };

            *into.lock().unwrap() = Some(got);
        });

        self.readers.push((slot, task));
    }

    fn follower(&mut self, changes: quoll_cache::Changes<Val>, lazy: bool) {
        let f = self.followers.len();

        self.followers.push((Arc::default(), None));

        if lazy {
            self.pending.push((f, changes));
        } else {
            self.poll_follower(f, changes);
        }
    }

    fn poll_follower(&mut self, f: usize, mut changes: quoll_cache::Changes<Val>) {
        let into = Arc::clone(&self.followers[f].0);
        let task = self.runtime.spawn(async move {
            loop {
                let told = match changes.next().await {
                    Some(Ok(value)) => Told::Val(value.id),
                    Some(Err(error)) => Told::Err(kind(&error)),
                    None => Told::End,
                };

                into.lock().unwrap().push(told);

                if told == Told::End {
                    return;
                }
            }
        });

        self.followers[f].1 = Some(task);
    }

    fn running_by(&self, k: u8) -> Option<Option<usize>> {
        let registry = self.registry.lock().unwrap();

        registry
            .loads
            .iter()
            .find(|load| load.key == k && load.end.is_some())
            .map(|load| load.by)
    }

    fn running(&self, k: u8) -> Vec<u64> {
        let registry = self.registry.lock().unwrap();

        registry
            .loads
            .iter()
            .filter(|load| load.key == k && load.end.is_some())
            .map(|load| load.id)
            .collect()
    }

    fn started(&self, k: u8) -> usize {
        self.registry
            .lock()
            .unwrap()
            .loads
            .iter()
            .filter(|load| load.key == k)
            .count()
    }

    fn ours(&self) -> usize {
        let readers = self
            .readers
            .iter()
            .filter(|(_, task)| !task.is_finished())
            .count();
        let followers = self
            .followers
            .iter()
            .filter(|(_, task)| task.as_ref().is_some_and(|task| !task.is_finished()))
            .count();

        readers + followers
    }

    fn sut_got(&self, got: Got) -> Got {
        match got {
            Got::Val(id) => Got::Val(*self.bound.lock().unwrap().get(&id).unwrap_or(&u64::MAX)),
            other => other,
        }
    }

    fn sut_told(&self, told: Told) -> Told {
        match told {
            Told::Val(id) => Told::Val(*self.bound.lock().unwrap().get(&id).unwrap_or(&u64::MAX)),
            other => other,
        }
    }
}

struct CacheTest;

fn quiet() {
    static ONCE: Once = Once::new();

    ONCE.call_once(|| {
        let hook = std::panic::take_hook();

        std::panic::set_hook(Box::new(move |info| {
            let text = info
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("");

            if !text.starts_with("quoll-model:") {
                hook(info);
            }
        }));

        // The `WARN` of a failure formats its error: a `Display` that panics panics there.
        let subscriber = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .finish();

        tracing::subscriber::set_global_default(subscriber).expect("one subscriber");
    });
}

impl StateMachineTest for CacheTest {
    type SystemUnderTest = Sut;
    type Reference = Reference;

    fn init_test(model: &Model) -> Sut {
        quiet();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        // Off a runtime, `Instant::now()` is the real clock. The paused one starts an hour ahead of it, more than a case
        // takes, so that a time taken there is always past for the runtime: else, on a slow machine, a load asked there
        // is due at a time that the runtime never reaches.
        runtime.block_on(tokio::time::advance(secs(3600)));

        let registry: Shared<Registry> = Arc::default();
        let cache = {
            let _entered = runtime.enter();

            Cache::builder()
                .source(&registry)
                .expire_after(ByValue)
                .max_capacity(model.cap)
                .build(|registry: Shared<Registry>, key: u8| loading(registry, key, None))
        };

        Sut {
            runtime,
            cache,
            registry,
            readers: Vec::new(),
            followers: Vec::new(),
            pending: Vec::new(),
            earlier: Vec::new(),
            b: Some(undriven()),
            bound: Mutex::default(),
        }
    }

    fn apply(mut sut: Sut, _: &Model, op: Op) -> Sut {
        // The followers made at the step before are polled after this one.
        sut.earlier = std::mem::take(&mut sut.pending);

        match op {
            Op::Get(k) => {
                let cache = sut.cache.clone();

                sut.reader(async move { cache.get(k).await });
            }
            Op::GetWith(k) => {
                let cache = sut.cache.clone();
                let own = Own::new(&sut.registry);
                let load = loading(Arc::clone(&sut.registry), k, Some(sut.readers.len()));
                let load = async move {
                    let _own = own;

                    load.await
                };

                sut.reader(async move { cache.get_with(k, load).await });
            }
            Op::Refresh { key, awaited, off } => {
                let cache = sut.cache.clone();
                let refresh = if off {
                    off_runtime(|| cache.refresh(key))
                } else {
                    let _entered = sut.runtime.enter();

                    cache.refresh(key)
                };

                if awaited {
                    sut.reader(async move { refresh.await });
                }
            }
            Op::RefreshAfter { key, window } => {
                let _entered = sut.runtime.enter();

                sut.cache.refresh_after(key, WINDOWS[window as usize]);
            }
            Op::Follow { key, off, lazy } => {
                let cache = sut.cache.clone();
                let changes = if off {
                    off_runtime(|| cache.changes(key))
                } else {
                    let _entered = sut.runtime.enter();

                    cache.changes(key)
                };

                sut.follower(changes, lazy);
            }
            Op::Unfollow(f) => {
                if let Some(task) = &sut.followers[f].1 {
                    task.abort();
                }

                let _entered = sut.runtime.enter();

                sut.pending.retain(|(p, _)| *p != f);
                sut.earlier.retain(|(p, _)| *p != f);
            }
            Op::RefreshOnB(key) => {
                let _entered = sut.b.as_ref().expect("a runtime B").enter();

                drop(sut.cache.refresh(key));
            }
            Op::StopB => {
                let _entered = sut.runtime.enter();

                drop(sut.b.take());
                sut.b = Some(undriven());
            }
            Op::Invalidate(k) => {
                let _entered = sut.runtime.enter();

                sut.cache.invalidate(&k);
            }
            Op::InvalidateAll => {
                let _entered = sut.runtime.enter();

                sut.cache.invalidate_all();
            }
            Op::End { key, end } => {
                let mut registry = sut.registry.lock().unwrap();
                let load = registry
                    .loads
                    .iter_mut()
                    .find(|load| load.key == key && load.end.is_some())
                    .expect("the cache runs a load of the key, as the model does");

                let _ = load.end.take().expect("running").send(end);
            }
            Op::Advance(i) => {
                sut.runtime
                    .block_on(tokio::time::advance(ADVANCES[i as usize]));
            }
        }

        for (f, changes) in std::mem::take(&mut sut.earlier) {
            sut.poll_follower(f, changes);
        }

        sut.runtime.block_on(settle());
        sut
    }

    fn check_invariants(sut: &Sut, model: &Model) {
        model.waits();

        // The loads: one at most per key, those the model starts, bound in order.
        for k in 0..KEYS {
            let running = sut.running(k);

            assert!(
                running.len() <= 1,
                "key {k}: {} loads run at once",
                running.len()
            );
            assert_eq!(
                running.len(),
                model.running(k),
                "key {k}: loads running, the cache's then the model's"
            );
            assert_eq!(
                sut.started(k),
                model.started[k as usize] as usize,
                "key {k}: loads started, the cache's then the model's"
            );

            // Rows 2, 4 and 14: the load runs the own load of the read that asked it, else the cache's.
            assert_eq!(
                sut.running_by(k),
                model.running_by(k),
                "key {k}: whose load runs, the cache's then the model's"
            );

            if let (Some(&sut_id), Some((&model_id, _))) = (
                running.first(),
                model.loads.iter().find(|(_, load)| load.key == k),
            ) {
                sut.bound.lock().unwrap().entry(model_id).or_insert(sut_id);
            }
        }

        for (r, expected) in model.readers.iter().enumerate() {
            let got = *sut.readers[r].0.lock().unwrap();

            assert_eq!(
                got,
                expected.map(|got| sut.sut_got(got)),
                "reader {r}: the cache's, then the model's"
            );
        }

        for (f, follower) in model.followers.iter().enumerate() {
            if !follower.alive {
                continue;
            }

            let log = sut.followers[f].0.lock().unwrap().clone();
            let expected: Vec<Told> = follower
                .log
                .iter()
                .map(|&told| sut.sut_told(told))
                .collect();

            assert_eq!(
                log, expected,
                "follower {f} of key {}: the cache's, then the model's",
                follower.key
            );
        }

        // Rows 1, 3 and 5: a read that asks no load drops its own; a load that ends or goes drops it.
        assert_eq!(
            sut.registry.lock().unwrap().own,
            model.own_loads(),
            "the reads' own loads alive: the cache's, then the model's"
        );

        let alive = sut.runtime.metrics().num_alive_tasks();

        assert_eq!(
            alive - sut.ours(),
            model.workers(),
            "worker tasks alive: the cache's, then the model's"
        );
    }
}

fn config() -> Config {
    let cases = std::env::var("MODEL_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(2000);
    let seed = std::env::var("MODEL_SEED")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(167);

    Config {
        cases,
        rng_seed: RngSeed::Fixed(seed),
        failure_persistence: None,
        max_shrink_iters: 20_000,
        ..Config::default()
    }
}

prop_state_machine! {
    #![proptest_config(config())]

    // Model: every row but 13, rule F, holds 1 to 8.
    #[test]
    fn a_key_follows_its_model(sequential 1..40 => CacheTest);
}
