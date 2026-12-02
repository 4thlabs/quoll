//! The family of the secrets an error or a log may hold, and every place quoll writes or hands one, with the app's
//! subscriber writing through `log::Scrubbed`. A row for each source of a secret: a DSN of the app's, a token in
//! another API's text, the app's own key in a URL's query, the same in anyhow, and, with `client`, the key of a query
//! scheme, the key of a header scheme and the credentials of the base URL. In each row, a column for each output:
//! quoll-cache's `WARN`, the 502 log of a cached value, the 500 log of `Error::internal`, the reader's error as the app
//! logs it, what the app logs of its own, and with `client` the span of `client::trace` with its failure fields. Every
//! column shows the cause and no secret.
//!
//! The errors themselves are kept as they were given: a secret of the app's is still in the error the reader holds,
//! for its code to read. quoll's own key never is. Each test has its own subscriber, on the one thread of its runtime,
//! where the cache's worker logs too.

#![cfg(feature = "server")]

use std::error::Error as StdError;
use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::response::IntoResponse;
use quoll::log::Scrubbed;
use quoll_cache::Cache;
use tokio::sync::watch;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::util::SubscriberInitExt;

/// What the test's subscriber writes, through `Scrubbed`.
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

/// The subscriber of an app, as the guides set it up, until the guard drops: each event and each span as it closes.
fn logging() -> (Logs, tracing::subscriber::DefaultGuard) {
    let logs = Logs::default();
    let writer = logs.clone();
    let guard = tracing_subscriber::fmt()
        .with_writer(move || Scrubbed::new(writer.clone()))
        .with_ansi(false)
        .with_span_events(FmtSpan::CLOSE)
        .finish()
        .set_default();

    (logs, guard)
}

/// What an app logs of an error it holds: its message and sources as a field, and its debug form.
fn app_logs(error: &(dyn StdError + 'static)) {
    tracing::error!(error, debug = ?error, "the app logs the error it got");
}

/// A row: the secret no column may show, and the cause each one shows.
struct Row {
    name: &'static str,
    secret: &'static str,
    cause: &'static str,
}

impl Row {
    fn clean(&self, column: &str, text: &str) {
        assert!(
            text.contains(self.cause),
            "{}, {column}: the cause is shown: {text}",
            self.name
        );
        assert!(
            !text.contains(self.secret),
            "{}, {column}: {} is shown: {text}",
            self.name,
            self.secret
        );
    }
}

/// The loads ended, each counted once its error is made. The worker logs a failure in the poll its loader returns in,
/// before the test's task runs again.
type Ended = Arc<watch::Sender<u32>>;

/// Runs each column of a row whose cache is `cache`, whose error given to `Error::internal` is `internal`, and whose
/// secret the app logs of its own as `own`. Returns the error the reader got, as the load gave it.
async fn columns(
    row: &Row,
    cache: Cache<String>,
    ended: &Ended,
    internal: impl Into<Box<dyn StdError + Send + Sync>>,
    own: &str,
) -> quoll_cache::Error {
    let (logs, _logging) = logging();
    let before = *ended.borrow();

    drop(cache.refresh());
    ended
        .subscribe()
        .wait_for(|count| *count > before)
        .await
        .expect("the cache keeps its source");

    let warn = logs.take();

    assert!(warn.contains(" WARN "), "{}: {warn}", row.name);
    row.clean("the WARN", &warn);

    let error = cache.get().await.expect_err("the load fails");

    app_logs(&error);
    row.clean("the reader's error, logged", &logs.take());

    drop(quoll::Error::from(error.clone()).into_response());
    row.clean("the 502 log", &logs.take());

    let internal = quoll::Error::internal(internal);

    app_logs(&internal);
    row.clean("the app's log of a 500", &logs.take());

    drop(internal.into_response());
    row.clean("the 500 log", &logs.take());

    tracing::warn!(upstream = %own, "the app logs a value of its own");
    row.clean("the app's own log", &logs.take());

    error
}

/// The columns of a row whose load is `$load`, an `async fn` that fails, its error also given to `Error::internal`,
/// and whose own value the app logs is `$own`.
macro_rules! row {
    ($row:expr, $load:ident, $own:expr) => {{
        let ended = Ended::default();
        let cache: Cache<String> =
            Cache::builder()
                .source(&ended)
                .build(|ended: Ended, _| async move {
                    let got = $load().await;

                    ended.send_modify(|count| *count += 1);
                    got
                });

        columns(
            &$row,
            cache,
            &ended,
            $load().await.expect_err("the load fails"),
            $own,
        )
        .await
    }};
}

/// A DSN of the app's, with its password.
const DSN: &str = "postgres://app:hunter2@db:5432/notes?sslmode=require";

async fn dsn() -> Result<String, String> {
    Err(format!("cannot reach {DSN}"))
}

#[tokio::test]
async fn d1_a_dsn_in_the_apps_text() {
    let row = Row {
        name: "D1",
        secret: "hunter2",
        cause: "db:5432",
    };
    let error = row!(row, dsn, DSN);

    assert!(
        error.to_string().contains("hunter2"),
        "the error is kept as the load gave it"
    );
}

/// A text of another API, which writes the token it was given.
async fn upstream() -> Result<String, String> {
    Err("127.0.0.1:1 refused the token Bearer tok-b3arer".to_owned())
}

#[tokio::test]
async fn u1_a_token_in_another_apis_text() {
    let row = Row {
        name: "U1",
        secret: "tok-b3arer",
        cause: "127.0.0.1:1",
    };

    row!(
        row,
        upstream,
        "127.0.0.1:1 sent authorization: Bearer tok-b3arer"
    );
}

/// A URL of the app's own, with its key in the query, on a port where nothing listens.
const OWN: &str = "http://127.0.0.1:1/today?city=paris&api_key=s3cret";

async fn own_query() -> Result<String, reqwest::Error> {
    reqwest::get(OWN).await?.text().await
}

async fn own_query_in_anyhow() -> anyhow::Result<String> {
    Ok(reqwest::get(OWN).await?.text().await?)
}

#[tokio::test]
async fn q1_the_apps_own_key_in_a_query() {
    let row = Row {
        name: "Q1",
        secret: "s3cret",
        cause: "city=paris",
    };
    let error = row!(row, own_query, OWN);
    let reqwest = error
        .downcast_ref::<reqwest::Error>()
        .expect("the load's own error");

    assert_eq!(
        reqwest.url().map(reqwest::Url::as_str),
        Some(OWN),
        "kept whole"
    );
}

#[tokio::test]
async fn a1_the_apps_own_key_in_a_query_in_anyhow() {
    let row = Row {
        name: "A1",
        secret: "s3cret",
        cause: "city=paris",
    };

    row!(row, own_query_in_anyhow, OWN);
}

#[cfg(feature = "client")]
mod client {
    //! The calls of quoll's client: the span of `client::trace` with its failure fields, the 502 of a handler that
    //! returns the call's error, and what the app logs of that error.

    use std::future::IntoFuture;

    use super::*;

    quoll::api! {
        api Sky = "/api";

        /// A key in the query.
        scheme Key = query "sky_key";

        /// A key in a header.
        scheme Header = header "X-Sky-Key";

        #[auth(Key)]
        group Forecasts {
            GET "/today?city={city}" => today(city: String) -> String;
        }

        #[auth(Header)]
        group Headed {
            GET "/headed" => headed() -> String;
        }

        group Open {
            GET "/open" => open() -> String;
        }
    }

    /// Checks each column of a call that `call` makes, and returns its error as the reader gets it.
    async fn call<F>(row: &Row, call: F) -> quoll::Error
    where
        F: IntoFuture<Output = quoll::Result<String>>,
    {
        let (logs, _logging) = logging();
        let error = call.await.expect_err("the call fails");
        let span = logs.take();

        assert!(span.contains("close"), "{}: {span}", row.name);
        assert!(
            span.contains("error.type"),
            "{}: the failure fields: {span}",
            row.name
        );
        row.clean("the span of client::trace", &span);

        app_logs(&error);
        row.clean("the reader's error, logged", &logs.take());

        drop(error.clone().into_response());
        row.clean("the 502 log", &logs.take());

        error
    }

    /// A client with `trace` first and `with` last, to `url`.
    fn sky(url: &str, with: impl reqwest_middleware::Middleware) -> SkyClient {
        quoll::client::builder()
            .with(quoll::client::trace())
            .with(with)
            .build::<Sky>(url)
            .expect("a client")
    }

    fn shown(error: &quoll::Error) -> String {
        std::iter::successors(Some(error as &(dyn StdError + 'static)), |&level| {
            level.source()
        })
        .map(|level| format!("{level} {level:?}"))
        .collect()
    }

    #[tokio::test]
    async fn k1_the_key_of_a_query_scheme() {
        let row = Row {
            name: "K1",
            secret: "k3y-of-sky",
            cause: "city=paris",
        };
        let sky = sky(REFUSED, quoll::client::key::<Key>("k3y-of-sky"));
        let error = call(&row, sky.forecasts().today("paris".to_owned())).await;

        // Not in the error either: `key` took it back out.
        assert!(!shown(&error).contains("k3y-of-sky"), "{}", shown(&error));
    }

    #[tokio::test]
    async fn h1_the_key_of_a_header_scheme() {
        let row = Row {
            name: "H1",
            secret: "k3y-of-sky",
            cause: "127.0.0.1:1",
        };
        let sky = sky(REFUSED, quoll::client::key::<Header>("k3y-of-sky"));

        call(&row, sky.headed().headed()).await;
    }

    #[tokio::test]
    async fn b1_the_credentials_of_the_base_url() {
        let row = Row {
            name: "B1",
            secret: "hunter2",
            cause: "127.0.0.1:1",
        };
        let sky = sky(
            "http://ana:hunter2@127.0.0.1:1",
            quoll::client::user_agent("sky"),
        );
        let error = call(&row, sky.open().open()).await;

        // reqwest moves them into a sensitive `Authorization` header as it builds the request.
        assert!(!shown(&error).contains("hunter2"), "{}", shown(&error));
    }

    /// A URL where no connection is accepted.
    const REFUSED: &str = "http://127.0.0.1:1";
}
