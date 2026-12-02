//! The keys and values of the benches: small ones, large ones, and tracked ones for the hit ratio.

use std::collections::{HashMap, HashSet};
use std::fmt::Debug;
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

/// The type of a key and of its value, and how the `i`th of each is made.
pub trait Size: 'static {
    /// The key.
    type Key: Clone + Debug + Eq + Hash + Send + Sync + 'static;
    /// The value.
    type Value: Clone + Send + Sync + 'static;

    /// The `i`th key.
    fn key(i: u64) -> Self::Key;
    /// The value that a load of `key` gives.
    fn value(key: &Self::Key) -> Self::Value;
}

/// A `u64` key and a `u64` value: the cost of the cache alone.
#[derive(Debug)]
pub struct Small;

impl Size for Small {
    type Key = u64;
    type Value = u64;

    fn key(i: u64) -> u64 {
        i
    }

    fn value(key: &u64) -> u64 {
        key.wrapping_mul(31)
    }
}

/// A `String` key of 56 bytes, the path of a route, and a value of 1 KiB, behind an `Arc` as quoll-cache's
/// docs advise for a value that is costly to clone.
#[derive(Debug)]
pub struct Large;

/// The bytes of a large value.
const VALUE: usize = 1024;

impl Size for Large {
    type Key = String;
    type Value = Arc<[u8]>;

    fn key(i: u64) -> String {
        format!("/api/v1/tenants/{:08}/users/{i:016}/settings", i % 97)
    }

    fn value(key: &String) -> Arc<[u8]> {
        let byte = key.len().to_le_bytes()[0];

        Arc::from(vec![byte; VALUE])
    }
}

/// A `u64` key and a [`Live`] value, whose copies are counted: what the hit ratio reads to know which keys a cache
/// holds, through no API of the cache.
#[derive(Debug)]
pub struct Tracked;

impl Size for Tracked {
    type Key = u64;
    type Value = Live;

    fn key(i: u64) -> u64 {
        i
    }

    fn value(key: &u64) -> Live {
        Live::new(*key)
    }
}

/// The copies alive of each key's value, made since the last [`Live::reset`].
static LIVE: LazyLock<Mutex<HashMap<u64, u64>>> = LazyLock::new(Mutex::default);

/// The count of [`Live::reset`]: a copy made before the last one is not counted.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn live() -> MutexGuard<'static, HashMap<u64, u64>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The value of a key, counted from its load to the drop of its last copy.
#[derive(Debug)]
pub struct Live {
    key: u64,
    generation: u64,
}

impl Live {
    fn new(key: u64) -> Self {
        let mut live = live();

        *live.entry(key).or_default() += 1;
        Self {
            key,
            generation: GENERATION.load(Ordering::Relaxed),
        }
    }

    /// The keys of which a copy is alive. Once the reader dropped what its reads gave, these are the keys the cache
    /// holds.
    #[must_use]
    pub fn held() -> HashSet<u64> {
        live().keys().copied().collect()
    }

    /// Forgets every copy, before a new cache is run. A copy made earlier, dropped later, is then not counted.
    pub fn reset() {
        let mut live = live();

        GENERATION.fetch_add(1, Ordering::Relaxed);
        live.clear();
    }
}

impl Clone for Live {
    fn clone(&self) -> Self {
        let mut live = live();

        if self.generation == GENERATION.load(Ordering::Relaxed) {
            *live.entry(self.key).or_default() += 1;
        }

        Self {
            key: self.key,
            generation: self.generation,
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut live = live();

        if self.generation != GENERATION.load(Ordering::Relaxed) {
            return;
        }

        if let Some(copies) = live.get_mut(&self.key) {
            *copies -= 1;

            if *copies == 0 {
                live.remove(&self.key);
            }
        }
    }
}
