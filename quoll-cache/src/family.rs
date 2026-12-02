//! The keys of a cache, at most `capacity` of them, the least recently read evicted first.
//!
//! One table holds every key's state, under one lock (see [`crate::table`]), and one worker per busy key acts on it
//! (see [`crate::worker`]). Every change from outside goes through [`Family::with_entry`]: the entry found or made,
//! changed, then settled, which gives its key a worker when it has work and none. The worker is spawned once the lock
//! is released, on the current runtime. With none, the work waits in the entry for the key's next call: the cache
//! keeps no runtime of its own.
//!
//! The map grows as keys come, so that a cache of one value holds one key's room. The bound is kept by hand rather
//! than by the map, so that a key whose load runs is never evicted.

use std::hash::Hash;
use std::num::NonZeroUsize;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::runtime::Handle;
use tokio::time::Instant;

use crate::table::{Done, Entry, Found, Table, Touch, outcome};
use crate::worker;
use crate::{Changes, Error, Policy};

/// The keys a cache holds when its builder gives no other bound.
pub(crate) const CAPACITY: NonZeroUsize = NonZeroUsize::new(10_000).expect("not zero");

/// What loads the value of a key.
pub(crate) type Loader<K, V> = Arc<dyn Fn(K) -> BoxFuture<'static, Result<V, Error>> + Send + Sync>;

/// The policy of a value, chosen once it is loaded, from its key and the value.
pub(crate) type Chooser<K, V> = Arc<dyn Fn(&K, &V) -> Policy + Send + Sync>;

/// The keys `K`, each loaded and kept by the family's loader and chooser.
pub(crate) struct Family<K, V> {
    inner: Arc<Inner<K, V>>,
}

/// A family that does not keep its keys alive, for what invalidates it from outside: its tags.
pub(crate) struct WeakFamily<K, V> {
    inner: Weak<Inner<K, V>>,
}

pub(crate) struct Inner<K, V> {
    pub(crate) chooser: Chooser<K, V>,
    pub(crate) loader: Loader<K, V>,
    capacity: NonZeroUsize,
    table: Mutex<Table<K, V>>,
}

impl<K, V> Family<K, V>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub(crate) fn new(
        chooser: Chooser<K, V>,
        loader: Loader<K, V>,
        capacity: NonZeroUsize,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                chooser,
                loader,
                capacity,
                table: Mutex::new(Table::new()),
            }),
        }
    }

    pub(crate) async fn get(&self, key: K) -> Result<V, Error> {
        let now = Instant::now();
        let runtime = Handle::try_current().is_ok();
        let touch = if runtime {
            Touch::Read
        } else {
            Touch::ReadFound
        };
        let found = self
            .with_entry(&key, touch, |entry| entry.read(now, runtime))
            .unwrap_or(Found::NoRuntime);

        match found {
            // The user's `Clone` runs out of the lock.
            Found::Ready(kept) => Ok(kept.value.clone()),
            Found::Wait(done) => outcome(done).await,
            // As `tokio::spawn` does, so that the cause shows at the first try.
            Found::NoRuntime => panic!("quoll-cache: get must be called within a Tokio runtime"),
        }
    }

    pub(crate) fn refresh(&self, key: K) -> Done<V> {
        self.with_made(&key, Entry::refresh)
    }

    pub(crate) fn refresh_after(&self, key: K, window: Duration) {
        // A window past the end of the clock never ends: it loads nothing.
        let Some(end) = Instant::now().checked_add(window) else {
            return;
        };

        self.with_made(&key, |entry| entry.refresh_after(end));
    }

    pub(crate) fn changes(&self, key: &K) -> Changes<V>
    where
        V: PartialEq,
    {
        Changes::new(self.with_made(key, Entry::changes))
    }

    pub(crate) fn invalidate(&self, key: &K) {
        self.remove(|_| vec![key.clone()]);
    }

    pub(crate) fn invalidate_all(&self) {
        self.remove(Table::keys);
    }

    /// Invalidates each key that `predicate` holds. The predicate is the user's code: it runs out of the lock, on a
    /// copy of the keys.
    pub(crate) fn invalidate_where(&self, predicate: impl Fn(&K) -> bool) {
        let keys = self.inner.lock().keys();
        let invalidated: Vec<K> = keys.into_iter().filter(|key| predicate(key)).collect();

        self.remove(|_| invalidated);
    }

    pub(crate) fn downgrade(&self) -> WeakFamily<K, V> {
        WeakFamily {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// Runs `change` on the entry of `key`, then gives the key a worker if it needs one: the one way the state of a
    /// key changes from outside its worker. `None` when the key has no entry and `touch` makes none.
    fn with_entry<R>(
        &self,
        key: &K,
        touch: Touch,
        change: impl FnOnce(&mut Entry<V>) -> R,
    ) -> Option<R> {
        let mut dropped = Vec::new();
        let (result, settled) = {
            let mut table = self.inner.lock();
            let entry = table.entry(key, touch, self.inner.capacity, &mut dropped)?;
            let result = change(entry);

            (result, table.settle(key, &self.inner))
        };

        // The user's values, evicted, dropped out of the lock.
        worker::dropped(dropped);

        if let Some(spawn) = settled {
            spawn.spawn();
        }

        Some(result)
    }

    /// [`with_entry`](Self::with_entry) on the entry of `key`, made when it has none, for a call that does not read.
    fn with_made<R>(&self, key: &K, change: impl FnOnce(&mut Entry<V>) -> R) -> R {
        self.with_entry(key, Touch::Other, change)
            .expect("a touch that is no read makes the entry")
    }

    /// Removes the keys that `chosen` gives, under the lock, then drops what they held and spawns the workers of the
    /// loads they had asked for, out of it.
    fn remove(&self, chosen: impl FnOnce(&Table<K, V>) -> Vec<K>) {
        let mut dropped = Vec::new();
        let mut spawns = Vec::new();
        // A key's `Clone` that panics stops the invalidation: what it removed is still dropped out of the lock, where
        // a `Drop` that panics too is caught rather than abort the unwinding.
        let removed = panic::catch_unwind(AssertUnwindSafe(|| {
            let mut table = self.inner.lock();

            for key in chosen(&table) {
                table.remove(&key, &self.inner, &mut dropped, &mut spawns);
            }
        }));

        if let Err(panic) = removed {
            // Unspawned, each worker ends the loads of its key, which then gets a worker at its next call.
            drop(spawns);
            worker::dropped(dropped);
            panic::resume_unwind(panic);
        }

        // What follows the changes of each key removed ends with its entry.
        worker::dropped(dropped);

        for spawn in spawns {
            spawn.spawn();
        }
    }
}

impl<K, V> WeakFamily<K, V> {
    /// Whether a cache still holds the family. It never upgrades: the last cache dropped meanwhile drops it in its own
    /// thread, not in the caller's.
    pub(crate) fn is_alive(&self) -> bool {
        self.inner.strong_count() > 0
    }

    /// The family, while a cache still holds it.
    pub(crate) fn upgrade(&self) -> Option<Family<K, V>> {
        self.inner.upgrade().map(|inner| Family { inner })
    }
}

impl<K, V> Inner<K, V> {
    pub(crate) fn lock(&self) -> MutexGuard<'_, Table<K, V>> {
        // The user's code that runs under the lock is the `Hash`, `Eq` and `Clone` of a key, before any change of the
        // table: a panic in it leaves the table as it was. An invalidation, whose `Clone` runs after, catches it and
        // leaves the key with no entry.
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K, V> Clone for Family<K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}
