//! A cache across runtimes and threads: a runtime that stops, a call from a thread with no runtime, and loads under
//! evictions on many threads. Each test makes its own runtimes.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use quoll_cache::{Cache, Policy};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

const SECOND: Duration = Duration::from_secs(1);

const MILLISECOND: Duration = Duration::from_millis(1);

/// A runtime of one thread, on paused time.
fn paused() -> Runtime {
    Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

/// A runtime of `threads` threads, on real time.
fn threads(threads: usize) -> Runtime {
    Builder::new_multi_thread()
        .worker_threads(threads)
        .enable_time()
        .build()
        .unwrap()
}

/// The loads of a test's cache: how many started, and how many ended.
#[derive(Default)]
struct Loads {
    started: watch::Sender<u32>,
    ended: watch::Sender<u32>,
}

impl Loads {
    fn ended(&self) -> u32 {
        *self.ended.borrow()
    }

    /// Waits until `n` loads have started.
    async fn started(&self, n: u32) {
        let mut started = self.started.subscribe();

        started.wait_for(|count| *count >= n).await.unwrap();
    }

    /// Waits until `n` loads have ended.
    async fn have_ended(&self, n: u32) {
        let mut ended = self.ended.subscribe();

        ended.wait_for(|count| *count >= n).await.unwrap();
    }
}

/// One value, which each load gives as the number of loads ended so far, itself included, after `delay`.
fn counting(policy: Policy, delay: Duration) -> (Arc<Loads>, Cache<u32>) {
    let loads = Arc::new(Loads::default());
    let cache = Cache::builder().source(&loads).expire_after(policy).build(
        move |loads: Arc<Loads>, _| async move {
            loads.started.send_modify(|count| *count += 1);
            sleep(delay).await;
            loads.ended.send_modify(|count| *count += 1);
            Ok::<_, String>(loads.ended())
        },
    );

    (loads, cache)
}

#[test]
fn a_window_dropped_with_its_runtime_loads_at_the_next_call() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);

    paused().block_on(async {
        value.get().await.unwrap();
        value.refresh_after(10 * SECOND);
    });
    paused().block_on(async {
        // Joins the window kept from the runtime that stopped, which loads at its end.
        value.refresh_after(SECOND);
        sleep(20 * SECOND).await;
    });
    assert_eq!(loads.ended(), 2);
}

#[test]
fn a_warm_value_dropped_with_its_runtime_is_warm_again_from_its_next_call() {
    let (loads, value) = counting(Policy::fresh(10 * SECOND).warm(), Duration::ZERO);

    paused().block_on(async {
        value.get().await.unwrap();
    });
    paused().block_on(async {
        sleep(11 * SECOND).await;
        // Expired: the read loads, then the value reloads 10 s after each load.
        value.get().await.unwrap();
        sleep(25 * SECOND).await;
    });
    assert_eq!(loads.ended(), 4);
}

#[test]
fn a_refresh_from_a_runtime_that_stops_leaves_the_warm_reloads_running() {
    let (loads, value) = counting(Policy::fresh(200 * MILLISECOND).warm(), 100 * MILLISECOND);
    let warm = threads(1);

    warm.block_on(async {
        value.get().await.unwrap();
    });

    let other = Builder::new_current_thread().enable_time().build().unwrap();

    // Asked while the warm reload sleeps: the key's worker, on the first runtime, loads it.
    assert_eq!(
        other.block_on(async { value.refresh().await }).ok(),
        Some(2)
    );
    drop(other);

    // A load every 300 ms, on the first runtime.
    let reloaded = warm.block_on(async { timeout(10 * SECOND, loads.have_ended(4)).await });

    assert!(reloaded.is_ok(), "warm still");
}

#[test]
fn an_invalidation_from_a_thread_with_no_runtime_keeps_the_queued_refresh() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), SECOND);
    let runtime = paused();
    let queued = runtime.block_on(async {
        drop(value.refresh());
        loads.started(1).await;

        let queued = value.refresh();
        let off = value.clone();

        std::thread::spawn(move || off.invalidate()).join().unwrap();
        queued.await
    });

    assert_eq!(queued.ok(), Some(2));
    assert_eq!(runtime.block_on(value.get()).ok(), Some(2), "and kept");
    assert_eq!(loads.ended(), 2);
}

#[test]
fn a_refresh_from_a_thread_with_no_runtime_runs_on_the_runtime_seen_last() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);
    let runtime = threads(1);

    runtime.block_on(value.get()).unwrap();

    let off = value.clone();
    let refreshed = std::thread::spawn(move || off.refresh()).join().unwrap();

    assert_eq!(runtime.block_on(async { refreshed.await }).ok(), Some(2));
    assert_eq!(loads.ended(), 2);
}

#[test]
fn with_no_runtime_ever_a_refresh_waits_for_the_next_call() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);

    let refreshed = value.refresh();

    value.refresh_after(SECOND);
    assert_eq!(loads.ended(), 0, "nothing ran it");

    paused().block_on(async {
        assert_eq!(value.get().await.ok(), Some(1), "the read starts it");
        assert_eq!(refreshed.await.ok(), Some(1));
    });
    value.invalidate();
}

#[test]
#[should_panic(expected = "quoll-cache: get must be called within a Tokio runtime")]
fn a_read_that_must_load_with_no_runtime_ever_panics() {
    let (_, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);
    let mut read = std::pin::pin!(value.get());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());

    let _ = read.as_mut().poll(&mut cx);
}

#[test]
fn a_refresh_from_a_thread_with_no_runtime_once_the_last_one_stopped_waits_for_the_next_call() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);

    // The read's worker ends with its load, before its runtime stops.
    paused().block_on(value.get()).unwrap();

    let off = value.clone();
    let refreshed = std::thread::spawn(move || off.refresh()).join().unwrap();

    paused().block_on(async {
        assert_eq!(
            value.get().await.ok(),
            Some(1),
            "fresh: the read starts the refresh"
        );

        let refreshed = timeout(SECOND, refreshed).await.expect("it loads");

        assert_eq!(refreshed.ok(), Some(2));
    });
    assert_eq!(loads.ended(), 2);
}

#[test]
#[should_panic(expected = "quoll-cache: get must be called within a Tokio runtime")]
fn a_read_that_must_load_from_a_thread_with_no_runtime_once_the_last_one_stopped_panics() {
    // Nothing is kept: each read loads.
    let (_, value) = counting(Policy::fresh(Duration::ZERO), Duration::ZERO);

    paused().block_on(value.get()).unwrap();

    let mut read = std::pin::pin!(value.get());
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());

    let _ = read.as_mut().poll(&mut cx);
}

#[test]
fn refreshes_that_wait_for_a_runtime_keep_the_cache_to_its_bound() {
    let keys: Cache<u32, u32> = Cache::builder()
        .max_capacity(100)
        .build(|(), key: u32| async move { Ok::<_, String>(key) });
    let refreshes: Vec<_> = (0..1000).map(|key| keys.refresh(key)).collect();

    paused().block_on(async {
        let mut evicted = 0;

        for refresh in refreshes {
            // A key kept still waits for its next call.
            if let Ok(ended) = timeout(SECOND, refresh).await {
                assert!(ended.is_err_and(|error| !error.is_panic()));
                evicted += 1;
            }
        }

        assert_eq!(evicted, 900);
    });
}

#[test]
fn a_runtime_that_stops_ends_its_loads_and_leaves_the_value_kept() {
    let (loads, value) = counting(Policy::fresh(SECOND).stale(Duration::MAX), 60 * SECOND);
    let queued = paused().block_on(async {
        timeout(120 * SECOND, value.get()).await.unwrap().unwrap();
        sleep(2 * SECOND).await;
        drop(value.refresh());
        sleep(SECOND).await;
        value.refresh()
    });

    paused().block_on(async {
        let queued = timeout(SECOND, queued).await.expect("it does not hang");

        assert!(
            queued.is_err_and(|error| !error.is_panic()),
            "dropped, not a panic"
        );
        assert_eq!(value.get().await.ok(), Some(1), "kept, and stale");
    });
    assert_eq!(loads.ended(), 1, "the loads that stopped gave nothing");
}

#[test]
fn no_two_loads_of_one_key_run_at_once_under_evictions() {
    let running: Arc<[AtomicUsize; 2]> = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let most = Arc::new(AtomicUsize::new(0));
    let keys: Cache<u32, usize> = Cache::builder()
        .source(&(Arc::clone(&running), Arc::clone(&most)))
        .expire_after(Policy::fresh(Duration::ZERO))
        .max_capacity(1)
        .build(
            |(running, most): (Arc<[AtomicUsize; 2]>, Arc<AtomicUsize>), key: usize| async move {
                let now = running[key].fetch_add(1, Ordering::SeqCst) + 1;

                most.fetch_max(now, Ordering::SeqCst);
                tokio::task::yield_now().await;
                running[key].fetch_sub(1, Ordering::SeqCst);
                Ok::<_, String>(0)
            },
        );

    threads(8).block_on(async {
        let readers: Vec<_> = (0..8)
            .map(|reader| {
                let keys = keys.clone();

                tokio::spawn(async move {
                    for i in 0..20_000 {
                        keys.get((i + reader) % 2).await.unwrap();
                    }
                })
            })
            .collect();

        for reader in readers {
            reader.await.unwrap();
        }
    });
    assert_eq!(most.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn an_idle_key_has_no_task_and_a_warm_key_one() {
    let keyed = |policy: Policy| -> Cache<u32, u32> {
        Cache::builder()
            .expire_after(policy)
            .build(|(), key: u32| async move { Ok::<_, String>(key) })
    };
    let (fresh, warm) = (
        keyed(Policy::fresh(60 * SECOND)),
        keyed(Policy::fresh(60 * SECOND).warm()),
    );

    for key in 0..10 {
        fresh.get(key).await.unwrap();
        warm.get(key).await.unwrap();
    }
    tokio::task::yield_now().await;

    let metrics = tokio::runtime::Handle::current().metrics();

    assert_eq!(
        metrics.num_alive_tasks(),
        10,
        "one sleeping worker per warm key"
    );
}
