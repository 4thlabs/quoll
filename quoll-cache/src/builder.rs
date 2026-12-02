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

    /// Each cache holds `keys` keys at most. A new key past the bound evicts the key least recently read, with its
    /// value and its warm reloads. The bound counts keys, not bytes.
    ///
    /// Zero keeps no value for the reads: only the readers that come during a load share it, as with a `fresh` of
    /// zero. The followers of [`changes`](Cache::changes) are told each value all the same, as a value usable for no
    /// time is kept for them, until another key comes: that key evicts the followed one, and its followers end. The
    /// [`refresh_after`](Cache::refresh_after) window of a key ends when another key comes too, as that key evicts it.
    /// Each [`build`](CacheBuilder::build) of such a cache logs it at `WARN`.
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
        // A cache that holds no key keeps no value: the path of a value usable for no time.
        let chooser: Chooser<K::Inner, V> = if self.capacity == 0 {
            tracing::warn!("max_capacity(0): this cache keeps nothing");
            Arc::new(|_, _| Policy::fresh(Duration::ZERO))
        } else {
            Arc::new(move |key, value| expiry.policy(K::as_outer(key), value))
        };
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
