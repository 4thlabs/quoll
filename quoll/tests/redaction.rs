//! The family of the errors that hold a secret in their text, and every place quoll and quoll-cache show one: a row
//! for each way an app makes the error, and in each row, a column for each place it is read or logged. Every cell shows
//! the cause, its host, and no credential, no query and no fragment of a URL. The one control, a token written outside
//! any URL that is not a `Bearer` token, shows as it is: the app keeps it out of its errors.
//!
//! The rows run in a server with or without `client`. The calls of quoll's client need `client`. Each test has its
//! own subscriber, on the one thread of its runtime, where the cache's worker logs too.

#![cfg(feature = "server")]

use std::error::Error as StdError;
use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::response::IntoResponse;
use quoll_cache::Cache;
use tokio::sync::watch;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::util::SubscriberInitExt;

/// A URL with its key in its query, on a port where nothing listens.
const URL: &str = "http://127.0.0.1:1/today?city=paris&key=s3cret";

/// What no cell may show.
const SECRETS: [&str; 5] = ["s3cret", "city=paris", "hunter2", "sslmode", "tok-b3arer"];

/// What a cell shows of the cause: the host of the URL, or of the DSN.
const CAUSES: [&str; 2] = ["127.0.0.1:1", "db:5432"];

/// What the test's subscriber writes.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    /// What was written since the last call.
    fn take(&self) -> String {
        let bytes = std::mem::take(&mut *self.0.lock().expect("no writer panics"));

        String::from_utf8(bytes).expect("the logs are UTF-8")
    }
}

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("no writer panics")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The logs of the test, until the guard drops: the events with their fields and sources, and each span as it closes.
fn logging() -> (Logs, tracing::subscriber::DefaultGuard) {
    let logs = Logs::default();
    let writer = logs.clone();
    let guard = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_span_events(FmtSpan::CLOSE)
        .finish()
        .set_default();

    (logs, guard)
}

/// The message, each source and the debug form, as an app that logs the error it holds writes them.
fn everything(error: &(dyn StdError + 'static)) -> String {
    let mut out = format!("{error:?}\n");
    let mut level = Some(error);

    while let Some(error) = level {
        out.push_str(&format!("{error}\n"));
        level = error.source();
    }

    out
}

/// Checks that `text` shows the cause and no secret.
fn clean(row: &str, column: &str, text: &str) {
    assert!(
        CAUSES.iter().any(|cause| text.contains(cause)),
        "{row}, {column}: the cause is shown: {text}"
    );

    for secret in SECRETS {
        assert!(
            !text.contains(secret),
            "{row}, {column}: {secret} is shown: {text}"
        );
    }
}

/// The loads ended, each counted once its error is made. The worker logs a failure in the poll its loader returns in,
/// before the test's task runs again.
type Ended = Arc<watch::Sender<u32>>;

/// What each column of a row shows: the cache's `WARN`, a reader's error, quoll's 502 of it, quoll's 500 of
/// `Error::internal`, and what an app that holds that 500 logs of it.
struct Columns {
    warn: String,
    reader: String,
    bad_gateway: String,
    internal: String,
    held: String,
}

impl Columns {
    fn each(&self) -> [(&'static str, &str); 5] {
        [
            ("the WARN", &self.warn),
            ("the reader", &self.reader),
            ("the 502 log", &self.bad_gateway),
            ("the 500 log", &self.internal),
            ("what the app logs", &self.held),
        ]
    }
}

/// The columns of the row whose cache is `cache`, and whose error given to `Error::internal` is `internal`.
async fn columns(
    cache: Cache<String>,
    ended: &Ended,
    internal: impl Into<Box<dyn StdError + Send + Sync>>,
) -> Columns {
    let (logs, _logging) = logging();
    let before = *ended.borrow();

    drop(cache.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count > before)
        .await
        .expect("the cache keeps its source");

    let warn = logs.take();
    let error = cache.get().await.expect_err("the load fails");
    let reader = everything(&error);

    drop(quoll::Error::from(error).into_response());

    let bad_gateway = logs.take();
    let internal = quoll::Error::internal(internal);
    let held = everything(&internal);

    drop(internal.into_response());

    Columns {
        warn,
        reader,
        bad_gateway,
        internal: logs.take(),
        held,
    }
}

/// The columns of a row whose load is `$load`, an `async fn` that fails, its error also given to `Error::internal`.
macro_rules! row {
    ($load:ident) => {{
        let ended = Ended::default();
        let cache: Cache<String> =
            Cache::builder()
                .source(&ended)
                .build(|ended: Ended, _| async move {
                    let got = $load().await;

                    ended.send_modify(|count| *count += 1);
                    got
                });

        columns(cache, &ended, $load().await.expect_err("the load fails")).await
    }};
}

/// Checks that each column of the row of `$load` shows the cause and no secret.
macro_rules! clean_row {
    ($name:ident, $load:ident) => {
        #[tokio::test]
        async fn $name() {
            for (column, text) in row!($load).each() {
                clean(stringify!($load), column, text);
            }
        }
    };
}

async fn text() -> reqwest::Result<String> {
    reqwest::get(URL).await?.text().await
}

#[derive(Debug, thiserror::Error)]
enum Formatted {
    #[error("the sky did not answer: {0}")]
    Sky(#[from] reqwest::Error),
}

#[derive(Debug, thiserror::Error)]
enum Quiet {
    #[error("the sky did not answer")]
    Sky(#[from] reqwest::Error),
}

#[derive(Debug, thiserror::Error)]
enum Transparent {
    #[error(transparent)]
    Sky(#[from] reqwest::Error),
}

#[derive(Debug, thiserror::Error)]
enum OverAnyhow {
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

#[derive(Debug, thiserror::Error)]
enum Page {
    #[error("the page could not be built: {0}")]
    Forecast(#[from] quoll_cache::Error),
}

async fn reqwest_bare() -> Result<String, reqwest::Error> {
    text().await
}

async fn reqwest_middleware() -> Result<String, reqwest_middleware::Error> {
    let http = reqwest_middleware::ClientBuilder::new(reqwest::Client::new()).build();

    Ok(http.get(URL).send().await?.text().await?)
}

async fn formatted() -> Result<String, Formatted> {
    Ok(text().await?)
}

async fn quiet() -> Result<String, Quiet> {
    Ok(text().await?)
}

async fn transparent() -> Result<String, Transparent> {
    Ok(text().await?)
}

async fn anyhow_bare() -> anyhow::Result<String> {
    Ok(text().await?)
}

async fn anyhow_context() -> anyhow::Result<String> {
    anyhow::Context::context(text().await, "asking the sky")
}

async fn transparent_over_anyhow() -> Result<String, OverAnyhow> {
    Ok(anyhow_bare().await?)
}

async fn eyre_bare() -> eyre::Result<String> {
    Ok(text().await?)
}

async fn io_other() -> std::io::Result<String> {
    text().await.map_err(std::io::Error::other)
}

async fn string() -> Result<String, String> {
    Err(format!("GET {URL} failed"))
}

async fn dsn() -> Result<String, String> {
    Err("cannot reach postgres://app:hunter2@db:5432/notes?sslmode=require".to_owned())
}

async fn reqwest_012() -> Result<String, reqwest012::Error> {
    reqwest012::get(URL).await?.text().await
}

async fn bearer() -> Result<String, String> {
    Err("127.0.0.1:1 refused the token Bearer tok-b3arer".to_owned())
}

async fn token() -> Result<String, String> {
    Err("127.0.0.1:1 refused the token tok-pl4in".to_owned())
}

clean_row!(r1_a_reqwest_error, reqwest_bare);
clean_row!(r2_a_reqwest_middleware_error, reqwest_middleware);
clean_row!(r3_a_message_that_writes_its_reqwest_source, formatted);
clean_row!(r4_a_message_over_a_reqwest_source, quiet);
clean_row!(r5_a_transparent_wrapper_of_reqwest, transparent);
clean_row!(a1_anyhow_with_a_bare_question_mark, anyhow_bare);
clean_row!(a2_anyhow_with_a_context, anyhow_context);
clean_row!(a3_a_transparent_wrapper_of_anyhow, transparent_over_anyhow);
clean_row!(e1_eyre_with_a_bare_question_mark, eyre_bare);
clean_row!(i1_an_io_error_over_reqwest, io_other);
clean_row!(s1_a_string_that_writes_the_url, string);
clean_row!(d1_a_dsn_in_the_apps_text, dsn);
clean_row!(k1_a_reqwest_of_another_version, reqwest_012);
clean_row!(b1_a_bearer_token, bearer);

#[tokio::test]
async fn t1_a_token_outside_any_url_shows_as_it_is() {
    for (column, text) in row!(token).each() {
        assert!(text.contains("tok-pl4in"), "{column}: {text}");
    }
}

#[tokio::test]
async fn n1_a_cache_whose_load_writes_the_error_of_another_cache() {
    let inner: Cache<String> = Cache::builder().build(|(), _| anyhow_bare());
    let ended = Ended::default();
    let cache: Cache<String> = Cache::builder().source(&(inner, Arc::clone(&ended))).build(
        |(inner, ended): (Cache<String>, Ended), _| async move {
            let got = inner.get().await.map_err(Page::from);

            ended.send_modify(|count| *count += 1);
            got
        },
    );
    let internal = anyhow_bare().await.expect_err("the load fails");

    for (column, text) in columns(cache, &ended, internal).await.each() {
        clean("N1", column, text);
    }
}

#[tokio::test]
async fn n2_a_cache_whose_load_makes_an_internal_error_of_another_cache() {
    let inner: Cache<String> = Cache::builder().build(|(), _| anyhow_bare());
    let ended = Ended::default();
    let cache: Cache<String> = Cache::builder().source(&(inner, Arc::clone(&ended))).build(
        |(inner, ended): (Cache<String>, Ended), _| async move {
            let got = inner.get().await.map_err(quoll::Error::internal);

            ended.send_modify(|count| *count += 1);
            got
        },
    );
    let internal = anyhow_bare().await.expect_err("the load fails");

    for (column, text) in columns(cache, &ended, internal).await.each() {
        clean("N2", column, text);
    }
}

#[cfg(feature = "client")]
mod client {
    //! The calls of quoll's client, with a key in their query: the span of `client::trace`, the 502 of a handler that
    //! returns the call's error, and what an app logs of that error.

    use super::*;

    quoll::api! {
        api Sky = "/api";

        /// A key in the query, which a URL shows.
        scheme Key = query "key";

        #[auth(Key)]
        group Forecasts {
            GET "/today" => today() -> String;
        }
    }

    /// A middleware of the app's, which wraps each error of the call in a transparent type of its own, as
    /// reqwest-retry does.
    struct Wrapping;

    #[derive(Debug, thiserror::Error)]
    #[error(transparent)]
    struct Wrapped(reqwest::Error);

    #[async_trait::async_trait]
    impl reqwest_middleware::Middleware for Wrapping {
        async fn handle(
            &self,
            request: reqwest::Request,
            extensions: &mut http::Extensions,
            next: reqwest_middleware::Next<'_>,
        ) -> reqwest_middleware::Result<reqwest::Response> {
            match next.run(request, extensions).await {
                Err(reqwest_middleware::Error::Reqwest(error)) => {
                    Err(reqwest_middleware::Error::middleware(Wrapped(error)))
                }
                other => other,
            }
        }
    }

    /// Checks each column of a call, with the middleware `Wrapping` or without it.
    async fn call(row: &str, wrapping: bool) {
        let (logs, _logging) = logging();
        let mut builder = quoll::client::builder().with(quoll::client::trace());

        if wrapping {
            builder = builder.with(Wrapping);
        }

        let sky = builder
            .with(quoll::client::key::<Key>("s3cret"))
            .build::<Sky>("http://127.0.0.1:1")
            .expect("a client");
        let error = sky.forecasts().today().await.expect_err("the call fails");
        let span = logs.take();
        let held = everything(&error);

        drop(error.into_response());

        assert!(span.contains("HTTP request"), "{row}: {span}");
        clean(row, "the span of client::trace", &span);
        clean(row, "the 502 log", &logs.take());
        clean(row, "what the app logs", &held);
    }

    #[tokio::test]
    async fn c1_a_call_with_a_key_in_its_query() {
        call("C1", false).await;
    }

    #[tokio::test]
    async fn c2_a_call_whose_error_a_middleware_wraps() {
        call("C2", true).await;
    }
}
