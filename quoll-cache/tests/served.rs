//! A follower is told the value a reader is served, and a failure only when nothing is served: one test per case of
//! the family of #196, each on paused time. Each test checks what a follower is told and when, against what a read
//! gets at the same time, and counts the loads.
//!
//! A long follower follows the key from the start, and is read without waiting, so the states it was not polled for
//! merge (rule F). An opening follower is made at the moment checked, and gives its first `next()` at once or not.
//!
//! A test awaits what it checks: a follower's items, a load's start. What must not come is checked once every task is
//! idle, which a timeout on the paused clock gives: that clock moves only when nothing else can run.

use std::panic;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::FutureExt;
use quoll_cache::{Cache, Changes, Policy};
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout};

const SECOND: Duration = Duration::from_secs(1);

/// Hangar's cards: fresh 60 s, then stale for ever.
const CARD: Policy = Policy::fresh(Duration::from_secs(60)).stale(Duration::MAX);
/// Hangar's containers: fresh 60 s, stale 120 s, warm.
const CONTAINERS: Policy = Policy::fresh(Duration::from_secs(60))
    .stale(Duration::from_secs(120))
    .warm();
/// Coalescing alone: expired at once.
const COALESCE: Policy = Policy::fresh(Duration::ZERO);

/// A source that answers its value after a delay, or fails with `down` when it has none.
#[derive(Default)]
struct Source {
    value: Mutex<Option<&'static str>>,
    delay: Mutex<Duration>,
    /// The loads started.
    loads: watch::Sender<usize>,
}

impl Source {
    fn set(&self, value: Option<&'static str>) {
        *self.value.lock().unwrap() = value;
    }

    fn slow(&self, delay: Duration) {
        *self.delay.lock().unwrap() = delay;
    }

    fn loads(&self) -> usize {
        *self.loads.borrow()
    }

    /// The loads started since `before`: one once it starts, or none once every task is idle with none started. The
    /// bound is short, so that no reload falls due meanwhile.
    async fn started_since(&self, before: usize) -> usize {
        let mut loads = self.loads.subscribe();
        let _ = timeout(
            Duration::from_millis(50),
            loads.wait_for(|loads| *loads > before),
        )
        .await;

        self.loads() - before
    }
}

type Values = Cache<String, u32>;

fn make(source: &Arc<Source>, policy: Policy, capacity: usize) -> Values {
    Cache::builder()
        .source(source)
        .expire_after(policy)
        .max_capacity(capacity)
        .build(|source: Arc<Source>, _key: u32| async move {
            source.loads.send_modify(|loads| *loads += 1);

            let delay = *source.delay.lock().unwrap();

            sleep(delay.max(Duration::from_millis(10))).await;

            let value = *source.value.lock().unwrap();

            value.map(str::to_owned).ok_or("down")
        })
}

/// An item of `next()`, as text.
fn show(item: Option<Result<String, quoll_cache::Error>>) -> String {
    match item {
        Some(Ok(value)) => format!("Ok({value})"),
        Some(Err(error)) => format!("Err({error})"),
        None => "end".to_owned(),
    }
}

/// The items a follower has ready now, as text.
fn ready(follower: &mut Changes<String>) -> Vec<String> {
    let mut items = Vec::new();

    while let Some(item) = follower.next().now_or_never() {
        let end = item.is_none();

        items.push(show(item));

        if end {
            break;
        }
    }

    items
}

/// What a moment shows: an opening follower's first item, a read at once, the loads it asked, and the read's answer.
#[derive(Debug, PartialEq)]
struct Moment {
    /// The first `next()` of a follower made now, `None` when it waits.
    opening: Option<String>,
    /// What a read gets at once, `None` when it waits.
    at_once: Option<String>,
    /// The loads that read asked.
    asked: usize,
    /// What the read gets once it ends.
    route: String,
}

impl Moment {
    fn new(opening: Option<&str>, at_once: Option<&str>, asked: usize, route: &str) -> Self {
        Self {
            opening: opening.map(str::to_owned),
            at_once: at_once.map(str::to_owned),
            asked,
            route: route.to_owned(),
        }
    }
}

async fn moment(cache: &Values, source: &Source) -> Moment {
    let opening = cache.changes(0).next().now_or_never().map(show);
    let before = source.loads();
    let at_once = cache.get(0).now_or_never().map(|read| show(Some(read)));

    let asked = source.started_since(before).await;
    let route = show(Some(cache.get(0).await));

    Moment {
        opening,
        at_once,
        asked,
        route,
    }
}

/// A follower read in a task of its own, which logs each item with the time since `start`.
struct Logged(watch::Sender<Vec<(Duration, String)>>);

impl Logged {
    fn new(mut follower: Changes<String>, start: Instant) -> Self {
        let log = watch::Sender::new(Vec::new());
        let into = log.clone();

        tokio::spawn(async move {
            while let Some(item) = follower.next().await {
                into.send_modify(|log| log.push((start.elapsed(), show(Some(item)))));
            }
        });

        Self(log)
    }

    fn told(&self) -> Vec<(u64, String)> {
        self.0
            .borrow()
            .iter()
            .map(|(at, item)| (at.as_secs(), item.clone()))
            .collect()
    }

    /// Waits until the follower was told `count` items.
    async fn told_at_least(&self, count: usize) {
        self.0
            .subscribe()
            .wait_for(|log| log.len() >= count)
            .await
            .expect("the log lives as long as this handle");
    }
}

/// Loads `X`, which a long follower is told, then `Y`, then a failure, while that follower does not wait: rule F
/// merges `Y` and the failure.
async fn x_then_y_then_down(policy: Policy) -> (Arc<Source>, Values, Changes<String>) {
    let source = Arc::new(Source::default());
    let cache = make(&source, policy, 100);
    let mut long = cache.changes(0);

    source.set(Some("X"));
    cache.get(0).await.unwrap();
    assert_eq!(ready(&mut long), ["Ok(X)"]);
    source.set(Some("Y"));
    cache.refresh(0).await.unwrap();
    source.set(None);
    assert!(cache.refresh(0).await.is_err());

    (source, cache, long)
}

// Case 1: a value kept and fresh.
// Model: rows 1 and 9, rule F.
#[tokio::test(start_paused = true)]
async fn a_fresh_value_is_told_as_a_read_gets_it() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CARD, 100);
    let mut long = cache.changes(0);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    assert_eq!(ready(&mut long), ["Ok(Y)"]);
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Ok(Y)"), Some("Ok(Y)"), 0, "Ok(Y)")
    );
}

// Case 2: a value kept and stale, which nobody follows.
// Model: rows 2 and 9, rule F.
#[tokio::test(start_paused = true)]
async fn a_stale_value_is_told_as_a_read_gets_it() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CARD, 100);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    sleep(61 * SECOND).await;
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Ok(Y)"), Some("Ok(Y)"), 1, "Ok(Y)"),
        "one reload, in the background"
    );
}

// Case 3: a value kept while the key fails, as a card stale for ever: a follower that opens during the failure.
// Model: rows 2, 9 and 16, rule F.
#[tokio::test(start_paused = true)]
async fn a_follower_opening_while_the_key_fails_is_told_the_value_a_read_gets() {
    let (source, cache, _long) = x_then_y_then_down(CARD).await;

    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Ok(Y)"), Some("Ok(Y)"), 0, "Ok(Y)"),
        "a read gets Y at once, in the failure's wait"
    );
}

// Case F: X told, then Y and a failure merged while the follower did not wait.
// Model: rules F, rows 15 and 16.
#[tokio::test(start_paused = true)]
async fn a_value_and_a_failure_merged_tell_the_value() {
    let (source, cache, mut long) = x_then_y_then_down(CARD).await;

    assert_eq!(ready(&mut long), ["Ok(Y)"], "the value a read gets");
    assert_eq!(
        moment(&cache, &source).await.at_once.as_deref(),
        Some("Ok(Y)")
    );
    assert_eq!(
        ready(&mut long),
        [] as [&str; 0],
        "the failure is no change"
    );
}

// Case 4: a value kept while the key fails, then expired, as the containers 180 s after their last success.
// Model: Age, rows 4, 9, 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn a_failing_keys_value_that_expires_tells_the_failure_as_it_expires() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CONTAINERS, 100);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();

    let loaded = Instant::now();
    let long = Logged::new(cache.changes(0), loaded);

    long.told_at_least(1).await;
    source.set(None);
    assert!(cache.refresh(0).await.is_err());
    sleep(179 * SECOND).await;
    assert_eq!(long.told(), [(0, "Ok(Y)".to_owned())], "Y, usable");
    assert_eq!(
        cache.get(0).now_or_never().map(|read| show(Some(read))),
        Some("Ok(Y)".to_owned()),
        "a read at 179 s"
    );
    sleep(SECOND).await;
    assert_eq!(
        long.told(),
        [(0, "Ok(Y)".to_owned()), (180, "Err(down)".to_owned())],
        "the failure, once Y expires"
    );
    sleep(20 * SECOND).await;
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Err(down)"), None, 1, "Err(down)"),
        "a read at 200 s waits for a load"
    );
}

// Case 4, with a reload that runs across the expiry: the key's worker tells the expiry on time, not at the load's end.
// Model: Age, rows 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn a_failing_keys_value_that_expires_during_a_load_tells_the_failure_as_it_expires() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CONTAINERS, 100);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();

    let loaded = Instant::now();
    let long = Logged::new(cache.changes(0), loaded);

    long.told_at_least(1).await;
    source.set(None);
    source.slow(100 * SECOND);
    // Fails at 100 s; its retry starts 2 s later and runs until 202 s, past the expiry at 180 s.
    assert!(cache.refresh(0).await.is_err());
    sleep(81 * SECOND).await;
    assert_eq!(source.loads(), 3, "the retry runs");
    assert_eq!(
        long.told(),
        [(0, "Ok(Y)".to_owned()), (180, "Err(down)".to_owned())],
        "told at the expiry, during the retry"
    );
    sleep(30 * SECOND).await;
    assert_eq!(long.told().len(), 2, "the retry's failure is no change");
}

/// A followed key whose value is usable until 20 s, whose warm reload fails at 9 s and whose retry runs from 11 s to
/// `late` past the expiry: what its follower is told, with the time since the start, and what a read gets at 30 s.
async fn a_retry_that_ends_at_the_expiry(
    late: Duration,
) -> (Vec<(Duration, Result<u32, String>)>, String) {
    let start = Instant::now();
    let count = Arc::new(AtomicUsize::new(0));
    let cache: Cache<u32> = Cache::builder()
        .source(&count)
        .expire_after(
            Policy::fresh(10 * SECOND)
                .stale(10 * SECOND)
                .retry(2 * SECOND),
        )
        .build(move |count: Arc<AtomicUsize>, _| async move {
            match count.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(1),
                1 => Err("down"),
                _ => {
                    tokio::time::sleep_until(start + 20 * SECOND + late).await;
                    Err("down")
                }
            }
        });

    assert_eq!(cache.get().await.ok(), Some(1));

    let mut follower = cache.changes();
    let told = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&told);

    tokio::spawn(async move {
        while let Some(item) = follower.next().await {
            let item = item.map_err(|error| error.to_string());

            into.lock().unwrap().push((start.elapsed(), item));
        }
    });
    sleep(30 * SECOND).await;

    let read = cache.get().await.map_err(|error| error.to_string());
    let told = told.lock().unwrap().clone();

    (told, format!("{read:?}"))
}

// Case 4, with a retry that ends at the expiry, where the load's end and the worker's timer come in one poll, or just
// after it, before or after that timer fires: the expiry is told at it, once.
// Model: Age, rows 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn a_failing_keys_value_that_expires_as_a_load_ends_tells_the_failure_then() {
    for late in [
        Duration::ZERO,
        Duration::from_micros(500),
        Duration::from_millis(2),
    ] {
        assert_eq!(
            a_retry_that_ends_at_the_expiry(late).await,
            (
                vec![
                    (Duration::ZERO, Ok(1)),
                    (20 * SECOND, Err("down".to_owned()))
                ],
                r#"Err("down")"#.to_owned()
            ),
            "a retry that ends {late:?} after the expiry"
        );
    }
}

// Case 4, with the first follower made during a reload that runs across the expiry: that load started with nobody
// following the key, and the follower is told the expiry at it all the same.
// Model: Age, rows 9, 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn a_first_follower_made_during_a_load_is_told_an_expiry_during_it_at_the_expiry() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CONTAINERS, 100);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();

    let loaded = Instant::now();

    source.set(None);
    source.slow(100 * SECOND);
    // Fails at 100 s; its warm retry starts 2 s later and runs until 202 s, past the expiry at 180 s.
    assert!(cache.refresh(0).await.is_err());
    sleep(50 * SECOND).await;

    let long = Logged::new(cache.changes(0), loaded);

    sleep(55 * SECOND).await;
    assert_eq!(source.loads(), 3, "the retry ran across the expiry");
    assert_eq!(
        long.told(),
        [(150, "Ok(Y)".to_owned()), (180, "Err(down)".to_owned())]
    );
}

/// A value usable until 20 s, then stale: no reload with no reader, and a retry 2 s after a failure.
const FAILS: Policy = Policy::fresh(Duration::from_secs(10))
    .stale(Duration::from_secs(10))
    .retry(Duration::from_secs(2));

/// `Y` loaded at 0 s, then a failure at 12 s, which keeps `Y` usable until 20 s; the source then takes `delay` for
/// each load.
async fn y_then_down_at_12_s(delay: Duration) -> (Arc<Source>, Values, Instant) {
    let source = Arc::new(Source::default());
    let cache = make(&source, FAILS, 100);
    let start = Instant::now();

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    sleep(12 * SECOND).await;
    source.set(None);
    assert!(cache.refresh(0).await.is_err());
    source.slow(delay);

    (source, cache, start)
}

/// Sleeps until `at` past `start`.
async fn until(start: Instant, at: Duration) {
    tokio::time::sleep_until(start + at).await;
}

/// A load that never ends, as far as these tests look.
const STALLS: Duration = Duration::from_secs(100_000);

// Case 4, with a load that started at 13 s with nobody following the key and that stalls: a follower made at 15 s is
// told the expiry at it, and one made after it agrees, while a read waits for the load.
// Model: Age, rows 3, 9, 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn a_follower_made_during_a_stalled_load_started_unfollowed_is_told_the_expiry_at_it() {
    let (source, cache, start) = y_then_down_at_12_s(STALLS).await;

    until(start, 13 * SECOND).await;
    drop(cache.refresh(0));
    until(start, 15 * SECOND).await;

    let during = Logged::new(cache.changes(0), start);

    until(start, 25 * SECOND).await;

    let after = Logged::new(cache.changes(0), start);

    after.told_at_least(1).await;
    assert_eq!(
        during.told(),
        [(15, "Ok(Y)".to_owned()), (20, "Err(down)".to_owned())]
    );
    assert_eq!(after.told(), [(25, "Err(down)".to_owned())]);
    assert_eq!(
        cache.get(0).now_or_never().map(|read| show(Some(read))),
        None,
        "a read joins the load"
    );
    sleep(3600 * SECOND).await;
    assert_eq!(during.told().len(), 2, "told once");
    assert_eq!(source.loads(), 3, "the load still runs");
}

// Case 4, with a load that started at 12.5 s while one follower followed the key, and that stalls: that follower
// leaves at 14 s, and another one made at 16 s is told the expiry at it.
// Model: Age, rows 9, 11, 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn a_follower_made_after_the_last_one_left_during_a_stalled_load_is_told_the_expiry_at_it() {
    let (source, cache, start) = y_then_down_at_12_s(STALLS).await;
    let first = cache.changes(0);

    drop(cache.refresh(0));
    until(start, 14 * SECOND).await;
    drop(first);
    until(start, 16 * SECOND).await;

    let second = Logged::new(cache.changes(0), start);

    until(start, 30 * SECOND).await;
    assert_eq!(
        second.told(),
        [(16, "Ok(Y)".to_owned()), (20, "Err(down)".to_owned())]
    );
    assert_eq!(source.loads(), 3);
}

/// A followed failing key invalidated at 15 s during a load that started at 13 s and stalls.
async fn invalidated_during_a_stalled_load() {
    let (source, cache, start) = y_then_down_at_12_s(STALLS).await;
    let long = Logged::new(cache.changes(0), start);

    until(start, 13 * SECOND).await;
    drop(cache.refresh(0));
    until(start, 15 * SECOND).await;
    cache.invalidate(&0);
    until(start, 25 * SECOND).await;
    assert_eq!(
        long.told(),
        [(12, "Ok(Y)".to_owned()), (15, "Err(down)".to_owned())]
    );
    assert_eq!(
        cache.get(0).now_or_never().map(|read| show(Some(read))),
        None,
        "a read waits for the orphan, then its own load"
    );
    sleep(3600 * SECOND).await;
    assert_eq!(long.told().len(), 2);
    assert_eq!(source.loads(), 3, "one load at a time, the orphan included");
}

// Case 7b, with the load running: a followed failing key invalidated during a load that stalls tells the failure at
// once, and its orphan keeps the worker waiting for its end, with no other load and no expiry left to tell. A worker
// that spun would keep the paused clock from moving: the case runs on a thread of its own, bounded in real time.
// Model: rows 3, 12 and 18, rule F.
#[test]
fn an_invalidated_followed_failing_key_tells_the_failure_while_its_orphan_runs() {
    let (done, finished) = mpsc::channel();
    let case = thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();

        runtime.block_on(invalidated_during_a_stalled_load());
        done.send(()).unwrap();
    });

    match finished.recv_timeout(60 * SECOND) {
        Ok(()) => {}
        Err(RecvTimeoutError::Disconnected) => panic::resume_unwind(case.join().unwrap_err()),
        Err(RecvTimeoutError::Timeout) => panic!("the worker spins while the orphan runs"),
    }
}

// Case 5: nothing kept, the first load failed.
// Model: rows 4, 9 and 17, rule F.
#[tokio::test(start_paused = true)]
async fn a_key_failing_with_nothing_kept_tells_the_failure() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CARD, 100);
    let mut long = cache.changes(0);

    assert_eq!(show(long.next().await), "Err(down)");
    assert_eq!(ready(&mut long), [] as [&str; 0]);
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Err(down)"), None, 1, "Err(down)")
    );
}

// Case 6: a first load running, nothing kept.
// Model: rows 3 and 9, rule F.
#[tokio::test(start_paused = true)]
async fn a_key_whose_first_load_runs_tells_nothing_yet() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CARD, 100);

    source.set(Some("Y"));
    source.slow(SECOND);

    let mut long = cache.changes(0);

    sleep(SECOND / 2).await;
    assert_eq!(ready(&mut long), [] as [&str; 0]);
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(None, None, 0, "Ok(Y)"),
        "the read joins the load"
    );
    assert_eq!(ready(&mut long), ["Ok(Y)"]);
}

// Case 7: an invalidation of a followed key that is not failing.
// Model: rows 4, 9 and 12, rule F.
#[tokio::test(start_paused = true)]
async fn an_invalidated_followed_key_tells_nothing_until_its_next_value() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CARD, 100);
    let mut long = cache.changes(0);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    assert_eq!(ready(&mut long), ["Ok(Y)"]);
    source.set(Some("Z"));
    source.slow(SECOND);
    cache.invalidate(&0);
    assert_eq!(ready(&mut long), [] as [&str; 0], "the invalidation");
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(None, None, 1, "Ok(Z)")
    );
    assert_eq!(ready(&mut long), ["Ok(Z)"]);
}

// Case 7b: an invalidation of a followed key that fails with Y kept: no value is served, and the failure is told.
// Model: rows 4, 12 and 16, rule F.
#[tokio::test(start_paused = true)]
async fn an_invalidated_followed_key_that_fails_tells_the_failure() {
    let (source, cache, mut long) = x_then_y_then_down(CARD).await;

    assert_eq!(ready(&mut long), ["Ok(Y)"], "before the invalidation");
    cache.invalidate(&0);
    assert_eq!(ready(&mut long), ["Err(down)"], "nothing served");
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Err(down)"), None, 1, "Err(down)")
    );
}

// Case 8: Y kept and followed, a reload running, the key invalidated during it, and that orphan fails.
// Model: rows 12 and 18, rule F.
#[tokio::test(start_paused = true)]
async fn an_orphan_that_fails_tells_the_failure() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CARD, 100);
    let mut long = cache.changes(0);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    assert_eq!(ready(&mut long), ["Ok(Y)"]);
    source.set(None);
    source.slow(SECOND);

    let refresh = cache.refresh(0);

    sleep(SECOND / 2).await;
    cache.invalidate(&0);
    assert_eq!(ready(&mut long), [] as [&str; 0], "the invalidation");
    assert!(refresh.await.is_err());
    assert_eq!(ready(&mut long), ["Err(down)"]);
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Err(down)"), None, 1, "Err(down)")
    );
}

// Case 9: a followed key past the capacity.
// Model: rows 9 and 19, rule F.
#[tokio::test(start_paused = true)]
async fn a_followed_key_past_the_capacity_tells_its_value() {
    let source = Arc::new(Source::default());
    let cache = make(&source, CARD, 1);
    let mut long = cache.changes(0);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    source.set(Some("W"));
    cache.get(1).await.unwrap();
    cache.get(2).await.unwrap();
    assert_eq!(ready(&mut long), ["Ok(Y)"]);
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Ok(Y)"), Some("Ok(Y)"), 0, "Ok(Y)"),
        "never evicted"
    );
}

// Case 10: a followed value kept for no time, not failing.
// Model: Age, rows 4, 9 and 15, rule F.
#[tokio::test(start_paused = true)]
async fn a_followed_value_kept_for_no_time_is_told() {
    let source = Arc::new(Source::default());
    let cache = make(&source, COALESCE, 100);
    let mut long = cache.changes(0);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    assert_eq!(ready(&mut long), ["Ok(Y)"]);
    assert_eq!(
        moment(&cache, &source).await,
        Moment::new(Some("Ok(Y)"), None, 1, "Ok(Y)"),
        "a read loads again"
    );
}

// Case C: a composite of two keys, as Hangar's containers and apps, the apps failing with Y kept: what two opening
// followers are told is what the route reads.
// Model: rows 1, 2, 9 and 16, rule F.
#[tokio::test(start_paused = true)]
async fn a_composite_of_followed_keys_is_told_what_its_route_reads() {
    let (_apps_source, apps, _apps_long) = x_then_y_then_down(CARD).await;
    let source = Arc::new(Source::default());
    let containers = make(&source, CONTAINERS, 100);
    let _long = containers.changes(0);

    source.set(Some("c1"));
    containers.get(0).await.unwrap();

    let told = (
        containers.changes(0).next().now_or_never().map(show),
        apps.changes(0).next().now_or_never().map(show),
    );
    let read = (
        show(Some(containers.get(0).await)),
        show(Some(apps.get(0).await)),
    );

    assert_eq!(told, (Some(read.0), Some(read.1)));
}

/// A source down for 2 h, then back: what a long follower is told after `Ok(Y)`, with the time since the failure, and
/// the loads over the whole run.
async fn down_for_two_hours(policy: Policy) -> (Vec<(u64, String)>, usize) {
    let source = Arc::new(Source::default());
    let cache = make(&source, policy, 100);
    let mut follower = cache.changes(0);

    source.set(Some("Y"));
    cache.get(0).await.unwrap();
    assert_eq!(show(follower.next().await), "Ok(Y)");

    let start = Instant::now();

    source.set(None);
    assert!(cache.refresh(0).await.is_err());

    let long = Logged::new(follower, start);

    sleep(7200 * SECOND).await;
    source.set(Some("Y"));
    sleep(700 * SECOND).await;

    (long.told(), source.loads())
}

// Case 12, a card: its value is served for the whole outage.
// Model: Wait, rows 2, 16 and 15, rule F.
#[tokio::test(start_paused = true)]
async fn a_card_down_for_two_hours_tells_nothing() {
    assert_eq!(down_for_two_hours(CARD).await, (Vec::new(), 138));
}

// Case 12, the containers: their value expires 180 s after its last load.
// Model: Age, Wait, rows 15, 16 and 22, rule F.
#[tokio::test(start_paused = true)]
async fn the_containers_down_for_two_hours_tell_the_failure_as_their_value_expires_then_their_return()
 {
    assert_eq!(
        down_for_two_hours(CONTAINERS).await,
        (
            vec![(180, "Err(down)".to_owned()), (7203, "Ok(Y)".to_owned())],
            138
        )
    );
}
