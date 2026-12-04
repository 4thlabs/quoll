//! The rules of a cache, each on paused time: the clock moves only when every task waits.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quoll_cache::{Cache, Changes, Expiry, One, Policy, Tags};
use tokio::sync::watch;
use tokio::time::{Instant, advance, sleep, sleep_until, timeout};

const SECOND: Duration = Duration::from_secs(1);

/// What a test loads from: a version that the test changes, read when a load starts, as a database is, then returned
/// after `delay`.
struct Source {
    version: AtomicU64,
    started: watch::Sender<u64>,
    ended: watch::Sender<u64>,
    delay: Duration,
    fail: AtomicBool,
    panic: AtomicBool,
}

impl Source {
    fn new(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            version: AtomicU64::new(1),
            started: watch::Sender::new(0),
            ended: watch::Sender::new(0),
            delay,
            fail: AtomicBool::new(false),
            panic: AtomicBool::new(false),
        })
    }

    fn change(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn loads(&self) -> u64 {
        *self.started.borrow()
    }

    /// Waits until `n` loads have started.
    async fn started(&self, n: u64) {
        let mut started = self.started.subscribe();

        started
            .wait_for(|count| *count >= n)
            .await
            .expect("the source lives");
    }

    /// Waits until `n` loads have ended. The cache keeps what the load gave before this test's task runs again: a test
    /// runs on one thread, and the load's task keeps it in the poll its loader returns in.
    async fn ended(&self, n: u64) {
        let mut ended = self.ended.subscribe();

        ended
            .wait_for(|count| *count >= n)
            .await
            .expect("the source lives");
    }

    async fn load(self: Arc<Self>) -> Result<u64, String> {
        let version = self.version.load(Ordering::SeqCst);

        self.started.send_modify(|count| *count += 1);
        sleep(self.delay).await;
        self.ended.send_modify(|count| *count += 1);
        if self.panic.swap(false, Ordering::SeqCst) {
            panic!("the source broke");
        }

        if self.fail.load(Ordering::SeqCst) {
            return Err("the source is down".to_owned());
        }

        Ok(version)
    }
}

/// The next state that `changes` tells within a minute, an error by its text.
async fn next<V: Clone>(changes: &mut Changes<V>) -> Option<Result<V, String>> {
    let told = timeout(60 * SECOND, changes.next())
        .await
        .expect("told within a minute")?;

    Some(told.map_err(|error| error.to_string()))
}

/// One value, loaded from `source`, kept by `policy`.
fn cached(policy: Policy, source: &Arc<Source>) -> Cache<u64> {
    Cache::builder()
        .source(source)
        .expire_after(policy)
        .build(|source: Arc<Source>, _| source.load())
}

/// A value per key, the key itself once `source` has loaded.
fn keyed(policy: Policy, source: &Arc<Source>) -> Cache<u32, u32> {
    Cache::builder()
        .source(source)
        .expire_after(policy)
        .build(|source: Arc<Source>, key: u32| async move { source.load().await.map(|_| key) })
}

// Model: holds 8.
#[tokio::test(start_paused = true)]
async fn nothing_loads_before_the_first_read() {
    let source = Source::new(Duration::ZERO);
    let value = cached(Policy::fresh(10 * SECOND), &source);

    sleep(60 * SECOND).await;
    assert_eq!(source.loads(), 0);
    assert_eq!(value.get().await.ok(), Some(1));
    assert_eq!(source.loads(), 1);
}

// Model: rows 1 and 4.
#[tokio::test(start_paused = true)]
async fn a_fresh_value_is_read_without_a_load_and_an_expired_one_waits() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();
    advance(9 * SECOND).await;
    assert_eq!(value.get().await.ok(), Some(1));
    assert_eq!(source.loads(), 1);

    advance(SECOND).await;

    let asked = Instant::now();

    assert_eq!(value.get().await.ok(), Some(2), "expired: the read waits");
    assert_eq!(asked.elapsed(), SECOND);
    assert_eq!(source.loads(), 2);
}

// Model: Age, rows 1 and 12.
#[tokio::test(start_paused = true)]
async fn without_a_policy_a_value_is_kept_until_it_is_invalidated() {
    let source = Source::new(Duration::ZERO);
    let value: Cache<u64> = Cache::builder()
        .source(&source)
        .build(|source: Arc<Source>, _| source.load());

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();
    sleep(Duration::from_secs(365 * 24 * 3600)).await;
    assert_eq!(value.get().await.ok(), Some(1));

    value.invalidate();
    assert_eq!(value.get().await.ok(), Some(2));
}

// Model: row 2.
#[tokio::test(start_paused = true)]
async fn a_stale_value_is_read_at_once_while_it_reloads() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).stale(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();
    advance(30 * SECOND).await;

    let asked = Instant::now();

    assert_eq!(value.get().await.ok(), Some(1), "stale: read at once");
    assert_eq!(asked.elapsed(), Duration::ZERO);
    assert_eq!(value.get().await.ok(), Some(1), "one reload for both reads");
    source.ended(2).await;
    assert_eq!(value.get().await.ok(), Some(2));
    assert_eq!(source.loads(), 2);
}

// Model: row 3, holds 1.
#[tokio::test(start_paused = true)]
async fn readers_of_one_key_share_one_load() {
    let source = Source::new(SECOND);
    let squares: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(10 * SECOND))
        .build(|source: Arc<Source>, n: u32| async move { source.load().await.map(|_| n * n) });

    let reads = (0..10).map(|_| squares.get(3));
    let values = futures_util::future::join_all(reads).await;

    assert!(values.iter().all(|value| value.as_ref().ok() == Some(&9)));
    assert_eq!(source.loads(), 1);
    assert_eq!(
        squares.get(4).await.ok(),
        Some(16),
        "another key, another load"
    );
    assert_eq!(source.loads(), 2);
}

// Model: rows 3 and 15.
#[tokio::test(start_paused = true)]
async fn a_reader_that_leaves_stops_nothing() {
    let source = Source::new(10 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    let left = timeout(SECOND, value.get()).await;

    assert!(left.is_err(), "the reader gave up");
    source.ended(1).await;
    assert_eq!(value.get().await.ok(), Some(1), "kept by the load it left");
    assert_eq!(source.loads(), 1);
}

// Model: rows 3 and 4, a `fresh` of zero.
#[tokio::test(start_paused = true)]
async fn coalescing_alone_is_a_fresh_of_zero() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(Duration::ZERO), &source);

    let (first, second) = tokio::join!(value.get(), value.get());

    assert_eq!((first.ok(), second.ok()), (Some(1), Some(1)));
    assert_eq!(source.loads(), 1);
    assert_eq!(value.get().await.ok(), Some(1));
    assert_eq!(source.loads(), 2, "nothing kept once the load ended");
}

// Outside the model: A cache.
#[tokio::test(start_paused = true)]
async fn each_load_is_given_its_own_clone_of_the_source() {
    let clones = Arc::new(AtomicU64::new(0));
    let value: Cache<usize> = Cache::builder()
        .source(&clones)
        .expire_after(Policy::fresh(Duration::ZERO))
        .build(
            |clones: Arc<AtomicU64>, _| async move { Ok::<_, String>(Arc::strong_count(&clones)) },
        );

    let (first, second) = (value.get().await.unwrap(), value.get().await.unwrap());

    assert!(
        first >= 3 && first == second,
        "the caller's, the cache's, and the load's: {first}"
    );
}

// Outside the model: A cache.
#[tokio::test(start_paused = true)]
async fn a_builder_is_left_as_it_was_by_each_method() {
    let source = Source::new(Duration::ZERO);
    let unbounded = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND));
    let bounded = unbounded.max_capacity(1);
    let load = |source: Arc<Source>, key: u32| async move { source.load().await.map(|_| key) };
    let one_key: Cache<u32, u32> = bounded.build(load);
    let many: Cache<u32, u32> = unbounded.build(load);

    for cache in [&one_key, &many] {
        cache.get(1).await.unwrap();
        cache.get(2).await.unwrap();
        cache.get(1).await.unwrap();
    }

    assert_eq!(
        source.loads(),
        3 + 2,
        "1 evicted by 2 from the bounded cache alone"
    );
}

// Model: Reload time, row 14.
#[tokio::test(start_paused = true)]
async fn a_warm_value_reloads_with_no_reader() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).warm(), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();
    source.started(2).await;

    let reload = Instant::now();

    source.started(4).await;
    assert_eq!(reload.elapsed(), 20 * SECOND, "9 s after each load ends");

    let asked = Instant::now();

    assert_eq!(
        value.get().await.ok(),
        Some(2),
        "never stale, never waited for"
    );
    assert_eq!(asked.elapsed(), Duration::ZERO, "read at once");

    drop(value);
    sleep(60 * SECOND).await;
    assert_eq!(source.loads(), 4, "dropped: no more loads");
}

// Model: Wait, rows 14 and 16.
#[tokio::test(start_paused = true)]
async fn a_warm_value_that_fails_is_tried_again_after_a_wait_that_doubles_up_to_fresh() {
    let source = Source::new(SECOND);
    let value = cached(
        Policy::fresh(10 * SECOND).stale(Duration::MAX).warm(),
        &source,
    );

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);
    source.change();

    let failing = Instant::now();

    // The warm reload 9 s after the first load ended, then after each 1 s failure a wait of 2 s, 4 s, 8 s, then 10 s,
    // the value's fresh.
    for (load, at) in [(2, 9), (3, 12), (4, 17), (5, 26), (6, 37), (7, 48), (8, 59)] {
        source.started(load).await;
        assert_eq!(failing.elapsed(), at * SECOND, "load {load}");
    }

    assert_eq!(
        value.get().await.ok(),
        Some(1),
        "stale for ever: the last value stays"
    );
}

// Model: row 12.
#[tokio::test(start_paused = true)]
async fn an_invalidated_key_stops_its_warm_reloads() {
    let source = Source::new(SECOND);
    let cache = keyed(Policy::fresh(10 * SECOND).warm(), &source);

    assert_eq!(cache.get(1).await.ok(), Some(1));
    source.started(2).await;
    cache.invalidate(&1);
    sleep(60 * SECOND).await;
    assert_eq!(source.loads(), 2);

    let asked = Instant::now();

    cache.get(1).await.unwrap();
    assert_eq!(asked.elapsed(), SECOND, "the next read waits for a load");
}

// Model: Warm, Reload time, row 17.
#[tokio::test(start_paused = true)]
async fn a_warm_value_whose_first_load_fails_is_loaded_again_with_no_reader() {
    let source = Source::new(Duration::ZERO);
    let value = cached(
        Policy::fresh(60 * SECOND).stale(120 * SECOND).warm(),
        &source,
    );
    let start = Instant::now();

    source.fail.store(true, Ordering::SeqCst);
    drop(value.refresh());

    // Down until 20 s: a wait of 2 s, 4 s, 8 s and 16 s after each failure. Back at 30 s, then warm, 54 s after each
    // load.
    for (load, at) in [(2, 2), (3, 6), (4, 14)] {
        timeout(120 * SECOND, source.started(load))
            .await
            .expect("loaded again within two minutes");
        assert_eq!(start.elapsed(), at * SECOND, "load {load}");
    }

    source.fail.store(false, Ordering::SeqCst);

    for (load, at) in [(5, 30), (6, 84), (7, 138)] {
        timeout(120 * SECOND, source.started(load))
            .await
            .expect("loaded again within two minutes");
        assert_eq!(start.elapsed(), at * SECOND, "load {load}");
    }

    sleep_until(start + 400 * SECOND).await;
    assert_eq!(source.loads(), 11, "kept loaded with no reader");

    let asked = Instant::now();

    assert_eq!(value.get().await.ok(), Some(1));
    assert_eq!(asked.elapsed(), Duration::ZERO, "read at once");
}

// Model: Warm, row 17.
#[tokio::test(start_paused = true)]
async fn a_value_that_is_not_warm_whose_first_load_fails_waits_for_a_read() {
    let source = Source::new(Duration::ZERO);
    let value = cached(Policy::fresh(10 * SECOND).stale(Duration::MAX), &source);

    source.fail.store(true, Ordering::SeqCst);
    drop(value.refresh());
    sleep(20 * SECOND).await;
    source.fail.store(false, Ordering::SeqCst);
    sleep(380 * SECOND).await;
    assert_eq!(source.loads(), 1, "no load with no reader");
}

// Model: Warm, Wait, row 17.
#[tokio::test(start_paused = true)]
async fn a_warm_key_that_never_loads_is_tried_again_at_its_wait() {
    let source = Source::new(Duration::ZERO);
    let cache = keyed(Policy::fresh(60 * SECOND).warm(), &source);
    let start = Instant::now();

    source.fail.store(true, Ordering::SeqCst);
    assert!(cache.get(7).await.is_err());

    // A wait of 2 s doubled up to the minute of `fresh`.
    for (load, at) in [
        (2, 2),
        (3, 6),
        (4, 14),
        (5, 30),
        (6, 62),
        (7, 122),
        (8, 182),
    ] {
        timeout(120 * SECOND, source.started(load))
            .await
            .expect("loaded again within two minutes");
        assert_eq!(start.elapsed(), at * SECOND, "load {load}");
    }

    sleep_until(start + 3600 * SECOND).await;
    assert_eq!(
        source.loads(),
        64,
        "a load a minute until the key is evicted"
    );
}

/// Warm once a value is kept: a key with no value is not tried again with no reader.
struct WarmOnceLoaded;

impl Expiry<u32, u32> for WarmOnceLoaded {
    fn policy(&self, _: &u32, value: Option<&u32>) -> Policy {
        let policy = Policy::fresh(60 * SECOND);

        if value.is_some() {
            policy.warm()
        } else {
            policy
        }
    }
}

// Model: Warm, row 17.
#[tokio::test(start_paused = true)]
async fn a_key_whose_policy_of_no_value_is_not_warm_is_not_tried_again() {
    let source = Source::new(Duration::ZERO);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(WarmOnceLoaded)
        .build(|source: Arc<Source>, key| async move { source.load().await.map(|_| key) });

    source.fail.store(true, Ordering::SeqCst);
    assert!(cache.get(7).await.is_err());
    sleep(3600 * SECOND).await;
    assert_eq!(source.loads(), 1, "no load with no reader");

    source.fail.store(false, Ordering::SeqCst);
    assert_eq!(cache.get(7).await.ok(), Some(7));
    source.started(3).await;
    assert_eq!(source.loads(), 3, "warm once loaded");
}

// Model: Warm, row 12.
#[tokio::test(start_paused = true)]
async fn an_invalidated_warm_value_that_is_failing_is_forgotten() {
    let source = Source::new(Duration::ZERO);
    let value = cached(Policy::fresh(10 * SECOND).warm(), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);
    source.started(2).await;
    value.invalidate();
    sleep(60 * SECOND).await;
    assert_eq!(source.loads(), 2, "nothing loads once it is forgotten");
}

// Model: Warm, rows 12 and 18.
#[tokio::test(start_paused = true)]
async fn a_warm_value_invalidated_while_a_reload_that_fails_runs_is_forgotten() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).warm(), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);
    source.started(2).await;
    value.invalidate();
    source.ended(2).await;
    sleep(120 * SECOND).await;
    assert_eq!(source.loads(), 2, "the orphan fails, then nothing loads");
}

// Model: Warm, rows 4, 12, 17 and 18.
#[tokio::test(start_paused = true)]
async fn a_read_that_fails_after_an_invalidation_makes_a_warm_key_retry() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).warm(), &source);
    let start = Instant::now();

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);
    source.started(2).await;
    value.invalidate();
    assert!(
        value.get().await.is_err(),
        "the read's load, once the orphan ends"
    );
    assert_eq!(start.elapsed(), 12 * SECOND);

    // The read's load is the entry's own: a warm demand again. Its wait is the key's, which the orphan's failure began:
    // 4 s, then 8 s.
    for (load, at) in [(4, 16), (5, 25)] {
        timeout(120 * SECOND, source.started(load))
            .await
            .expect("loaded again within two minutes");
        assert_eq!(start.elapsed(), at * SECOND, "load {load}");
    }

    sleep_until(start + 130 * SECOND).await;
    assert_eq!(
        source.loads(),
        14,
        "then a wait of 10 s, its `fresh`, after each load of 1 s"
    );
}

// Model: Warm, rows 6, 12, 17 and 18.
#[tokio::test(start_paused = true)]
async fn a_refresh_asked_before_an_invalidation_that_fails_makes_a_warm_key_retry() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).warm(), &source);
    let start = Instant::now();

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);
    source.started(2).await;

    let queued = value.refresh();

    value.invalidate();
    assert!(
        queued.await.is_err(),
        "the refresh's load, once the orphan ends"
    );
    assert_eq!(start.elapsed(), 12 * SECOND);

    // The refresh's load is the entry's own, as a load asked after the invalidation is: a warm demand again.
    timeout(120 * SECOND, source.started(4))
        .await
        .expect("loaded again within two minutes");
    assert_eq!(start.elapsed(), 16 * SECOND, "its wait of 4 s");

    sleep_until(start + 130 * SECOND).await;
    assert_eq!(
        source.loads(),
        14,
        "then a wait of 10 s, its `fresh`, after each load of 1 s"
    );
}

// Model: row 6.
#[tokio::test(start_paused = true)]
async fn a_refresh_gives_the_value_loaded_after_it() {
    let source = Source::new(5 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    let first = value.get();
    tokio::pin!(first);
    // The first load starts, reading version 1, then the source changes while it runs.
    tokio::select! {
        biased;
        _ = &mut first => unreachable!("it loads for 5 s"),
        () = source.started(1) => {}
    }
    source.change();

    let refreshed = value.refresh();

    assert_eq!(first.await.ok(), Some(1));
    assert_eq!(
        refreshed.await.ok(),
        Some(2),
        "a load that started after the event"
    );
    assert_eq!(value.get().await.ok(), Some(2));
}

// Model: rows 1 and 6.
#[tokio::test(start_paused = true)]
async fn a_refresh_lets_readers_read_the_kept_value_meanwhile() {
    let source = Source::new(5 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();

    let refreshed = value.refresh();
    let asked = Instant::now();

    assert_eq!(value.get().await.ok(), Some(1));
    assert_eq!(asked.elapsed(), Duration::ZERO);
    assert_eq!(refreshed.await.ok(), Some(2));
}

// Model: row 6.
#[tokio::test(start_paused = true)]
async fn a_dropped_refresh_loads_all_the_same() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();
    drop(value.refresh());
    source.ended(2).await;
    assert_eq!(value.get().await.ok(), Some(2));
}

// Model: row 6.
#[tokio::test(start_paused = true)]
async fn a_refresh_of_a_key_not_kept_loads_it() {
    let source = Source::new(SECOND);
    let cache = keyed(Policy::fresh(60 * SECOND), &source);

    assert_eq!(cache.refresh(7).await.ok(), Some(7));
    assert_eq!(cache.get(7).await.ok(), Some(7));
    assert_eq!(source.loads(), 1);
}

// Model: row 6.
#[tokio::test(start_paused = true)]
async fn the_refreshes_during_a_load_share_one_load_after_it() {
    let source = Source::new(5 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    let running = value.refresh();
    source.started(2).await;

    let burst: Vec<_> = (0..10)
        .map(|_| {
            source.change();
            value.refresh()
        })
        .collect();

    assert_eq!(running.await.ok(), Some(1));
    for refreshed in burst {
        assert_eq!(refreshed.await.ok(), Some(11));
    }

    assert_eq!(
        source.loads(),
        3,
        "the first, the running one, and one for the burst"
    );
}

// Model: rows 7 and 14.
#[tokio::test(start_paused = true)]
async fn the_events_of_a_burst_gather_into_one_load() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    for _ in 0..10 {
        source.change();
        value.refresh_after(SECOND / 4);
        advance(SECOND / 100).await;
    }

    source.ended(2).await;
    assert_eq!(value.get().await.ok(), Some(11), "loaded after the burst");
    assert_eq!(source.loads(), 2, "one load for the ten events");

    let awaited = value.refresh();

    value.refresh_after(SECOND / 4);
    assert_eq!(
        awaited.await.ok(),
        Some(11),
        "a refresh waits for no window"
    );
    source.ended(4).await;
    assert_eq!(source.loads(), 4, "and the window gives its own load");
}

// Model: row 12.
#[tokio::test(start_paused = true)]
async fn a_key_invalidated_during_its_window_is_not_loaded() {
    let source = Source::new(SECOND);
    let cache = keyed(Policy::fresh(60 * SECOND), &source);

    assert_eq!(cache.get(1).await.ok(), Some(1));
    cache.refresh_after(1, SECOND);
    cache.invalidate(&1);
    assert!(
        timeout(10 * SECOND, source.started(2)).await.is_err(),
        "no load"
    );
}

// Model: row 10, rule F.
#[tokio::test(start_paused = true)]
async fn changes_give_each_value_that_differs_from_the_one_before() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).warm(), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    let mut changes = value.changes();

    assert_eq!(next(&mut changes).await, Some(Ok(1)), "the state first");
    source.ended(2).await;
    source.change();
    source.ended(3).await;
    assert_eq!(
        next(&mut changes).await,
        Some(Ok(2)),
        "the warm reload that kept 1 again told nothing"
    );

    let told = timeout(60 * SECOND, changes.next()).await;

    assert!(told.is_err(), "the next reloads keep 2: nothing told");
}

// Model: rule F, holds 3.
#[tokio::test(start_paused = true)]
async fn changes_give_the_latest_value_only() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);
    let mut changes = value.changes();

    for _ in 0..3 {
        source.change();
        value.refresh().await.unwrap();
    }

    assert_eq!(
        next(&mut changes).await,
        Some(Ok(4)),
        "2 and 3 came and went"
    );
}

// Model: rows 12 and 13.
#[tokio::test(start_paused = true)]
async fn changes_stay_when_the_value_is_invalidated_and_end_once_the_cache_is_dropped() {
    let source = Source::new(SECOND);
    let cache = keyed(Policy::fresh(60 * SECOND), &source);

    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();

    let mut one = cache.changes(1);
    let mut two = cache.changes(2);

    assert_eq!(next(&mut one).await, Some(Ok(1)), "the state first");
    assert_eq!(next(&mut two).await, Some(Ok(2)), "the state first");

    let asked = Instant::now();

    cache.invalidate(&1);
    timeout(60 * SECOND, source.ended(3))
        .await
        .expect("reloaded within a minute");
    assert_eq!(asked.elapsed(), SECOND, "followed: reloaded at once");
    cache.invalidate_all();
    timeout(60 * SECOND, source.ended(5))
        .await
        .expect("reloaded within a minute");
    assert_eq!(
        asked.elapsed(),
        2 * SECOND + Duration::from_millis(100),
        "both reloaded at once, but key 1 100 ms after its last load ended"
    );

    let told = timeout(30 * SECOND, one.next()).await;

    assert!(told.is_err(), "the same value again: no change, and no end");
    assert_eq!(source.loads(), 5, "nothing else loads");

    drop(cache);
    assert_eq!(next(&mut one).await, None);
    assert_eq!(next(&mut two).await, None);
}

// Model: Warm, rows 9 and 11.
#[tokio::test(start_paused = true)]
async fn a_followed_value_is_reloaded_as_a_warm_one_until_its_last_follower_is_dropped() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).stale(Duration::MAX), &source);

    assert_eq!(value.get().await.ok(), Some(1));

    let loaded = Instant::now();
    let changes = value.changes();

    source.change();
    timeout(60 * SECOND, source.started(2))
        .await
        .expect("followed: reloaded with no reader");
    assert_eq!(loaded.elapsed(), 9 * SECOND, "at 9/10 of fresh");
    timeout(60 * SECOND, source.started(3))
        .await
        .expect("still followed");
    assert_eq!(loaded.elapsed(), 19 * SECOND, "9 s after each load ends");

    drop(changes);
    sleep(60 * SECOND).await;
    assert_eq!(source.loads(), 3, "no follower: no reload with no reader");
    assert_eq!(value.get().await.ok(), Some(2));
}

// Model: rows 9 and 14, holds 1.
#[tokio::test(start_paused = true)]
async fn the_followers_of_a_value_make_one_load() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));

    let loaded = Instant::now();
    let followers = [value.changes(), value.changes(), value.changes()];

    for (load, at) in [(2, 9), (3, 19), (4, 29)] {
        timeout(60 * SECOND, source.started(load))
            .await
            .expect("followed: reloaded with no reader");
        assert_eq!(loaded.elapsed(), at * SECOND, "load {load}");
        assert_eq!(source.loads(), load, "one reload for the three");
    }

    drop(followers);
    source.ended(4).await;
    sleep(60 * SECOND).await;
    assert_eq!(source.loads(), 4, "no follower: no reload with no reader");
}

// Model: Warm, row 14.
#[tokio::test(start_paused = true)]
async fn a_warm_value_loads_as_often_followed_or_not() {
    let (alone, followed) = (Source::new(SECOND), Source::new(SECOND));
    let policy = Policy::fresh(10 * SECOND).warm();
    let (left, watched) = (cached(policy, &alone), cached(policy, &followed));
    let (first, second) = tokio::join!(left.get(), watched.get());

    first.unwrap();
    second.unwrap();

    let loaded = Instant::now();
    let mut changes = Some(watched.changes());

    // Each reload 9 s after the load before it ends, followed from the second load to the fifth, then no longer.
    for (load, at) in [(2, 9), (3, 19), (4, 29), (5, 39), (6, 49), (7, 59)] {
        if load == 6 {
            drop(changes.take());
        }

        let (alone_started, followed_started) = tokio::join!(
            async {
                alone.started(load).await;
                loaded.elapsed()
            },
            async {
                followed.started(load).await;
                loaded.elapsed()
            },
        );

        assert_eq!(alone_started, at * SECOND, "load {load} of the value alone");
        assert_eq!(
            followed_started,
            at * SECOND,
            "load {load} of the followed one"
        );
    }
}

// Model: row 9, rule F.
#[tokio::test(start_paused = true)]
async fn changes_tell_first_the_value_a_read_is_served_even_after_a_failure() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(60 * SECOND).stale(Duration::MAX), &source);

    assert_eq!(value.get().await.ok(), Some(1));

    let asked = Instant::now();

    assert_eq!(next(&mut value.changes()).await, Some(Ok(1)));
    assert_eq!(asked.elapsed(), Duration::ZERO, "at once");

    // A failure before anything follows the value: the entry keeps it.
    let down = Source::new(SECOND);
    let failing = cached(Policy::fresh(60 * SECOND).stale(Duration::MAX), &down);

    assert_eq!(failing.get().await.ok(), Some(1));
    down.fail.store(true, Ordering::SeqCst);
    assert!(failing.refresh().await.is_err());
    assert_eq!(failing.get().await.ok(), Some(1), "the value stays");

    let asked = Instant::now();

    assert_eq!(
        next(&mut failing.changes()).await,
        Some(Ok(1)),
        "the last load failed after the value, which a read is still served"
    );
    assert_eq!(asked.elapsed(), Duration::ZERO, "at once");

    // A failure with no value: a read gets the failure, and so does a follower.
    let never = Source::new(SECOND);
    let empty = cached(Policy::fresh(60 * SECOND), &never);

    never.fail.store(true, Ordering::SeqCst);
    assert!(empty.get().await.is_err());

    let asked = Instant::now();

    assert_eq!(
        next(&mut empty.changes()).await,
        Some(Err("the source is down".to_owned())),
        "no value to serve"
    );
    assert_eq!(
        asked.elapsed(),
        SECOND,
        "the key went absent with its failure: the follower's own load"
    );

    let unknown = cached(Policy::fresh(60 * SECOND), &source);
    let asked = Instant::now();

    assert_eq!(
        next(&mut unknown.changes()).await,
        Some(Ok(1)),
        "no value: the follower asks for it"
    );
    assert_eq!(asked.elapsed(), SECOND, "the time of its load");
}

/// What `changes` tells for `span`, a failure as `failed`.
async fn told(changes: &mut Changes<u64>, span: Duration) -> Vec<String> {
    let end = Instant::now() + span;
    let mut seen = Vec::new();

    while let Ok(Some(told)) = tokio::time::timeout_at(end, changes.next()).await {
        seen.push(match told {
            Ok(value) => format!("ok({value})"),
            Err(_) => "failed".to_owned(),
        });
    }

    seen
}

// Model: rows 15 and 16, rule F.
#[tokio::test(start_paused = true)]
async fn a_failing_source_whose_value_is_still_served_tells_nothing() {
    const HOUR: Duration = Duration::from_secs(3600);

    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(HOUR / 2).stale(Duration::MAX), &source);

    assert_eq!(value.get().await.ok(), Some(1));

    let mut tab = value.changes();

    assert_eq!(told(&mut tab, 10 * SECOND).await, ["ok(1)"], "the state");

    source.fail.store(true, Ordering::SeqCst);

    let before = source.loads();

    assert_eq!(
        told(&mut tab, 2 * HOUR).await,
        [] as [&str; 0],
        "a read is served the value throughout"
    );
    assert_eq!(
        source.loads() - before,
        17,
        "over the failed loads of 2 h, the waits up to 10 minutes"
    );
    assert_eq!(value.get().await.ok(), Some(1), "what a read is served");

    let mut late = value.changes();

    assert_eq!(
        told(&mut late, 10 * SECOND).await,
        ["ok(1)"],
        "a follower that starts during the failure"
    );

    source.fail.store(false, Ordering::SeqCst);
    assert_eq!(
        told(&mut tab, HOUR).await,
        [] as [&str; 0],
        "back with the same value: no change"
    );
    assert_eq!(told(&mut late, Duration::ZERO).await, [] as [&str; 0]);
}

// Model: Age, rows 15, 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn a_failing_source_is_told_once_its_value_expires_and_its_recovery_once_even_with_the_same_value()
 {
    const HOUR: Duration = Duration::from_secs(3600);

    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(HOUR / 2), &source);

    assert_eq!(value.get().await.ok(), Some(1));

    let loaded = Instant::now();
    let mut tab = value.changes();

    assert_eq!(told(&mut tab, 10 * SECOND).await, ["ok(1)"], "the state");

    source.fail.store(true, Ordering::SeqCst);

    let before = source.loads();
    let end = Instant::now() + 2 * HOUR;
    let mut at = Vec::new();

    while let Ok(Some(told)) = tokio::time::timeout_at(end, tab.next()).await {
        assert!(told.is_err(), "no other value");
        at.push(loaded.elapsed());
    }

    assert_eq!(at, [HOUR / 2], "once, as the value expires");
    assert_eq!(
        source.loads() - before,
        17,
        "over the failed loads of 2 h, the waits up to 10 minutes"
    );

    let mut late = value.changes();

    assert_eq!(
        told(&mut late, 10 * SECOND).await,
        ["failed"],
        "a follower that starts during the failure"
    );

    source.fail.store(false, Ordering::SeqCst);
    assert_eq!(
        told(&mut tab, HOUR).await,
        ["ok(1)"],
        "back with the same value: told once"
    );
    assert_eq!(told(&mut late, Duration::ZERO).await, ["ok(1)"]);
}

// Model: rows 12 and 18.
#[tokio::test(start_paused = true)]
async fn a_load_running_at_an_invalidation_keeps_nothing() {
    let source = Source::new(5 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    let before = value.refresh();

    source.started(1).await;
    source.change();
    value.invalidate();
    assert_eq!(
        value.get().await.ok(),
        Some(2),
        "a new load, not the one running"
    );
    assert_eq!(
        before.await.ok(),
        Some(1),
        "the old load still answers who waited for it"
    );
    assert_eq!(value.get().await.ok(), Some(2), "and kept nothing");
    assert_eq!(source.loads(), 2);
}

// Model: row 12.
#[tokio::test(start_paused = true)]
async fn invalidate_entries_if_and_invalidate_all() {
    let source = Source::new(Duration::ZERO);
    let cache = keyed(Policy::fresh(60 * SECOND), &source);

    for key in 1..=4 {
        cache.get(key).await.unwrap();
    }

    cache.invalidate_entries_if(|key| key % 2 == 0);
    for key in 1..=4 {
        cache.get(key).await.unwrap();
    }

    assert_eq!(source.loads(), 4 + 2, "2 and 4 loaded again");

    cache.invalidate_all();
    for key in 1..=4 {
        cache.get(key).await.unwrap();
    }

    assert_eq!(source.loads(), 6 + 4);
}

/// A service the app calls.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Service(&'static str);

// Model: row 12.
#[tokio::test(start_paused = true)]
async fn tags_invalidate_a_tag_across_caches() {
    let source = Source::new(Duration::ZERO);
    let tags = Tags::new();
    let calls = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND))
        .tags(&tags);
    let status: Cache<u64, Service> = calls.build(|source: Arc<Source>, _| source.load());
    let pages: Cache<u64, (Service, u32)> = calls.build(|source: Arc<Source>, _| source.load());
    let (forgejo, gitea) = (Service("forgejo"), Service("gitea"));

    status.get(forgejo.clone()).await.unwrap();
    status.get(gitea.clone()).await.unwrap();
    pages.get((forgejo.clone(), 1)).await.unwrap();
    pages.get((gitea.clone(), 1)).await.unwrap();
    assert_eq!(source.loads(), 4);

    tags.invalidate(&forgejo);
    status.get(forgejo.clone()).await.unwrap();
    status.get(gitea.clone()).await.unwrap();
    pages.get((forgejo.clone(), 1)).await.unwrap();
    pages.get((gitea.clone(), 1)).await.unwrap();
    assert_eq!(
        source.loads(),
        6,
        "forgejo's keys loaded again in both caches"
    );

    tags.invalidate_where(|service| service.0.starts_with('g'));
    status.get(gitea.clone()).await.unwrap();
    pages.get((gitea, 1)).await.unwrap();
    assert_eq!(source.loads(), 8);
}

// Outside the model: Tags.
#[tokio::test(start_paused = true)]
async fn tags_hold_no_cache_alive() {
    let source = Source::new(Duration::ZERO);
    let tags = Tags::new();
    let calls = Cache::builder().source(&source).tags(&tags);

    for _ in 0..3 {
        let status: Cache<u64, Service> = calls.build(|source: Arc<Source>, _| source.load());

        status.get(Service("forgejo")).await.unwrap();
    }

    drop(calls);
    tags.invalidate(&Service("forgejo"));
    assert_eq!(
        Arc::strong_count(&source),
        1,
        "the dropped caches let their source go"
    );
}

// Model: row 17.
#[tokio::test(start_paused = true)]
async fn a_failed_load_goes_to_its_readers_and_is_not_kept() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    source.fail.store(true, Ordering::SeqCst);

    let (first, second) = tokio::join!(value.get(), value.get());

    assert_eq!(first.unwrap_err().to_string(), "the source is down");
    assert_eq!(
        second.unwrap_err().to_string(),
        "the source is down",
        "one load, its error to both"
    );
    assert_eq!(source.loads(), 1);

    source.fail.store(false, Ordering::SeqCst);
    assert_eq!(value.get().await.ok(), Some(1), "the next read loads again");
}

// Model: rows 2 and 16.
#[tokio::test(start_paused = true)]
async fn a_failed_reload_keeps_the_stale_value_and_the_next_one_waits() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).stale(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);
    advance(20 * SECOND).await;
    assert_eq!(value.get().await.ok(), Some(1));
    source.ended(2).await;

    let failed = Instant::now();

    assert_eq!(
        value.get().await.ok(),
        Some(1),
        "the reload failed: the stale value stays"
    );
    advance(SECOND).await;
    assert_eq!(value.get().await.ok(), Some(1));
    assert_eq!(
        source.loads(),
        2,
        "within the wait, a stale read loads nothing"
    );

    advance(SECOND).await;
    assert_eq!(value.get().await.ok(), Some(1));
    source.started(3).await;
    assert_eq!(
        failed.elapsed(),
        2 * SECOND,
        "the first read after the wait"
    );
    source.ended(3).await;

    // The third load failed: the wait is 4 s now. Past `fresh + stale`, a read loads at once, and gets its error.
    advance(60 * SECOND).await;

    let asked = Instant::now();

    assert_eq!(
        value.get().await.unwrap_err().to_string(),
        "the source is down",
        "expired"
    );
    assert_eq!(asked.elapsed(), SECOND, "its own load");
    assert_eq!(source.loads(), 4);
}

// Outside the model: Errors and panics.
#[tokio::test(start_paused = true)]
async fn the_error_gives_back_the_loaders_error() {
    let value: Cache<u64> = Cache::builder()
        .build(|(), _| async { Err::<u64, _>(std::io::Error::other("no config file")) });
    let error = value.get().await.unwrap_err();

    assert_eq!(error.to_string(), "no config file");
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind),
        Some(std::io::ErrorKind::Other)
    );
    assert!(!error.is_panic());
}

// Model: row 16.
#[tokio::test(start_paused = true)]
async fn a_load_that_panics_is_an_error_and_leaves_the_kept_value() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).stale(60 * SECOND), &source);

    source.panic.store(true, Ordering::SeqCst);
    assert!(
        value.get().await.unwrap_err().is_panic(),
        "the readers get the panic"
    );
    assert_eq!(value.get().await.ok(), Some(1), "the next read loads again");

    source.panic.store(true, Ordering::SeqCst);
    source.change();
    assert!(value.refresh().await.unwrap_err().is_panic());
    assert_eq!(value.get().await.ok(), Some(1), "the kept value stays");
}

/// The policy of each city, from the app's config.
struct Minutes(HashMap<u32, u64>);

impl Expiry<u32, u32> for Minutes {
    fn policy(&self, city: &u32, _: Option<&u32>) -> Policy {
        let minutes = self.0.get(city).copied().unwrap_or(10);

        Policy::fresh(Duration::from_secs(60 * minutes))
    }
}

// Model: Age, row 15.
#[tokio::test(start_paused = true)]
async fn an_expiry_gives_each_key_its_policy() {
    let source = Source::new(Duration::ZERO);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Minutes(HashMap::from([(1, 1)])))
        .build(|source: Arc<Source>, key| async move { source.load().await.map(|_| key) });

    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();
    advance(2 * 60 * SECOND).await;
    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();
    assert_eq!(
        source.loads(),
        3,
        "1 expired after a minute, 2 is fresh for 10"
    );
}

/// An expiry that panics, once.
struct Broken(AtomicBool);

impl Expiry<u64> for Broken {
    fn policy(&self, _: &One, _: Option<&u64>) -> Policy {
        assert!(!self.0.swap(false, Ordering::SeqCst), "the expiry broke");

        Policy::fresh(60 * SECOND)
    }
}

/// Warm for a value, and broken for no value.
struct BrokenForNone;

impl Expiry<u64> for BrokenForNone {
    fn policy(&self, _: &One, value: Option<&u64>) -> Policy {
        assert!(value.is_some(), "the expiry broke");

        Policy::fresh(60 * SECOND).warm()
    }
}

// Model: Warm, row 17.
#[tokio::test(start_paused = true)]
async fn an_expiry_that_panics_for_no_value_falls_back_to_a_policy_that_is_not_warm() {
    let source = Source::new(Duration::ZERO);
    let value: Cache<u64> = Cache::builder()
        .source(&source)
        .expire_after(BrokenForNone)
        .build(|source: Arc<Source>, _| source.load());

    source.fail.store(true, Ordering::SeqCst);
    assert_eq!(
        value.get().await.map_err(|error| error.to_string()),
        Err("the source is down".to_owned()),
        "the load's own error"
    );
    sleep(3600 * SECOND).await;
    assert_eq!(source.loads(), 1, "no load with no reader");
}

// Model: rows 16 and 17.
#[tokio::test(start_paused = true)]
async fn an_expiry_that_panics_is_an_error_and_leaves_nothing_stuck() {
    let source = Source::new(SECOND);
    let value: Cache<u64> = Cache::builder()
        .source(&source)
        .expire_after(Broken(AtomicBool::new(true)))
        .build(|source: Arc<Source>, _| source.load());

    assert!(value.get().await.unwrap_err().is_panic());
    assert_eq!(value.get().await.ok(), Some(1), "the next read loads again");
}

// Model: row 19.
#[tokio::test(start_paused = true)]
async fn a_new_key_past_the_capacity_evicts_the_least_recently_read() {
    let source = Source::new(Duration::ZERO);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND))
        .max_capacity(2)
        .build(|source: Arc<Source>, key| async move { source.load().await.map(|_| key) });

    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();
    cache.get(1).await.unwrap();
    cache.get(3).await.unwrap();
    assert_eq!(source.loads(), 3);

    cache.get(1).await.unwrap();
    assert_eq!(source.loads(), 3, "1 was read last: kept");
    cache.get(2).await.unwrap();
    assert_eq!(source.loads(), 4, "2 was evicted");
}

// Model: row 19.
#[tokio::test(start_paused = true)]
async fn an_evicted_key_stops_its_warm_reloads() {
    let source = Source::new(Duration::ZERO);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(10 * SECOND).warm())
        .max_capacity(1)
        .build(|source: Arc<Source>, key| async move { source.load().await.map(|_| key) });

    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();

    let evicted = Instant::now();

    source.started(2 + 3).await;
    assert_eq!(evicted.elapsed(), 27 * SECOND, "2 alone reloads, every 9 s");
}

/// An informer: loaded at the start, refreshed at each event, warm as the net for an event lost.
// Model: rows 2, 6 and 14.
#[tokio::test(start_paused = true)]
async fn an_informer() {
    let source = Source::new(SECOND);
    let containers = cached(
        Policy::fresh(600 * SECOND).stale(Duration::MAX).warm(),
        &source,
    );
    let (events, mut received) = tokio::sync::mpsc::channel::<()>(16);

    // Loaded at the start: the server answers once it holds the list.
    assert_eq!(containers.refresh().await.ok(), Some(1));

    let watched = containers.clone();

    tokio::spawn(async move {
        while received.recv().await.is_some() {
            drop(watched.refresh());
        }
    });

    source.change();
    events.send(()).await.unwrap();
    source.ended(2).await;
    assert_eq!(
        containers.get().await.ok(),
        Some(2),
        "refreshed by the event"
    );

    // An event lost: the warm reload sees the change within `fresh`.
    source.change();

    let lost = Instant::now();

    source.ended(3).await;
    assert!(lost.elapsed() <= 601 * SECOND, "{:?}", lost.elapsed());
    assert_eq!(containers.get().await.ok(), Some(3));
    assert_eq!(source.loads(), 3);
}

// Model: row 9.
#[tokio::test(start_paused = true)]
async fn changes_start_from_the_value_kept() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));

    let mut changes = value.changes();

    assert_eq!(next(&mut changes).await, Some(Ok(1)), "the state first");
    value.refresh().await.unwrap();

    let told = timeout(60 * SECOND, changes.next()).await;

    assert!(
        told.is_err(),
        "the reload that kept 1 again is no change: {told:?}"
    );
    source.change();
    value.refresh().await.unwrap();
    assert_eq!(next(&mut changes).await, Some(Ok(2)));
}

// Model: Reload time, rows 12 and 18, rule F.
#[tokio::test(start_paused = true)]
async fn changes_of_a_value_invalidated_during_a_load_are_told_the_reload_after_it() {
    let source = Source::new(5 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    assert_eq!(value.get().await.ok(), Some(1));

    let mut changes = value.changes();

    assert_eq!(next(&mut changes).await, Some(Ok(1)), "the state first");
    source.change();
    drop(value.refresh());
    source.started(2).await;

    let asked = Instant::now();

    value.invalidate();
    source.change();
    assert_eq!(
        next(&mut changes).await,
        Some(Ok(3)),
        "the reload, not the orphan's 2"
    );
    assert_eq!(
        asked.elapsed(),
        10 * SECOND + Duration::from_millis(100),
        "100 ms after the orphan ends, the key's last load"
    );
    assert_eq!(source.loads(), 3);
}

// Model: rows 12 and 18.
#[tokio::test(start_paused = true)]
async fn a_refresh_queued_at_an_invalidation_loads_after_the_running_one_and_is_kept() {
    let source = Source::new(5 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    drop(value.refresh());
    source.started(1).await;
    source.change();

    let queued = value.refresh();
    let invalidated = Instant::now();

    value.invalidate();
    assert_eq!(
        queued.await.ok(),
        Some(2),
        "a load that started after the call"
    );
    assert_eq!(
        invalidated.elapsed(),
        10 * SECOND,
        "once the running load ended: one load of the key at a time"
    );
    assert_eq!(
        value.get().await.ok(),
        Some(2),
        "kept by the key's new entry"
    );
    assert_eq!(source.loads(), 2);
}

/// Invalidates a value while its load runs 5 s, then reads it with `read`, which needs a load.
async fn read_after_an_invalidation<F>(case: &str, read: impl FnOnce(Cache<u64>) -> F)
where
    F: Future<Output = Result<u64, quoll_cache::Error>>,
{
    let source = Source::new(5 * SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);
    let start = Instant::now();

    drop(value.refresh());
    source.started(1).await;
    source.change();
    value.invalidate();

    let (got, ()) = tokio::join!(read(value.clone()), async {
        sleep(4 * SECOND).await;
        assert_eq!(source.loads(), 1, "{case}: no load beside the orphan");
        source.started(2).await;
        assert_eq!(start.elapsed(), 5 * SECOND, "{case}: once the orphan ended");
    });

    assert_eq!(got.ok(), Some(2), "{case}: the new load's value");
    assert_eq!(start.elapsed(), 10 * SECOND, "{case}");
    assert_eq!(value.get().await.ok(), Some(2), "{case}: kept");
    assert_eq!(source.loads(), 2, "{case}");
}

// Model: rows 12 and 18, holds 1.
#[tokio::test(start_paused = true)]
async fn a_read_after_an_invalidation_loads_once_the_running_load_ends() {
    read_after_an_invalidation("get", |value| async move { value.get().await }).await;
    read_after_an_invalidation("refresh", |value| async move { value.refresh().await }).await;
}

// Model: Evictable, row 19, holds 1.
#[tokio::test(start_paused = true)]
async fn a_key_whose_invalidated_load_runs_is_not_evicted() {
    let source = Source::new(5 * SECOND);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND))
        .max_capacity(1)
        .build(|source: Arc<Source>, key| async move { source.load().await.map(|_| key) });
    let start = Instant::now();

    drop(cache.refresh(1));
    source.started(1).await;
    cache.invalidate(&1);

    // Evicted by the read of 2, the key would lose its worker, and its next read would load beside the orphan.
    let (two, one) = tokio::join!(cache.get(2), async {
        source.started(2).await;
        cache.get(1).await
    });

    assert_eq!((two.ok(), one.ok()), (Some(2), Some(1)));
    assert_eq!(
        start.elapsed(),
        10 * SECOND,
        "the read of 1 loads once its orphan ended"
    );
    assert_eq!(source.loads(), 3);
}

// Model: rows 18 and 19.
#[tokio::test(start_paused = true)]
async fn the_keys_invalidated_during_their_loads_evict_no_value_once_their_loads_end() {
    let source = Source::new(5 * SECOND);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND))
        .max_capacity(4)
        .build(|source: Arc<Source>, key| async move { source.load().await.map(|_| key) });

    // 1 and 2 hold values, then 3 and 4 are invalidated while they load.
    let _ = tokio::join!(cache.get(1), cache.get(2));
    drop(cache.refresh(3));
    drop(cache.refresh(4));
    source.started(4).await;
    cache.invalidate_entries_if(|key| *key > 2);
    // Each worker leaves its key in the poll its orphan ends in, before this test runs again.
    source.ended(4).await;

    // With 1 and 2, the bound holds 5 and 6: no entry is left of 3 and 4 to count toward it.
    let _ = tokio::join!(cache.get(5), cache.get(6));
    let _ = tokio::join!(cache.get(1), cache.get(2));

    assert_eq!(source.loads(), 6, "1 and 2 were not evicted");
}

// Model: rows 12 and 18.
#[tokio::test(start_paused = true)]
async fn a_window_that_ends_during_an_invalidated_load_loads_nothing() {
    let source = Source::new(5 * SECOND);
    let cache = keyed(Policy::fresh(60 * SECOND), &source);

    // The load runs past the window, which then finds the key invalidated.
    drop(cache.refresh(1));
    source.started(1).await;
    cache.refresh_after(1, SECOND);
    cache.invalidate(&1);
    assert!(
        timeout(10 * SECOND, source.started(2)).await.is_err(),
        "no load"
    );
}

/// A policy from the value: warm while it is 1, fresh for a minute after.
struct ByValue;

impl Expiry<u64> for ByValue {
    fn policy(&self, _: &One, value: Option<&u64>) -> Policy {
        match value {
            Some(1) => Policy::fresh(10 * SECOND).warm(),
            _ => Policy::fresh(60 * SECOND),
        }
    }
}

// Model: row 15.
#[tokio::test(start_paused = true)]
async fn an_expiry_is_asked_again_at_each_load() {
    let source = Source::new(SECOND);
    let value: Cache<u64> = Cache::builder()
        .source(&source)
        .expire_after(ByValue)
        .build(|source: Arc<Source>, _| source.load());

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();
    source.ended(2).await;
    sleep(100 * SECOND).await;
    assert_eq!(source.loads(), 2, "2 is not warm: no reload after it");
    assert_eq!(value.get().await.ok(), Some(2));
    assert_eq!(source.loads(), 3, "2 expired a minute after its load");
}

/// An error with a cause.
#[derive(Debug)]
struct Down(std::io::Error);

impl std::fmt::Display for Down {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the daemon is down")
    }
}

impl std::error::Error for Down {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

// Outside the model: Errors and panics.
#[tokio::test(start_paused = true)]
async fn the_error_keeps_the_source_of_the_loaders_error() {
    let value: Cache<u64> = Cache::builder()
        .build(|(), _| async { Err::<u64, _>(Down(std::io::Error::other("connection refused"))) });
    let error = value.get().await.unwrap_err();

    assert_eq!(error.to_string(), "the daemon is down");
    assert_eq!(
        std::error::Error::source(&error).map(ToString::to_string),
        Some("connection refused".to_owned())
    );
}

// Model: row 19, holds 7.
#[tokio::test(start_paused = true)]
async fn a_cache_holds_10_000_keys_by_default() {
    let source = Source::new(Duration::ZERO);
    let cache = keyed(Policy::fresh(60 * SECOND), &source);
    // Each value kept holds one count of it: the values the cache holds, whatever the shard of their key.
    let held = Arc::new(());
    let counted: Cache<Arc<()>, u32> = Cache::builder()
        .source(&held)
        .build(|held: Arc<()>, _| async move { Ok::<_, std::convert::Infallible>(held) });

    for key in 0..20_000 {
        cache.get(key).await.unwrap();
        drop(counted.get(key).await.unwrap());
    }

    assert_eq!(Arc::strong_count(&held) - 2, 10_000, "10 000 values held");
    // The last 625 keys read are each among the last 625 of their shard: a 16th of the capacity.
    for key in 20_000 - 625..20_000 {
        cache.get(key).await.unwrap();
    }
    assert_eq!(source.loads(), 20_000, "the keys read last are kept");
    cache.get(0).await.unwrap();
    assert_eq!(source.loads(), 20_001, "0 was evicted");
}

// Model: row 19, holds 7.
#[tokio::test(start_paused = true)]
async fn keys_that_load_together_are_evicted_to_the_bound_as_their_loads_end() {
    let source = Source::new(Duration::ZERO);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND))
        .max_capacity(1)
        .build(|source: Arc<Source>, key: u32| async move {
            sleep(SECOND * key).await;
            source.load().await.map(|_| key)
        });
    let (one, two) = tokio::join!(cache.get(1), cache.get(2));

    assert_eq!((one.ok(), two.ok()), (Some(1), Some(2)));
    cache.get(2).await.unwrap();
    assert_eq!(source.loads(), 2, "2 kept");
    cache.get(1).await.unwrap();
    assert_eq!(
        source.loads(),
        3,
        "1 evicted as its load ended, while 2 loaded"
    );
}

// Model: Evictable, row 19, holds 1.
#[tokio::test(start_paused = true)]
async fn a_key_whose_load_runs_is_not_evicted() {
    let source = Source::new(SECOND);
    let cache: Cache<u32, u32> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND))
        .max_capacity(1)
        .build(|source: Arc<Source>, key| async move { source.load().await.map(|_| key) });

    let (one, two, again) = tokio::join!(cache.get(1), cache.get(2), cache.get(1));

    assert_eq!(
        (one.ok(), two.ok(), again.ok()),
        (Some(1), Some(2), Some(1))
    );
    assert_eq!(source.loads(), 2, "the readers of 1 share its load");
}

/// Checks that `cache` holds one key, keeps a value 10 s, loads from `source` and joined `tags`.
async fn check_settings(cache: &Cache<u64, Service>, source: &Source, tags: &Tags<Service>) {
    let (forgejo, gitea) = (Service("forgejo"), Service("gitea"));

    cache.get(forgejo.clone()).await.unwrap();
    cache.get(gitea).await.unwrap();
    cache.get(forgejo.clone()).await.unwrap();
    assert_eq!(source.loads(), 3, "one key: gitea evicted forgejo");

    advance(11 * SECOND).await;
    cache.get(forgejo.clone()).await.unwrap();
    assert_eq!(source.loads(), 4, "fresh for 10 s");

    tags.invalidate(&forgejo);
    cache.get(forgejo).await.unwrap();
    assert_eq!(source.loads(), 5, "the tags invalidate it");
}

// Outside the model: A cache.
#[tokio::test(start_paused = true)]
async fn each_builder_method_keeps_the_other_settings() {
    let ten_seconds = Policy::fresh(10 * SECOND);

    let (source, tags) = (Source::new(Duration::ZERO), Tags::new());
    let cache = Cache::builder()
        .max_capacity(1)
        .tags(&tags)
        .expire_after(ten_seconds)
        .source(&source)
        .build(|source: Arc<Source>, _| source.load());

    check_settings(&cache, &source, &tags).await;

    let (source, tags) = (Source::new(Duration::ZERO), Tags::new());
    let cache = Cache::builder()
        .source(&source)
        .expire_after(ten_seconds)
        .tags(&tags)
        .max_capacity(1)
        .build(|source: Arc<Source>, _| source.load());

    check_settings(&cache, &source, &tags).await;
}

// Model: row 20.
#[test]
fn a_load_dropped_with_its_runtime_frees_its_key() {
    let paused = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
    };
    let source = Source::new(60 * SECOND);
    let value = cached(Policy::fresh(600 * SECOND), &source);
    let first = paused();
    let queued = first.block_on(async {
        drop(value.refresh());
        source.started(1).await;
        value.refresh()
    });

    drop(first);
    paused().block_on(async {
        let queued = timeout(SECOND, queued).await.expect("it does not hang");

        assert!(
            queued.is_err_and(|error| !error.is_panic()),
            "dropped, not a panic"
        );
        assert_eq!(value.get().await.ok(), Some(1), "the next read loads");
        assert_eq!(value.refresh().await.ok(), Some(1));
    });
}

/// Whether the clones of a [`Fragile`] key panic.
static FRAGILE: AtomicBool = AtomicBool::new(false);

/// A key whose `Clone` panics while [`FRAGILE`] is set.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Fragile(u32);

impl Clone for Fragile {
    fn clone(&self) -> Self {
        assert!(!FRAGILE.load(Ordering::SeqCst), "the key's clone broke");
        Self(self.0)
    }
}

// Model: holds 4.
#[tokio::test(start_paused = true)]
async fn a_refresh_clones_no_key_for_its_worker() {
    let source = Source::new(Duration::ZERO);
    let cache: Cache<u64, Fragile> = Cache::builder()
        .source(&source)
        .expire_after(Policy::fresh(60 * SECOND))
        .build(|source: Arc<Source>, _| source.load());

    cache.get(Fragile(1)).await.unwrap();

    let key = Fragile(1);

    FRAGILE.store(true, Ordering::SeqCst);

    let refreshed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cache.refresh(key)));

    FRAGILE.store(false, Ordering::SeqCst);
    // The worker shares the key the table stores: only its load clones it.
    assert!(refreshed.is_ok(), "no clone for its worker");

    let again = timeout(SECOND, cache.refresh(Fragile(1))).await;

    assert_eq!(
        again.ok().and_then(Result::ok),
        Some(1),
        "the key gets a worker"
    );
}

/// A value whose `PartialEq` panics once `breaks` is set.
#[derive(Debug, Clone)]
struct Touchy {
    version: u64,
    breaks: Arc<AtomicBool>,
}

impl PartialEq for Touchy {
    fn eq(&self, other: &Self) -> bool {
        assert!(!self.breaks.load(Ordering::SeqCst), "the comparison broke");
        self.version == other.version
    }
}

/// One `Touchy` value, of the version that `source` holds when its load starts.
fn touchy(source: &Arc<(AtomicU64, Arc<AtomicBool>)>) -> Cache<Touchy> {
    Cache::builder().source(source).build(
        |source: Arc<(AtomicU64, Arc<AtomicBool>)>, _| async move {
            Ok::<_, String>(Touchy {
                version: source.0.load(Ordering::SeqCst),
                breaks: Arc::clone(&source.1),
            })
        },
    )
}

// Model: rule F, holds 4.
#[tokio::test(start_paused = true)]
async fn a_comparison_that_panics_still_tells_the_change() {
    let breaks = Arc::new(AtomicBool::new(false));
    let source = Arc::new((AtomicU64::new(1), Arc::clone(&breaks)));
    let value = touchy(&source);

    value.get().await.unwrap();

    let mut changes = value.changes();

    assert_eq!(
        next(&mut changes).await.map(|told| told.unwrap().version),
        Some(1),
        "the state first"
    );
    breaks.store(true, Ordering::SeqCst);
    source.0.store(2, Ordering::SeqCst);
    value.refresh().await.unwrap();

    let told = timeout(SECOND, changes.next()).await;

    assert_eq!(
        told.ok().flatten().map(|value| value.unwrap().version),
        Some(2)
    );
}

// Model: Kept, rows 4 and 9.
#[tokio::test(start_paused = true)]
async fn a_value_usable_for_no_time_is_kept_expired_and_each_read_loads_again() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(Duration::ZERO), &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.change();
    assert_eq!(value.get().await.ok(), Some(2), "expired: the read loads");

    let mut changes = value.changes();

    assert_eq!(
        next(&mut changes).await,
        Some(Ok(2)),
        "kept, as an expired value is"
    );
    assert_eq!(source.loads(), 2);
}

// Model: Reload time, rows 1 and 14.
#[tokio::test(start_paused = true)]
async fn a_warm_value_is_read_at_once_at_each_instant_around_its_reload() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND).warm(), &source);

    value.get().await.unwrap();

    let loaded = Instant::now();

    // The reload starts 9 s after the load ended, and ends at 10 s, when the value stops being fresh.
    for tenths in 80..=125 {
        sleep_until(loaded + tenths * SECOND / 10).await;

        let asked = Instant::now();

        value.get().await.unwrap();
        assert_eq!(asked.elapsed(), Duration::ZERO, "at {tenths}/10 s");
    }

    assert_eq!(source.loads(), 2);
}

/// A value kept by `policy` and loaded from a source that fails from its second load on, a stale read's reload at
/// 21 s, which has just failed.
async fn failing(policy: Policy) -> (Arc<Source>, Cache<u64>) {
    let source = Source::new(SECOND);
    let value = cached(policy, &source);

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);
    advance(20 * SECOND).await;
    assert_eq!(value.get().await.ok(), Some(1), "stale: a reload starts");
    source.ended(2).await;

    (source, value)
}

// Model: Wait, rows 6, 7 and 14.
#[tokio::test(start_paused = true)]
async fn a_refresh_and_the_end_of_a_window_load_at_once_during_the_wait() {
    let (source, value) = failing(Policy::fresh(10 * SECOND).stale(60 * SECOND)).await;
    let failed = Instant::now();

    value.refresh_after(SECOND / 4);
    source.started(3).await;
    assert_eq!(failed.elapsed(), SECOND / 4, "at the end of the window");
    source.ended(3).await;

    source.fail.store(false, Ordering::SeqCst);
    source.change();

    let asked = Instant::now();

    assert_eq!(value.refresh().await.ok(), Some(2));
    assert_eq!(asked.elapsed(), SECOND, "its own load, at once");
}

// Model: Wait, row 15.
#[tokio::test(start_paused = true)]
async fn a_success_ends_the_wait() {
    let source = Source::new(SECOND);
    let value = cached(
        Policy::fresh(10 * SECOND).stale(Duration::MAX).warm(),
        &source,
    );

    assert_eq!(value.get().await.ok(), Some(1));
    source.fail.store(true, Ordering::SeqCst);

    let start = Instant::now();

    // Fails at 10 s, waits 2 s, and the third load succeeds at 13 s.
    source.started(3).await;
    source.fail.store(false, Ordering::SeqCst);
    assert_eq!(start.elapsed(), 12 * SECOND);

    // Reloaded 9 s after, which fails: the wait starts again from 2 s.
    source.started(4).await;
    source.fail.store(true, Ordering::SeqCst);
    assert_eq!(start.elapsed(), 22 * SECOND);
    source.started(5).await;
    assert_eq!(
        start.elapsed(),
        25 * SECOND,
        "2 s after the failure, not 8 s"
    );
}

// Model: Wait, row 12.
#[tokio::test(start_paused = true)]
async fn an_invalidation_ends_the_wait() {
    let (source, value) = failing(Policy::fresh(10 * SECOND).stale(60 * SECOND)).await;

    // A second failure in a row: the wait is 4 s.
    advance(2 * SECOND).await;
    value.get().await.unwrap();
    source.ended(3).await;

    value.invalidate();
    source.fail.store(false, Ordering::SeqCst);
    assert_eq!(value.get().await.ok(), Some(1), "loaded again");
    source.fail.store(true, Ordering::SeqCst);
    advance(10 * SECOND).await;
    value.get().await.unwrap();
    source.ended(5).await;

    // The first failure of the new entry: 2 s.
    advance(2 * SECOND).await;
    value.get().await.unwrap();
    assert!(
        timeout(SECOND, source.started(6)).await.is_ok(),
        "the stale read after 2 s reloads"
    );
}

// Model: Wait, row 2.
#[tokio::test(start_paused = true)]
async fn a_retry_of_zero_tries_again_at_the_next_read() {
    let (source, value) = failing(
        Policy::fresh(10 * SECOND)
            .stale(60 * SECOND)
            .retry(Duration::ZERO),
    )
    .await;
    let failed = Instant::now();

    assert_eq!(value.get().await.ok(), Some(1));
    source.started(3).await;
    assert_eq!(failed.elapsed(), Duration::ZERO);
}

/// The clones of the key `Brittle(2)` left before one panics, while it is set.
static BRITTLE: Mutex<Option<u32>> = Mutex::new(None);

/// A key whose `Clone`, for `Brittle(2)`, panics once [`BRITTLE`] runs out.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Brittle(u32);

impl Clone for Brittle {
    fn clone(&self) -> Self {
        if self.0 == 2 {
            let mut left = BRITTLE.lock().unwrap();

            match *left {
                Some(0) => {
                    *left = None;
                    drop(left);
                    panic!("the key's clone broke");
                }
                Some(n) => *left = Some(n - 1),
                None => {}
            }
        }

        Self(self.0)
    }
}

// Model: row 12, holds 4.
#[tokio::test(start_paused = true)]
async fn an_invalidation_clones_no_key_and_keeps_the_loads_asked_for() {
    let source = Source::new(Duration::ZERO);
    let cache: Cache<u64, Brittle> = Cache::builder()
        .source(&source)
        .build(|source: Arc<Source>, _| source.load());
    let off = cache.clone();
    // Asked for from a thread with no runtime: each waits in its entry, 1 the key read last.
    let (two, one) = std::thread::spawn(move || (off.refresh(Brittle(2)), off.refresh(Brittle(1))))
        .join()
        .unwrap();

    // A clone of 2 would panic at the second: an invalidation runs none.
    *BRITTLE.lock().unwrap() = Some(1);

    let invalidated =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cache.invalidate_all()));

    *BRITTLE.lock().unwrap() = None;
    assert!(invalidated.is_ok(), "no clone");
    assert!(timeout(SECOND, two).await.expect("2 ends").is_ok());
    assert!(timeout(SECOND, one).await.expect("1 ends").is_ok());

    let read = timeout(SECOND, cache.get(Brittle(1))).await;

    assert!(read.is_ok_and(|read| read.is_ok()), "1 gets a worker again");
}

// Model: row 14.
#[tokio::test(start_paused = true)]
async fn a_window_that_ends_during_a_load_joins_the_refresh_queued_after_it() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(60 * SECOND), &source);

    drop(value.refresh());
    source.started(1).await;
    // Both during the first load: one burst, one load after it.
    value.refresh_after(SECOND / 4);
    assert!(value.refresh().await.is_ok());
    assert!(
        timeout(10 * SECOND, source.started(3)).await.is_err(),
        "the ended window loaded with the refresh"
    );
}

/// A cache of names whose own load is the cache's: "cache".
fn named() -> Cache<&'static str, u32> {
    Cache::builder()
        .expire_after(Policy::fresh(10 * SECOND).stale(60 * SECOND))
        .build(|(), _: u32| async { Ok::<_, String>("cache") })
}

/// The caller of a read, which its own load holds.
struct Caller(&'static str);

fn caller(name: &'static str) -> Arc<Caller> {
    Arc::new(Caller(name))
}

/// The reads' own loads: how many were polled, and how many ended.
struct Loads {
    polled: watch::Sender<u64>,
    ended: watch::Sender<u64>,
}

impl Loads {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            polled: watch::Sender::new(0),
            ended: watch::Sender::new(0),
        })
    }

    fn polled(&self) -> u64 {
        *self.polled.borrow()
    }

    /// Once `count` loads were polled.
    async fn started(&self, count: u64) {
        let mut polled = self.polled.subscribe();

        polled.wait_for(|polled| *polled >= count).await.unwrap();
    }

    /// Once `count` loads ended. A load's value is kept in the poll of the worker in which it ends, before the task
    /// told of it runs.
    async fn ended(&self, count: u64) {
        let mut ended = self.ended.subscribe();

        ended.wait_for(|ended| *ended >= count).await.unwrap();
    }
}

/// A read's own load, for `caller`, after a second: it holds `caller` until it is dropped, and counts its polls and
/// its end.
fn own(
    caller: &Arc<Caller>,
    loads: &Arc<Loads>,
) -> impl Future<Output = Result<&'static str, String>> + Send + 'static {
    let (caller, loads) = (Arc::clone(caller), Arc::clone(loads));

    async move {
        loads.polled.send_modify(|polled| *polled += 1);
        sleep(SECOND).await;
        loads.ended.send_modify(|ended| *ended += 1);
        Ok(caller.0)
    }
}

// Model: rows 1, 2, 4 and 14.
#[tokio::test(start_paused = true)]
async fn a_read_runs_its_own_load_where_it_asks_one() {
    let names = named();
    let loads = Loads::new();
    let (ana, bob, carl) = (caller("ana"), caller("bob"), caller("carl"));

    assert_eq!(names.get_with(1, own(&ana, &loads)).await.ok(), Some("ana"));
    assert_eq!(Arc::strong_count(&ana), 1, "dropped as its load ends");

    assert_eq!(names.get_with(1, own(&bob, &loads)).await.ok(), Some("ana"));
    assert_eq!(loads.polled(), 1, "fresh: bob's is not polled");
    assert_eq!(Arc::strong_count(&bob), 1, "and dropped");

    advance(30 * SECOND).await;
    assert_eq!(
        names.get_with(1, own(&carl, &loads)).await.ok(),
        Some("ana")
    );
    loads.ended(2).await;
    assert_eq!(
        names.get(1).await.ok(),
        Some("carl"),
        "stale: carl's reloads"
    );
    assert_eq!(Arc::strong_count(&carl), 1);

    assert_eq!(
        names.refresh(1).await.ok(),
        Some("cache"),
        "a refresh runs the cache's"
    );
}

// Model: row 3.
#[tokio::test(start_paused = true)]
async fn a_read_that_joins_a_load_drops_its_own_unpolled() {
    let names = named();
    let loads = Loads::new();
    let (ana, bob) = (caller("ana"), caller("bob"));

    let (first, second) = tokio::join!(
        names.get_with(1, own(&ana, &loads)),
        names.get_with(1, own(&bob, &loads)),
    );

    assert_eq!((first.ok(), second.ok()), (Some("ana"), Some("ana")));
    assert_eq!(loads.polled(), 1, "one load, ana's");
    assert_eq!((Arc::strong_count(&ana), Arc::strong_count(&bob)), (1, 1));
}

// Model: rows 4, 6, 12 and 18.
#[tokio::test(start_paused = true)]
async fn a_refresh_that_comes_before_the_load_starts_gets_the_reads_value() {
    let names = named();
    let loads = Loads::new();
    let (ana, bob) = (caller("ana"), caller("bob"));
    let first = tokio::spawn({
        let names = names.clone();
        let load = own(&ana, &loads);

        async move { names.get_with(1, load).await }
    });

    loads.started(1).await;
    // Ana's load runs on as an orphan: bob's load waits for it, and the refresh joins bob's.
    names.invalidate(&1);

    let second = tokio::spawn({
        let names = names.clone();
        let load = own(&bob, &loads);

        async move { names.get_with(1, load).await }
    });

    tokio::task::yield_now().await;

    let refreshed = names.refresh(1).await;
    let second = second.await.unwrap();

    assert_eq!(first.await.unwrap().ok(), Some("ana"));
    assert_eq!((second.ok(), refreshed.ok()), (Some("bob"), Some("bob")));
    assert_eq!(loads.polled(), 2);
}

// Model: row 5.
#[test]
fn a_read_off_a_runtime_drops_its_own_load() {
    let names = {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let _entered = runtime.enter();

        named()
    };
    let loads = Loads::new();
    let ana = caller("ana");
    let read = futures_util::FutureExt::now_or_never(names.get_with(1, own(&ana, &loads)));

    assert!(read.is_some_and(|read| read.is_err()), "no runtime");
    assert_eq!(loads.polled(), 0);
    assert_eq!(Arc::strong_count(&ana), 1);
}

// Model: rows 4 and 16.
#[tokio::test(start_paused = true)]
async fn one_value_runs_the_reads_own_load_and_gives_its_error() {
    let source = Source::new(SECOND);
    let value = cached(Policy::fresh(10 * SECOND), &source);

    let failed = value
        .get_with(async { Err::<u64, _>("the read's own load failed") })
        .await
        .unwrap_err();

    assert_eq!(failed.to_string(), "the read's own load failed");
    assert_eq!(source.loads(), 0, "the cache's load never ran");
    assert_eq!(
        value.get_with(async { Ok::<_, String>(7) }).await.ok(),
        Some(7)
    );
    assert_eq!(value.get().await.ok(), Some(7), "kept");
}
