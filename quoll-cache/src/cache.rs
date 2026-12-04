//! A cache: one value, or a value per key.

use std::error::Error as StdError;
use std::fmt;
use std::hash::Hash;
use std::time::Duration;

use crate::family::Family;
use crate::table::Own;
use crate::{Changes, Error, Refresh};

/// One value, `Cache<V>`, or a value per key, `Cache<V, K>`, each loaded by the cache's load and kept by its policy.
///
/// [`Cache::builder`] gives a builder, whose [`build`](crate::CacheBuilder::build) makes a cache. Nothing loads when
/// the cache is built: the first read loads the value and waits for it. A read gives a clone of the value: a value
/// that is costly to clone may be an `Arc`. A clone of a `Cache` is a handle on the same values.
///
/// ```
/// use std::time::Duration;
///
/// use quoll_cache::{Cache, Policy};
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), quoll_cache::Error> {
/// let minute = Cache::builder().expire_after(Policy::fresh(Duration::from_secs(60)));
/// let config: Cache<String> =
///     minute.build(|(), _| async { Ok::<_, String>("debug = false".to_owned()) });
/// let lengths: Cache<usize, String> =
///     minute.build(|(), word: String| async move { Ok::<_, String>(word.len()) });
///
/// assert_eq!(config.get().await?, "debug = false");
/// assert_eq!(lengths.get("quoll".to_owned()).await?, 5);
/// # Ok(())
/// # }
/// ```
///
/// A value has at most one load running. The readers that come during it wait for it, and share what it gives. The
/// load runs in a task of its own: a reader that leaves stops nothing, and what the load gives is kept.
///
/// A key's work runs on the Tokio runtime of the call that gives it, or on the one its worker already runs on. In an
/// app with one runtime, every load runs on it. From a thread with no runtime, enter one with
/// [`Handle::enter`](tokio::runtime::Handle::enter), or the load waits for the key's next call. A
/// [`get`](Cache::get) that must load there returns an [`Error`]. A `refresh`, a `refresh_after` or an invalidation
/// there waits: its load starts at the key's next call, or ends with an [`Error`] if the key is evicted first. On a
/// `current_thread` runtime, a load runs only while that runtime is driven, and a reader on another runtime waits for
/// it. A runtime that stops ends the load running on it and the refresh queued after it, with an [`Error`]. The value
/// kept stays, and the window and the warm reloads go on from the key's next call. Each [`Changes::next`] is a call
/// of its key.
///
/// The runtime needs its timers: `enable_time` or `enable_all` on its builder, which `#[tokio::main]` and
/// `#[tokio::test]` turn on. On a runtime without them, the worker of a warm key or of a window panics in tokio as it
/// goes to sleep, and the read itself still returns. So does the worker of a followed key that fails while it serves a
/// value, as it waits for the expiry, during a load too: that load's readers then get an [`Error`]. tokio gives no way
/// to check it beforehand.
///
/// A cache holds 10 000 keys at most, or the bound of [`max_capacity`](crate::CacheBuilder::max_capacity), but for the
/// keys whose load runs or is about to start, the keys whose load still runs after an invalidation, the followed keys,
/// and the key just made. A new key past the bound, the end of each load past it, and a key's last follower dropped
/// past it, evict the key least recently read of its shard, with its value and its warm reloads: a cache has one shard
/// per 64 keys of its bound, 16 at most.
///
/// [The model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model) gives the state of a key, and the
/// row of each call and each event.
pub struct Cache<V, K: Shape = One> {
    pub(crate) family: Family<K::Inner, V>,
}

/// The key of a cache of one value, `Cache<V>`: there is none. It is neither `Hash` nor `Eq`, so it is no [`Key`].
#[derive(Debug, Clone, Copy, Default)]
pub struct One;

/// A key of a cache of a value per key, `Cache<V, K>`: any type that is `Clone`, `Eq` and `Hash`.
///
/// A key's `Eq` must not call the cache that holds it. It runs under the cache's lock, which such a call takes again:
/// std's `Mutex` may then deadlock or panic.
pub trait Key: Clone + Eq + Hash + Send + Sync + 'static {}

impl<T: Clone + Eq + Hash + Send + Sync + 'static> Key for T {}

/// Whether a cache keeps one value, [`One`], or a value per key, a [`Key`].
pub trait Shape: Clone + Send + Sync + 'static + sealed::Sealed {
    /// The key of the cache's map: `()` for one value.
    #[doc(hidden)]
    type Inner: Clone + Eq + Hash + Send + Sync + 'static;

    /// The key given to the loader, from the key of the map.
    #[doc(hidden)]
    fn from_inner(inner: Self::Inner) -> Self;

    /// The key given to the expiry, seen from the key of the map.
    #[doc(hidden)]
    fn as_outer(inner: &Self::Inner) -> &Self;
}

pub(crate) mod sealed {
    /// Only this crate implements [`Shape`](super::Shape): for [`One`](super::One), and for every
    /// [`Key`](super::Key), whose blanket impl leaves no other type to implement it for.
    pub trait Sealed {}

    /// Only this crate implements [`Join`](crate::Join): for [`NoTags`](crate::NoTags) and [`Tags`](crate::Tags).
    /// A seal of its own, as every key is [`Sealed`].
    pub trait Joins {}
}

impl sealed::Sealed for One {}

impl Shape for One {
    type Inner = ();

    fn from_inner((): ()) -> Self {
        One
    }

    fn as_outer((): &()) -> &Self {
        &One
    }
}

impl<K: Key> sealed::Sealed for K {}

impl<K: Key> Shape for K {
    type Inner = K;

    fn from_inner(inner: K) -> Self {
        inner
    }

    fn as_outer(inner: &K) -> &Self {
        inner
    }
}

impl<V: Clone + Send + Sync + 'static> Cache<V> {
    /// The value: at once while it is fresh or stale, else once a load ends. A stale read starts a reload in the
    /// background. Rows 1 to 5 of [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    ///
    /// # Errors
    ///
    /// The error of the load this read waited for, or its panic. An error when it must start a load and no Tokio
    /// runtime runs here: "a cached value must load within a Tokio runtime, and none runs here". A read that joins a
    /// running load, or one the key's worker runs next, gets that load's value.
    pub async fn get(&self) -> Result<V, Error> {
        self.family.get(()).await
    }

    /// As [`get`](Self::get), but the load this read asks for runs `load`, not the cache's: what this call knows
    /// that the cache's load does not. A read of a value missing, expired or stale asks for a load. A read that finds
    /// the value fresh, joins a load that runs or is asked already, or runs off a runtime, drops `load` unpolled. A
    /// [`refresh`](Self::refresh) that comes before the load starts joins it. Every other load runs the cache's.
    ///
    /// # Errors
    ///
    /// As [`get`](Self::get): the error of the load this read waited for, `load`'s own or another's, or its panic.
    pub async fn get_with<F, E>(&self, load: F) -> Result<V, Error>
    where
        F: Future<Output = Result<V, E>> + Send + 'static,
        E: Into<Box<dyn StdError + Send + Sync>>,
    {
        self.family.get_with((), Some(own(load))).await
    }

    /// Says that the value changed: a load starts now, or once the running one ends, as that one may have read before
    /// the change. Readers get the kept value meanwhile.
    ///
    /// Awaited, the [`Refresh`] gives the value of a load that started after the call, or that load's error. Dropped,
    /// the load runs all the same. The refreshes that come while a load runs share one load after it. Row 6 of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    pub fn refresh(&self) -> Refresh<V> {
        Refresh::new(self.family.refresh(()))
    }

    /// Starts a load once `window` has passed. The `refresh_after` calls that come meanwhile join it, so that the
    /// events of a burst give one load. The value invalidated during the window is not loaded. A window of 100 years or
    /// more never ends. Rows 7, 8 and 14 of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    pub fn refresh_after(&self, window: Duration) {
        self.family.refresh_after((), window);
    }

    /// Follows the value: its state first, the value kept or the failure of the last load, then each value a load
    /// keeps that differs from the one before it, each first failure of a row, and the first success after it.
    ///
    /// While the [`Changes`] lives, the value is reloaded as a [warm](crate::Policy::warm) one is. With no value, it
    /// loads at once when none of its loads has ended, else 100 ms or more after its last load, and after a failure at
    /// the end of its wait. Rows 9 to 11 and rule F of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    #[must_use]
    pub fn changes(&self) -> Changes<V>
    where
        V: PartialEq,
    {
        self.family.changes(())
    }

    /// Drops the value and its warm reloads: the next read waits for a new load. A load running now still answers its
    /// readers, and keeps nothing. A refresh queued after that load still loads once it ends, and keeps its value. Any
    /// load the value needs afterwards also starts once it ends: a key has one load at a time. A followed value keeps
    /// its [`Changes`], and reloads 100 ms or more after its last load, or at the end of its wait when it is failing.
    /// Rows 12 and 18 of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    pub fn invalidate(&self) {
        self.family.invalidate_all();
    }
}

impl<V: Clone + Send + Sync + 'static, K: Key> Cache<V, K> {
    /// The value of `key`: at once while it is fresh or stale, else once a load ends. A stale read starts a reload in
    /// the background. Rows 1 to 5 of [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    ///
    /// # Errors
    ///
    /// The error of the load this read waited for, or its panic. An error when it must start a load and no Tokio
    /// runtime runs here: "a cached value must load within a Tokio runtime, and none runs here". A read that joins a
    /// running load, or one the key's worker runs next, gets that load's value.
    pub async fn get(&self, key: K) -> Result<V, Error> {
        self.family.get(key).await
    }

    /// As [`get`](Self::get), but the load this read asks for runs `load`, not the cache's: what this call knows
    /// that the key does not carry, such as the request that asks. A read of a value missing, expired or stale, rows 2
    /// and 4 of [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model), asks for a load. A
    /// read that finds the value fresh, joins a load that runs or is asked already, or runs off a runtime, rows 1, 3
    /// and 5, drops `load` unpolled. The load runs in the key's worker, not in the caller's task: a caller that leaves
    /// cancels nothing.
    ///
    /// A [`refresh`](Self::refresh) that comes before the load starts joins it, and gets the value `load` gives. Every
    /// other load runs the cache's: a refresh asked on its own, a window, a warm reload. The policy of the value is
    /// chosen as for the cache's load.
    ///
    /// ```
    /// use quoll_cache::Cache;
    ///
    /// /// A page, loaded for the caller that asks: the caller is not part of the key.
    /// async fn page(id: u32, caller: &'static str) -> Result<String, std::io::Error> {
    ///     Ok(format!("page {id}, loaded for {caller}"))
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), quoll_cache::Error> {
    /// let pages: Cache<String, u32> = Cache::builder().build(|(), id: u32| page(id, "a refresh"));
    ///
    /// let first = pages.get_with(7, page(7, "ana")).await?;
    /// // Still fresh: bob's load is dropped unpolled.
    /// let second = pages.get_with(7, page(7, "bob")).await?;
    ///
    /// assert_eq!(first, "page 7, loaded for ana");
    /// assert_eq!(second, first);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`get`](Self::get): the error of the load this read waited for, `load`'s own or another's, or its panic.
    pub async fn get_with<F, E>(&self, key: K, load: F) -> Result<V, Error>
    where
        F: Future<Output = Result<V, E>> + Send + 'static,
        E: Into<Box<dyn StdError + Send + Sync>>,
    {
        self.family.get_with(key, Some(own(load))).await
    }

    /// Says that the value of `key` changed, kept or not: a load starts now, or once the running one ends. Readers get
    /// the kept value meanwhile.
    ///
    /// Awaited, the [`Refresh`] gives the value of a load that started after the call, or that load's error. Dropped,
    /// the load runs all the same. Row 6 of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    pub fn refresh(&self, key: K) -> Refresh<V> {
        Refresh::new(self.family.refresh(key))
    }

    /// Starts a load of `key` once `window` has passed. The `refresh_after` calls of the key that come meanwhile join
    /// it. The key invalidated during the window is not loaded. A window of 100 years or more never ends. Rows 7, 8
    /// and 14 of [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    ///
    /// A key with no entry yet gets one, which counts toward [`max_capacity`](crate::CacheBuilder::max_capacity) as a
    /// read key does: many keys that are never read evict the values that are.
    pub fn refresh_after(&self, key: K, window: Duration) {
        self.family.refresh_after(key, window);
    }

    /// Follows the value of `key`: its state first, the value kept or the failure of the last load, then each value a
    /// load keeps that differs from the one before it, each first failure of a row, and the first success after it.
    ///
    /// While one of its [`Changes`] lives, the key is reloaded as a [warm](crate::Policy::warm) one is. With no value,
    /// it loads at once when none of its loads has ended, else 100 ms or more after its last load, and after a failure
    /// at the end of its wait. Rows 9 to 11 and rule F of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    ///
    /// A followed key is never evicted: it stays past [`max_capacity`](crate::CacheBuilder::max_capacity) until its
    /// last `Changes` is dropped. The memory of a cache grows with the keys it follows, which the app bounds.
    #[must_use]
    pub fn changes(&self, key: K) -> Changes<V>
    where
        V: PartialEq,
    {
        self.family.changes(key)
    }

    /// Drops the value of `key` and its warm reloads: its next read waits for a new load. A load of it running now
    /// still answers its readers, and keeps nothing. A refresh queued after that load still loads once it ends, and
    /// keeps its value. Any load the key needs afterwards also starts once it ends: a key has one load at a time. A
    /// followed key keeps its [`Changes`], and reloads 100 ms or more after its last load, or at the end of its wait
    /// when it is failing. Rows 12 and 18 of
    /// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model).
    pub fn invalidate(&self, key: &K) {
        self.family.invalidate(key);
    }

    /// Invalidates each key for which `predicate` is true, as [`invalidate`](Cache::invalidate) does. It goes over the
    /// shards of the cache one after the other, not all at one moment: a key made by a read while it runs may be
    /// invalidated or kept.
    pub fn invalidate_entries_if(&self, predicate: impl Fn(&K) -> bool) {
        self.family.invalidate_where(predicate);
    }

    /// Invalidates every key, as [`invalidate`](Cache::invalidate) does. It goes over the shards of the cache one after
    /// the other, not all at one moment: a key made by a read while it runs may be invalidated or kept.
    pub fn invalidate_all(&self) {
        self.family.invalidate_all();
    }
}

impl<V, K: Shape> Clone for Cache<V, K> {
    fn clone(&self) -> Self {
        Self {
            family: self.family.clone(),
        }
    }
}

impl<V, K: Shape> fmt::Debug for Cache<V, K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cache").finish_non_exhaustive()
    }
}

/// A read's own load, boxed, its error made the cache's.
fn own<V, F, E>(load: F) -> Own<V>
where
    F: Future<Output = Result<V, E>> + Send + 'static,
    E: Into<Box<dyn StdError + Send + Sync>>,
{
    Box::pin(async move { load.await.map_err(|error| Error::failed(error.into())) })
}
