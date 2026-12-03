//! The builder of a cache: its source, its policy, its capacity and its tags.

use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;

use crate::cache::Shape;
use crate::family::{CAPACITY, Chooser, Family, Loader};
use crate::{Cache, Error, Expiry, Join, NoTags, Policy, Tags};

/// The settings of a cache, from [`Cache::builder`].
///
/// Each method gives a new builder and leaves this one as it is, so that one builder makes several caches, and the
/// settings they share are written once.
///
/// - [`source`](CacheBuilder::source): what each load is given a clone of, the app's client. `()` without it.
/// - [`expire_after`](CacheBuilder::expire_after): a [`Policy`], or an [`Expiry`]. Without it, the values are kept
///   until they are invalidated or evicted.
/// - [`max_capacity`](CacheBuilder::max_capacity): the keys a cache holds, 10 000 without it.
/// - [`tags`](CacheBuilder::tags): the [`Tags`] each cache joins.
pub struct CacheBuilder<S, X, G> {
    capacity: usize,
    expiry: Arc<X>,
    source: S,
    tags: G,
}

impl Cache<()> {
    /// A builder with no source, whose caches keep their values until they are invalidated or evicted, 10 000 keys at
    /// most, and join no tags.
    #[must_use]
    pub fn builder() -> CacheBuilder<(), Policy, NoTags> {
        CacheBuilder {
            capacity: CAPACITY,
            expiry: Arc::new(Policy::fresh(Duration::MAX)),
            source: (),
            tags: NoTags,
        }
    }
}

impl<S: Clone, X, G: Clone> CacheBuilder<S, X, G> {
    /// Each load is given its own clone of `source`: the client of the daemon or of the API it calls.
    #[must_use]
    pub fn source<T: Clone>(&self, source: &T) -> CacheBuilder<T, X, G> {
        CacheBuilder {
            capacity: self.capacity,
            expiry: Arc::clone(&self.expiry),
            source: source.clone(),
            tags: self.tags.clone(),
        }
    }

    /// The policy of every value, a [`Policy`], or an [`Expiry`], which gives each value its policy from its key and
    /// the value itself, each time it is loaded.
    #[must_use]
    pub fn expire_after<Y>(&self, expiry: Y) -> CacheBuilder<S, Y, G> {
        CacheBuilder {
            capacity: self.capacity,
            expiry: Arc::new(expiry),
            source: self.source.clone(),
            tags: self.tags.clone(),
        }
    }

    /// Each cache holds `keys` keys at most, but for the keys whose load runs or is about to start, the keys whose
    /// load still runs after an invalidation, and the key just made. A new key past the bound, and the end of each load
    /// past it, evict the keys least recently read of their shard, with their values and their warm reloads (row 19 of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model)). The bound counts keys, not
    /// bytes. With fewer keys in a shard's part than the loads of that shard that run at once, a key whose load ends is
    /// evicted at once, even one read more recently: with `max_capacity(1)` and a long load of one key running, each
    /// read of another key loads it.
    ///
    /// A cache has one shard per 64 keys of its bound, 16 at most, and the hash of a key picks its shard. A shard may
    /// get more keys than its part, and evict while the cache holds fewer keys than its bound: after reads of as many
    /// distinct keys as the bound, 4.8 % fewer at 1 000 keys and 1.6 % at 10 000. Set the bound above the keys that are
    /// read again and again: with as many keys as the bound read in a loop, about half the reads load. A bound 25 %
    /// above them keeps that under 3 % up to 1 000 keys, and 10 % above under 4 % from 5 000 keys
    /// ([Capacity](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#capacity)). The fix of this is
    /// [#176](https://github.com/4thlabs/quoll/issues/176).
    ///
    /// Zero keeps no value: a load answers its readers alone, and each key is evicted as its last load ends. Its
    /// followers are told no value, and end then. A key that is only followed never loads: its followers wait until
    /// another key is made or a load ends, which evicts it. Each [`build`](CacheBuilder::build) of such a cache logs it
    /// at `WARN`.
    #[must_use]
    pub fn max_capacity(&self, keys: usize) -> Self {
        let capacity = keys;

        CacheBuilder {
            capacity,
            expiry: Arc::clone(&self.expiry),
            source: self.source.clone(),
            tags: self.tags.clone(),
        }
    }

    /// Each cache joins `tags`, whose [`invalidate`](Tags::invalidate) invalidates a tag's keys in all of them. The
    /// key of such a cache is its tag alone, or a pair of its tag and the call's own arguments.
    #[must_use]
    pub fn tags<T>(&self, tags: &Tags<T>) -> CacheBuilder<S, X, Tags<T>> {
        CacheBuilder {
            capacity: self.capacity,
            expiry: Arc::clone(&self.expiry),
            source: self.source.clone(),
            tags: tags.clone(),
        }
    }

    /// A cache whose values `load` loads, given a clone of the source and the key: `Cache<V>` for one value, whose
    /// load ignores its key, `|source, _|`, and `Cache<V, K>` for a value per key.
    ///
    /// The load gives `Result<V, E>`, where `E` is any error type, or a `String`. Nothing loads before the first read.
    pub fn build<V, K, F, Fut, E>(&self, load: F) -> Cache<V, K>
    where
        V: Clone + Send + Sync + 'static,
        K: Shape,
        S: Send + Sync + 'static,
        X: Expiry<V, K> + Send + Sync + 'static,
        G: Join<V, K>,
        F: Fn(S, K) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<V, E>> + Send + 'static,
        E: Into<Box<dyn StdError + Send + Sync>>,
    {
        let source = self.source.clone();
        let loader: Loader<K::Inner, V> = Arc::new(move |key| -> BoxFuture<'static, _> {
            let loading = load(source.clone(), K::from_inner(key));

            Box::pin(async move { loading.await.map_err(|error| Error::failed(error.into())) })
        });
        let expiry = Arc::clone(&self.expiry);
        let chooser: Chooser<K::Inner, V> =
            Arc::new(move |key, value| expiry.policy(K::as_outer(key), value));

        // The bound evicts each key as its load ends.
        if self.capacity == 0 {
            tracing::warn!("max_capacity(0): this cache keeps nothing");
        }
        let cache = Cache {
            family: Family::new(chooser, loader, self.capacity),
        };

        self.tags.join(&cache);
        cache
    }
}

impl<S: Clone, X, G: Clone> Clone for CacheBuilder<S, X, G> {
    fn clone(&self) -> Self {
        Self {
            capacity: self.capacity,
            expiry: Arc::clone(&self.expiry),
            source: self.source.clone(),
            tags: self.tags.clone(),
        }
    }
}

impl<S, X, G> fmt::Debug for CacheBuilder<S, X, G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CacheBuilder")
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}
