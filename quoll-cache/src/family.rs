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

use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::runtime::Handle;
use tokio::time::Instant;

use crate::changes::Followed;
use crate::keys::At;
use crate::table::{Done, Entry, Found, Table, Touch, outcome};
use crate::worker;
use crate::{Changes, Error, Policy};

/// The keys a cache holds when its builder gives no other bound.
pub(crate) const CAPACITY: usize = 10_000;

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
    capacity: usize,
    /// The hasher of the keys, run out of the lock: the table keeps each key's hash.
    hasher: RandomState,
    table: Mutex<Table<K, V>>,
}

impl<K, V> Family<K, V>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub(crate) fn new(chooser: Chooser<K, V>, loader: Loader<K, V>, capacity: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                chooser,
                loader,
                capacity,
                hasher: RandomState::new(),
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
            .with_entry(key, touch, |entry| entry.read(now, runtime))
            .unwrap_or(Found::NoRuntime);

        match found {
            // The user's `Clone` runs out of the lock.
            Found::Ready(kept) => Ok(kept.value.clone()),
            Found::Wait(done) => outcome(done).await,
            // The first read shows the cause, through its `Result`, as `Handle::try_current` does.
            Found::NoRuntime => Err(Error::no_runtime()),
        }
    }

    pub(crate) fn refresh(&self, key: K) -> Done<V> {
        self.with_made(key, Entry::refresh)
    }

    pub(crate) fn refresh_after(&self, key: K, window: Duration) {
        // A window of a century or more never ends: it loads nothing.
        let Some(end) = crate::table::after(Instant::now(), window) else {
            return;
        };

        self.with_made(key, |entry| entry.refresh_after(end));
    }

    pub(crate) fn changes(&self, key: K) -> Changes<V>
    where
        V: PartialEq,
    {
        let (told, (hash, key)) = self
            .with_at(key, Touch::Other, |table, at| {
                (table.get_mut(at).follow(), table.stored(at))
            })
            .expect("a touch that is no read makes the entry");
        let follower = Follower {
            inner: Arc::downgrade(&self.inner),
            hash,
            key: Some(key),
        };

        Changes::new(told, Box::new(follower), V::eq)
    }

    pub(crate) fn invalidate(&self, key: &K) {
        // The user's `Hash`, out of the lock, then its `Eq`, before any change.
        let hash = self.inner.hasher.hash_one(key);

        self.remove(|table| table.find(hash, key).into_iter().collect());
    }

    pub(crate) fn invalidate_all(&self) {
        self.remove(Table::all);
    }

    /// Invalidates each key that `predicate` holds. The predicate is the user's code: it runs out of the lock, on the
    /// keys as they are stored, then each key chosen is found again as the same `Arc`.
    pub(crate) fn invalidate_where(&self, predicate: impl Fn(&K) -> bool) {
        let keys = self.inner.lock().keys();
        let (chosen, others): (Vec<_>, Vec<_>) =
            keys.into_iter().partition(|(_, key)| predicate(key));

        self.remove(|table| {
            chosen
                .iter()
                .filter_map(|(hash, key)| table.find_same(*hash, key))
                .collect()
        });
        // The last `Arc` of a key removed meanwhile may be one of these.
        worker::dropped((chosen, others));
    }

    pub(crate) fn downgrade(&self) -> WeakFamily<K, V> {
        WeakFamily {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// Runs `change` on the entry of `key`, then gives the key a worker if it needs one: the one way the state of a
    /// key changes from outside its worker. `None` when the key has no entry and `touch` makes none.
    ///
    /// The user's code runs at the edges: the key's `Hash` before the lock, its `Eq` under it before any change, and
    /// the `Drop` of what the change removed, and of the key when the table did not take it, after it.
    fn with_entry<R>(
        &self,
        key: K,
        touch: Touch,
        change: impl FnOnce(&mut Entry<V>) -> R,
    ) -> Option<R> {
        self.with_at(key, touch, |table, at| change(table.get_mut(at)))
    }

    /// [`with_entry`](Self::with_entry), with the table and the entry's place.
    fn with_at<R>(
        &self,
        key: K,
        touch: Touch,
        change: impl FnOnce(&mut Table<K, V>, At) -> R,
    ) -> Option<R> {
        let hash = self.inner.hasher.hash_one(&key);
        let mut key = Some(key);
        let mut dropped = Vec::new();
        let settled = {
            let mut table = self.inner.lock();

            table
                .entry(hash, &mut key, touch, self.inner.capacity, &mut dropped)
                .map(|at| (change(&mut table, at), table.settle(at, &self.inner)))
        };

        // The key, when the table did not take it, with what the change removed.
        worker::dropped((dropped, key));

        let (result, spawn) = settled?;

        if let Some(spawn) = spawn {
            spawn.spawn();
        }

        Some(result)
    }

    /// [`with_entry`](Self::with_entry) on the entry of `key`, made when it has none, for a call that does not read.
    fn with_made<R>(&self, key: K, change: impl FnOnce(&mut Entry<V>) -> R) -> R {
        self.with_entry(key, Touch::Other, change)
            .expect("a touch that is no read makes the entry")
    }

    /// Removes the entries that `chosen` gives, under the lock, then drops what they held and spawns the workers of
    /// the loads they had asked for, out of it.
    fn remove(&self, chosen: impl FnOnce(&Table<K, V>) -> Vec<At>) {
        let mut dropped = Vec::new();
        let mut spawns = Vec::new();

        {
            let mut table = self.inner.lock();

            for at in chosen(&table) {
                table.remove(at, &self.inner, &mut dropped, &mut spawns);
            }
        }

        // What follows the changes of each key removed ends with its entry.
        worker::dropped(dropped);

        for spawn in spawns {
            spawn.spawn();
        }
    }
}

/// The key a [`Changes`] follows: its entry found again by its stored hash and as the same `Arc`, with no user code.
/// It holds no `Arc` of the cache: the cache dropped ends its followers.
struct Follower<K, V> {
    inner: Weak<Inner<K, V>>,
    hash: u64,
    /// Taken as the follower drops, where its `Drop`, the user's, is caught.
    key: Option<Arc<K>>,
}

impl<K, V> Followed for Follower<K, V>
where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    fn call(&self) {
        let (Some(inner), Some(key)) = (self.inner.upgrade(), &self.key) else {
            return;
        };
        let spawn = {
            let mut table = inner.lock();

            table
                .find_same(self.hash, key)
                .and_then(|at| table.settle(at, &inner))
        };

        if let Some(spawn) = spawn {
            spawn.spawn();
        }

        // The last cache dropped meanwhile leaves this `Arc` the last one: the user's loader, expiry and values are
        // dropped with it, their `Drop` caught.
        worker::dropped(inner);
    }
}

impl<K, V> Drop for Follower<K, V> {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };

        if let Some(inner) = self.inner.upgrade() {
            let mut removed = Vec::new();
            let taken = inner.lock().unfollow(self.hash, &key, &mut removed);

            // Each part on its own, as two panics at once would abort. The last cache dropped meanwhile leaves this
            // `Arc` the last one, dropped with its `Drop` caught.
            if let Some((told, (kept, failure))) = taken {
                worker::dropped(told);
                worker::dropped(kept);
                worker::dropped(failure);
            }

            worker::dropped(removed);
            worker::dropped(inner);
        }

        // The last `Arc` of a key removed from its table may be this one.
        worker::dropped(key);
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
        // The one user code that runs under the lock is a key's `Eq`, in `Table::find`, before any change: a panic in it
        // leaves the table as it was, and the lock's poison means nothing.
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
