//! A panic in the user's code, wherever the cache runs it: the `Clone`, `Hash`, `Eq` and `Drop` of a key, the `Clone`
//! and `Drop` of a value, and a predicate. None leaves a key without its loads, a reader waiting for ever, or the
//! cache stuck. Each test makes its own runtime, as some call the cache from a thread with no runtime.

use std::hash::{Hash, Hasher};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use futures_util::FutureExt;
use quoll_cache::{Cache, Policy};
use tokio::runtime::Runtime;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

const SECOND: Duration = Duration::from_secs(1);

fn paused() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .unwrap()
}

/// One of a key's methods, broken by a test: its call for the key `id` panics once `skip` calls of it have passed,
/// once, or at every call after that when it is sticky, as a key whose state broke does.
#[derive(Default)]
struct Arm {
    id: AtomicU32,
    skip: AtomicU32,
    sticky: AtomicBool,
}

impl Arm {
    fn set(&self, id: u32, skip: u32, sticky: bool) {
        self.skip.store(skip, SeqCst);
        self.sticky.store(sticky, SeqCst);
        self.id.store(id, SeqCst);
    }

    fn off(&self) {
        self.id.store(0, SeqCst);
    }

    fn check(&self, id: u32, what: &str) {
        if self.id.load(SeqCst) != id {
            return;
        }

        if self.skip.load(SeqCst) > 0 {
            self.skip.fetch_sub(1, SeqCst);
            return;
        }

        if !self.sticky.load(SeqCst) {
            self.off();
        }

        panic!("the key's {what} broke");
    }
}

/// The methods of a test's keys, each one broken on its own.
#[derive(Default)]
struct Arms {
    clone: Arm,
    hash: Arm,
    eq: Arm,
    drop: Arm,
}

/// A key whose `Clone`, `Hash`, `Eq` and `Drop` panic when its test arms them. Its id alone makes it.
struct Key(u32, Arc<Arms>);

impl Clone for Key {
    fn clone(&self) -> Self {
        self.1.clone.check(self.0, "clone");
        Self(self.0, Arc::clone(&self.1))
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.1.hash.check(self.0, "hash");
        self.0.hash(state);
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.1.eq.check(self.0, "eq");
        self.0 == other.0
    }
}

impl Eq for Key {}

impl Drop for Key {
    fn drop(&mut self) {
        self.1.drop.check(self.0, "drop");
    }
}

/// The loads of a test: each one gives its key's id times 100, plus its rank among the loads of the cache.
struct Loads {
    started: watch::Sender<u32>,
    delay: Duration,
}

impl Loads {
    fn count(&self) -> u32 {
        *self.started.borrow()
    }

    /// Waits until `n` loads have started.
    async fn started(&self, n: u32) {
        self.started
            .subscribe()
            .wait_for(|count| *count >= n)
            .await
            .expect("the loads live");
    }
}

/// A cache of keys whose methods `arms` breaks, each load taking `delay`.
fn keyed(
    policy: Policy,
    capacity: usize,
    delay: Duration,
) -> (Arc<Arms>, Arc<Loads>, Cache<u32, Key>) {
    let loads = Arc::new(Loads {
        started: watch::Sender::new(0),
        delay,
    });
    let cache = Cache::builder()
        .source(&loads)
        .expire_after(policy)
        .max_capacity(capacity)
        .build(|loads: Arc<Loads>, key: Key| async move {
            let mut rank = 0;

            loads.started.send_modify(|count| {
                *count += 1;
                rank = *count;
            });
            sleep(loads.delay).await;
            Ok::<_, String>(key.0 * 100 + rank)
        });

    (Arc::default(), loads, cache)
}

/// What a read gave in `SECOND * 30`, or `None` when it hangs.
async fn within<T>(
    read: impl Future<Output = Result<T, quoll_cache::Error>>,
) -> Option<Result<T, String>> {
    timeout(30 * SECOND, read)
        .await
        .ok()
        .map(|read| read.map_err(|error| format!("{error} (panic: {})", error.is_panic())))
}

#[test]
fn an_invalidation_of_a_key_whose_refresh_waits_for_a_runtime_clones_no_key() {
    let (arms, loads, cache) = keyed(Policy::fresh(600 * SECOND), 100, Duration::ZERO);
    let key = |id| Key(id, Arc::clone(&arms));
    let rt = paused();

    rt.block_on(cache.get(key(1))).unwrap();

    // Asked for from a thread with no runtime: it waits in the entry, with no worker.
    let off = cache.clone();
    let off_key = key(1);
    let queued = std::thread::spawn(move || off.refresh(off_key))
        .join()
        .unwrap();

    // The second clone of the key would be the one for its worker.
    arms.clone.set(1, 1, false);

    let invalidated =
        rt.block_on(async { panic::catch_unwind(AssertUnwindSafe(|| cache.invalidate(&key(1)))) });

    arms.clone.off();
    assert!(invalidated.is_ok(), "the invalidation clones no key");
    assert_eq!(rt.block_on(within(queued.into_future())), Some(Ok(102)));
    assert_eq!(
        rt.block_on(within(cache.get(key(1)))),
        Some(Ok(102)),
        "kept"
    );
    assert_eq!(loads.count(), 2);
}

#[test]
fn an_invalidation_while_a_load_runs_and_a_refresh_waits_clones_no_key() {
    let (arms, loads, cache) = keyed(Policy::fresh(600 * SECOND), 100, 5 * SECOND);
    let key = |id| Key(id, Arc::clone(&arms));

    paused().block_on(async {
        let first = cache.refresh(key(1));

        loads.started(1).await;

        let queued = cache.refresh(key(1));

        arms.clone.set(1, 1, false);

        let invalidated = panic::catch_unwind(AssertUnwindSafe(|| cache.invalidate(&key(1))));

        arms.clone.off();
        assert!(invalidated.is_ok());
        assert_eq!(
            within(first.into_future()).await,
            Some(Ok(101)),
            "the orphan answers"
        );
        assert_eq!(within(queued.into_future()).await, Some(Ok(102)));
        assert_eq!(within(cache.get(key(1))).await, Some(Ok(102)), "kept");
    });
    assert_eq!(loads.count(), 2);
}

#[test]
fn the_hash_of_a_key_that_panics_while_the_table_grows_leaves_the_cache_working() {
    let (arms, _, cache) = keyed(Policy::fresh(600 * SECOND), 3, Duration::ZERO);
    let (tx, rx) = mpsc::channel();
    let reader = cache.clone();
    let broken = Arc::clone(&arms);

    // On a thread of its own, so that a cache that hangs fails the test rather than hang it.
    std::thread::spawn(move || {
        paused().block_on(async {
            for id in 1..=3 {
                reader.get(Key(id, Arc::clone(&broken))).await.unwrap();
            }

            // The fourth key grows the table, which rehashes the three others.
            broken.hash.set(1, 0, true);

            for id in 4..=8 {
                let read = AssertUnwindSafe(reader.get(Key(id, Arc::clone(&broken))))
                    .catch_unwind()
                    .await;

                tx.send((id, read.ok().and_then(Result::ok))).unwrap();
            }
        });
    });

    for id in 4..=8 {
        let read = rx.recv_timeout(10 * SECOND).expect("the cache answers");

        assert_eq!(read.0, id);
        assert!(read.1.is_some_and(|value| value / 100 == id), "{read:?}");
    }

    arms.hash.off();
}

#[test]
fn a_warm_key_whose_hash_panics_at_every_call_goes_on_reloading() {
    let (arms, loads, cache) = keyed(Policy::fresh(10 * SECOND).warm(), 100, Duration::ZERO);

    paused().block_on(async {
        cache.get(Key(1, Arc::clone(&arms))).await.unwrap();

        let start = Instant::now();

        arms.hash.set(1, 0, true);
        // The worker finds its key with no hash of it: reloads at 9 s and 18 s.
        assert!(timeout(60 * SECOND, loads.started(3)).await.is_ok());
        assert_eq!(start.elapsed(), 18 * SECOND);
        arms.hash.off();
    });
}

#[test]
fn a_warm_key_whose_hash_panics_once_goes_on_reloading() {
    let (arms, loads, cache) = keyed(Policy::fresh(10 * SECOND).warm(), 100, Duration::ZERO);

    paused().block_on(async {
        cache.get(Key(1, Arc::clone(&arms))).await.unwrap();

        let start = Instant::now();

        arms.hash.set(1, 0, false);
        // Six warm reloads in the minute, at 9 s each.
        assert!(timeout(60 * SECOND, loads.started(7)).await.is_ok());
        assert_eq!(start.elapsed(), 54 * SECOND);
        arms.hash.off();
    });
}

#[test]
fn a_key_whose_drop_panics_as_it_is_evicted_ends_its_refresh() {
    let (arms, _, cache) = keyed(Policy::fresh(600 * SECOND), 1, Duration::ZERO);
    let key = |id| Key(id, Arc::clone(&arms));
    let rt = paused();
    let off = cache.clone();
    let off_key = key(1);
    // Asked for from a thread with no runtime: it waits in the entry of 1, which can be evicted.
    let queued = std::thread::spawn(move || off.refresh(off_key))
        .join()
        .unwrap();

    arms.drop.set(1, 0, false);

    let evicting = rt.block_on(AssertUnwindSafe(cache.get(key(2))).catch_unwind());

    arms.drop.off();
    assert_eq!(
        evicting.ok().and_then(Result::ok),
        Some(201),
        "the drop is caught"
    );

    let ended = rt.block_on(within(queued.into_future()));

    assert!(
        ended.as_ref().is_some_and(|ended| ended
            .as_ref()
            .is_err_and(|error| error.ends_with("(panic: false)"))),
        "dropped with its entry: {ended:?}"
    );
}

#[test]
fn a_key_whose_eq_panics_as_its_load_ends_keeps_the_value() {
    let (arms, loads, cache) = keyed(Policy::fresh(600 * SECOND), 100, SECOND);
    let key = |id| Key(id, Arc::clone(&arms));

    paused().block_on(async {
        let reader = {
            let (cache, key) = (cache.clone(), key(1));

            tokio::spawn(async move { within(cache.get(key)).await })
        };

        loads.started(1).await;
        arms.eq.set(1, 0, false);

        let read = reader.await.unwrap();

        arms.eq.off();
        assert_eq!(read, Some(Ok(101)), "the worker finds its key with no `Eq`");
        assert_eq!(within(cache.get(key(1))).await, Some(Ok(101)), "kept");
    });
    assert_eq!(loads.count(), 1);
}

/// A value whose `Drop` panics for the key 1, once `breaks` is set.
#[derive(Debug, Clone)]
struct Loud(u32, Arc<AtomicBool>);

impl Drop for Loud {
    fn drop(&mut self) {
        if self.0 == 1 && self.1.swap(false, SeqCst) {
            panic!("the value's drop broke");
        }
    }
}

#[test]
fn a_value_whose_drop_panics_as_the_cache_is_dropped_leaves_no_refresh_waiting() {
    let breaks = Arc::new(AtomicBool::new(false));
    let cache: Cache<Loud, u32> =
        Cache::builder()
            .source(&breaks)
            .build(|breaks: Arc<AtomicBool>, key: u32| async move {
                Ok::<_, String>(Loud(key, breaks))
            });
    let rt = paused();

    rt.block_on(cache.get(1)).unwrap();

    // Asked for from a thread with no runtime: each one waits in its entry.
    let off = cache.clone();
    let queued: Vec<_> = std::thread::spawn(move || (2..=50).map(|key| off.refresh(key)).collect())
        .join()
        .unwrap();

    breaks.store(true, SeqCst);

    let dropped = panic::catch_unwind(AssertUnwindSafe(|| drop(cache)));

    assert!(dropped.is_ok(), "the drop of the value is caught");

    for refresh in queued {
        let ended = rt.block_on(within(refresh.into_future()));

        assert!(
            ended.is_some_and(|ended| ended.is_err()),
            "ended with its cache"
        );
    }
}

/// A value whose `Clone` panics once `breaks` is set.
#[derive(Debug)]
struct Fussy(Arc<AtomicBool>);

impl Clone for Fussy {
    fn clone(&self) -> Self {
        assert!(!self.0.swap(false, SeqCst), "the value's clone broke");
        Self(Arc::clone(&self.0))
    }
}

#[test]
fn a_value_whose_clone_panics_panics_in_its_reader_alone() {
    let breaks = Arc::new(AtomicBool::new(false));
    let value: Cache<Fussy> = Cache::builder()
        .source(&breaks)
        .build(|breaks: Arc<AtomicBool>, _| async move { Ok::<_, String>(Fussy(breaks)) });
    let rt = paused();

    rt.block_on(value.get()).unwrap();
    breaks.store(true, SeqCst);

    let read = rt.block_on(AssertUnwindSafe(value.get()).catch_unwind());

    assert!(read.is_err(), "the reader gets the panic");
    assert!(
        rt.block_on(within(value.get()))
            .is_some_and(|read| read.is_ok())
    );
}

#[test]
fn a_predicate_that_panics_invalidates_nothing() {
    let (arms, loads, cache) = keyed(Policy::fresh(600 * SECOND), 100, Duration::ZERO);
    let key = |id| Key(id, Arc::clone(&arms));
    let rt = paused();

    for id in 1..=4 {
        rt.block_on(cache.get(key(id))).unwrap();
    }

    let invalidated = panic::catch_unwind(AssertUnwindSafe(|| {
        cache.invalidate_entries_if(|key| {
            assert!(key.0 != 3, "the predicate broke");
            key.0 == 1
        });
    }));

    assert!(invalidated.is_err(), "the caller gets the panic");

    for id in 1..=4 {
        assert_eq!(
            rt.block_on(within(cache.get(key(id)))),
            Some(Ok(id * 100 + id))
        );
    }

    assert_eq!(loads.count(), 4, "every key kept");
}

#[test]
fn a_read_that_evicts_a_value_whose_drop_panics_clones_no_key_for_its_worker() {
    let breaks = Arc::new(AtomicBool::new(false));
    let arms = Arc::new(Arms::default());
    let cache: Cache<Loud, Key> = Cache::builder().source(&breaks).max_capacity(1).build(
        |breaks: Arc<AtomicBool>, key: Key| async move { Ok::<_, String>(Loud(key.0, breaks)) },
    );
    let rt = paused();

    rt.block_on(cache.get(Key(1, Arc::clone(&arms)))).unwrap();
    breaks.store(true, SeqCst);
    // The first clone of 2 is the one for its load; a second would be for its worker.
    arms.clone.set(2, 1, false);

    let read = rt.block_on(AssertUnwindSafe(cache.get(Key(2, Arc::clone(&arms)))).catch_unwind());

    arms.clone.off();
    assert!(read.is_ok_and(|read| read.is_ok_and(|value| value.0 == 2)));
}

#[test]
fn a_key_whose_hash_or_eq_panics_in_a_read_leaves_the_cache_as_it_was() {
    let (arms, loads, cache) = keyed(Policy::fresh(600 * SECOND), 100, Duration::ZERO);
    let key = |id| Key(id, Arc::clone(&arms));
    let rt = paused();

    rt.block_on(cache.get(key(1))).unwrap();

    for arm in [&arms.hash, &arms.eq] {
        arm.set(1, 0, false);

        let read = rt.block_on(AssertUnwindSafe(cache.get(key(1))).catch_unwind());

        arm.off();
        assert!(read.is_err(), "the reader gets the panic");
        assert_eq!(
            rt.block_on(within(cache.get(key(1)))),
            Some(Ok(101)),
            "kept"
        );
    }

    assert_eq!(
        rt.block_on(async { within(cache.refresh(key(1)).into_future()).await }),
        Some(Ok(102))
    );
    assert_eq!(loads.count(), 2);
}

#[test]
fn a_key_whose_clone_panics_in_its_load_gives_the_loads_panic() {
    let (arms, loads, cache) = keyed(Policy::fresh(600 * SECOND), 100, Duration::ZERO);
    let key = |id| Key(id, Arc::clone(&arms));
    let rt = paused();

    arms.clone.set(1, 0, false);

    let refreshed = rt.block_on(async {
        let refresh = panic::catch_unwind(AssertUnwindSafe(|| cache.refresh(key(1))));

        match refresh {
            Ok(refresh) => within(refresh.into_future()).await,
            Err(_) => None,
        }
    });

    arms.clone.off();
    assert_eq!(
        refreshed,
        Some(Err(
            "the load of a cached value panicked (panic: true)".to_owned()
        ))
    );
    assert_eq!(
        rt.block_on(within(cache.get(key(1)))),
        Some(Ok(101)),
        "the next read loads"
    );
    assert_eq!(loads.count(), 1, "the panic came before the loader");
}

/// A panic's payload whose own `Drop` panics: dropped where the cache caught it, it would panic again, out of the catch.
struct Bomb;

impl Drop for Bomb {
    fn drop(&mut self) {
        panic!("the payload's drop broke");
    }
}

/// A value whose `Drop` panics with a [`Bomb`] once `breaks` is set.
#[derive(Debug)]
struct Dud(Arc<AtomicBool>);

impl Drop for Dud {
    fn drop(&mut self) {
        if self.0.swap(false, SeqCst) {
            panic::panic_any(Bomb);
        }
    }
}

#[test]
fn an_invalidation_that_drops_a_value_whose_drop_panics_with_a_payload_that_panics_returns() {
    let breaks = Arc::new(AtomicBool::new(false));
    let value: Cache<Arc<Dud>> = Cache::builder()
        .source(&breaks)
        .build(|breaks: Arc<AtomicBool>, _| async move { Ok::<_, String>(Arc::new(Dud(breaks))) });

    drop(paused().block_on(value.get()).unwrap());
    breaks.store(true, SeqCst);

    let invalidated = panic::catch_unwind(AssertUnwindSafe(|| value.invalidate()));

    assert!(invalidated.is_ok(), "the payload is not dropped");
}

#[test]
fn a_load_that_panics_with_a_payload_that_panics_on_drop_gives_its_readers_the_panic() {
    let loads = Arc::new(AtomicU32::new(0));
    let value: Cache<u32> =
        Cache::builder()
            .source(&loads)
            .build(|loads: Arc<AtomicU32>, _| async move {
                if loads.fetch_add(1, SeqCst) == 0 {
                    panic::panic_any(Bomb);
                }

                Ok::<_, String>(7)
            });
    let rt = paused();

    assert_eq!(
        rt.block_on(within(value.get())),
        Some(Err(
            "the load of a cached value panicked (panic: true)".to_owned()
        ))
    );
    assert_eq!(
        rt.block_on(within(value.get())),
        Some(Ok(7)),
        "the next read loads"
    );
}

/// A value whose `PartialEq` panics with a [`Bomb`] once `breaks` is set.
#[derive(Debug, Clone)]
struct Touchy(u32, Arc<AtomicBool>);

impl PartialEq for Touchy {
    fn eq(&self, other: &Self) -> bool {
        if self.1.swap(false, SeqCst) {
            panic::panic_any(Bomb);
        }

        self.0 == other.0
    }
}

#[test]
fn a_comparison_that_panics_with_a_payload_that_panics_on_drop_counts_as_a_change() {
    let breaks = Arc::new(AtomicBool::new(false));
    let loads = Arc::new(AtomicU32::new(0));
    let value: Cache<Touchy> = Cache::builder()
        .source(&(Arc::clone(&breaks), loads))
        .build(
            |(breaks, loads): (Arc<AtomicBool>, Arc<AtomicU32>), _| async move {
                Ok::<_, String>(Touchy(loads.fetch_add(1, SeqCst), breaks))
            },
        );
    let rt = paused();
    let mut changes = value.changes();

    let seen = rt.block_on(async {
        value.get().await.unwrap();
        breaks.store(true, SeqCst);

        let refreshed = within(value.refresh().into_future()).await;

        (refreshed, timeout(SECOND, changes.next()).await)
    });

    assert!(matches!(seen.0, Some(Ok(Touchy(1, _)))), "{seen:?}");
    assert!(matches!(seen.1, Ok(Some(Ok(Touchy(1, _))))), "{seen:?}");
}

/// A panic's payload that counts its drops.
struct Counted(Arc<AtomicU32>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

#[test]
fn the_payload_of_each_load_that_panics_is_dropped_once() {
    let drops = Arc::new(AtomicU32::new(0));
    let value: Cache<u32> =
        Cache::builder()
            .source(&drops)
            .build(|drops: Arc<AtomicU32>, _| async move {
                if drops.load(SeqCst) < 3 {
                    panic::panic_any(Counted(drops));
                }

                Ok::<_, String>(7)
            });
    let rt = paused();

    for _ in 0..3 {
        assert!(
            rt.block_on(within(value.get()))
                .is_some_and(|read| read.is_err())
        );
    }

    assert_eq!(drops.load(SeqCst), 3, "none leaks");
    assert_eq!(rt.block_on(within(value.get())), Some(Ok(7)));
}

/// A value whose `Drop` panics with a [`Counted`] once `breaks` is set.
#[derive(Debug)]
struct Noisy(Arc<AtomicBool>, Arc<AtomicU32>);

impl Drop for Noisy {
    fn drop(&mut self) {
        if self.0.swap(false, SeqCst) {
            panic::panic_any(Counted(Arc::clone(&self.1)));
        }
    }
}

#[test]
fn the_payload_of_a_drop_that_panics_is_dropped_once() {
    let breaks = Arc::new(AtomicBool::new(false));
    let drops = Arc::new(AtomicU32::new(0));
    let value: Cache<Arc<Noisy>> = Cache::builder()
        .source(&(Arc::clone(&breaks), Arc::clone(&drops)))
        .build(
            |(breaks, drops): (Arc<AtomicBool>, Arc<AtomicU32>), _| async move {
                Ok::<_, String>(Arc::new(Noisy(breaks, drops)))
            },
        );

    drop(paused().block_on(value.get()).unwrap());
    breaks.store(true, SeqCst);
    value.invalidate();

    assert_eq!(drops.load(SeqCst), 1, "it does not leak");
}
