//! A failure that no reader waits for is logged at `WARN`. The tests are alone in their binary, each with its
//! subscriber: tracing keeps whether a callsite is enabled for the whole process, and the tests of other files, which
//! run with no subscriber, would turn it off.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quoll_cache::{Cache, Expiry, One, Policy};
use tokio::sync::watch;
use tokio::time::{Instant, advance, sleep};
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

// Model: row 16.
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

// A failure while a value is served is no change for a follower: the `WARN` alone shows it.
// Model: rows 9 and 16, rule F.
#[tokio::test(start_paused = true)]
async fn a_failure_while_a_value_is_served_is_logged_at_warn_and_tells_a_follower_nothing() {
    let logs = Logs::default();
    let _logged = logging(&logs);
    let ended = Arc::new(watch::Sender::new(0));
    // The first load gives a value, and each one after fails.
    let value: Cache<u32> = Cache::builder()
        .source(&ended)
        .expire_after(Policy::fresh(10 * SECOND).stale(Duration::MAX))
        .build(|ended: Arc<watch::Sender<u32>>, _| async move {
            sleep(SECOND).await;
            ended.send_modify(|count| *count += 1);
            match *ended.borrow() {
                1 => Ok(1),
                _ => Err("the source is down".to_owned()),
            }
        });
    let mut changes = value.changes();

    assert_eq!(changes.next().await.map(Result::ok), Some(Some(1)));
    // The reload of a followed value, 9 s after its load, fails a second later.
    ended
        .subscribe()
        .wait_for(|count| *count >= 2)
        .await
        .unwrap();
    assert!(
        logs.text().contains("WARN") && logs.text().contains("the source is down"),
        "{}",
        logs.text()
    );
    assert!(
        tokio::time::timeout(600 * SECOND, changes.next())
            .await
            .is_err(),
        "the value is still served"
    );
    assert_eq!(value.get().await.ok(), Some(1));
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

// Model: Wait, rows 2 and 16.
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

/// A policy that needs a value: it panics with none.
struct NeedsValue;

impl Expiry<u32> for NeedsValue {
    fn policy(&self, _: &One, value: Option<&u32>) -> Policy {
        assert!(value.is_some(), "the expiry needs a value");
        Policy::fresh(60 * SECOND)
    }
}

// An `Expiry` that panics when it is asked with no value is logged at `WARN`, and its reader keeps the load's error.
// Model: row 17, an `Expiry` that panics.
#[tokio::test(start_paused = true)]
async fn an_expiry_that_panics_with_no_value_is_logged_at_warn() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let value: Cache<u32> = Cache::builder()
        .expire_after(NeedsValue)
        .build(|(), _| async { Err::<u32, _>("the source is down".to_owned()) });
    let error = value.get().await.unwrap_err();

    assert!(!error.is_panic());
    assert_eq!(error.to_string(), "the source is down");
    assert!(
        logs.text().contains("WARN")
            && logs
                .text()
                .contains("the expiry of a key with no value panicked: a key with no value retries as with no expire_after"),
        "{}",
        logs.text()
    );
}

// Model: row 17.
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

// Model: row 16.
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

// Model: Reload time, row 16.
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
    // The warm reload at 9 s fails: the next one waits its wait of zero, raised to the 100 ms of every warm reload.
    ended
        .subscribe()
        .wait_for(|count| *count >= 2)
        .await
        .unwrap();
    assert!(logs.text().contains("retry_in=100ms"), "{}", logs.text());
}

// Model: row 16.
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

/// What makes a value load with no reader, after its first load.
#[derive(Clone, Copy)]
enum Trigger {
    /// Nothing: a warm reload or a stale read fails on its own.
    None,
    /// A refresh nobody awaits, at this time.
    Refresh(Duration),
    /// A `refresh_after(30 s)` window, then a refresh nobody awaits, at this time.
    WindowThenRefresh(Duration),
}

/// What a run of a value saw: its first load gives 1, and each load after fails at once.
struct Seen {
    /// The `retry_in` of each `WARN`, `None` where it has none.
    retry_in: Vec<Option<String>>,
    /// When each failing load started, in whole seconds from the first load.
    failing: Vec<u64>,
    /// The reads that got the error.
    read_errors: u32,
}

impl Seen {
    fn retry_in(&self, first: usize) -> Vec<Option<&str>> {
        self.retry_in
            .iter()
            .take(first)
            .map(Option::as_deref)
            .collect()
    }

    fn failing(&self, first: usize) -> &[u64] {
        &self.failing[..first.min(self.failing.len())]
    }
}

/// Runs a value of `policy` until `horizon`, read every `reads` or never after its first read, and loaded with no
/// reader by `trigger`.
async fn run(policy: Policy, trigger: Trigger, reads: Option<Duration>, horizon: Duration) -> Seen {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let start = Instant::now();
    let loads: Arc<Mutex<Vec<Duration>>> = Arc::default();
    let value: Cache<u32> = Cache::builder().source(&loads).expire_after(policy).build(
        move |loads: Arc<Mutex<Vec<Duration>>>, _| async move {
            let mut loads = loads.lock().unwrap();

            loads.push(start.elapsed());

            match loads.len() {
                1 => Ok(1),
                _ => Err("connection refused".to_owned()),
            }
        },
    );

    value.get().await.unwrap();

    let end = start + horizon;
    let mut triggered = false;
    let mut read_errors = 0;

    while Instant::now() < end {
        let due = match trigger {
            Trigger::None => None,
            Trigger::Refresh(at) | Trigger::WindowThenRefresh(at) => Some(start + at),
        };

        if let Some(due) = due
            && !triggered
            && Instant::now() >= due
        {
            triggered = true;

            if let Trigger::WindowThenRefresh(_) = trigger {
                value.refresh_after(30 * SECOND);
            }

            drop(value.refresh());
        }

        match reads {
            Some(every) => {
                if value.get().await.is_err() {
                    read_errors += 1;
                }

                sleep(every).await;
            }
            None => {
                let next = due.filter(|_| !triggered).unwrap_or(end);

                tokio::time::sleep_until(next.min(end)).await;
            }
        }
    }

    // A load that started at the end logs in its first poll.
    tokio::task::yield_now().await;

    let text = logs.text();
    let retry_in = text
        .lines()
        .filter(|line| line.contains("WARN"))
        .map(|line| {
            let (_, after) = line.split_once("retry_in=")?;

            after.split_whitespace().next().map(str::to_owned)
        })
        .collect();
    let failing = loads
        .lock()
        .unwrap()
        .iter()
        .skip(1)
        .map(Duration::as_secs)
        .collect();

    Seen {
        retry_in,
        failing,
        read_errors,
    }
}

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

// Model: Wait, row 16.
#[tokio::test(start_paused = true)]
async fn a_warm_value_that_fails_with_no_reader_logs_each_wait_of_its_warm_reload() {
    for policy in [
        Policy::fresh(MINUTE).warm(),
        Policy::fresh(MINUTE).stale(HOUR).warm(),
    ] {
        let seen = run(policy, Trigger::None, None, 2 * MINUTE).await;

        assert_eq!(seen.retry_in.len(), 6);
        assert_eq!(
            seen.retry_in(4),
            [Some("2s"), Some("4s"), Some("8s"), Some("16s")]
        );
        assert_eq!(seen.failing, [54, 56, 60, 68, 84, 116]);
    }
}

// Model: rows 4 and 16.
#[tokio::test(start_paused = true)]
async fn a_warm_value_read_each_second_logs_the_waits_of_its_warm_reloads_alone() {
    let seen = run(
        Policy::fresh(MINUTE).warm(),
        Trigger::None,
        Some(SECOND),
        2 * MINUTE,
    )
    .await;

    // Past `fresh`, each read loads and gets the error: no `WARN`.
    assert_eq!(seen.retry_in(4), [Some("2s"), Some("4s")]);
    assert_eq!(seen.failing.len(), 62);
    assert_eq!(seen.failing(6), [54, 56, 60, 61, 62, 63]);
    assert_eq!(seen.read_errors, 60);
}

// Model: Reload time, row 16.
#[tokio::test(start_paused = true)]
async fn a_warm_value_with_a_retry_of_zero_retries_ten_times_a_second() {
    let policy = Policy::fresh(MINUTE).warm().retry(Duration::ZERO);
    let alone = run(policy, Trigger::None, None, 2 * MINUTE).await;

    assert_eq!(alone.retry_in(3), [Some("100ms"); 3]);
    assert_eq!(
        alone.failing(11),
        [54, 54, 54, 54, 54, 54, 54, 54, 54, 54, 55]
    );
    assert_eq!(alone.failing.len(), 661, "every 100 ms from 54 s to 2 min");
}

// Model: rows 6 and 16.
#[tokio::test(start_paused = true)]
async fn a_stale_value_whose_refresh_fails_with_no_read_logs_no_retry_in() {
    let policy = Policy::fresh(MINUTE).stale(HOUR);

    for at in [100 * SECOND, 10 * SECOND] {
        let seen = run(policy, Trigger::Refresh(at), None, 2 * HOUR).await;

        assert_eq!(seen.retry_in, [None], "nothing loads it but a read");
        assert_eq!(
            seen.failing,
            [at.as_secs()],
            "and nothing loads it in two hours"
        );
    }
}

// Model: Wait, rows 2 and 16.
#[tokio::test(start_paused = true)]
async fn a_stale_value_read_each_second_logs_no_retry_in_while_its_stale_reads_back_off() {
    let policy = Policy::fresh(MINUTE).stale(HOUR);
    let refreshed = run(
        policy,
        Trigger::Refresh(100 * SECOND),
        Some(SECOND),
        300 * SECOND,
    )
    .await;

    assert_eq!(refreshed.retry_in(4), [None; 4]);
    assert_eq!(refreshed.retry_in.len(), 9);
    assert_eq!(refreshed.failing(6), [60, 62, 66, 74, 90, 100]);

    let read = run(policy, Trigger::None, Some(SECOND), 300 * SECOND).await;

    assert_eq!(read.retry_in(4), [None; 4]);
    assert_eq!(read.retry_in.len(), 8);
    assert_eq!(read.failing(6), [60, 62, 66, 74, 90, 122]);
}

// Model: rows 2 and 16.
#[tokio::test(start_paused = true)]
async fn a_stale_value_read_every_ten_minutes_logs_no_retry_in() {
    let seen = run(
        Policy::fresh(MINUTE).stale(HOUR),
        Trigger::Refresh(100 * SECOND),
        Some(600 * SECOND),
        2 * HOUR,
    )
    .await;

    assert_eq!(seen.retry_in(4), [None; 4]);
    assert_eq!(seen.retry_in.len(), 6);
    assert_eq!(seen.failing.len(), 11);
    assert_eq!(seen.failing(6), [600, 1200, 1800, 2400, 3000, 3600]);
    assert_eq!(seen.read_errors, 5);
}

// Model: Wait, rows 2 and 16.
#[tokio::test(start_paused = true)]
async fn a_stale_value_with_a_retry_of_zero_logs_no_retry_in() {
    let policy = Policy::fresh(MINUTE).stale(HOUR).retry(Duration::ZERO);
    let alone = run(policy, Trigger::Refresh(100 * SECOND), None, 2 * HOUR).await;

    assert_eq!(alone.retry_in, [None]);
    assert_eq!(alone.failing, [100]);

    let read = run(
        policy,
        Trigger::Refresh(100 * SECOND),
        Some(SECOND),
        300 * SECOND,
    )
    .await;

    assert_eq!(read.retry_in(4), [None; 4]);
    assert_eq!(read.retry_in.len(), 240, "a load per read, as `retry` says");
    assert_eq!(read.failing(6), [60, 61, 62, 63, 64, 65]);
}

// Model: rows 7 and 16.
#[tokio::test(start_paused = true)]
async fn a_window_logs_the_wait_until_its_end() {
    for (policy, at) in [
        (Policy::fresh(MINUTE).stale(HOUR), 100_u64),
        (Policy::fresh(MINUTE), 10),
    ] {
        let seen = run(
            policy,
            Trigger::WindowThenRefresh(Duration::from_secs(at)),
            None,
            2 * HOUR,
        )
        .await;

        assert_eq!(seen.retry_in, [Some("30s".to_owned()), None]);
        assert_eq!(seen.failing, [at, at + 30], "the window's load at its end");
    }
}

// Model: row 16.
#[tokio::test(start_paused = true)]
async fn a_value_past_its_stale_window_or_fresh_only_logs_no_retry_in() {
    let past = run(
        Policy::fresh(10 * SECOND).stale(10 * SECOND),
        Trigger::Refresh(30 * SECOND),
        None,
        2 * MINUTE,
    )
    .await;

    assert_eq!(past.retry_in, [None]);
    assert_eq!(past.failing, [30]);

    let fresh = Policy::fresh(MINUTE);
    let alone = run(fresh, Trigger::Refresh(10 * SECOND), None, 2 * HOUR).await;

    assert_eq!(alone.retry_in, [None]);
    assert_eq!(alone.failing, [10]);

    let read = run(
        fresh,
        Trigger::Refresh(10 * SECOND),
        Some(SECOND),
        300 * SECOND,
    )
    .await;

    assert_eq!(
        read.retry_in,
        [None],
        "each read past `fresh` gets the error"
    );
    assert_eq!(read.failing.len(), 241);
    assert_eq!(read.failing(6), [10, 60, 61, 62, 63, 64]);
    assert_eq!(read.read_errors, 240);
}

// Model: Wait, row 2.
#[tokio::test(start_paused = true)]
async fn a_value_fresh_for_no_time_waits_two_seconds_between_its_stale_reloads() {
    let millisecond = Some(Duration::from_millis(1));
    let stale = Policy::fresh(Duration::ZERO).stale(HOUR);
    let read = run(stale, Trigger::None, millisecond, MINUTE).await;

    // Read a thousand times a second.
    assert_eq!(read.retry_in(4), [None; 4]);
    assert_eq!(read.retry_in.len(), 30);
    assert_eq!(read.failing(6), [0, 2, 4, 6, 8, 10]);

    let patient = run(stale.retry(10 * SECOND), Trigger::None, millisecond, MINUTE).await;

    assert_eq!(
        patient.retry_in.len(),
        6,
        "`retry` counts below `fresh` too"
    );
    assert_eq!(patient.failing, [0, 10, 20, 30, 40, 50]);

    let alone = run(stale, Trigger::Refresh(10 * SECOND), None, 2 * HOUR).await;

    assert_eq!(alone.retry_in, [None]);
    assert_eq!(alone.failing, [10]);
}

// Model: Wait.
#[tokio::test(start_paused = true)]
async fn a_value_fresh_for_less_than_its_retry_waits_its_retry() {
    let millisecond = Some(Duration::from_millis(1));
    let short = run(
        Policy::fresh(SECOND).stale(HOUR),
        Trigger::None,
        millisecond,
        MINUTE,
    )
    .await;

    assert_eq!(short.retry_in(4), [None; 4]);
    assert_eq!(short.retry_in.len(), 30);
    assert_eq!(short.failing(6), [1, 3, 5, 7, 9, 11]);

    let long = run(
        Policy::fresh(MINUTE).stale(HOUR).retry(600 * SECOND),
        Trigger::None,
        Some(SECOND),
        1800 * SECOND,
    )
    .await;

    assert_eq!(
        long.retry_in(4),
        [None; 3],
        "a `retry` above `fresh` is kept"
    );
    assert_eq!(long.failing, [60, 660, 1260]);
}

// Model: rows 6 and 16.
#[tokio::test(start_paused = true)]
async fn a_failure_with_a_refresh_asked_during_its_load_logs_a_retry_in_of_zero() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let ended = Arc::new(watch::Sender::new(0));
    let value: Cache<u32> = Cache::builder()
        .source(&ended)
        .expire_after(Policy::fresh(MINUTE))
        .build(|ended: Arc<watch::Sender<u32>>, _| async move {
            sleep(SECOND).await;
            ended.send_modify(|count| *count += 1);
            match *ended.borrow() {
                1 => Ok(1),
                _ => Err("the source is down".to_owned()),
            }
        });

    value.get().await.unwrap();
    drop(value.refresh());
    // Asked during the load that fails: it starts as that load ends.
    tokio::task::yield_now().await;
    drop(value.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count >= 2)
        .await
        .unwrap();
    assert!(logs.text().contains("retry_in=0ns"), "{}", logs.text());
}

// Model: `max_capacity(0)`.
#[test]
fn a_cache_of_no_key_is_logged_at_warn_as_it_is_built() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    let builder = Cache::builder().max_capacity(0);

    assert!(!logs.text().contains("WARN"), "{}", logs.text());

    let _keys: Cache<u32, u32> = builder.build(|(), key: u32| async move { Ok::<_, String>(key) });

    assert!(
        logs.text().contains("WARN")
            && logs.text().contains(
                "max_capacity(0): this cache keeps the values of its followed keys alone"
            ),
        "{}",
        logs.text()
    );
}

// Model: rows 2, 6 and 16.
#[tokio::test(start_paused = true)]
async fn the_failure_of_a_load_a_get_with_gave_is_not_logged_but_the_caches_own_is() {
    let logs = Logs::default();
    let _logging = logging(&logs);
    // The loads ended, the read's and the cache's: each logs or not in the poll it ends in, before this task runs.
    let ended = Arc::new(watch::Sender::new(0));
    let value: Cache<u32> = Cache::builder()
        .source(&ended)
        .expire_after(Policy::fresh(10 * SECOND).stale(60 * SECOND))
        .build(|ended: Arc<watch::Sender<u32>>, _| async move {
            ended.send_modify(|count| *count += 1);
            Err::<u32, _>("the cache's own load failed".to_owned())
        });

    assert_eq!(
        value.get_with(async { Ok::<_, String>(1) }).await.ok(),
        Some(1)
    );

    // Stale: the read gets the value at once, and its own load fails with no reader.
    advance(30 * SECOND).await;

    let own = {
        let ended = Arc::clone(&ended);

        async move {
            sleep(SECOND).await;
            ended.send_modify(|count| *count += 1);
            Err::<u32, _>("the read's own load failed".to_owned())
        }
    };

    assert_eq!(value.get_with(own).await.ok(), Some(1));
    ended
        .subscribe()
        .wait_for(|count| *count >= 1)
        .await
        .unwrap();
    assert!(!logs.text().contains("WARN"), "{}", logs.text());

    // A refresh that nobody awaits runs the cache's own load, whose failure is logged.
    drop(value.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count >= 2)
        .await
        .unwrap();
    assert!(
        logs.text().contains("WARN") && logs.text().contains("the cache's own load failed"),
        "{}",
        logs.text()
    );
    assert!(
        !logs.text().contains("the read's own load failed"),
        "{}",
        logs.text()
    );
}
