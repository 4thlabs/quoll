//! What follows the changes of a value, on each path that changes its value, its failure or its followers: a value
//! kept for no time, a log that panics, a follower made with no runtime or left on a runtime that stopped, the last
//! follower gone, and the latest state told rather than each event.

use std::cell::Cell;
use std::fmt;
use std::future::{Future, poll_fn};
use std::panic::AssertUnwindSafe;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::task::Poll;
use std::time::Duration;

use futures_util::FutureExt;
use quoll_cache::{Cache, Changes, Expiry, One, Policy};
use tokio::runtime::Runtime;
use tokio::sync::watch;
use tokio::task::yield_now;
use tokio::time::{Instant, sleep, timeout};

const SECOND: Duration = Duration::from_secs(1);

/// A value, and whether its policy keeps it for no time.
#[derive(Debug, Clone)]
struct Value {
    version: u64,
    zero: bool,
}

thread_local! {
    /// The comparisons made on this thread: a test on one thread counts its own.
    static COMPARED: Cell<u64> = const { Cell::new(0) };
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        COMPARED.set(COMPARED.get() + 1);
        self.version == other.version
    }
}

/// The error of a load, whose `Display` panics when it is garbled.
#[derive(Debug)]
struct Down {
    garbled: bool,
}

impl fmt::Display for Down {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        assert!(!self.garbled, "the error's Display panicked");
        f.write_str("the source is down")
    }
}

impl std::error::Error for Down {}

#[derive(Default)]
struct Source {
    version: AtomicU64,
    started: watch::Sender<u64>,
    fail: AtomicBool,
    garbled: AtomicBool,
    zero: AtomicBool,
}

impl Source {
    fn new() -> Arc<Self> {
        let source = Self::default();

        source.version.store(1, SeqCst);
        Arc::new(source)
    }

    fn loads(&self) -> u64 {
        *self.started.borrow()
    }

    async fn started(&self, n: u64) {
        let mut started = self.started.subscribe();

        started.wait_for(|count| *count >= n).await.unwrap();
    }

    async fn load(self: Arc<Self>) -> Result<Value, Down> {
        let version = self.version.load(SeqCst);

        self.started.send_modify(|count| *count += 1);
        sleep(SECOND).await;
        if self.fail.load(SeqCst) {
            return Err(Down {
                garbled: self.garbled.load(SeqCst),
            });
        }

        Ok(Value {
            version,
            zero: self.zero.load(SeqCst),
        })
    }
}

/// `policy`, but for no time for a value that says so.
struct ZeroWhenAsked(Policy);

impl<K> Expiry<Value, K> for ZeroWhenAsked {
    fn policy(&self, _: &K, value: Option<&Value>) -> Policy {
        if value.is_some_and(|value| value.zero) {
            Policy::fresh(Duration::ZERO)
        } else {
            self.0
        }
    }
}

fn cached(policy: Policy, source: &Arc<Source>) -> Cache<Value> {
    Cache::builder()
        .source(source)
        .expire_after(ZeroWhenAsked(policy))
        .build(|source: Arc<Source>, _| source.load())
}

fn keyed(policy: Policy, capacity: usize, source: &Arc<Source>) -> Cache<Value, u32> {
    Cache::builder()
        .source(source)
        .max_capacity(capacity)
        .expire_after(ZeroWhenAsked(policy))
        .build(|source: Arc<Source>, key: u32| async move {
            let value = source.load().await?;

            Ok::<_, Down>(Value {
                version: u64::from(key),
                ..value
            })
        })
}

const LONG: Policy = Policy::fresh(Duration::from_secs(60)).stale(Duration::MAX);

/// What the next change says within 30 s: `ok(version)`, `failed`, `end`, or `nothing`.
async fn next(changes: &mut Changes<Value>) -> String {
    match timeout(30 * SECOND, changes.next()).await {
        Err(_) => "nothing".to_owned(),
        Ok(None) => "end".to_owned(),
        Ok(Some(Ok(value))) => format!("ok({})", value.version),
        Ok(Some(Err(_))) => "failed".to_owned(),
    }
}

fn paused() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

// A success kept for no time, after a failure that left no value served: the value before it was kept for no time.
// Model: row 15, rule F.
#[tokio::test(start_paused = true)]
async fn a_success_kept_for_no_time_ends_the_failure() {
    let source = Source::new();
    let value = cached(LONG, &source);

    source.zero.store(true, SeqCst);
    value.get().await.unwrap();

    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    source.fail.store(true, SeqCst);
    assert!(value.refresh().await.is_err());
    assert_eq!(next(&mut tab).await, "failed");

    source.fail.store(false, SeqCst);
    assert!(value.refresh().await.is_ok());
    assert_eq!(next(&mut tab).await, "ok(1)", "the recovery is told");
    assert_eq!(
        next(&mut value.changes()).await,
        "ok(1)",
        "a later follower is not told the old failure"
    );
}

// A value kept for no time, with no failure before it.
// Model: Kept, row 15, rule F.
#[tokio::test(start_paused = true)]
async fn a_value_kept_for_no_time_is_told() {
    let source = Source::new();
    let value = cached(LONG, &source);

    value.get().await.unwrap();

    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    source.version.store(2, SeqCst);
    source.zero.store(true, SeqCst);
    value.refresh().await.unwrap();
    assert_eq!(next(&mut tab).await, "ok(2)");
    assert_eq!(
        next(&mut value.changes()).await,
        "ok(2)",
        "a later follower starts from the same state"
    );
}

// The `Display` of the WARN panics. The value is kept for no time, so the failure leaves no value served.
// Model: row 16, holds 4.
#[tokio::test(start_paused = true)]
async fn a_display_that_panics_in_the_warn_still_tells_the_failure_and_its_end() {
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::io::sink)
        .finish();
    let _logged = tracing::subscriber::set_default(subscriber);
    let source = Source::new();
    let value = cached(LONG, &source);

    source.zero.store(true, SeqCst);
    value.get().await.unwrap();

    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    source.fail.store(true, SeqCst);
    source.garbled.store(true, SeqCst);
    // No reader: the failure is logged, and its `Display` panics.
    drop(value.refresh());
    assert_eq!(next(&mut tab).await, "failed");
    assert_eq!(next(&mut value.changes()).await, "failed");

    source.fail.store(false, SeqCst);
    value.refresh().await.unwrap();
    assert_eq!(next(&mut tab).await, "ok(1)", "back with the same value");
}

// A follower made on a thread with no runtime.
// Model: a call of the key, rows 9 and 10.
#[test]
fn a_follower_made_with_no_runtime_keeps_its_value_warm() {
    let source = Source::new();
    let value = cached(Policy::fresh(10 * SECOND).stale(Duration::MAX), &source);
    let runtime = paused();

    runtime.block_on(value.get()).unwrap();

    let off = value.clone();
    let mut tab = std::thread::spawn(move || off.changes()).join().unwrap();

    runtime.block_on(async {
        assert_eq!(next(&mut tab).await, "ok(1)");
        assert!(
            timeout(60 * SECOND, source.started(2)).await.is_ok(),
            "reloaded as a warm value"
        );
    });
}

// A follower polled on a thread with no runtime, while its key fails and serves a value that expires: it has no timer
// to wait for the expiry with, and waits for the next change.
// Model: a call of the key, rows 10 and 16, rule F.
#[test]
fn a_follower_polled_with_no_runtime_while_its_value_is_served_and_failing_does_not_panic() {
    let source = Source::new();
    let value = cached(Policy::fresh(60 * SECOND), &source);

    paused().block_on(async {
        value.get().await.unwrap();
        source.fail.store(true, SeqCst);
        assert!(value.refresh().await.is_err());
    });

    let mut tab = value.changes();
    let told = std::thread::spawn(move || {
        let first = tab.next().now_or_never();
        let first = first.map(|told| told.map(|told| told.map(|value| value.version).ok()));
        let second = tab.next().now_or_never().is_none();

        (first, second)
    })
    .join()
    .expect("no panic with no runtime");

    assert_eq!(told, (Some(Some(Some(1))), true), "the value, then a wait");
}

// The worker of a key no longer followed.
// Model: row 11, holds 5.
#[tokio::test(start_paused = true)]
async fn a_key_no_longer_followed_has_no_task() {
    let source = Source::new();
    let value = cached(Policy::fresh(3600 * SECOND).stale(Duration::MAX), &source);
    let metrics = tokio::runtime::Handle::current().metrics();

    value.get().await.unwrap();

    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    // On real time from here, so that a timeout bounds the waits below, which yield and never let paused time move.
    tokio::time::resume();
    // The worker that `next` started runs its first step, and sleeps until the warm reload at 54 min.
    assert!(tasks_reach(1).await, "the worker sleeps");
    drop(tab);
    // Woken, the worker exits at its next step, long before its deadline.
    assert!(
        tasks_reach(0).await,
        "{} tasks after the last follower",
        metrics.num_alive_tasks()
    );
    assert_eq!(source.loads(), 1);
}

/// Whether the runtime's tasks come to `count` within a second, each other task running first.
async fn tasks_reach(count: usize) -> bool {
    let metrics = tokio::runtime::Handle::current().metrics();
    let reached = timeout(SECOND, async {
        loop {
            yield_now().await;

            if metrics.num_alive_tasks() == count {
                return;
            }
        }
    });

    reached.await.is_ok()
}

// A value usable for no time stays once its last follower is dropped, as an expired value does.
// Model: Kept, rows 11 and 19.
#[tokio::test(start_paused = true)]
async fn a_value_usable_for_no_time_stays_after_its_last_follower_and_counts_toward_the_bound() {
    let source = Source::new();
    let cache = keyed(LONG, 2, &source);

    cache.get(1).await.unwrap();
    source.zero.store(true, SeqCst);

    let tab = cache.changes(9);

    cache.get(9).await.unwrap();
    drop(tab);
    source.zero.store(false, SeqCst);
    cache.get(2).await.unwrap();
    cache.get(1).await.unwrap();
    assert_eq!(
        source.loads(),
        4,
        "key 9 kept its entry, which key 2 evicted key 1 for"
    );
}

// A follower of a key invalidated, or past the bound, before its first `next`.
// Model: rows 9, 12 and 19, Evictable, rule F.
#[tokio::test(start_paused = true)]
async fn a_follower_of_a_key_invalidated_or_past_the_bound_before_its_first_next_is_told_its_value()
{
    let source = Source::new();
    let cache = keyed(LONG, 2, &source);

    cache.get(1).await.unwrap();

    let mut invalidated = cache.changes(1);

    cache.invalidate(&1);
    assert_eq!(next(&mut invalidated).await, "ok(1)", "the value reloaded");
    assert_eq!(source.loads(), 2, "reloaded for its follower");

    cache.get(2).await.unwrap();

    let mut past = cache.changes(2);

    cache.get(3).await.unwrap();
    cache.get(4).await.unwrap();
    assert_eq!(next(&mut past).await, "ok(2)", "followed: not evicted");
}

// A cache of capacity zero keeps a followed key's value, and nothing else.
// Model: Kept, rows 9, 11 and 19, `max_capacity(0)`.
#[tokio::test(start_paused = true)]
async fn a_cache_of_capacity_zero_keeps_the_value_of_a_followed_key_alone() {
    let source = Source::new();
    let value: Cache<Value> = Cache::builder()
        .source(&source)
        .max_capacity(0)
        .expire_after(LONG)
        .build(|source: Arc<Source>, _| source.load());
    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)", "loaded for its follower");
    assert_eq!(
        value.get().await.map(|value| value.version).ok(),
        Some(1),
        "kept while followed"
    );
    assert_eq!(source.loads(), 1);
    drop(tab);
    source.version.store(2, SeqCst);
    assert_eq!(
        value.get().await.map(|value| value.version).ok(),
        Some(2),
        "its last follower gone, the key was evicted"
    );
    assert_eq!(
        value.get().await.map(|value| value.version).ok(),
        Some(2),
        "not kept for a read"
    );
    assert_eq!(source.loads(), 3);
}

// A refresh asked while a load runs keeps its key past the bound of a cache of capacity zero, until that refresh's
// load ends: the value of the first load is not kept meanwhile.
// Model: Kept, rows 6, 15 and 19, `max_capacity(0)`.
#[tokio::test(start_paused = true)]
async fn a_cache_of_capacity_zero_keeps_no_value_while_a_refresh_waits() {
    let source = Source::new();
    let value: Cache<Value> = Cache::builder()
        .source(&source)
        .max_capacity(0)
        .expire_after(LONG)
        .build(|source: Arc<Source>, _| source.load());
    let first = tokio::spawn({
        let value = value.clone();

        async move { value.get().await.map(|value| value.version).ok() }
    });

    source.started(1).await;
    source.version.store(2, SeqCst);

    let refreshed = value.refresh();

    assert_eq!(first.await.unwrap(), Some(1));
    source.started(2).await;
    assert_eq!(
        value.get().await.map(|value| value.version).ok(),
        Some(2),
        "the read waits for the refresh's load: the first value is not kept"
    );
    assert_eq!(source.loads(), 2, "the read joined the refresh's load");
    assert_eq!(refreshed.await.map(|value| value.version).ok(), Some(2));
    assert_eq!(
        value.get().await.map(|value| value.version).ok(),
        Some(2),
        "evicted as the refresh's load ended"
    );
    assert_eq!(source.loads(), 3);
}

// A follower that waits while its key's worker panics at each step: on a runtime without timers, the worker panics as
// it goes to sleep until its warm reload.
// Model: row 10, and the limit of a runtime without timers.
#[test]
fn a_waiting_follower_starts_no_worker_again_after_one_that_panicked() {
    let value: Cache<u64> = Cache::builder()
        .expire_after(Policy::fresh(60 * SECOND).stale(Duration::MAX))
        .build(|(), _| async { Ok::<_, String>(1) });
    let no_timers = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let polls = no_timers.block_on(async {
        value.get().await.unwrap();

        let mut tab = value.changes();

        assert_eq!(tab.next().await.map(Result::ok), Some(Some(1)));

        // The follower in a task of its own, polled only when it is woken.
        let polls = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&polls);
        let follower = tokio::spawn(async move {
            let mut next = pin!(tab.next());

            poll_fn(|cx| {
                counted.fetch_add(1, SeqCst);
                next.as_mut().poll(cx)
            })
            .await
        });

        for _ in 0..50 {
            yield_now().await;
        }

        follower.abort();
        polls.load(SeqCst)
    });

    assert!(
        polls <= 2,
        "the follower polled {polls} times: a worker started again at each"
    );
}

// A follower that waits while its key's worker runs on a runtime that stops.
// Model: rows 10 and 20.
#[test]
fn a_waiting_follower_restarts_the_reloads_once_its_keys_runtime_stops() {
    restarts_once_stopped(drop);
}

// The same, the runtime dropped while its thread unwinds from a panic of its own: no worker panicked.
// Model: rows 10 and 20.
#[test]
fn a_waiting_follower_restarts_the_reloads_once_its_keys_runtime_stops_in_a_panic() {
    restarts_once_stopped(|runtime| {
        /// Drops the runtime as the panic unwinds.
        struct Unwinding(Option<Runtime>);

        impl Drop for Unwinding {
            fn drop(&mut self) {
                drop(self.0.take());
            }
        }

        let unwound = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let _held = Unwinding(Some(runtime));

            panic!("a panic of the thread's own");
        }));

        assert!(unwound.is_err());
    });
}

/// A follower waits on its own runtime while its key's worker sleeps on another, which `stop` drops: the follower
/// gives the key a worker on its runtime, and is told the reload.
fn restarts_once_stopped(stop: impl FnOnce(Runtime)) {
    let loads = Arc::new(AtomicU64::new(0));
    let value: Cache<u64> = Cache::builder()
        .source(&loads)
        .expire_after(Policy::fresh(Duration::from_millis(200)).stale(Duration::MAX))
        .build(|loads: Arc<AtomicU64>, _| async move {
            Ok::<_, String>(loads.fetch_add(1, SeqCst) + 1)
        });
    let first = real_time();
    // The follower's first `next` starts the key's worker on the first runtime.
    let mut tab = first.block_on(async {
        value.get().await.unwrap();

        let mut tab = value.changes();

        assert_eq!(tab.next().await.map(Result::ok), Some(Some(1)));
        tab
    });
    let (waiting, waits) = std::sync::mpsc::channel();
    let follower = std::thread::spawn(move || {
        real_time().block_on(async move {
            let mut next = std::pin::pin!(tab.next());
            let polled = poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx).is_pending())).await;

            assert!(polled, "the follower waits");
            waiting.send(()).unwrap();
            timeout(10 * SECOND, next).await
        })
    });

    waits.recv().unwrap();
    // The worker is dropped with its runtime, while the follower waits on its own.
    stop(first);

    let told = follower.join().unwrap();

    assert_eq!(
        told.ok().flatten().map(Result::ok),
        Some(Some(2)),
        "reloaded on the follower's runtime"
    );
}

/// A runtime of one thread, on real time.
fn real_time() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}

// A runtime that stops while a key is followed.
// Model: rows 10 and 20.
#[test]
fn a_followed_key_whose_runtime_stopped_is_warm_again_at_its_followers_next_call() {
    let source = Source::new();
    let value = cached(Policy::fresh(10 * SECOND).stale(Duration::MAX), &source);
    let mut tab = {
        let first = paused();

        first.block_on(async {
            value.get().await.unwrap();

            let mut tab = value.changes();

            assert_eq!(next(&mut tab).await, "ok(1)");
            tab
        })
        // Its worker sleeps there, and is dropped with it.
    };

    paused().block_on(async {
        source.version.store(2, SeqCst);
        assert_eq!(next(&mut tab).await, "ok(2)", "reloaded on this runtime");
    });
}

// An entry that a follower made, whose load failed, left with no value.
// Model: rows 11 and 17, holds 6.
#[tokio::test(start_paused = true)]
async fn a_follower_that_leaves_a_key_with_no_value_removes_its_entry() {
    let source = Source::new();
    let cache = keyed(LONG, 2, &source);

    cache.get(1).await.unwrap();
    source.fail.store(true, SeqCst);

    let mut tab = cache.changes(9);

    assert_eq!(next(&mut tab).await, "failed");
    drop(tab);
    // The key's worker wakes, has nothing left to do, and removes the entry: a failure alone holds no key.
    yield_now().await;
    source.fail.store(false, SeqCst);
    cache.get(2).await.unwrap();
    cache.get(1).await.unwrap();
    assert_eq!(source.loads(), 3, "key 9 left no entry to evict key 1 for");
}

// A failure that came and went while the follower did not wait. The value is kept for no time, so the failure left
// no value served while it lasted.
// Model: rule F, holds 3.
#[tokio::test(start_paused = true)]
async fn a_failure_that_came_and_went_unseen_tells_nothing() {
    let source = Source::new();
    let value = cached(LONG, &source);

    source.zero.store(true, SeqCst);
    value.get().await.unwrap();

    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    source.fail.store(true, SeqCst);
    assert!(value.refresh().await.is_err());
    source.fail.store(false, SeqCst);
    value.refresh().await.unwrap();
    assert_eq!(
        next(&mut tab).await,
        "nothing",
        "the latest state is the one it has"
    );
}

// A follower made during a load.
// Model: row 9.
#[tokio::test(start_paused = true)]
async fn a_follower_made_during_a_load_starts_from_the_value_kept() {
    let source = Source::new();
    let value = cached(LONG, &source);

    value.get().await.unwrap();
    source.version.store(2, SeqCst);

    let refreshed = value.refresh();

    source.started(2).await;

    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    refreshed.await.unwrap();
    assert_eq!(next(&mut tab).await, "ok(2)");
}

// A follower made before any value.
// Model: Warm, Reload time, rows 9 and 15.
#[tokio::test(start_paused = true)]
async fn a_follower_made_before_any_value_loads_it_and_keeps_it_warm() {
    let source = Source::new();
    let value = cached(Policy::fresh(10 * SECOND).stale(Duration::MAX), &source);
    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)", "loaded with no read");
    source.version.store(2, SeqCst);
    assert_eq!(next(&mut tab).await, "ok(2)", "reloaded at 9 s");
}

// Followed keys past the bound, which counts the keys nobody follows, one of them invalidated, then their cache
// dropped.
// Model: Evictable, rows 9, 12, 13 and 19, holds 7.
#[tokio::test(start_paused = true)]
async fn a_followed_key_stays_past_the_bound_and_through_an_invalidation_until_its_cache_is_dropped()
 {
    let source = Source::new();
    let cache = keyed(LONG, 2, &source);

    cache.get(1).await.unwrap();

    let (mut one, mut two) = (cache.changes(1), cache.changes(2));

    assert_eq!(next(&mut one).await, "ok(1)");
    assert_eq!(next(&mut two).await, "ok(2)", "loaded for its follower");
    cache.get(3).await.unwrap();
    cache.get(4).await.unwrap();
    assert_eq!(source.loads(), 4);
    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();
    cache.get(3).await.unwrap();
    cache.get(4).await.unwrap();
    assert_eq!(
        source.loads(),
        4,
        "keys 1 and 2 stay, and the bound counts keys 3 and 4 alone"
    );
    cache.get(5).await.unwrap();
    cache.get(3).await.unwrap();
    assert_eq!(source.loads(), 6, "key 3 was evicted for key 5");

    cache.invalidate(&2);
    cache.get(2).await.unwrap();
    assert_eq!(source.loads(), 7, "the read joined its reload");

    drop(cache);
    assert_eq!(next(&mut one).await, "end");
    assert_eq!(next(&mut two).await, "end");
}

/// A card of an app: fresh for 30 minutes, stale for ever, warm while followed.
const CARD: Policy = Policy::fresh(Duration::from_secs(1800)).stale(Duration::MAX);
/// An informer: warm, reloaded at each event.
const INFORMER: Policy = Policy::fresh(Duration::from_secs(600))
    .stale(Duration::MAX)
    .warm();

// Study e1 of #180: a card whose first load fails, then the service comes back.
// Model: Wait, Reload time, rows 9 and 17, rule F.
#[tokio::test(start_paused = true)]
async fn a_followed_key_whose_first_load_fails_is_told_the_failure_then_the_value_once_back() {
    let source = Source::new();
    let cards = keyed(CARD, 1000, &source);

    source.fail.store(true, SeqCst);
    assert!(cards.get(1).await.is_err(), "the page's read");

    let mut stream = cards.changes(1);

    assert_eq!(next(&mut stream).await, "failed", "at open");
    source.fail.store(false, SeqCst);
    assert_eq!(next(&mut stream).await, "ok(1)", "retried with no read");
    assert_eq!(source.loads(), 3);
}

// Study e2 of #180: a followed card past the bound of two other reads.
// Model: Evictable, rows 6, 15 and 19, holds 7.
#[tokio::test(start_paused = true)]
async fn a_followed_key_past_the_bound_stays_and_is_told_its_reloads() {
    let source = Source::new();
    let cards: Cache<Value, u32> = Cache::builder()
        .source(&source)
        .max_capacity(2)
        .expire_after(CARD)
        .build(|source: Arc<Source>, _| source.load());

    cards.get(1).await.unwrap();

    let mut stream = cards.changes(1);

    assert_eq!(next(&mut stream).await, "ok(1)");
    cards.get(2).await.unwrap();
    cards.get(3).await.unwrap();
    source.version.store(2, SeqCst);
    drop(cards.refresh(1));
    assert_eq!(next(&mut stream).await, "ok(2)", "not evicted");
    cards.get(1).await.unwrap();
    assert_eq!(source.loads(), 4, "key 1 kept its value");
}

// Study e3 of #180: a warm informer failing at open, whose refreshes fail.
// Model: rows 6, 9, 16 and 17, rule F.
#[tokio::test(start_paused = true)]
async fn a_warm_key_failing_from_the_start_is_told_its_failure_once_then_its_first_success() {
    let source = Source::new();
    let apps = cached(INFORMER, &source);

    source.fail.store(true, SeqCst);
    assert!(apps.get().await.is_err());

    let mut follower = apps.changes();

    assert_eq!(next(&mut follower).await, "failed", "at open");

    for _ in 0..3 {
        assert!(apps.refresh().await.is_err());
    }

    assert_eq!(next(&mut follower).await, "nothing", "one failure per row");
    source.fail.store(false, SeqCst);
    apps.refresh().await.unwrap();
    assert_eq!(next(&mut follower).await, "ok(1)", "the first success");
}

// Study e4 of #180: a key followed and never read.
// Model: row 9.
#[tokio::test(start_paused = true)]
async fn a_key_followed_and_never_read_loads_for_its_follower() {
    let source = Source::new();
    let cards = keyed(CARD, 1000, &source);
    let mut stream = cards.changes(7);

    assert_eq!(next(&mut stream).await, "ok(7)");
    assert_eq!(source.loads(), 1);
}

// A followed key that keeps failing with no value: 2 s, 4 s, 8 s, then `fresh`, after each failed load of a second.
// Model: Wait, Reload time, rows 9 and 17.
#[tokio::test(start_paused = true)]
async fn a_followed_key_failing_with_no_value_is_retried_at_its_doubling_wait_up_to_fresh() {
    let source = Source::new();
    let value = cached(Policy::fresh(10 * SECOND).stale(Duration::MAX), &source);
    let start = Instant::now();

    source.fail.store(true, SeqCst);

    let mut tab = value.changes();
    let mut starts = Vec::new();

    for n in 1..=6 {
        timeout(60 * SECOND, source.started(n))
            .await
            .expect("retried within a minute");
        starts.push(start.elapsed().as_secs());
    }

    assert_eq!(starts, [0, 3, 8, 17, 28, 39]);
    assert_eq!(next(&mut tab).await, "failed");
    source.fail.store(false, SeqCst);
    assert_eq!(next(&mut tab).await, "ok(1)", "told the first success");
}

/// A policy that needs a value: it panics with none.
struct NeedsValue;

impl Expiry<Value> for NeedsValue {
    fn policy(&self, _: &One, value: Option<&Value>) -> Policy {
        assert!(value.is_some(), "the expiry needs a value");
        LONG
    }
}

// An `Expiry` that panics when it is asked with no value: the readers and the followers keep the load's own error, and
// the key waits as with no `expire_after`.
// Model: rows 9 and 17, holds 4, an `Expiry` that panics.
#[tokio::test(start_paused = true)]
async fn an_expiry_that_panics_with_no_value_keeps_the_loads_error_and_the_key_still_retries() {
    let source = Source::new();
    let value: Cache<Value> = Cache::builder()
        .source(&source)
        .expire_after(NeedsValue)
        .build(|source: Arc<Source>, _| source.load());

    source.fail.store(true, SeqCst);
    assert!(
        !value.get().await.unwrap_err().is_panic(),
        "the reader keeps the loader's error"
    );

    let mut tab = value.changes();
    let told = timeout(30 * SECOND, tab.next()).await.unwrap().unwrap();
    let error = told.unwrap_err();

    assert!(!error.is_panic(), "the follower's own load: {error}");
    assert_eq!(error.to_string(), "the source is down");
    source.fail.store(false, SeqCst);

    let asked = Instant::now();

    assert_eq!(next(&mut tab).await, "ok(1)");
    assert_eq!(
        asked.elapsed(),
        3 * SECOND,
        "2 s after the failure, as with no `expire_after`, then its load"
    );
}

// A followed key failing with no value, invalidated between two retries: its backoff holds. Its retries start at 0,
// 3 and 8 s, the last failing at 9 s, so the next one is at 17 s.
// Model: Wait, rows 12 and 17.
#[tokio::test(start_paused = true)]
async fn an_invalidated_followed_key_that_is_failing_keeps_its_backoff() {
    let source = Source::new();
    let value = cached(Policy::fresh(10 * SECOND).stale(Duration::MAX), &source);
    let start = Instant::now();

    source.fail.store(true, SeqCst);

    let _tab = value.changes();

    timeout(60 * SECOND, source.started(3))
        .await
        .expect("retried within a minute");
    sleep(2 * SECOND).await;
    value.invalidate();
    timeout(60 * SECOND, source.started(4))
        .await
        .expect("retried within a minute");
    assert_eq!(start.elapsed(), 17 * SECOND, "not at once, at 10 s");
}

// A cache of capacity zero: a key's last follower goes while a refresh's load runs and another refresh waits. The
// value kept for the follower goes with it: a read during the next load waits for it.
// Model: Kept, rows 6, 11 and 15, `max_capacity(0)`.
#[tokio::test(start_paused = true)]
async fn a_cache_of_capacity_zero_keeps_no_value_once_its_last_follower_goes_during_a_refresh() {
    let source = Source::new();
    let value: Cache<Value> = Cache::builder()
        .source(&source)
        .max_capacity(0)
        .expire_after(LONG)
        .build(|source: Arc<Source>, _| source.load());
    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    source.version.store(2, SeqCst);

    let refreshed = value.refresh();

    source.started(2).await;
    source.version.store(3, SeqCst);

    let again = value.refresh();

    drop(tab);
    assert_eq!(refreshed.await.map(|value| value.version).ok(), Some(2));
    source.started(3).await;
    assert_eq!(
        value.get().await.map(|value| value.version).ok(),
        Some(3),
        "the read joined the next load: neither value 1 nor 2 is kept"
    );
    assert_eq!(again.await.map(|value| value.version).ok(), Some(3));
    assert_eq!(source.loads(), 3);
}

// A follower dropped while its thread unwinds evicts nothing: the `Drop` of another key's value does not run there.
// The next new key evicts.
// Model: row 11, holds 7.
#[tokio::test(start_paused = true)]
async fn a_follower_dropped_while_its_thread_unwinds_evicts_nothing() {
    let source = Source::new();
    let cache = keyed(LONG, 1, &source);

    cache.get(2).await.unwrap();

    let mut tab = cache.changes(1);

    assert_eq!(next(&mut tab).await, "ok(1)");

    let unwound = std::panic::catch_unwind(AssertUnwindSafe(move || {
        let _tab = tab;

        panic!("the follower's thread unwinds");
    }));

    assert!(unwound.is_err());
    cache.get(2).await.unwrap();
    assert_eq!(source.loads(), 2, "key 2 stayed");
    cache.get(3).await.unwrap();
    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();
    assert_eq!(
        source.loads(),
        5,
        "key 3 evicted keys 1 and 2, then each evicted the other"
    );
}

// A followed key with no value and no `expire_after`, whose source is down for more than half an hour: its wait
// doubles from 2 s and stops growing at 10 minutes. Each load takes a second. Back, the source is told within 10
// minutes.
// Model: Wait, rows 9 and 17, no `expire_after`.
#[tokio::test(start_paused = true)]
async fn the_wait_of_a_followed_key_stops_growing_at_ten_minutes_with_no_expire_after() {
    let source = Source::new();
    let value: Cache<Value> = Cache::builder()
        .source(&source)
        .build(|source: Arc<Source>, _| source.load());
    let start = Instant::now();

    source.fail.store(true, SeqCst);

    let mut tab = value.changes();
    let mut starts = Vec::new();

    for n in 1..=12 {
        timeout(20 * 60 * SECOND, source.started(n))
            .await
            .expect("retried within 20 minutes");
        starts.push(start.elapsed().as_secs());
    }

    assert_eq!(
        starts,
        [0, 3, 8, 17, 34, 67, 132, 261, 518, 1031, 1632, 2233],
        "waits of 2 s to 512 s, then 600 s"
    );
    assert_eq!(next(&mut tab).await, "failed");
    sleep(2 * SECOND).await;
    source.fail.store(false, SeqCst);

    let back = Instant::now();
    let told = timeout(20 * 60 * SECOND, tab.next()).await;

    assert!(matches!(told, Ok(Some(Ok(_)))), "told the first success");
    assert!(back.elapsed() <= 600 * SECOND, "{:?}", back.elapsed());
}

// A warm key that nobody follows fails its warm reloads. During its second one, a refresh is asked, the key is
// invalidated, then followed: the orphan fails at 14 s and doubles the key's wait from the 2 s it had, to 4 s, then the
// refresh's load fails at 15 s, and doubles it to 8 s.
// Model: Wait, rows 6, 12, 17 and 18.
#[tokio::test(start_paused = true)]
async fn the_wait_of_a_key_carries_on_across_an_invalidation_whatever_follows_it() {
    let source = Source::new();
    let value = cached(
        Policy::fresh(10 * SECOND).stale(Duration::MAX).warm(),
        &source,
    );
    let start = Instant::now();

    value.get().await.unwrap();
    source.fail.store(true, SeqCst);
    // The warm reloads start at 10 s and fail at 11 s, then at 13 s.
    timeout(60 * SECOND, source.started(3))
        .await
        .expect("reloaded within a minute");
    drop(value.refresh());
    value.invalidate();

    let mut tab = value.changes();

    // The orphan ends at 14 s, then the refresh's load runs, and fails at 15 s.
    timeout(60 * SECOND, source.started(5))
        .await
        .expect("retried within a minute");
    assert_eq!(start.elapsed(), 23 * SECOND, "8 s after 15 s, not 2 s");
    assert_eq!(next(&mut tab).await, "failed");
}

/// A source that answers at once, and keeps when each of its loads started.
#[derive(Default)]
struct AtOnce {
    starts: std::sync::Mutex<Vec<Instant>>,
}

// A followed key invalidated every 10 ms for half a second: each reload starts 100 ms or more after the last load
// ended, as the key keeps when it ended.
// Model: Reload time, rows 9 and 12.
#[tokio::test(start_paused = true)]
async fn a_followed_key_invalidated_every_ten_milliseconds_reloads_at_most_ten_times_a_second() {
    let source = Arc::new(AtOnce::default());
    let value: Cache<u32> =
        Cache::builder()
            .source(&source)
            .build(|source: Arc<AtOnce>, _| async move {
                source.starts.lock().unwrap().push(Instant::now());
                Ok::<_, Down>(1)
            });
    let mut tab = value.changes();

    assert!(matches!(
        timeout(30 * SECOND, tab.next()).await,
        Ok(Some(Ok(1)))
    ));

    for _ in 0..50 {
        value.invalidate();
        yield_now().await;
        sleep(Duration::from_millis(10)).await;
    }

    let starts = source.starts.lock().unwrap().clone();
    let gaps: Vec<Duration> = starts.windows(2).map(|pair| pair[1] - pair[0]).collect();

    assert!(starts.len() >= 5, "it still reloads: {gaps:?}");
    assert!(
        gaps.iter().all(|&gap| gap >= Duration::from_millis(100)),
        "{gaps:?}"
    );
}

/// Invalidates the cache every 10 ms until `until`, so that each load it starts, of 50 ms, becomes an orphan.
async fn invalidated_until(value: &Cache<u32>, until: Instant) {
    while Instant::now() < until {
        value.invalidate();
        yield_now().await;
        sleep(Duration::from_millis(10)).await;
    }
}

/// The gaps between the starts of the loads of `source`.
fn gaps(source: &AtOnce) -> Vec<Duration> {
    let starts = source.starts.lock().unwrap();

    starts.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

// A followed key invalidated every 10 ms with a load of 50 ms: each load is an orphan, whose end is the key's last
// load, and the next starts 100 ms or more after it, not back to back.
// Model: Reload time, rows 12 and 18.
#[tokio::test(start_paused = true)]
async fn a_followed_key_invalidated_during_each_load_waits_the_floor_after_its_orphan() {
    let source = Arc::new(AtOnce::default());
    let value: Cache<u32> =
        Cache::builder()
            .source(&source)
            .build(|source: Arc<AtOnce>, _| async move {
                source.starts.lock().unwrap().push(Instant::now());
                sleep(Duration::from_millis(50)).await;
                Ok::<_, Down>(1)
            });
    let mut tab = value.changes();

    assert!(matches!(
        timeout(30 * SECOND, tab.next()).await,
        Ok(Some(Ok(1)))
    ));

    invalidated_until(&value, Instant::now() + SECOND).await;

    let gaps = gaps(&source);

    assert!(gaps.len() >= 5, "it still reloads: {gaps:?}");
    assert!(
        gaps.iter().all(|&gap| gap >= Duration::from_millis(150)),
        "50 ms of load, then 100 ms: {gaps:?}"
    );
}

// A followed key that keeps failing, invalidated every 10 ms with a load of 50 ms: each failure of an orphan is the
// key's, and the wait doubles as without the invalidations.
// Model: Wait, rows 12, 17 and 18.
#[tokio::test(start_paused = true)]
async fn the_failures_of_the_orphans_of_a_followed_key_double_its_wait() {
    let source = Arc::new(AtOnce::default());
    let value: Cache<u32> =
        Cache::builder()
            .source(&source)
            .build(|source: Arc<AtOnce>, _| async move {
                source.starts.lock().unwrap().push(Instant::now());
                sleep(Duration::from_millis(50)).await;
                Err::<u32, _>(Down { garbled: false })
            });
    let mut tab = value.changes();

    assert!(matches!(
        timeout(30 * SECOND, tab.next()).await,
        Ok(Some(Err(_)))
    ));

    invalidated_until(&value, Instant::now() + 20 * SECOND).await;

    let gaps = gaps(&source);
    let millis: Vec<u128> = gaps.iter().map(Duration::as_millis).collect();

    // 2 s, 4 s, then 8 s of wait, each after a load of 50 ms.
    assert_eq!(millis, [2050, 4050, 8050], "{gaps:?}");
}

// A followed value kept for no time is never reloaded ahead, but its failed reload is retried at the end of its
// wait, as any followed key that is failing.
// Model: Warm, Reload time, row 16.
#[tokio::test(start_paused = true)]
async fn a_followed_value_kept_for_no_time_is_retried_after_a_failure() {
    let source = Source::new();
    let value = cached(LONG, &source);

    source.zero.store(true, SeqCst);

    let mut tab = value.changes();

    assert_eq!(next(&mut tab).await, "ok(1)");
    assert_eq!(next(&mut tab).await, "nothing");
    assert_eq!(source.loads(), 1, "no time to reload ahead in");

    source.fail.store(true, SeqCst);
    assert!(value.refresh().await.is_err());
    assert_eq!(next(&mut tab).await, "failed");

    let failed = Instant::now();

    source.fail.store(false, SeqCst);
    source.version.store(2, SeqCst);
    assert_eq!(next(&mut tab).await, "ok(2)");
    assert_eq!(
        failed.elapsed(),
        3 * SECOND,
        "2 s of wait, then 1 s of load"
    );
}

/// A policy of no value that retries after 7 s, told apart from the 2 s of the default.
struct SlowCold;

impl Expiry<Value> for SlowCold {
    fn policy(&self, _: &One, value: Option<&Value>) -> Policy {
        match value {
            Some(_) => LONG,
            None => Policy::fresh(600 * SECOND).retry(7 * SECOND),
        }
    }
}

// A follower that comes while the first load of a key fails: the key waits as the policy of no value says.
// Model: Wait, rows 9 and 17.
#[tokio::test(start_paused = true)]
async fn a_follower_that_comes_during_a_failing_load_waits_as_the_policy_of_no_value_says() {
    let source = Source::new();
    let value: Cache<Value> = Cache::builder()
        .source(&source)
        .expire_after(SlowCold)
        .build(|source: Arc<Source>, _| source.load());
    let start = Instant::now();

    source.fail.store(true, SeqCst);

    let read = tokio::spawn({
        let value = value.clone();

        async move { value.get().await.is_err() }
    });

    source.started(1).await;

    let mut tab = value.changes();

    assert!(read.await.unwrap());
    timeout(60 * SECOND, source.started(2))
        .await
        .expect("retried within a minute");
    assert_eq!(
        start.elapsed(),
        8 * SECOND,
        "the load fails at 1 s, then 7 s"
    );
    assert_eq!(next(&mut tab).await, "failed");
}

// Each follower compares each value it is told with the one it gave last: 3 values that differ and 3 that do not.
// Model: rule F.
#[tokio::test(start_paused = true)]
async fn each_follower_compares_each_new_value_once() {
    let source = Source::new();
    let value = cached(LONG, &source);

    value.get().await.unwrap();

    let mut tabs = [value.changes(), value.changes(), value.changes()];

    for tab in &mut tabs {
        assert_eq!(next(tab).await, "ok(1)");
    }

    COMPARED.set(0);
    for (version, differs) in [
        (2, true),
        (2, false),
        (3, true),
        (3, false),
        (4, true),
        (4, false),
    ] {
        source.version.store(version, SeqCst);
        value.refresh().await.unwrap();

        // One poll of each follower: it compares the value with the one it gave last, and tells it or waits.
        for tab in &mut tabs {
            let polled = poll_fn(|cx| Poll::Ready(pin!(tab.next()).poll(cx))).await;
            let told = match polled {
                Poll::Ready(Some(Ok(told))) => Some(told.version),
                Poll::Pending => None,
                other => panic!("{other:?}"),
            };

            assert_eq!(told, differs.then_some(version), "version {version}");
        }
    }

    assert_eq!(COMPARED.get(), 6 * 3, "6 loads, 3 followers");
}

// Followers come and go on several threads while the key loads.
// Model: rows 9 and 11, holds 5 and 6.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn followers_that_come_and_go_while_the_key_loads_leave_it_consistent() {
    let version = Arc::new(AtomicU64::new(0));
    let value: Cache<u64> = Cache::builder()
        .source(&version)
        .expire_after(Policy::fresh(Duration::from_secs(600)))
        .build(|version: Arc<AtomicU64>, _| async move {
            tokio::task::yield_now().await;
            Ok::<_, String>(version.load(SeqCst))
        });

    value.get().await.unwrap();

    let tasks: Vec<_> = (0..8)
        .map(|task| {
            let (value, version) = (value.clone(), Arc::clone(&version));

            tokio::spawn(async move {
                for _ in 0..200 {
                    if task % 2 == 0 {
                        version.fetch_add(1, SeqCst);
                        value.refresh().await.unwrap();
                    } else {
                        let mut changes = value.changes();
                        let first = changes.next().await.unwrap().unwrap();

                        assert!(first <= version.load(SeqCst));
                    }
                }
            })
        })
        .collect();

    for task in tasks {
        task.await.unwrap();
    }

    let kept = value.get().await.unwrap();
    let mut changes = value.changes();

    assert_eq!(changes.next().await.unwrap().unwrap(), kept);
    drop(changes);

    let metrics = tokio::runtime::Handle::current().metrics();
    let settled = timeout(10 * SECOND, async {
        while metrics.num_alive_tasks() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await;

    assert!(settled.is_ok(), "{} tasks", metrics.num_alive_tasks());
}
