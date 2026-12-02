//! A failure that no reader waits for is logged at `WARN`. The test is alone in its binary: tracing keeps whether a
//! callsite is enabled for the whole process, and the tests of other files, which run with no subscriber, would turn it
//! off.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quoll_cache::{Cache, Policy};
use tokio::sync::watch;
use tokio::time::sleep;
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
    // The warm reload starts 10 s after the second load ends, and fails a second later.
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
}
