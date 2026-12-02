//! A secret that `client::key` adds is never seen above it: the key of a query scheme is taken back out of the URL of
//! the answer and of the reqwest error on the way up, and every header and cookie it writes is marked sensitive. Each
//! observer above `key` is checked, for a call refused and for an answer of an error status: a middleware before it,
//! `error_for_status` there, the closure of `retry`, and the call's error with its sources. The route's own pairs stay.

#![cfg(feature = "client")]

use std::error::Error as StdError;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use http::Extensions;
use quoll::client::{Attempt, TokenSource};
use reqwest_middleware::{ClientBuilder, Middleware, Next};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

quoll::api! {
    api Sky = "/api";

    /// A key in the query, after the route's own pairs.
    scheme Key = query "key";

    /// A key in a header of its own.
    scheme Header = header "X-Api-Key";

    /// A key in a cookie.
    scheme Session = cookie "session";

    /// A bearer token, as OpenID Connect describes it.
    scheme Login = openid "https://accounts.example.com/.well-known/openid-configuration";

    #[auth(Key)]
    group Forecasts {
        GET "/today?page={page}" => today(page: u32) -> String;
    }

    #[auth(Header)]
    group Headed {
        GET "/headed" => headed() -> String;
    }

    #[auth(Session)]
    group Cookied {
        GET "/cookied" => cookied() -> String;
    }

    #[auth(Bearer)]
    group Bearing {
        GET "/bearing" => bearing() -> String;
    }

    #[auth(Login)]
    group Logged {
        GET "/logged" => logged() -> String;
    }
}

/// The secret every scheme sends, which nothing above `key` may show.
const SECRET: &str = "s3cret-k3y";

/// What the observers saw, one text per observation.
type Seen = Arc<Mutex<Vec<String>>>;

fn seen(seen: &Seen) -> Vec<String> {
    std::mem::take(&mut *seen.lock().expect("no test panics while holding it"))
}

/// What a middleware's call returns.
type Handled<'a> =
    Pin<Box<dyn Future<Output = reqwest_middleware::Result<reqwest::Response>> + Send + 'a>>;

/// Gives a closure the signature reqwest-middleware takes, for every lifetime of its request.
fn middleware<F>(handle: F) -> F
where
    F: for<'a> Fn(reqwest::Request, &'a mut Extensions, Next<'a>) -> Handled<'a>
        + Send
        + Sync
        + 'static,
{
    handle
}

/// A middleware of the app's before `key`: it records what comes back, as a logger of the app writes it, and what
/// `error_for_status` makes of an answer.
fn outer(seen: &Seen) -> impl Middleware {
    let seen = Arc::clone(seen);

    middleware(move |request, extensions, next| {
        let seen = Arc::clone(&seen);

        Box::pin(async move {
            let outcome = next.run(request, extensions).await;
            let text = match &outcome {
                Ok(response) => {
                    let status = response.error_for_status_ref().err();

                    format!(
                        "{} {:?} {status:?}",
                        response.url(),
                        status.as_ref().map(ToString::to_string)
                    )
                }
                Err(error) => format!("{error} {error:?}"),
            };

            seen.lock()
                .expect("no test panics while holding it")
                .push(text);
            outcome
        })
    })
}

/// A middleware after `key`: it records the headers of the request as a log of it writes them.
fn inner(seen: &Seen) -> impl Middleware {
    let seen = Arc::clone(seen);

    middleware(move |request, extensions, next| {
        seen.lock()
            .expect("no test panics while holding it")
            .push(format!("{:?}", request.headers()));
        next.run(request, extensions)
    })
}

/// `retry(1)`, whose closure records the attempt and its error.
fn retrying(seen: &Seen) -> impl Middleware {
    let seen = Arc::clone(seen);

    quoll::client::retry(1).when(move |attempt: &Attempt| {
        let error = attempt.error().map(|error| format!("{error} {error:?}"));

        seen.lock()
            .expect("no test panics while holding it")
            .push(format!("{attempt:?} {error:?}"));
        attempt.transient()
    })
}

/// The text of `error` in every form a log writes it: its message and its debug form, and those of each error it
/// comes from.
fn shown(error: &quoll::Error) -> String {
    let mut shown = vec![error.to_string(), format!("{error:?}")];
    let mut source = error.source();

    while let Some(error) = source {
        shown.push(error.to_string());
        shown.push(format!("{error:?}"));
        source = error.source();
    }

    shown.join("\n")
}

/// A server that answers each request `503 Service Unavailable`, and its URL.
async fn unavailable() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let url = format!("http://{}", listener.local_addr().expect("an address"));

    tokio::spawn(async move {
        while let Ok((mut connection, _)) = listener.accept().await {
            let mut head = Vec::new();
            let mut buffer = [0; 1024];

            while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                match connection.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => head.extend_from_slice(&buffer[..read]),
                }
            }

            let _ = connection
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy")
                .await;
        }
    });

    url
}

/// A URL where no connection is accepted.
const REFUSED: &str = "http://127.0.0.1:1";

/// The call of the route with the query key, through a middleware before `retry`, `retry` and `key`, to `url`: what
/// each observer saw, and the call's error.
async fn query_call(url: &str) -> (Vec<String>, quoll::Error) {
    let observed = Seen::default();
    let http = ClientBuilder::new(reqwest::Client::new())
        .with(outer(&observed))
        .with(retrying(&observed))
        .with(quoll::client::key::<Key>(SECRET))
        .build();
    let error = Sky::client_with(http, url)
        .expect("the url is the api's")
        .forecasts()
        .today(2)
        .await
        .expect_err("the call fails");

    (seen(&observed), error)
}

fn assert_no_key(texts: &[String], url: bool) {
    assert!(!texts.is_empty());

    for text in texts {
        assert!(!text.contains(SECRET), "{text}");

        if url {
            assert!(
                text.contains("page=2"),
                "the route's own pair stays: {text}"
            );
        }
    }
}

#[tokio::test]
async fn a_call_refused_shows_no_query_key_above_key() {
    let (observed, error) = query_call(REFUSED).await;
    let (outer, retried): (Vec<_>, Vec<_>) = observed
        .into_iter()
        .partition(|text| !text.starts_with("Attempt"));

    assert_no_key(&outer, true);
    assert_no_key(&retried, false);
    assert_eq!(retried.len(), 2, "{retried:?}");
    assert!(
        retried.iter().all(|text| text.contains("page=2")),
        "the error the closure reads: {retried:?}"
    );
    assert_no_key(&[shown(&error)], true);

    // The call's error keeps reqwest's, its URL without the key and with the route's own pair.
    let reqwest = error
        .source()
        .and_then(|source| source.downcast_ref::<reqwest_middleware::Error>())
        .and_then(|error| match error {
            reqwest_middleware::Error::Reqwest(error) => Some(error),
            reqwest_middleware::Error::Middleware(_) => None,
        })
        .expect("the error of reqwest");

    assert!(reqwest.is_connect());
    assert_eq!(
        reqwest.url().map(reqwest::Url::as_str),
        Some("http://127.0.0.1:1/api/today?page=2")
    );
}

#[tokio::test]
async fn an_error_status_shows_no_query_key_above_key() {
    let url = unavailable().await;
    let (observed, error) = query_call(&url).await;

    assert!(
        observed.iter().any(|text| text.contains("503")),
        "{observed:?}"
    );
    assert_no_key(
        &observed
            .iter()
            .filter(|text| !text.starts_with("Attempt"))
            .cloned()
            .collect::<Vec<_>>(),
        true,
    );
    assert_no_key(&observed, false);
    assert_eq!(error.status(), Some(http::StatusCode::SERVICE_UNAVAILABLE));
    assert!(!shown(&error).contains(SECRET));
}

#[tokio::test]
async fn a_route_of_no_query_scheme_keeps_its_url_whole() {
    let observed = Seen::default();
    let http = ClientBuilder::new(reqwest::Client::new())
        .with(outer(&observed))
        .with(quoll::client::key::<Key>(SECRET))
        .build();

    let error = http
        .get(format!("{REFUSED}/feed?page=2&key=the-apps"))
        .send()
        .await
        .expect_err("refused");

    assert_eq!(
        error.url().map(reqwest::Url::as_str),
        Some("http://127.0.0.1:1/feed?page=2&key=the-apps")
    );
}

/// A token source that gives the secret.
struct Tokens;

impl TokenSource for Tokens {
    async fn token(&self) -> quoll::Result<String> {
        Ok(SECRET.to_owned())
    }

    async fn refresh(&self, _: &str) -> quoll::Result<String> {
        Ok(SECRET.to_owned())
    }
}

/// Calls each route of a header, a cookie and a bearer scheme, with its credential, to `url`: the headers seen after
/// the credential, and the texts seen above it.
async fn header_calls(url: &str) -> (Vec<String>, Vec<String>) {
    let after = Seen::default();
    let above = Seen::default();
    let with = |credential: Box<dyn Middleware>| {
        let http = ClientBuilder::new(reqwest::Client::new())
            .with(outer(&above))
            .with_arc(Arc::from(credential))
            .with(inner(&after))
            .build();

        Sky::client_with(http, url).expect("the url is the api's")
    };
    let mut errors = Vec::new();

    errors.push(
        with(Box::new(quoll::client::key::<Header>(SECRET)))
            .headed()
            .headed()
            .await,
    );
    errors.push(
        with(Box::new(quoll::client::key::<Session>(SECRET)))
            .cookied()
            .cookied()
            .await,
    );
    errors.push(
        with(Box::new(quoll::client::bearer(SECRET)))
            .bearing()
            .bearing()
            .await,
    );
    errors.push(
        with(Box::new(quoll::client::bearer_from(Tokens)))
            .bearing()
            .bearing()
            .await,
    );
    errors.push(
        with(Box::new(quoll::client::key::<Login>(SECRET)))
            .logged()
            .logged()
            .await,
    );

    let mut above = seen(&above);

    above.extend(
        errors
            .iter()
            .map(|error| shown(error.as_ref().expect_err("the call fails"))),
    );
    (seen(&after), above)
}

fn assert_sensitive(after: &[String], above: &[String]) {
    assert_eq!(after.len(), 5, "{after:?}");

    for headers in after {
        assert!(headers.contains("Sensitive"), "{headers}");
        assert!(!headers.contains(SECRET), "{headers}");
    }

    for text in above {
        assert!(!text.contains(SECRET), "{text}");
    }
}

#[tokio::test]
async fn the_headers_and_cookies_of_a_call_refused_are_sensitive() {
    let (after, above) = header_calls(REFUSED).await;

    assert_sensitive(&after, &above);
}

#[tokio::test]
async fn the_headers_and_cookies_of_an_error_status_are_sensitive() {
    let url = unavailable().await;
    let (after, above) = header_calls(&url).await;

    assert_sensitive(&after, &above);
}

/// The app's own error, given to `Error::internal`, stays as it was: its URL whole, the app's own query included.
#[tokio::test]
async fn an_internal_error_keeps_the_reqwest_error_it_was_given() {
    let url = format!("{REFUSED}/feed?page=2&token=the-apps");
    let fetched = reqwest::get(&url).await.expect_err("refused");
    let error = quoll::Error::internal(fetched);
    let given = error
        .source()
        .and_then(|source| source.downcast_ref::<reqwest::Error>())
        .expect("the reqwest error as given");

    assert_eq!(given.url().map(reqwest::Url::as_str), Some(url.as_str()));
}

/// A reqwest error in a type of the middleware's own, as reqwest-retry's `RetryError` holds it.
#[derive(Debug)]
struct Wrapped(reqwest::Error);

impl std::fmt::Display for Wrapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl StdError for Wrapped {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0.source()
    }
}

/// A middleware that fails each call with the reqwest error of the rest of the chain in a type of its own.
fn wrapping() -> impl Middleware {
    middleware(|request, extensions, next| {
        Box::pin(async move {
            next.run(request, extensions)
                .await
                .map_err(|error| match error {
                    reqwest_middleware::Error::Reqwest(error) => {
                        reqwest_middleware::Error::middleware(Wrapped(error))
                    }
                    error => error,
                })
        })
    })
}

/// The call of the route with the query key, `wrapping` before or after `key`: the call's error.
async fn wrapped_call(before_key: bool) -> quoll::Error {
    let mut http = ClientBuilder::new(reqwest::Client::new());

    if before_key {
        http = http
            .with(wrapping())
            .with(quoll::client::key::<Key>(SECRET));
    } else {
        http = http
            .with(quoll::client::key::<Key>(SECRET))
            .with(wrapping());
    }

    Sky::client_with(http.build(), REFUSED)
        .expect("the url is the api's")
        .forecasts()
        .today(2)
        .await
        .expect_err("the call fails")
}

/// The limit of `key`: a middleware after it that wraps the reqwest error in its own type keeps the key, out of its
/// reach. Given before `key`, the same middleware sees the error without it.
#[tokio::test]
async fn a_middleware_after_key_that_wraps_the_error_in_its_own_type_keeps_the_key() {
    let after = shown(&wrapped_call(false).await);
    let before = shown(&wrapped_call(true).await);

    assert!(after.contains(SECRET), "out of key's reach: {after}");
    assert!(!before.contains(SECRET), "{before}");
    assert!(before.contains("page=2"), "{before}");
}
