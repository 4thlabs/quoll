//! The keys of a cache, at most `capacity` of them, the least recently read of a shard evicted first.
//!
//! The keys are split by their hash into shards: one per 64 keys of capacity, 16 at most and one at least. Each shard
//! is a table that holds its keys' state and its part of the capacity, under a lock of its own (see [`crate::table`]),
//! and one worker per busy key acts on it (see [`crate::worker`]). Every change from outside goes through
//! [`Family::with_entry`]: the entry found or made, changed, then settled, which gives its key a worker when it has
//! work and none. The worker is spawned once the lock is released, on the current runtime. With none, the work waits in
//! the entry for the key's next call: the cache keeps no runtime of its own.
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
use crate::{Changes, Error, Policy};

/// The keys a cache holds when its builder gives no other bound.
pub(crate) const CAPACITY: usize = 10_000;

/// The keys of capacity that make a shard: a cache has one shard per 64 keys of its capacity, and one at least.
const KEYS_PER_SHARD: usize = 64;
/// The shards of a cache at most.
const MAX_SHARDS: usize = 16;

/// What loads the value of a key.
pub(crate) type Loader<K, V> = Arc<dyn Fn(K) -> BoxFuture<'static, Result<V, Error>> + Send + Sync>;

/// The policy of a value, chosen once it is loaded, from its key and the value.
pub(crate) type Chooser<K, V> = Arc<dyn Fn(&K, Option<&V>) -> Policy + Send + Sync>;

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
    /// The hasher of the keys, run out of the lock: the table keeps each key's hash.
    hasher: RandomState,
    tables: Box<[Mutex<Table<K, V>>]>,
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
                hasher: RandomState::new(),
                tables: parts(capacity)
                    .map(|part| Mutex::new(Table::new(part)))
                    .collect(),
            }),
        }
    }

    pub(crate) async fn get(&self, key: K) -> Result<V, Error> {
        self.get_with(key, None).await
    }

    /// A read whose load, when it asks one, is `own` rather than the cache's.
    pub(crate) async fn get_with(
        &self,
        key: K,
        mut own: Option<crate::table::Own<V>>,
    ) -> Result<V, Error> {
        let now = Instant::now();
        let runtime = Handle::try_current().is_ok();
        let touch = if runtime {
            Touch::Read
        } else {
            Touch::ReadFound
        };
        let found = self
            .with_entry(key, touch, |entry| entry.read(now, runtime, &mut own))
            .unwrap_or(Found::NoRuntime);

        // Not asked: the read's own load is dropped unpolled, out of the lock.
        drop(own);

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
            key,
        };

        Changes::new(told, Box::new(follower), V::eq)
    }

    pub(crate) fn invalidate(&self, key: &K) {
        // The user's `Hash`, out of the lock, then its `Eq`, before any change.
        let hash = self.inner.hasher.hash_one(key);

        self.remove(self.inner.shard(hash), |table| {
            table.find(hash, key).into_iter().collect()
        });
    }

    /// Invalidates every key, one shard after the other: no row promises that the keys go at one moment, and a lock on
    /// every shard at once would stop every read of the cache.
    pub(crate) fn invalidate_all(&self) {
        for shard in 0..self.inner.tables.len() {
            self.remove(shard, Table::all);
        }
    }

    /// Invalidates each key that `predicate` holds, one shard after the other, as `invalidate_all` does. The predicate
    /// is the user's code: it runs out of the locks, on the keys as they are stored, then each key chosen is found again
    /// as the same `Arc`.
    pub(crate) fn invalidate_where(&self, predicate: impl Fn(&K) -> bool) {
        let keys: Vec<_> = (0..self.inner.tables.len())
            .flat_map(|shard| self.inner.lock_shard(shard).keys())
            .collect();
        let (chosen, others): (Vec<_>, Vec<_>) =
            keys.into_iter().partition(|(_, key)| predicate(key));

        for shard in 0..self.inner.tables.len() {
            self.remove(shard, |table| {
                chosen
                    .iter()
                    .filter(|(hash, _)| self.inner.shard(*hash) == shard)
                    .filter_map(|(hash, key)| table.find_same(*hash, key))
                    .collect()
            });
        }
        // The last `Arc` of a key removed meanwhile may be one of these: dropped out of the lock.
        drop((chosen, others));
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
    /// the `Drop` of what the change removed, and of the key when the table did not take it, after it, uncaught.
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
            let mut table = self.inner.lock(hash);

            table
                .entry(hash, &mut key, touch, &mut dropped)
                .map(|at| (change(&mut table, at), table.settle(at, &self.inner)))
        };

        // The key, when the table did not take it, with what the change removed, out of the lock.
        drop((dropped, key));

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
    /// the loads they had asked for, or of the followed keys, out of it.
    fn remove(&self, shard: usize, chosen: impl FnOnce(&Table<K, V>) -> Vec<At>) {
        let mut dropped = Vec::new();
        let mut told = Vec::new();
        let mut spawns = Vec::new();

        {
            let mut table = self.inner.lock_shard(shard);

            for at in chosen(&table) {
                table.remove(at, &self.inner, &mut dropped, &mut told, &mut spawns);
            }
        }

        // What each key removed held, and the state its followers were told before, out of the lock.
        drop((dropped, told));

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
    key: Arc<K>,
}

impl<K, V> Followed for Follower<K, V>
where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    fn call(&self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let spawn = {
            let mut table = inner.lock(self.hash);

            table
                .find_same(self.hash, &self.key)
                .and_then(|at| table.settle(at, &inner))
        };

        if let Some(spawn) = spawn {
            spawn.spawn();
        }
    }
}

impl<K, V> Drop for Follower<K, V> {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let mut removed = Vec::new();
        let told = inner
            .lock(self.hash)
            .unfollow(self.hash, &self.key, &mut removed);

        // What the last follower took out of the entry, out of the lock.
        drop((told, removed));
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

/// The part of the capacity of each shard: one shard per [`KEYS_PER_SHARD`] keys, [`MAX_SHARDS`] at most, the parts
/// equal but for one more key in each of the first ones, so that they add up to `capacity`.
fn parts(capacity: usize) -> impl Iterator<Item = usize> {
    let shards = (capacity / KEYS_PER_SHARD).clamp(1, MAX_SHARDS);

    (0..shards).map(move |shard| capacity / shards + usize::from(shard < capacity % shards))
}

impl<K, V> Inner<K, V> {
    /// The shard of a key, from bits 32 and up of its hash: a table's buckets take the low bits, so the keys of a
    /// shard still spread over all of its buckets.
    fn shard(&self, hash: u64) -> usize {
        ((hash >> 32) as usize) % self.tables.len()
    }

    pub(crate) fn lock(&self, hash: u64) -> MutexGuard<'_, Table<K, V>> {
        self.lock_shard(self.shard(hash))
    }

    fn lock_shard(&self, shard: usize) -> MutexGuard<'_, Table<K, V>> {
        // The one user code that runs under the lock is a key's `Eq`, in `Table::find`, before any change: a panic in
        // it leaves the table as it was, and the lock's poison means nothing.
        self.tables[shard]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K, V> Clone for Family<K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::hash::BuildHasher;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::{Family, Loader, parts};
    use crate::Policy;

    // Model: row 19, holds 7.
    #[tokio::test(start_paused = true)]
    async fn a_key_past_its_shards_part_evicts_the_oldest_key_of_that_shard_alone() {
        let loads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&loads);
        let loader: Loader<u32, u32> = Arc::new(move |key| {
            counted.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move { Ok(key) })
        });
        let family = Family::new(
            Arc::new(|_: &u32, _: Option<&u32>| Policy::fresh(Duration::from_secs(60))),
            loader,
            128,
        );
        // Two shards of 64 keys: the keys of each, sorted by the family's own hasher.
        let shard = |key: &u32| family.inner.shard(family.inner.hasher.hash_one(key));
        let (first, second): (Vec<u32>, Vec<u32>) = (0..1_000).partition(|key| shard(key) == 0);

        // The oldest key of the cache is in the second shard, and the first shard gets one key past its part: the
        // cache holds 75 keys, under its bound of 128.
        let read = [second[0]].into_iter().chain(first[..65].iter().copied());
        for key in read.chain(second[1..10].iter().copied()) {
            family.get(key).await.unwrap();
        }
        assert_eq!(loads.load(Ordering::Relaxed), 75);

        for key in second[..10].iter().chain(&first[1..65]) {
            family.get(*key).await.unwrap();
        }
        assert_eq!(
            loads.load(Ordering::Relaxed),
            75,
            "every key but the first shard's oldest is kept"
        );

        family.get(first[0]).await.unwrap();
        assert_eq!(
            loads.load(Ordering::Relaxed),
            76,
            "the first shard's oldest key was evicted"
        );
    }

    #[test]
    fn a_cache_has_one_shard_per_64_keys_of_capacity_and_16_at_most() {
        let shards = |capacity| parts(capacity).count();

        assert_eq!(shards(0), 1);
        assert_eq!(shards(127), 1);
        assert_eq!(shards(128), 2);
        assert_eq!(shards(1_000), 15);
        assert_eq!(shards(1_024), 16);
        assert_eq!(shards(10_000), 16);
    }

    #[test]
    fn the_parts_of_the_shards_add_up_to_the_capacity() {
        for capacity in [
            0, 1, 63, 64, 127, 128, 1_000, 1_023, 1_024, 10_000, 1_000_003,
        ] {
            let parts: Vec<_> = parts(capacity).collect();

            assert_eq!(parts.iter().sum::<usize>(), capacity, "capacity {capacity}");
            assert!(
                parts.windows(2).all(|pair| pair[0] - pair[1] <= 1),
                "capacity {capacity}"
            );
        }
    }
}
