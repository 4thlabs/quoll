//! How long a value is used once it is loaded, and whether it is reloaded with no reader.

use std::time::Duration;

use crate::table::LONGEST;

/// How long a value is used once it is loaded, and whether it is reloaded with no reader.
///
/// - [`fresh(d)`](Policy::fresh): for `d` after its load ends, a read gets the value as it is.
/// - [`.stale(s)`](Policy::stale): for `s` after that, a read still gets it at once, and starts a reload in the
///   background, unless the last load failed less than its wait ago. Past both, the value is expired: a read waits
///   for a new load.
/// - [`.warm()`](Policy::warm): the value is reloaded with no reader at 9/10 of `fresh` after each load ends, from
///   its first load on, whether that load failed or not, and never sooner than 100 ms after it. A key with no value is
///   loaded again at the end of each wait while its loads fail, when the cache's [`Expiry`] gives a warm policy for
///   `None`.
/// - [`.retry(first)`](Policy::retry): after a failed load, a load with no reader, a stale read's or a warm one, waits
///   `first`, doubled at each failure in a row, up to `fresh` or 10 minutes, whichever is shorter, and never under
///   `first`. 2 s by default.
///
/// These are the Age, the Reload time and the Wait of
/// [the model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model). A `fresh` of zero and no `stale`
/// gives a value expired at once: it is kept as any expired value is, and each read waits for a load, which the readers
/// that come during it share. Such a cache, `COALESCE` below, keeps the last value of each key until the capacity
/// evicts it, up to 10 000 keys by default: for coalescing alone, a small
/// [`max_capacity`](crate::CacheBuilder::max_capacity) bounds that memory.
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
/// /// An informer: loaded at the start, reloaded at each event, and every 9 minutes as the net for a lost event.
/// const INFORMER: Policy = Policy::fresh(Duration::from_secs(600)).stale(Duration::MAX).warm();
/// /// Coalescing alone. Each value is kept, expired, until the capacity evicts it: give such a cache a small
/// /// `max_capacity`.
/// const COALESCE: Policy = Policy::fresh(Duration::ZERO);
/// # let _ = (TTL, SWR, AHEAD, INFORMER, COALESCE);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Policy {
    fresh: Duration,
    stale: Duration,
    warm: bool,
    retry: Duration,
}

/// The wait after a first failed load, by default.
const RETRY: Duration = Duration::from_secs(2);

impl Policy {
    /// The policy of a cache built without `expire_after`: its values are kept until they are invalidated or evicted.
    /// A key with no value whose `Expiry` panicked waits as this policy says, up to the longest wait of 10 minutes.
    pub(crate) const FOREVER: Self = Self::fresh(Duration::MAX);

    /// A value fresh for `fresh` after its load ends, then expired, and never reloaded with no reader.
    #[must_use]
    pub const fn fresh(fresh: Duration) -> Self {
        Self {
            fresh,
            stale: Duration::ZERO,
            warm: false,
            retry: RETRY,
        }
    }

    /// The value is still read at once for `stale` after it stops being fresh, and each such read starts a reload in
    /// the background, unless the last load failed less than its wait ago: see [`retry`](Policy::retry).
    /// `Duration::MAX` keeps it for ever.
    #[must_use]
    pub const fn stale(self, stale: Duration) -> Self {
        Self { stale, ..self }
    }

    /// The value is reloaded with no reader at 9/10 of `fresh` after each load ends, from its first load on, whether
    /// that load failed or not. The last tenth of `fresh` is the reload's budget: a load that ends within it leaves no
    /// reader waiting, with or without a `stale`. After a failed load, the reload waits as [`retry`](Policy::retry)
    /// says.
    ///
    /// A key with no value is loaded again at the end of each wait while its loads fail, when the policy that the
    /// [`Expiry`] gives for `None` is warm, until a load succeeds or the key is invalidated or evicted. A `Policy`
    /// gives itself for `None`: a warm keyed cache retries a key that never loads until it is evicted, unless its
    /// `Expiry` gives a policy that is not warm for `None`.
    ///
    /// A reload never starts sooner than 100 ms after the load before it ends, after a success as after a failure, a
    /// wait of zero included, so that a tiny `fresh` does not reload in a loop: 10 times a second at most. A value
    /// fresh for less than about 112 ms is then expired for a while before its reload, and a read in that time waits
    /// for a load.
    ///
    /// A `fresh` of zero has no time to reload ahead in: `warm` then changes nothing. A reload that would wait 100
    /// years or more never starts.
    ///
    /// A value that is not warm is reloaded so too while a [`Changes`](crate::Changes) follows it.
    #[must_use]
    pub const fn warm(self) -> Self {
        Self {
            warm: !self.fresh.is_zero(),
            ..self
        }
    }

    /// After a failed load, a load with no reader waits `first`, doubled at each failure in a row, up to `fresh` or 10
    /// minutes, whichever is shorter, and never under `first`. A stale read meanwhile gets the stale value and starts
    /// nothing. A warm reload starts at the end of the wait, and never sooner than 100 ms after the failed load, as
    /// after a success. A read with no usable value, a [`refresh`](crate::Cache::refresh) and the end of a
    /// [`refresh_after`](crate::Cache::refresh_after) window load at once. The wait is the key's: an invalidation keeps
    /// it, only a success ends it, and a key that goes absent forgets it. 2 s by default.
    ///
    /// A `first` above `fresh` is kept. `Duration::ZERO` tries again at the next read, and a warm reload 100 ms after
    /// the failed load. Against a source that keeps failing, a warm or followed key then loads 10 times a second with
    /// no reader, and each of those failures is logged at `WARN`: about 10 lines a second per key. A wait of 100 years
    /// or more never ends.
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use quoll_cache::Policy;
    ///
    /// /// Stale for a day, and tried again 10 s after a failure, then 20 s, 40 s... up to 10 minutes.
    /// const PATIENT: Policy = Policy::fresh(Duration::from_secs(600))
    ///     .stale(Duration::from_secs(24 * 3600))
    ///     .retry(Duration::from_secs(10));
    /// # let _ = PATIENT;
    /// ```
    #[must_use]
    pub const fn retry(self, first: Duration) -> Self {
        Self {
            retry: first,
            ..self
        }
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

    /// The wait after a failed load, when the last load before it failed after `before`: `retry`, doubled at each
    /// failure in a row, up to `fresh` or 10 minutes, whichever is shorter.
    pub(crate) fn retry_after(&self, before: Option<Duration>) -> Duration {
        before
            .map_or(self.retry, |wait| wait.saturating_mul(2))
            .min(self.fresh.min(LONGEST))
            // Never under `first`: a value fresh for less than its retry, or a wait carried from another policy across
            // an invalidation, would otherwise wait less than it says.
            .max(self.retry)
    }
}

/// The policy of each value of a cache, chosen from its key and the value itself, each time the value is loaded.
///
/// After each failed load, the cache asks it with `None`: with no value kept, the `retry` and the `fresh` of that policy
/// give the key's wait before its next load with no reader, which a follower of the key or a warm policy for `None` asks
/// for. An `Expiry` that panics there is logged at `WARN`, the load's readers keep its error, and the key waits as a
/// cache with no `expire_after` does, which is not warm.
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
///     fn policy(&self, city: &String, _: Option<&u32>) -> Policy {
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
    /// The policy of `value`, just loaded for `key`. `None` after a load of `key` that failed: with no value kept, its
    /// policy gives the key's wait, and when it is [`warm`](Policy::warm), the key is loaded again at the end of that
    /// wait with no reader. A keyed cache that does not want an unknown key retried gives a policy that is not warm
    /// for `None`.
    fn policy(&self, key: &K, value: Option<&V>) -> Policy;
}

impl<V, K> Expiry<V, K> for Policy {
    fn policy(&self, _: &K, _: Option<&V>) -> Policy {
        *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    // Model: Wait.
    #[test]
    fn a_wait_doubles_up_to_fresh_or_ten_minutes_and_never_under_retry() {
        let card = Policy::fresh(1800 * SECOND);
        let waits: Vec<u64> = std::iter::successors(Some(card.retry_after(None)), |&wait| {
            Some(card.retry_after(Some(wait)))
        })
        .take(11)
        .map(|wait| wait.as_secs())
        .collect();

        assert_eq!(waits, [2, 4, 8, 16, 32, 64, 128, 256, 512, 600, 600]);
        assert_eq!(
            Policy::FOREVER.retry_after(Some(400 * SECOND)),
            LONGEST,
            "no `expire_after`"
        );
        assert_eq!(
            Policy::fresh(10 * SECOND).retry_after(Some(8 * SECOND)),
            10 * SECOND,
            "a `fresh` under 10 minutes"
        );
        assert_eq!(
            Policy::fresh(SECOND).retry_after(None),
            2 * SECOND,
            "a `fresh` under `retry`"
        );
        assert_eq!(
            Policy::FOREVER
                .retry(1200 * SECOND)
                .retry_after(Some(1200 * SECOND)),
            1200 * SECOND,
            "a `retry` over 10 minutes"
        );
        assert_eq!(
            Policy::fresh(10 * SECOND).retry_after(Some(Duration::ZERO)),
            2 * SECOND,
            "a wait of zero carried from another policy"
        );
    }
}
