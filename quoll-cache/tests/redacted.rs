//! The URL of a load's error shows without its query wherever the error goes: in the `WARN` of a failure no reader
//! waits for, through another cache, and to its reader, whatever the error's type. The tests are alone in their
//! binary, each with its subscriber, as in `warn.rs`.

use std::error::Error as StdError;
use std::fmt;
use std::io::Write;
use std::sync::{Arc, Mutex};

use quoll_cache::Cache;
use tokio::sync::watch;
use tracing_subscriber::util::SubscriberInitExt;

/// A URL with its key in its query, on a port where nothing listens.
const URL: &str = "http://127.0.0.1:1/today?city=paris&key=s3cret";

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

/// The loads ended, each counted once its error is made. The cache logs a failure before the test's task runs again:
/// the test runs on one thread, and the load's task logs it in the poll its loader returns in.
type Ended = Arc<watch::Sender<u32>>;

/// What `cache` logs of a failure of its load that no reader waits for.
async fn warned(cache: &Cache<String>, ended: &Ended) -> String {
    let logs = Logs::default();
    let writer = logs.clone();
    let _logging = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish()
        .set_default();
    let before = *ended.borrow();

    drop(cache.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count > before)
        .await
        .unwrap();

    logs.text()
}

/// Checks that `log` shows the URL's path and nothing of its query.
fn stripped(case: &str, log: &str) {
    assert!(log.contains(" WARN "), "{case}: {log}");
    assert!(
        log.contains("http://127.0.0.1:1/today"),
        "{case}, with the cause: {log}"
    );
    assert!(
        !log.contains("s3cret") && !log.contains("city=paris"),
        "{case}: {log}"
    );
}

async fn fetched() -> Result<String, reqwest::Error> {
    reqwest::get(URL).await?.text().await
}

async fn chained() -> Result<String, reqwest_middleware::Error> {
    let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new()).build();

    Ok(client.get(URL).send().await?.text().await?)
}

/// An app's error that holds a reqwest error as its source, or the error of another cache.
#[derive(Debug)]
struct Wrapped<E> {
    message: &'static str,
    cause: E,
}

impl<E: fmt::Display> fmt::Display for Wrapped<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.message {
            "" => self.cause.fmt(f),
            message => f.write_str(message),
        }
    }
}

impl<E: StdError + 'static> StdError for Wrapped<E> {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.cause)
    }
}

#[tokio::test]
async fn the_warn_of_a_reqwest_error_shows_its_url_without_its_query() {
    let ended = Ended::default();
    let loads = Cache::builder().source(&ended);
    let bare: Cache<String> = loads.build(|ended: Ended, _| async move {
        let got = fetched().await;

        ended.send_modify(|count| *count += 1);
        got
    });
    let middleware: Cache<String> = loads.build(|ended: Ended, _| async move {
        let got = chained().await;

        ended.send_modify(|count| *count += 1);
        got
    });
    let wrapped: Cache<String> = loads.build(|ended: Ended, _| async move {
        let got = fetched().await.map_err(|cause| Wrapped {
            message: "the forecast failed",
            cause,
        });

        ended.send_modify(|count| *count += 1);
        got
    });

    for (case, cache) in [
        ("bare", bare),
        ("middleware", middleware),
        ("wrapped", wrapped),
    ] {
        stripped(case, &warned(&cache, &ended).await);
    }
}

#[tokio::test]
async fn the_error_of_another_cache_is_stripped_already() {
    let forecast: Cache<String> = Cache::builder().build(|(), _| fetched());
    let ended = Ended::default();
    let pages = Cache::builder().source(&(forecast, Arc::clone(&ended)));
    let passed_on: Cache<String> =
        pages.build(|(forecast, ended): (Cache<String>, Ended), _| async move {
            let got = forecast.get().await;

            ended.send_modify(|count| *count += 1);
            got
        });
    let shown: Cache<String> =
        pages.build(|(forecast, ended): (Cache<String>, Ended), _| async move {
            let got = forecast
                .get()
                .await
                .map_err(|cause| Wrapped { message: "", cause });

            ended.send_modify(|count| *count += 1);
            got
        });
    let quiet: Cache<String> =
        pages.build(|(forecast, ended): (Cache<String>, Ended), _| async move {
            let got = forecast.get().await.map_err(|cause| Wrapped {
                message: "the page failed",
                cause,
            });

            ended.send_modify(|count| *count += 1);
            got
        });

    for (case, cache) in [("passed on", passed_on), ("shown", shown), ("quiet", quiet)] {
        stripped(case, &warned(&cache, &ended).await);
    }
}

#[tokio::test]
async fn a_reader_gets_the_error_stripped() {
    let forecast: Cache<String> = Cache::builder().build(|(), _| fetched());
    let error = forecast.get().await.unwrap_err();
    let text = error.to_string();

    assert!(text.contains("http://127.0.0.1:1/today"), "{text}");
    assert!(!text.contains("s3cret"), "{text}");

    let debug = format!("{error:?}");

    assert!(!debug.contains("s3cret"), "{debug}");

    // The loader's error as it gave it, for the app's own code.
    let reqwest = error
        .downcast_ref::<reqwest::Error>()
        .expect("its type kept");

    assert_eq!(reqwest.url().map(reqwest::Url::as_str), Some(URL));
}

async fn fetched_anyhow() -> anyhow::Result<String> {
    Ok(reqwest::get(URL).await?.text().await?)
}

#[tokio::test]
async fn a_reqwest_error_in_anyhow_is_stripped() {
    let ended = Ended::default();
    let cache: Cache<String> =
        Cache::builder()
            .source(&ended)
            .build(|ended: Ended, _| async move {
                let got = fetched_anyhow().await;

                ended.send_modify(|count| *count += 1);
                got
            });

    stripped("anyhow, warn", &warned(&cache, &ended).await);

    let error = cache.get().await.unwrap_err();
    let text = format!("{error} {error:?}");

    assert!(text.contains("http://127.0.0.1:1/today"), "{text}");
    assert!(!text.contains("s3cret"), "the reader's error: {text}");
}
