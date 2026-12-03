//! Values a caller gives that once panicked, or reloaded in a loop: each has a meaning. A worker's panic is caught by
//! tokio and would pass unseen, so a panic hook keeps each one with the name of its thread. Each test drives a runtime
//! of one thread, on its own thread, and reads the panics of that thread alone.

use std::panic;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use quoll_cache::{Cache, Expiry, One, Policy};
use tokio::runtime::{Builder, Runtime};
use tokio::time::{Instant, advance, sleep};

const SECOND: Duration = Duration::from_secs(1);

const YEAR: Duration = Duration::from_secs(365 * 24 * 3600);

/// Each panic seen in the process, with the name of its thread.
static PANICS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The panics of this thread since its test began, once the hook is set.
fn panics_here() -> Vec<String> {
    let here = std::thread::current().name().unwrap_or_default().to_owned();

    PANICS
        .lock()
        .unwrap()
        .iter()
        .filter(|(thread, _)| *thread == here)
        .map(|(_, message)| message.clone())
        .collect()
}

/// A runtime of one thread, on paused time, with the hook set.
fn paused() -> Runtime {
    static HOOK: Once = Once::new();

    HOOK.call_once(|| {
        let default = panic::take_hook();

        panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current().name().unwrap_or_default().to_owned();
            let payload = info.payload();
            let message = payload
                .downcast_ref::<&str>()
                .map(|message| (*message).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_default();

            PANICS.lock().unwrap().push((thread, message));
            default(info);
        }));
    });

    Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

/// Lets the tasks spawned so far run.
async fn settle() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

/// The furthest wait from now that tokio's clock can hold, to the nanosecond.
fn furthest() -> Duration {
    let now = Instant::now();
    let (mut low, mut high) = (Duration::ZERO, Duration::MAX);

    while high - low > Duration::from_nanos(1) {
        let middle = low + (high - low) / 2;

        if now.checked_add(middle).is_some() {
            low = middle;
        } else {
            high = middle;
        }
    }

    low
}

/// A cache of one value whose loads count themselves, each taking a second and giving its rank.
fn counting(policy: impl Expiry<u32> + Send + Sync + 'static) -> (Arc<AtomicU32>, Cache<u32>) {
    let loads = Arc::new(AtomicU32::new(0));
    let cache = Cache::builder().source(&loads).expire_after(policy).build(
        |loads: Arc<AtomicU32>, _| async move {
            sleep(SECOND).await;
            Ok::<_, String>(loads.fetch_add(1, SeqCst) + 1)
        },
    );

    (loads, cache)
}

// Model: row 19, `max_capacity(0)`.
#[test]
fn a_cache_of_no_key_keeps_nothing_and_shares_the_load_in_flight() {
    let loads = Arc::new(AtomicU32::new(0));
    let keys: Cache<u32, u32> = Cache::builder()
        .source(&loads)
        .max_capacity(std::hint::black_box(0))
        .build(|loads: Arc<AtomicU32>, key: u32| async move {
            sleep(SECOND).await;
            loads.fetch_add(1, SeqCst);
            Ok::<_, String>(key)
        });

    paused().block_on(async {
        let (first, second) = tokio::join!(keys.get(1), keys.get(1));

        assert_eq!((first.ok(), second.ok()), (Some(1), Some(1)));
        assert_eq!(loads.load(SeqCst), 1, "the readers share one load");
        assert_eq!(keys.get(1).await.ok(), Some(1));
        assert_eq!(loads.load(SeqCst), 2, "and nothing is kept");
    });
    assert_eq!(panics_here(), [] as [String; 0]);
}

// Model: Warm.
#[test]
fn warm_on_a_fresh_of_zero_read_from_config_is_not_warm() {
    let seconds = std::hint::black_box(0);

    assert_eq!(
        Policy::fresh(Duration::from_secs(seconds)).warm(),
        Policy::fresh(Duration::ZERO)
    );
    assert_eq!(
        Policy::fresh(Duration::ZERO).stale(SECOND).warm(),
        Policy::fresh(Duration::ZERO).stale(SECOND)
    );
    assert_ne!(Policy::fresh(SECOND).warm(), Policy::fresh(SECOND));
}

/// An expiry that gives each value the `fresh` of the app's config, warm.
struct FromConfig(u64);

impl Expiry<u32> for FromConfig {
    fn policy(&self, _: &One, _: Option<&u32>) -> Policy {
        Policy::fresh(Duration::from_secs(self.0)).warm()
    }
}

// Model: Warm, row 4.
#[test]
fn an_expiry_that_gives_a_warm_fresh_of_zero_loads_at_each_read() {
    let (loads, value) = counting(FromConfig(0));

    paused().block_on(async {
        assert_eq!(value.get().await.ok(), Some(1));
        assert_eq!(value.get().await.ok(), Some(2));
        settle().await;
    });
    assert_eq!(loads.load(SeqCst), 2, "no warm reload");
    assert_eq!(panics_here(), [] as [String; 0]);
}

// Model: Never, row 8.
#[test]
fn a_window_that_ends_at_the_end_of_the_clock_never_loads() {
    let (loads, value) = counting(Policy::fresh(Duration::MAX));

    paused().block_on(async {
        // tokio adds a millisecond to each deadline, past the end of the clock here.
        value.refresh_after(furthest() - Duration::from_micros(500));
        settle().await;
    });
    assert_eq!(loads.load(SeqCst), 0);
    assert_eq!(panics_here(), [] as [String; 0]);
}

/// An expiry that gives each value the warm `fresh` it holds.
struct Warm(Duration);

impl Expiry<u32> for Warm {
    fn policy(&self, _: &One, _: Option<&u32>) -> Policy {
        Policy::fresh(self.0).warm()
    }
}

// Model: Never, Reload time.
#[test]
fn a_warm_reload_due_at_the_end_of_the_clock_never_starts() {
    let runtime = paused();
    // The load takes a second: its reload is due 9/10 of `fresh` after now and that second.
    let target = runtime.block_on(async { furthest() }) - SECOND - Duration::from_micros(500);
    let mut fresh = target + target / 9;

    while fresh - fresh / 10 > target {
        fresh -= Duration::from_nanos(1);
    }

    let (loads, value) = counting(Warm(fresh));

    runtime.block_on(async {
        assert_eq!(value.get().await.ok(), Some(1));
        settle().await;
    });
    assert_eq!(loads.load(SeqCst), 1);
    assert_eq!(panics_here(), [] as [String; 0]);
}

/// Moves tokio's clock by `years`, a year at a time: its timer takes a far deadline in steps.
async fn pass(years: u32) {
    for _ in 0..years {
        advance(YEAR).await;
        settle().await;
    }
}

// Model: Never, rows 7 and 8.
#[test]
fn a_window_of_a_hundred_years_never_ends_and_one_of_ninety_nine_does() {
    let (loads, value) = counting(Policy::fresh(Duration::MAX));

    paused().block_on(async {
        value.refresh_after(100 * YEAR);
        pass(101).await;
        assert_eq!(loads.load(SeqCst), 0, "never");

        value.refresh_after(99 * YEAR);
        pass(100).await;
        assert_eq!(loads.load(SeqCst), 1, "at its end");
    });
    assert_eq!(panics_here(), [] as [String; 0]);
}

/// The `fresh` whose warm wait, `fresh - fresh / 10`, is the longest under a century, and the next one, whose wait is a
/// century.
fn around_a_century() -> (Duration, Duration) {
    let century = 100 * YEAR;
    let nanos = |duration: Duration| u64::try_from(duration.as_nanos()).unwrap();
    let wait = |nanos: u64| {
        let fresh = Duration::from_nanos(nanos);

        fresh - fresh / 10
    };
    // The wait of `low` is under a century, and the wait of `high` is not.
    let (mut low, mut high) = (nanos(century), nanos(2 * century));

    while high - low > 1 {
        let middle = low + (high - low) / 2;

        if wait(middle) < century {
            low = middle;
        } else {
            high = middle;
        }
    }

    (Duration::from_nanos(low), Duration::from_nanos(high))
}

// Model: Never, Reload time.
#[test]
fn a_warm_reload_that_waits_just_under_a_century_starts_and_one_that_waits_a_century_never_does() {
    let (under, at) = around_a_century();

    for (fresh, loaded) in [(under, 2), (at, 1)] {
        let (loads, value) = counting(Warm(fresh));

        paused().block_on(async {
            assert_eq!(value.get().await.ok(), Some(1));
            pass(101).await;
        });
        assert_eq!(loads.load(SeqCst), loaded, "fresh {fresh:?}");
    }
    assert_eq!(panics_here(), [] as [String; 0]);
}

/// What `run` gives, from a thread of its own, or `None` when it has not come back in 10 s: a worker that loads in a
/// loop never lets a runtime of one thread run anything else.
fn alone<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (sent, got) = std::sync::mpsc::channel();

    std::thread::spawn(move || {
        let _ = sent.send(run());
    });

    got.recv_timeout(10 * SECOND).ok()
}

/// A cache of one value whose loads count themselves and are ready at once: the first gives a value, and each one
/// after it gives one too, or fails when `fails` is set.
fn ready(policy: Policy, fails: bool) -> (Arc<AtomicU32>, Cache<u32>) {
    let loads = Arc::new(AtomicU32::new(0));
    let cache = Cache::builder().source(&loads).expire_after(policy).build(
        move |loads: Arc<AtomicU32>, _| async move {
            match loads.fetch_add(1, SeqCst) {
                0 => Ok(1),
                _ if fails => Err("the source is down".to_owned()),
                loaded => Ok(loaded + 1),
            }
        },
    );

    (loads, cache)
}

// Model: Reload time.
#[test]
fn a_warm_reload_of_a_tiny_fresh_comes_ten_times_a_second_after_a_success_and_after_a_failure() {
    let tiny = Policy::fresh(Duration::from_nanos(1)).warm();

    for (policy, fails) in [(tiny, false), (tiny.retry(Duration::ZERO), true)] {
        let loaded = alone(move || {
            let (loads, value) = ready(policy, fails);

            paused().block_on(async {
                value.get().await.unwrap();
                // Warm reloads at 0.1, 0.2... 0.9 s.
                sleep(Duration::from_millis(950)).await;
            });
            loads.load(SeqCst)
        });

        assert_eq!(loaded, Some(10), "fails: {fails}");
    }
}

// Model: Reload time.
#[test]
fn a_warm_reload_of_a_tiny_fresh_leaves_a_runtime_of_one_thread_running() {
    let fired = alone(|| {
        let (loads, value) = ready(Policy::fresh(Duration::from_nanos(1)).warm(), false);

        // On paused time, the sleep fires only once every other task waits: the warm worker, for its floor.
        paused().block_on(async {
            value.get().await.unwrap();
            sleep(Duration::from_millis(50)).await;
        });
        loads.load(SeqCst)
    });

    assert_eq!(
        fired,
        Some(1),
        "the sleep fired before the first warm reload"
    );
}

// Model: Reload time.
#[test]
fn a_warm_reload_of_a_fresh_of_a_second_still_comes_at_nine_tenths() {
    let (loads, value) = ready(Policy::fresh(SECOND).warm(), false);

    paused().block_on(async {
        value.get().await.unwrap();
        sleep(Duration::from_millis(899)).await;
        assert_eq!(loads.load(SeqCst), 1);

        sleep(Duration::from_millis(2)).await;
        assert_eq!(loads.load(SeqCst), 2, "at 900 ms");
    });
}

// Model: row 19, holds 2.
#[test]
fn a_cache_of_no_key_answers_a_burst_of_new_keys_that_all_load() {
    let loads = Arc::new(AtomicU32::new(0));
    let keys: Cache<u32, u32> = Cache::builder().source(&loads).max_capacity(0).build(
        |loads: Arc<AtomicU32>, key: u32| async move {
            sleep(SECOND).await;
            loads.fetch_add(1, SeqCst);
            Ok::<_, String>(key)
        },
    );

    paused().block_on(async {
        let reads = (0..2000).map(|key| keys.get(key));
        let read = futures_util::future::join_all(reads).await;

        assert!(
            read.into_iter()
                .zip(0..)
                .all(|(read, key)| read.ok() == Some(key))
        );
        assert_eq!(loads.load(SeqCst), 2000);
        assert_eq!(keys.get(0).await.ok(), Some(0));
        assert_eq!(loads.load(SeqCst), 2001, "none kept");
    });
}
