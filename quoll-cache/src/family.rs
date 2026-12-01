//! The slots of a cache, one per key, at most `capacity` keys, the least recently read evicted first.
//!
//! The map grows as keys come, so that a cache of one value holds one key's room. The bound is kept by hand rather
//! than by the map, so that a key whose load runs is never evicted: its readers and a new read would get two loads.
//! Past the bound while every older key loads, the map holds more keys until the next one comes.

use std::hash::Hash;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use lru::LruCache;

use crate::slot::{Chooser, Done, Loader, Slot};
use crate::{Changes, Error};

/// The keys a cache holds when its builder gives no other bound.
pub(crate) const CAPACITY: NonZeroUsize = NonZeroUsize::new(10_000).expect("not zero");

/// The slots of a family, least recently read first.
type Slots<K, V> = LruCache<K, Arc<Slot<K, V>>>;

/// The slots of the keys `K`, each loaded and kept by the family's loader and chooser.
pub(crate) struct Family<K, V> {
    inner: Arc<Inner<K, V>>,
}

/// A family that does not keep its slots alive, for what invalidates it from outside: its tags.
pub(crate) struct WeakFamily<K, V> {
    inner: Weak<Inner<K, V>>,
}

struct Inner<K, V> {
    chooser: Chooser<K, V>,
    loader: Loader<K, V>,
    capacity: NonZeroUsize,
    slots: Mutex<Slots<K, V>>,
}

/// Whether finding a slot counts as a read of its key, which keeps it from eviction.
#[derive(Clone, Copy)]
enum Touch {
    Read,
    Other,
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
                slots: Mutex::new(LruCache::unbounded()),
            }),
        }
    }

    pub(crate) async fn get(&self, key: K) -> Result<V, Error> {
        self.slot(&key, Touch::Read).read(key).await
    }

    pub(crate) fn refresh(&self, key: K) -> Done<V> {
        self.slot(&key, Touch::Other).refresh(key)
    }

    pub(crate) fn refresh_after(&self, key: K, window: Duration) {
        self.slot(&key, Touch::Other).refresh_after(key, window);
    }

    pub(crate) fn changes(&self, key: &K) -> Changes<V>
    where
        V: PartialEq,
    {
        self.slot(key, Touch::Other).changes()
    }

    pub(crate) fn invalidate(&self, key: &K) {
        let slot = self.inner.lock().pop(key);

        if let Some(slot) = slot {
            slot.leave();
        }
    }

    pub(crate) fn invalidate_all(&self) {
        let slots = {
            let mut slots = self.inner.lock();
            let mut taken = Vec::with_capacity(slots.len());

            while let Some((_, slot)) = slots.pop_lru() {
                taken.push(slot);
            }

            taken
        };

        for slot in slots {
            slot.leave();
        }
    }

    /// Invalidates each key that `predicate` holds. The predicate is the user's code: it runs out of the lock, on a
    /// copy of the keys.
    pub(crate) fn invalidate_where(&self, predicate: impl Fn(&K) -> bool) {
        let keys: Vec<K> = self
            .inner
            .lock()
            .iter()
            .map(|(key, _)| key.clone())
            .collect();
        let invalidated: Vec<K> = keys.into_iter().filter(|key| predicate(key)).collect();
        let slots: Vec<_> = {
            let mut slots = self.inner.lock();

            invalidated
                .iter()
                .filter_map(|key| slots.pop(key))
                .collect()
        };

        for slot in slots {
            slot.leave();
        }
    }

    pub(crate) fn downgrade(&self) -> WeakFamily<K, V> {
        WeakFamily {
            inner: Arc::downgrade(&self.inner),
        }
    }

    /// The slot of `key`, made when it has none, which may evict the key least recently read.
    fn slot(&self, key: &K, touch: Touch) -> Arc<Slot<K, V>> {
        let mut slots = self.inner.lock();
        let found = match touch {
            Touch::Read => slots.get(key),
            Touch::Other => slots.peek(key),
        };

        if let Some(slot) = found {
            return Arc::clone(slot);
        }

        let slot = Slot::new(
            Arc::clone(&self.inner.chooser),
            Arc::clone(&self.inner.loader),
        );
        slots.put(key.clone(), Arc::clone(&slot));

        let evicted = Self::evict(&mut slots, self.inner.capacity, key);

        drop(slots);
        for evicted in evicted {
            evicted.leave();
        }

        slot
    }

    /// Evicts the keys least recently read past `capacity`, but `new` and the keys whose load runs.
    fn evict(slots: &mut Slots<K, V>, capacity: NonZeroUsize, new: &K) -> Vec<Arc<Slot<K, V>>> {
        let mut evicted = Vec::new();

        while slots.len() > capacity.get() {
            // The iterator goes from the key read last to the key read first.
            let oldest = slots
                .iter()
                .rev()
                .find(|(key, slot)| *key != new && !slot.is_loading())
                .map(|(key, _)| key.clone());
            let Some(oldest) = oldest else { break };

            evicted.extend(slots.pop(&oldest));
        }

        evicted
    }
}

impl<K, V> WeakFamily<K, V> {
    /// The family, while a cache still holds it.
    pub(crate) fn upgrade(&self) -> Option<Family<K, V>> {
        self.inner.upgrade().map(|inner| Family { inner })
    }
}

impl<K, V> Inner<K, V> {
    fn lock(&self) -> MutexGuard<'_, Slots<K, V>> {
        // The user's code that runs under the lock is the `Hash`, `Eq` and `Clone` of a key, before any change of the
        // keys: a panic in it leaves them as they were.
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K, V> Clone for Family<K, V> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}
