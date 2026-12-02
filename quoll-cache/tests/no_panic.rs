//! Values a caller gives that once panicked: each has a meaning. A worker's panic is caught by tokio and would pass
//! unseen, so a panic hook keeps each one with the name of its thread. Each test drives a runtime of one thread, on its
//! own thread, and reads the panics of that thread alone.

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
    fn policy(&self, _: &One, _: &u32) -> Policy {
        Policy::fresh(Duration::from_secs(self.0)).warm()
    }
}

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
    fn policy(&self, _: &One, _: &u32) -> Policy {
        Policy::fresh(self.0).warm()
    }
}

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
