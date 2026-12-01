//! How long a value is used once it is loaded, and whether it is reloaded with no reader.

use std::time::Duration;

/// How long a value is used once it is loaded, and whether it is reloaded with no reader.
///
/// - [`fresh(d)`](Policy::fresh): for `d` after its load ends, a read gets the value as it is.
/// - [`.stale(s)`](Policy::stale): for `s` after that, a read still gets it at once, and starts a reload in the
///   background. Past both, the value is expired: a read waits for a new load.
/// - [`.warm()`](Policy::warm): the value is reloaded `fresh` after each load ends, with no reader, from its first
///   load on.
///
/// A `fresh` of zero keeps nothing: only the readers that come during a load share it. A value usable for no time,
/// `fresh` of zero and no `stale`, is not kept, and replaces the value kept before it. With a `stale`, it is kept for
/// its `stale`.
///
/// ```
/// use std::time::Duration;
///
/// use quoll_cache::Policy;
///
/// const MINUTE: Duration = Duration::from_secs(60);
///
/// /// A time to live.
/// const TTL: Policy = Policy::fresh(MINUTE);
/// /// Stale-while-revalidate.
/// const SWR: Policy = Policy::fresh(MINUTE).stale(Duration::from_secs(600));
/// /// Refresh-ahead.
/// const AHEAD: Policy = Policy::fresh(MINUTE).warm();
/// /// An informer: loaded at the start, reloaded at each event, and every 10 minutes as the net for a lost event.
/// const INFORMER: Policy = Policy::fresh(Duration::from_secs(600)).stale(Duration::MAX).warm();
/// /// Coalescing alone.
/// const COALESCE: Policy = Policy::fresh(Duration::ZERO);
/// # let _ = (TTL, SWR, AHEAD, INFORMER, COALESCE);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Policy {
    fresh: Duration,
    stale: Duration,
    warm: bool,
}

impl Policy {
    /// A value fresh for `fresh` after its load ends, then expired, and never reloaded with no reader.
    #[must_use]
    pub const fn fresh(fresh: Duration) -> Self {
        Self {
            fresh,
            stale: Duration::ZERO,
            warm: false,
        }
    }

    /// The value is still read at once for `stale` after it stops being fresh, and each such read starts a reload in
    /// the background. `Duration::MAX` keeps it for ever.
    #[must_use]
    pub const fn stale(self, stale: Duration) -> Self {
        Self { stale, ..self }
    }

    /// The value is reloaded `fresh` after each load ends, with no reader, from its first load on.
    ///
    /// # Panics
    ///
    /// When `fresh` is zero, which would reload it without end. In a `const`, it does not compile:
    ///
    /// ```compile_fail
    /// use std::time::Duration;
    ///
    /// use quoll_cache::Policy;
    ///
    /// const NEVER_FRESH: Policy = Policy::fresh(Duration::ZERO).warm();
    /// # let _ = NEVER_FRESH;
    /// ```
    #[must_use]
    pub const fn warm(self) -> Self {
        assert!(
            !self.fresh.is_zero(),
            "a warm value needs a fresh duration above zero"
        );

        Self { warm: true, ..self }
    }

    pub(crate) fn fresh_for(&self) -> Duration {
        self.fresh
    }

    /// How long the value is read at once after its load: fresh, then stale.
    pub(crate) fn usable_for(&self) -> Duration {
        self.fresh.saturating_add(self.stale)
    }

    pub(crate) fn is_warm(&self) -> bool {
        self.warm
    }
}

/// The policy of each value of a cache, chosen from its key and the value itself, each time the value is loaded.
///
/// [`CacheBuilder::expire_after`](crate::CacheBuilder::expire_after) takes one. A [`Policy`] is an `Expiry` that gives
/// itself to every value. A duration that the app's config gives per key goes here:
///
/// ```
/// use std::collections::HashMap;
/// use std::time::Duration;
///
/// use quoll_cache::{Cache, Expiry, Policy};
///
/// /// The minutes each city's temperature is fresh for, from the app's config.
/// struct Minutes(HashMap<String, u64>);
///
/// impl Expiry<u32, String> for Minutes {
///     fn policy(&self, city: &String, _: &u32) -> Policy {
///         let minutes = self.0.get(city).copied().unwrap_or(10);
///
///         Policy::fresh(Duration::from_secs(60 * minutes))
///     }
/// }
///
/// let minutes = Minutes(HashMap::from([("paris".to_owned(), 1)]));
/// let temperatures: Cache<u32, String> = Cache::builder()
///     .expire_after(minutes)
///     .build(|(), _city| async { Ok::<_, String>(21) });
/// # let _ = temperatures;
/// ```
///
/// A cache of one value, `Cache<V>`, asks it with the key [`One`](crate::One).
pub trait Expiry<V, K = crate::One> {
    /// The policy of `value`, just loaded for `key`.
    fn policy(&self, key: &K, value: &V) -> Policy;
}

impl<V, K> Expiry<V, K> for Policy {
    fn policy(&self, _: &K, _: &V) -> Policy {
        *self
    }
}
