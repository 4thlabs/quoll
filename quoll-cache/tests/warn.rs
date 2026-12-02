//! A failure that no reader waits for is logged at `WARN`. The tests are alone in their binary, each with its
//! subscriber: tracing keeps whether a callsite is enabled for the whole process, and the tests of other files, which
//! run with no subscriber, would turn it off.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quoll_cache::{Cache, Policy};
use tokio::sync::watch;
use tokio::time::{Instant, sleep};
use tracing_subscriber::util::SubscriberInitExt;

const SECOND: Duration = Duration::from_secs(1);

/// What the tests' subscriber writes.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_failure_no_reader_waits_for_is_logged_at_warn() {
    let logs = Logs::default();
    let writer = logs.clone();
    let _default = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish()
        .set_default();
    // The loads ended. The cache logs a failure before this test's task runs again: the test runs on one thread, and
    // the load's task logs it in the poll its loader returns in.
    let ended = Arc::new(watch::Sender::new(0));
    // The first load fails, the second gives a value, and each one after fails.
    let value: Cache<u32> = Cache::builder()
        .source(&ended)
        .expire_after(Policy::fresh(10 * SECOND).stale(60 * SECOND).warm())
        .build(|ended: Arc<watch::Sender<u32>>, _| async move {
            sleep(SECOND).await;
            ended.send_modify(|count| *count += 1);
            match *ended.borrow() {
                2 => Ok(1),
                _ => Err("the source is down".to_owned()),
            }
        });

    assert!(value.get().await.is_err());
    assert!(
        !logs.text().contains("WARN"),
        "its reader got it: {}",
        logs.text()
    );

    value.get().await.unwrap();
    // The warm reload starts 9 s after the second load ends, and fails a second later.
    ended
        .subscribe()
        .wait_for(|count| *count >= 3)
        .await
        .unwrap();
    assert!(
        logs.text().contains("WARN") && logs.text().contains("the source is down"),
        "{}",
        logs.text()
    );
    assert!(
        logs.text().contains("retry_in=2s"),
        "the wait before the next try: {}",
        logs.text()
    );
}

/// Logs to `logs` in this thread, until the guard is dropped.
fn logging(logs: &Logs) -> tracing::subscriber::DefaultGuard {
    let writer = logs.clone();

    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish()
        .set_default()
}

#[tokio::test(start_paused = true)]
async fn a_source_that_fails_at_once_is_asked_five_times_in_its_first_minute_whatever_the_reads() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let loads = Arc::new(watch::Sender::new(0));
    // An informer: the first load gives a value, and each one after fails at once.
    let value: Cache<u32> = Cache::builder()
        .source(&loads)
        .expire_after(Policy::fresh(600 * SECOND).stale(Duration::MAX).warm())
        .build(|loads: Arc<watch::Sender<u32>>, _| async move {
            loads.send_modify(|count| *count += 1);
            match *loads.borrow() {
                1 => Ok(1),
                _ => Err("connection refused".to_owned()),
            }
        });
    let tried = || (*loads.borrow() - 1, logs.text().matches(" WARN ").count());

    value.get().await.unwrap();
    // The warm reload at 540 s is the first to fail. From then on, a thousand reads a second.
    sleep(540 * SECOND).await;

    let down = Instant::now();
    let mut first_minute = None;

    while down.elapsed() < 120 * SECOND {
        assert_eq!(value.get().await.ok(), Some(1), "fresh, then stale");
        if first_minute.is_none() && down.elapsed() >= 60 * SECOND {
            first_minute = Some(tried());
        }

        sleep(Duration::from_millis(1)).await;
    }

    assert_eq!(
        first_minute,
        Some((5, 5)),
        "at 540, 542, 546, 554 and 570 s"
    );
    assert_eq!(
        tried(),
        (6, 6),
        "then at 602 s: a stale read starts nothing in the wait"
    );
}

#[tokio::test(start_paused = true)]
async fn the_failure_of_a_key_that_keeps_no_value_has_no_retry_in() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let ended = Arc::new(watch::Sender::new(0));
    let value: Cache<u32> =
        Cache::builder()
            .source(&ended)
            .build(|ended: Arc<watch::Sender<u32>>, _| async move {
                ended.send_modify(|count| *count += 1);
                Err::<u32, _>("the source is down".to_owned())
            });

    // A refresh nobody awaits, of a value never loaded: no load waits after it.
    drop(value.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count >= 1)
        .await
        .unwrap();
    assert!(
        logs.text().contains("the source is down"),
        "{}",
        logs.text()
    );
    assert!(!logs.text().contains("retry_in"), "{}", logs.text());
}

#[tokio::test(start_paused = true)]
async fn the_failure_of_a_value_that_nothing_reloads_alone_has_no_retry_in() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let ended = Arc::new(watch::Sender::new(0));
    // The first load gives a value, and each one after fails.
    let value: Cache<u32> = Cache::builder()
        .source(&ended)
        .expire_after(Policy::fresh(60 * SECOND))
        .build(|ended: Arc<watch::Sender<u32>>, _| async move {
            ended.send_modify(|count| *count += 1);
            match *ended.borrow() {
                1 => Ok(1),
                _ => Err("the source is down".to_owned()),
            }
        });

    value.get().await.unwrap();
    // A refresh nobody awaits: neither warm nor read stale, the value is loaded again only by a reader.
    drop(value.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count >= 2)
        .await
        .unwrap();
    assert!(
        logs.text().contains("the source is down"),
        "{}",
        logs.text()
    );
    assert!(!logs.text().contains("retry_in"), "{}", logs.text());
}

/// A value whose first load gives 1, and each load after fails, counted once it ended.
fn first_then_down(ended: &Arc<watch::Sender<u32>>, policy: Policy) -> Cache<u32> {
    Cache::builder().source(ended).expire_after(policy).build(
        |ended: Arc<watch::Sender<u32>>, _| async move {
            ended.send_modify(|count| *count += 1);
            match *ended.borrow() {
                1 => Ok(1),
                _ => Err("the source is down".to_owned()),
            }
        },
    )
}

#[tokio::test(start_paused = true)]
async fn a_warm_value_with_a_retry_of_zero_logs_the_wait_of_its_warm_reload() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let ended = Arc::new(watch::Sender::new(0));
    let value = first_then_down(
        &ended,
        Policy::fresh(10 * SECOND).warm().retry(Duration::ZERO),
    );

    value.get().await.unwrap();
    // The warm reload at 9 s fails: the next one waits 9/10 of `fresh` again.
    ended
        .subscribe()
        .wait_for(|count| *count >= 2)
        .await
        .unwrap();
    assert!(logs.text().contains("retry_in=9s"), "{}", logs.text());
}

#[tokio::test(start_paused = true)]
async fn the_failure_of_a_value_past_its_stale_window_has_no_retry_in() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let ended = Arc::new(watch::Sender::new(0));
    let value = first_then_down(&ended, Policy::fresh(10 * SECOND).stale(10 * SECOND));

    value.get().await.unwrap();
    // At 30 s, a refresh nobody awaits: the next read waits for its load, as the value is no longer stale.
    sleep(30 * SECOND).await;
    drop(value.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count >= 2)
        .await
        .unwrap();
    assert!(
        logs.text().contains("the source is down"),
        "{}",
        logs.text()
    );
    assert!(!logs.text().contains("retry_in"), "{}", logs.text());
}

/// A key whose `Drop` panics once its flag is set. Its id alone makes it.
#[derive(Clone)]
struct Loud(u32, Arc<std::sync::atomic::AtomicBool>);

impl PartialEq for Loud {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for Loud {}

impl std::hash::Hash for Loud {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl Drop for Loud {
    fn drop(&mut self) {
        if self.1.swap(false, std::sync::atomic::Ordering::SeqCst) {
            panic!("the key's drop broke");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_drop_of_an_evicted_key_that_panics_is_logged_at_warn() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let breaks = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cache: Cache<u32, Loud> = Cache::builder()
        .max_capacity(1)
        .build(|(), key: Loud| async move { Ok::<_, String>(key.0) });

    cache.get(Loud(1, Arc::clone(&breaks))).await.unwrap();
    breaks.store(true, std::sync::atomic::Ordering::SeqCst);

    // The key 2 evicts the key 1, whose last copy the cache drops.
    assert_eq!(cache.get(Loud(2, Arc::default())).await.ok(), Some(2));
    assert!(
        logs.text().contains("WARN")
            && logs
                .text()
                .contains("the drop of a cached key or value panicked"),
        "{}",
        logs.text()
    );
}
