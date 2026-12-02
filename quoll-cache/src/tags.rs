//! Tags, which invalidate the keys of one service, user or tenant across caches.

use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::Cache;
use crate::cache::{Key, Shape, sealed};
use crate::family::WeakFamily;

/// Tags that invalidate keys across caches: the keys of a service, a user or a tenant.
///
/// [`CacheBuilder::tags`](crate::CacheBuilder::tags) makes each cache of the builder join them. The key of such a cache
/// is its tag `T` alone, or a pair of its tag and the call's own arguments: a [`Tagged`] key.
/// [`invalidate`](Tags::invalidate) invalidates the keys of a tag in every cache that joined.
///
/// ```
/// use std::time::Duration;
///
/// use quoll_cache::{Cache, Policy, Tags};
///
/// /// A service the app calls.
/// #[derive(Debug, Clone, PartialEq, Eq, Hash)]
/// struct Service(&'static str);
///
/// let tags = Tags::new();
/// let calls = Cache::builder()
///     .expire_after(Policy::fresh(Duration::from_secs(60)))
///     .tags(&tags);
/// let status: Cache<String, Service> = calls.build(|(), service: Service| async move {
///     Ok::<_, String>(format!("{} is up", service.0))
/// });
/// let pages: Cache<String, (Service, u32)> =
///     calls.build(|(), (service, page): (Service, u32)| async move {
///         Ok::<_, String>(format!("page {page} of {}", service.0))
///     });
///
/// // Both caches forget Forgejo's keys.
/// tags.invalidate(&Service("forgejo"));
/// # let _ = (status, pages);
/// ```
///
/// The tags hold no cache alive: a cache dropped leaves them.
pub struct Tags<T> {
    members: Arc<Mutex<Vec<Arc<dyn Member<T>>>>>,
}

/// A key that belongs to a tag `T`: the tag itself, or a pair of the tag and the call's own arguments.
pub trait Tagged<T> {
    /// The tag of this key.
    fn tag(&self) -> &T;
}

impl<T> Tagged<T> for T {
    fn tag(&self) -> &T {
        self
    }
}

impl<T, A> Tagged<T> for (T, A) {
    fn tag(&self) -> &T {
        &self.0
    }
}

/// What a built cache joins: nothing, [`NoTags`], or the [`Tags`] of its builder.
pub trait Join<V, K: Shape>: sealed::Joins {
    /// Adds `cache` to the members of the tags, if any.
    #[doc(hidden)]
    fn join(&self, cache: &Cache<V, K>);
}

/// No tags: each cache of the builder is invalidated on its own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTags;

impl sealed::Joins for NoTags {}

impl<V, K: Shape> Join<V, K> for NoTags {
    fn join(&self, _: &Cache<V, K>) {}
}

impl<T> sealed::Joins for Tags<T> {}

impl<V, K, T> Join<V, K> for Tags<T>
where
    V: Clone + Send + Sync + 'static,
    K: Key + Tagged<T>,
    T: 'static,
{
    fn join(&self, cache: &Cache<V, K>) {
        let joined = Joined {
            family: cache.family.downgrade(),
            tag: PhantomData,
        };
        let mut members = self.lock();

        // The caches dropped since leave, so that a builder that makes caches again and again keeps no list of them.
        members.retain(|member| member.alive());
        members.push(Arc::new(joined));
    }
}

/// A cache that joined some tags, as they see it.
trait Member<T>: Send + Sync {
    fn alive(&self) -> bool;

    fn invalidate_where(&self, predicate: &dyn Fn(&T) -> bool);
}

struct Joined<K, V, T> {
    family: WeakFamily<K, V>,
    tag: PhantomData<fn(&T)>,
}

impl<K, V, T> Member<T> for Joined<K, V, T>
where
    K: Key + Tagged<T>,
    V: Clone + Send + Sync + 'static,
{
    fn alive(&self) -> bool {
        // Under the lock of the members: an upgrade there could drop the last cache, and the user's values with it.
        self.family.is_alive()
    }

    fn invalidate_where(&self, predicate: &dyn Fn(&T) -> bool) {
        if let Some(family) = self.family.upgrade() {
            family.invalidate_where(|key: &K| predicate(key.tag()));
            // The last cache, dropped meanwhile, leaves this handle the last: the values go with it, and their `Drop`
            // is caught.
            crate::worker::dropped(family);
        }
    }
}

impl<T> Tags<T> {
    /// Tags that no cache joined yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            members: Arc::default(),
        }
    }

    /// Invalidates the keys of `tag` in every cache that joined these tags.
    pub fn invalidate(&self, tag: &T)
    where
        T: PartialEq,
    {
        self.invalidate_where(|other| other == tag);
    }

    /// Invalidates the keys of each tag for which `predicate` is true, in every cache that joined these tags.
    pub fn invalidate_where(&self, predicate: impl Fn(&T) -> bool) {
        // The predicate is the user's code: it runs out of the lock, on a copy of the list.
        let members = self.lock().clone();

        for member in members {
            member.invalidate_where(&predicate);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<dyn Member<T>>>> {
        // No code of the user's runs under the lock.
        self.members.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T> Default for Tags<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Clone for Tags<T> {
    fn clone(&self) -> Self {
        Self {
            members: Arc::clone(&self.members),
        }
    }
}

impl<T> fmt::Debug for Tags<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tags").finish_non_exhaustive()
    }
}
