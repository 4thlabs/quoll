//! Each cache behind one trait: a read that loads the value it does not hold, and an invalidation.
//!
//! A cache takes its key as its API does. quoll-cache and moka take it by value, so a read clones the caller's key,
//! and that clone is part of its time. quick_cache and mini-moka borrow it, and clone it only to store it.

use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Size, block_on};

/// A cache under bench: `S` gives its keys and values.
pub trait Bench: Send + Sync + 'static {
    /// The keys and values.
    type S: Size;

    /// A cache of `capacity` keys at most, whose loads `loads` counts.
    fn new(capacity: u64, loads: Loads) -> Self;

    /// The value of `key`, loaded when the cache does not hold it.
    fn get(&self, key: &<Self::S as Size>::Key) -> <Self::S as Size>::Value;

    /// Drops the value of `key`.
    fn invalidate(&self, key: &<Self::S as Size>::Key);

    /// Runs the eviction that the cache put off, so that it holds what its bound says. Only moka and mini-moka put it
    /// off.
    fn settle(&self) {}

    /// Whether the cache holds `key`, by its own API, which reads no value and changes no order. quoll-cache has
    /// none: `None`.
    fn contains(&self, _key: &<Self::S as Size>::Key) -> Option<bool> {
        None
    }
}

/// The keys `0..n`, made before the time starts.
pub fn keys<S: Size>(n: u64) -> Vec<S::Key> {
    (0..n).map(S::key).collect()
}

/// A cache of `capacity` that holds `keys`.
pub fn loaded<C: Bench>(capacity: u64, keys: &[<C::S as Size>::Key]) -> C {
    let cache = C::new(capacity, Loads::default());

    for key in keys {
        cache.get(key);
    }

    cache
}

/// What the loads of a cache count, for its hit ratio. The timed benches count nothing, so that their threads share
/// no counter.
#[derive(Debug, Clone, Default)]
pub struct Loads(Option<Arc<AtomicU64>>);

impl Loads {
    /// Loads counted by `counter`.
    #[must_use]
    pub fn counted(counter: &Arc<AtomicU64>) -> Self {
        Self(Some(Arc::clone(counter)))
    }

    /// The load of `key`, counted.
    fn load<S: Size>(&self, key: &S::Key) -> S::Value {
        if let Some(counter) = &self.0 {
            counter.fetch_add(1, Ordering::Relaxed);
        }

        S::value(key)
    }
}

/// quoll-cache: a `Cache<V, K>` with no expiry, read through [`block_on`].
pub struct Quoll<S: Size>(quoll_cache::Cache<S::Value, S::Key>);

impl<S: Size> Bench for Quoll<S> {
    type S = S;

    fn new(capacity: u64, loads: Loads) -> Self {
        let capacity = usize::try_from(capacity).expect("a capacity that fits a usize");
        let cache =
            quoll_cache::Cache::builder()
                .max_capacity(capacity)
                .build(move |(), key: S::Key| {
                    let value = loads.load::<S>(&key);

                    async move { Ok::<_, Infallible>(value) }
                });

        Self(cache)
    }

    fn get(&self, key: &S::Key) -> S::Value {
        block_on(self.0.get(key.clone())).expect("a load that never fails")
    }

    fn invalidate(&self, key: &S::Key) {
        self.0.invalidate(key);
    }
}

/// moka's `sync::Cache`, read with `get_with`.
pub struct MokaSync<S: Size> {
    cache: moka::sync::Cache<S::Key, S::Value>,
    loads: Loads,
}

impl<S: Size> Bench for MokaSync<S> {
    type S = S;

    fn new(capacity: u64, loads: Loads) -> Self {
        Self {
            cache: moka::sync::Cache::new(capacity),
            loads,
        }
    }

    fn get(&self, key: &S::Key) -> S::Value {
        self.cache
            .get_with(key.clone(), || self.loads.load::<S>(key))
    }

    fn invalidate(&self, key: &S::Key) {
        self.cache.invalidate(key);
    }

    fn settle(&self) {
        self.cache.run_pending_tasks();
    }

    fn contains(&self, key: &S::Key) -> Option<bool> {
        Some(self.cache.contains_key(key))
    }
}

/// moka's `future::Cache`, read with `get_with` through [`block_on`].
pub struct MokaFuture<S: Size> {
    cache: moka::future::Cache<S::Key, S::Value>,
    loads: Loads,
}

impl<S: Size> Bench for MokaFuture<S> {
    type S = S;

    fn new(capacity: u64, loads: Loads) -> Self {
        Self {
            cache: moka::future::Cache::new(capacity),
            loads,
        }
    }

    fn get(&self, key: &S::Key) -> S::Value {
        block_on(
            self.cache
                .get_with(key.clone(), async { self.loads.load::<S>(key) }),
        )
    }

    fn invalidate(&self, key: &S::Key) {
        block_on(self.cache.invalidate(key));
    }

    fn settle(&self) {
        block_on(self.cache.run_pending_tasks());
    }

    fn contains(&self, key: &S::Key) -> Option<bool> {
        Some(self.cache.contains_key(key))
    }
}

/// quick_cache's `sync::Cache`, read with `get_or_insert_with`.
pub struct QuickCache<S: Size> {
    cache: quick_cache::sync::Cache<S::Key, S::Value>,
    loads: Loads,
}

impl<S: Size> Bench for QuickCache<S> {
    type S = S;

    fn new(capacity: u64, loads: Loads) -> Self {
        let capacity = usize::try_from(capacity).expect("a capacity that fits a usize");

        Self {
            cache: quick_cache::sync::Cache::new(capacity),
            loads,
        }
    }

    fn get(&self, key: &S::Key) -> S::Value {
        let loaded = self
            .cache
            .get_or_insert_with(key, || Ok::<_, Infallible>(self.loads.load::<S>(key)));

        match loaded {
            Ok(value) => value,
            Err(never) => match never {},
        }
    }

    fn invalidate(&self, key: &S::Key) {
        self.cache.remove(key);
    }

    fn contains(&self, key: &S::Key) -> Option<bool> {
        Some(self.cache.contains_key(key))
    }
}

/// mini-moka's `sync::Cache`. It has no read that loads, so a miss is a `get`, a load, then an `insert`: two readers
/// of one key may both load it.
pub struct MiniMoka<S: Size> {
    cache: mini_moka::sync::Cache<S::Key, S::Value>,
    loads: Loads,
}

impl<S: Size> Bench for MiniMoka<S> {
    type S = S;

    fn new(capacity: u64, loads: Loads) -> Self {
        Self {
            cache: mini_moka::sync::Cache::new(capacity),
            loads,
        }
    }

    fn get(&self, key: &S::Key) -> S::Value {
        if let Some(value) = self.cache.get(key) {
            return value;
        }

        let value = self.loads.load::<S>(key);

        self.cache.insert(key.clone(), value.clone());
        value
    }

    fn invalidate(&self, key: &S::Key) {
        self.cache.invalidate(key);
    }

    fn settle(&self) {
        mini_moka::sync::ConcurrentCacheExt::sync(&self.cache);
    }

    fn contains(&self, key: &S::Key) -> Option<bool> {
        Some(self.cache.contains_key(key))
    }
}

// The caches' own `Debug` needs a `Debug` value, which the benches do not ask of their values.
macro_rules! debug {
    ($($name:ident),*) => {
        $(
            impl<S: Size> fmt::Debug for $name<S> {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.debug_struct(stringify!($name)).finish_non_exhaustive()
                }
            }
        )*
    };
}

debug!(Quoll, MokaSync, MokaFuture, QuickCache, MiniMoka);
