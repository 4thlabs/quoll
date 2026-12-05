//! A cache across runtimes and threads: a runtime that stops, a call from a thread with no runtime, and loads under
//! evictions on many threads. Each test makes its own runtimes.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use futures_util::FutureExt;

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

/// A runtime of one thread, on real time, driven only inside its `block_on`.
fn current() -> Runtime {
    Builder::new_current_thread().enable_time().build().unwrap()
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

// Model: row 20.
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
        timeout(60 * SECOND, loads.have_ended(2))
            .await
            .expect("the window loads");
    });
    assert_eq!(loads.ended(), 2);
}

// Model: row 20.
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
        timeout(60 * SECOND, loads.have_ended(4))
            .await
            .expect("warm again");
    });
    assert_eq!(loads.ended(), 4);
}

// Model: a call of the key, row 20.
#[test]
fn a_refresh_from_a_runtime_that_stops_leaves_the_warm_reloads_running() {
    let (loads, value) = counting(Policy::fresh(200 * MILLISECOND).warm(), 100 * MILLISECOND);
    let warm = threads(1);

    warm.block_on(async {
        value.get().await.unwrap();
    });

    let other = Builder::new_current_thread().enable_time().build().unwrap();

    // Asked from another runtime, whether the warm reload sleeps or runs: the key's worker, on the first runtime,
    // loads it.
    let refreshed = other.block_on(async { value.refresh().await });

    assert!(refreshed.is_ok_and(|ended| ended >= 2));
    drop(other);

    // Two more warm reloads, on the first runtime.
    let ended = loads.ended();
    let reloaded = warm.block_on(async { timeout(10 * SECOND, loads.have_ended(ended + 2)).await });

    assert!(reloaded.is_ok(), "warm still");
}

// Model: row 20.
#[test]
fn a_refresh_queued_on_a_sleeping_worker_ends_when_its_runtime_stops() {
    let (_, value) = counting(Policy::fresh(10 * SECOND).warm(), Duration::ZERO);
    let warm = paused();

    // The key's worker sleeps on `warm` until the warm reload.
    warm.block_on(value.get()).unwrap();

    let other = threads(1);
    // Wakes the worker on `warm`, which nothing drives.
    let queued = other.block_on(async { value.refresh() });

    drop(warm);

    let ended = other
        .block_on(async { timeout(10 * SECOND, queued).await })
        .expect("it does not hang");

    assert!(
        ended.is_err_and(|error| !error.is_panic()),
        "dropped with its runtime"
    );
}

// Model: a call of the key, row 6.
#[test]
fn a_refresh_from_a_thread_with_no_runtime_runs_at_the_next_call_not_on_the_runtime_before() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);
    let before = current();

    // The key's worker ends with the load, and nothing drives `before` after it.
    before.block_on(value.get()).unwrap();

    let off = value.clone();
    let refreshed = std::thread::spawn(move || off.refresh()).join().unwrap();
    let (read, refreshed) = threads(1).block_on(async {
        // The key's next call, from a runtime that is driven, starts the refresh there.
        let read = value.get().await;

        (read, timeout(10 * SECOND, refreshed).await)
    });

    assert_eq!(read.ok(), Some(1), "fresh");
    assert_eq!(refreshed.expect("it does not hang").ok(), Some(2));
    assert_eq!(loads.ended(), 2);
    drop(before);
}

// Model: a call of the key, rows 4 and 6.
#[test]
fn a_read_on_a_driven_runtime_runs_the_load_a_thread_with_no_runtime_asked_for() {
    // Each read loads: the value is kept, expired at once.
    let (loads, value) = counting(Policy::fresh(Duration::ZERO), Duration::ZERO);
    let before = current();

    before.block_on(value.get()).unwrap();

    let off = value.clone();
    let refreshed = std::thread::spawn(move || off.refresh()).join().unwrap();
    let read = threads(1)
        .block_on(async { timeout(10 * SECOND, value.get()).await })
        .expect("it does not hang");

    assert_eq!(read.ok(), Some(2), "the read joins the refresh, run here");
    assert_eq!(loads.ended(), 2);
    drop((before, refreshed));
}

/// An error whose `Display` panics.
#[derive(Debug)]
struct Garbled;

impl fmt::Display for Garbled {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("the error's Display panicked")
    }
}

impl std::error::Error for Garbled {}

// Model: row 16, holds 4.
#[test]
fn a_display_that_panics_in_the_log_of_a_failure_leaves_the_worker_running() {
    let loads = Arc::new(Loads::default());
    // The second load fails with an error whose `Display` panics.
    let value: Cache<u32> =
        Cache::builder()
            .source(&loads)
            .build(|loads: Arc<Loads>, _| async move {
                loads.started.send_modify(|count| *count += 1);
                sleep(SECOND).await;
                loads.ended.send_modify(|count| *count += 1);
                match loads.ended() {
                    2 => Err(Garbled),
                    ended => Ok(ended),
                }
            });
    // A subscriber formats the error of a failure that no reader waits for.
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::io::sink)
        .finish();
    let _logged = tracing::subscriber::set_default(subscriber);
    let queued = paused().block_on(async {
        value.get().await.unwrap();
        drop(value.refresh());
        loads.started(2).await;

        // Queued behind the load that fails.
        let queued = value.refresh();

        timeout(10 * SECOND, queued).await
    });

    assert_eq!(queued.expect("it does not hang").ok(), Some(3));
}

// Model: row 12.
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

// Model: a call of the key, row 6.
#[test]
fn a_refresh_from_a_thread_that_enters_a_runtime_runs_on_it() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);
    let runtime = threads(1);

    runtime.block_on(value.get()).unwrap();

    let off = value.clone();
    let handle = runtime.handle().clone();
    let refreshed = std::thread::spawn(move || {
        let _in = handle.enter();

        off.refresh()
    })
    .join()
    .unwrap();

    assert_eq!(runtime.block_on(async { refreshed.await }).ok(), Some(2));
    assert_eq!(loads.ended(), 2);
}

// Model: a call of the key, row 6, holds 2.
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

/// The first poll of `read`, from a thread with no runtime.
fn first_poll<T>(read: impl Future<Output = T>) -> Poll<T> {
    let mut read = std::pin::pin!(read);
    let mut cx = Context::from_waker(Waker::noop());

    read.as_mut().poll(&mut cx)
}

/// The message of a read that must load with no runtime.
const NO_RUNTIME: &str = "a cached value must load within a Tokio runtime, and none runs here";

// Model: row 5.
#[test]
fn a_read_that_must_load_with_no_runtime_ever_returns_an_error() {
    let (loads, value) = counting(Policy::fresh(600 * SECOND), Duration::ZERO);
    let Poll::Ready(read) = first_poll(value.get()) else {
        panic!("the read waits");
    };
    let error = read.unwrap_err();

    assert_eq!(error.to_string(), NO_RUNTIME);
    assert!(!error.is_panic());
    assert!(error.downcast_ref::<std::io::Error>().is_none());

    // The next read, from a runtime, loads.
    assert_eq!(paused().block_on(value.get()).ok(), Some(1));
    assert_eq!(loads.ended(), 1);
}

// Model: rows 6 and 20.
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

// Model: rows 5 and 20.
#[test]
fn a_read_that_must_load_from_a_thread_with_no_runtime_once_the_last_one_stopped_returns_an_error()
{
    // Each read loads: the value is kept, expired at once.
    let (_, value) = counting(Policy::fresh(Duration::ZERO), Duration::ZERO);

    paused().block_on(value.get()).unwrap();

    let Poll::Ready(read) = first_poll(value.get()) else {
        panic!("the read waits");
    };

    assert_eq!(read.unwrap_err().to_string(), NO_RUNTIME);
}

// Model: row 5.
#[test]
fn a_read_that_must_load_from_a_thread_with_no_runtime_evicts_no_key() {
    let loads = Arc::new(AtomicUsize::new(0));
    let keys: Cache<u32, u32> = Cache::builder().source(&loads).max_capacity(1).build(
        |loads: Arc<AtomicUsize>, key: u32| async move {
            loads.fetch_add(1, Ordering::SeqCst);
            Ok::<_, String>(key)
        },
    );
    let runtime = paused();

    assert_eq!(runtime.block_on(keys.get(1)).ok(), Some(1));

    let off = keys.clone();
    let read = std::thread::spawn(move || first_poll(off.get(2)))
        .join()
        .unwrap();

    assert!(
        matches!(read, Poll::Ready(Err(ref error)) if error.to_string() == NO_RUNTIME),
        "{read:?}"
    );
    assert_eq!(runtime.block_on(keys.get(1)).ok(), Some(1));
    assert_eq!(loads.load(Ordering::SeqCst), 1, "1 is still kept");
}

// Model: row 19, holds 7.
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

// Model: row 20.
#[test]
fn a_runtime_that_stops_ends_its_loads_and_leaves_the_value_kept() {
    let (loads, value) = counting(Policy::fresh(SECOND).stale(Duration::MAX), 60 * SECOND);
    let queued = paused().block_on(async {
        timeout(120 * SECOND, value.get()).await.unwrap().unwrap();
        sleep(2 * SECOND).await;
        drop(value.refresh());
        loads.started(2).await;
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

// Model: row 19, holds 1.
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

// Model: holds 5.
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
    let metrics = tokio::runtime::Handle::current().metrics();
    // The workers of the fresh keys exit once their load is told; the warm ones sleep until 54 s.
    let settled = timeout(SECOND, async {
        while metrics.num_alive_tasks() != 10 {
            sleep(MILLISECOND).await;
        }
    })
    .await;

    assert!(
        settled.is_ok(),
        "one sleeping worker per warm key: {} tasks",
        metrics.num_alive_tasks()
    );
}

/// Wakes the thread that waits in `block_on`.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs `future` on this thread with no runtime: the thread parks until it is woken.
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);

    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }

        thread::park();
    }
}

/// One value: the first load gives 1, and every load after it fails.
fn down_after_one(policy: Policy) -> (Arc<AtomicU32>, Cache<u32>) {
    let count = Arc::new(AtomicU32::new(0));
    let value = Cache::builder().source(&count).expire_after(policy).build(
        |count: Arc<AtomicU32>, _| async move {
            match count.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(1),
                _ => Err("down".to_owned()),
            }
        },
    );

    (count, value)
}

/// A source that gives 1 until it is switched down, then fails, and keeps when its last success started.
#[derive(Default)]
struct Switch {
    down: AtomicBool,
    last_ok: Mutex<Option<Instant>>,
}

fn switched(switch: &Arc<Switch>, policy: Policy) -> Cache<u32> {
    Cache::builder().source(switch).expire_after(policy).build(
        |switch: Arc<Switch>, _| async move {
            if switch.down.load(Ordering::SeqCst) {
                return Err("down".to_owned());
            }

            *switch.last_ok.lock().unwrap() = Some(Instant::now());
            Ok(1)
        },
    )
}

// A follower that waits in `next()` on a thread with no runtime, on real time: its key fails while its value is
// usable, and the value expires 2 s after its last load while every reload fails. The key's worker tells the expiry.
// The source fails only once the follower gave the value, so that it is told the value first whenever its thread runs,
// and the expiry is counted from the start of the last load that succeeded.
// Model: rows 16 and 22, rule F.
#[test]
fn a_follower_waiting_with_no_runtime_is_told_the_expiry_of_its_failing_keys_value() {
    let runtime = threads(1);
    let switch = Arc::new(Switch::default());
    // Warm: the key's worker stays on the runtime, and reloads it with no call.
    let value = switched(&switch, Policy::fresh(SECOND).stale(SECOND).warm());

    runtime.block_on(async {
        assert_eq!(value.get().await.ok(), Some(1));
    });

    let mut changes = value.changes();
    let (send, told) = mpsc::channel();

    thread::spawn(move || {
        while let Some(item) = block_on(changes.next()) {
            let item = item.map_err(|error| error.to_string());

            if send.send((Instant::now(), item)).is_err() {
                return;
            }
        }
    });

    let (_, first) = told.recv_timeout(6 * SECOND).expect("the value");

    assert_eq!(first, Ok(1));
    switch.down.store(true, Ordering::SeqCst);

    let (at, second) = told.recv_timeout(10 * SECOND).expect("the expiry is told");
    let last_ok = switch.last_ok.lock().unwrap().expect("a load succeeded");

    assert_eq!(second, Err("down".to_owned()));
    assert!(
        at >= last_ok + 2 * SECOND,
        "not before the expiry: {:?} after the last success",
        at - last_ok
    );
    assert_eq!(
        runtime
            .block_on(value.get())
            .map_err(|error| error.to_string()),
        Err("down".to_owned()),
        "what a read gets then"
    );
}

// A follower polled on a runtime built without timers, while its failing key serves a value: its `next()` gives the
// value, then waits with no panic, as it sets no timer of its own. The key's worker is not run here.
// Model: rows 10 and 16, rule F.
#[test]
fn a_follower_on_a_runtime_without_timers_does_not_panic() {
    let runtime = Builder::new_current_thread().build().unwrap();
    let (_count, value) = down_after_one(Policy::fresh(60 * SECOND));

    runtime.block_on(async {
        assert_eq!(value.get().await.ok(), Some(1));
        assert!(value.refresh().await.is_err());

        let mut changes = value.changes();

        assert_eq!(
            changes
                .next()
                .now_or_never()
                .map(|told| told.map(Result::ok)),
            Some(Some(Some(1))),
            "the value served"
        );

        let second = std::panic::AssertUnwindSafe(changes.next())
            .catch_unwind()
            .now_or_never();

        assert!(second.is_none(), "waits, with no panic");
    });
}

// A key nobody follows, on a runtime built without timers, that fails while it keeps a value: its stale read asks a
// reload, which runs. The expiry of a failing key sets a timer for a followed key alone. The value is stale at once, a
// `fresh` of zero, and the test awaits the reload's end.
// Model: rows 2 and 16, rule F.
#[test]
fn a_key_nobody_follows_that_fails_reloads_on_a_runtime_without_timers() {
    let runtime = Builder::new_current_thread().build().unwrap();
    let ended = Arc::new(watch::Sender::new(0_u32));
    let value: Cache<u32> = Cache::builder()
        .source(&ended)
        .expire_after(
            Policy::fresh(Duration::ZERO)
                .stale(60 * SECOND)
                .retry(Duration::ZERO),
        )
        .build(|ended: Arc<watch::Sender<u32>>, _| async move {
            let loaded = match *ended.borrow() {
                0 => Ok(1),
                1 => Err("down".to_owned()),
                _ => Ok(2),
            };

            ended.send_modify(|ended| *ended += 1);
            loaded
        });

    runtime.block_on(async {
        assert_eq!(value.get().await.ok(), Some(1));
        assert!(value.refresh().await.is_err());
        assert_eq!(value.get().await.ok(), Some(1), "stale, and a reload asked");

        ended
            .subscribe()
            .wait_for(|ended| *ended >= 3)
            .await
            .unwrap();

        assert_eq!(value.get().await.ok(), Some(2), "the reload ran");
    });
}

// A limit: a follower made and polled on a thread with no runtime, on a key with no worker, as the key is not warm and
// its last load ended and its worker exited. Its value expires 2 s after its load while the key fails: a follower
// that waits is told at the key's next call from a runtime, as its loads wait for one, and a `next()` that runs past
// the expiry tells it on its own.
//
// The order cannot be forced: the key fails only through a load, so a worker ran then, and the follower must come once
// it exited, while the value is usable. The test checks the rule on each side of that race: a follower that gave the
// value is told nothing until a read, and one whose first `next()` came past the expiry gave the failure.
// Model: rows 5, 10 and 22, rule F.
#[test]
fn a_follower_with_no_runtime_on_a_key_with_no_worker_is_told_the_expiry_at_its_next_call() {
    let runtime = threads(1);
    let (_count, value) = down_after_one(Policy::fresh(SECOND).stale(SECOND));
    // Before the load: its value expires 2 s after this at least.
    let start = Instant::now();

    runtime.block_on(async {
        assert_eq!(value.get().await.ok(), Some(1));
        assert!(value.refresh().await.is_err());

        // The worker of the refresh exits once its load is told: a follower made before then would keep it.
        let metrics = tokio::runtime::Handle::current().metrics();
        let exited = timeout(6 * SECOND, async {
            while metrics.num_alive_tasks() != 0 {
                sleep(MILLISECOND).await;
            }
        })
        .await;

        assert!(exited.is_ok(), "the key's worker exits");
    });

    // After the load: its value expires 2 s after this at most.
    let loaded = Instant::now();
    let mut changes = value.changes();
    let (send, told) = mpsc::channel();

    thread::spawn(move || {
        while let Some(item) = block_on(changes.next()) {
            if send
                .send((Instant::now(), item.map_err(|error| error.to_string())))
                .is_err()
            {
                return;
            }
        }
    });

    let (at, first) = told.recv_timeout(6 * SECOND).expect("the state as it is");
    let waited = first == Ok(1);

    if waited {
        let past_the_expiry = (loaded + 3 * SECOND).saturating_duration_since(Instant::now());

        assert!(
            told.recv_timeout(past_the_expiry).is_err(),
            "nothing told at the expiry, with no worker"
        );
    } else {
        assert_eq!(first, Err("down".to_owned()));
        assert!(at >= start + 2 * SECOND, "not before the expiry");
    }

    let read = runtime
        .block_on(value.get())
        .map_err(|error| error.to_string());

    assert_eq!(read, Err("down".to_owned()), "what a read gets");

    if waited {
        assert_eq!(
            told.recv_timeout(6 * SECOND).map(|(_, item)| item),
            Ok(Err("down".to_owned())),
            "told at the key's next call"
        );
    }
}

// A limit: on a runtime built without timers, a follower made during a load that started with nobody following its
// failing key gives that load an expiry to wait for. The worker panics in tokio as it sets the timer, during the load,
// whose reader gets "dropped".
// Model: rows 9 and 20, rule F.
#[test]
fn a_follower_made_during_a_load_on_a_runtime_without_timers_ends_its_reader_as_dropped() {
    let runtime = Builder::new_current_thread().build().unwrap();
    let count = Arc::new(AtomicU32::new(0));
    let gate = Arc::new(tokio::sync::Notify::new());
    let opens = Arc::clone(&gate);
    let value: Cache<u32> = Cache::builder()
        .source(&count)
        .expire_after(Policy::fresh(3600 * SECOND).stale(3600 * SECOND))
        .build(move |count: Arc<AtomicU32>, _| {
            let opens = Arc::clone(&opens);

            async move {
                match count.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(1),
                    1 => Err("down"),
                    _ => {
                        opens.notified().await;
                        Err("down again")
                    }
                }
            }
        });

    runtime.block_on(async {
        assert_eq!(value.get().await.ok(), Some(1));
        assert!(value.refresh().await.is_err());

        let reader = tokio::spawn(std::future::IntoFuture::into_future(value.refresh()));

        tokio::task::yield_now().await;
        assert_eq!(count.load(Ordering::SeqCst), 3, "the load runs");

        let mut changes = value.changes();

        assert_eq!(
            changes.next().await.map(|told| told.ok()),
            Some(Some(1)),
            "the value served"
        );

        for _ in 0..10 {
            tokio::task::yield_now().await;
        }

        gate.notify_one();

        let read = reader.await.unwrap().map_err(|error| error.to_string());

        assert_eq!(
            read,
            Err("the load of a cached value was dropped before it ended".to_owned())
        );
    });
}
