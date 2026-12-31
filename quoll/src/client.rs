//! The client of a contract: [`builder()`], which builds it with middleware, and the usual middleware, on
//! reqwest-middleware; and [`follow()`], which calls a stream route again each time its stream ends.
//!
//! A client runs its middleware on each request in the order they are added: the first sees the request first, and
//! the answer last.
//!
//! | Middleware        | What it does                                                                        |
//! | ----------------- | ----------------------------------------------------------------------------------- |
//! | [`bearer()`]      | `Authorization: Bearer`, on the routes that take [`Bearer`]                         |
//! | [`bearer_from()`] | the same, with a token asked of a [`TokenSource`] before each call, and after a 401 |
//! | [`basic()`]       | `Authorization: Basic`, on the routes that take [`Basic`]                           |
//! | [`key()`]         | the credential of any scheme that implements [`ClientScheme`]                       |
//! | [`on_request()`]  | a closure that changes each request of a contract before it leaves                  |
//! | [`user_agent()`]  | `User-Agent`, on a request that has none                                            |
//! | [`request_id()`]  | a new `X-Request-Id` per call, on a request that has none                           |
//! | [`retry()`]       | a call tried again after a failure that may pass, or as a closure decides           |
//! | [`timeout()`]     | a deadline per attempt and per hop                                                  |
//! | [`trace()`]       | a tracing span per call, named by its operation                                     |
//! | [`redirects()`]   | redirects followed one hop at a time, through the middleware after it               |
//!
//! The [`Builder`] puts the helpers of quoll in the order they work in, whatever the order they are given in, and any
//! other middleware where it is given:
//!
//! ```no_run
//! # use std::time::Duration;
//! use quoll::client;
//! # quoll::api! {
//! #     pub api Api = "/api";
//! #     #[auth(Bearer)]
//! #     pub group Notes { GET "/notes/{id}" => get(id: i64) -> String; }
//! # }
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let api = client::builder()
//!     .with(client::bearer("mF_9.B5f-4.1JqM"))
//!     .with(client::redirects(5))
//!     .with(client::retry(3))
//!     .with(client::request_id())
//!     .with(client::timeout(Duration::from_secs(10)))
//!     .with(client::user_agent("notes-cli/0.1"))
//!     .with(client::trace())
//!     .build::<Api>("http://localhost:8080")?;
//! # Ok(())
//! # }
//! ```
//!
//! The helpers of authentication, [`bearer`], [`bearer_from`], [`basic`] and [`key`], and the closure of
//! [`on_request`], act on the requests of a contract to its api's own origin only: a request that carries no
//! [`Route`], as one sent to another host through the same `ClientWithMiddleware`, and a hop of [`redirects`] to
//! another origin, go as they are. [`redirects`] comes before all of them, so that they run on each hop.
//!
//! Each helper is a middleware for `reqwest_middleware::ClientBuilder` too, whose `ClientWithMiddleware`
//! `Api::client_with` takes. There, they run in the order they are added, which is to be the one the builder puts
//! them in, from the first to the last:
//!
//! ```no_run
//! # use std::time::Duration;
//! # use quoll::client;
//! # quoll::api! {
//! #     pub api Api = "/api";
//! #     #[auth(Bearer)]
//! #     pub group Notes { GET "/notes/{id}" => get(id: i64) -> String; }
//! # }
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let http = reqwest::Client::builder()
//!     .redirect(reqwest::redirect::Policy::none())
//!     .build()?;
//! let http = reqwest_middleware::ClientBuilder::new(http)
//!     .with(client::trace()) // one span around the whole call
//!     .with(client::user_agent("notes-cli/0.1"))
//!     .with(client::request_id()) // before `retry`: one id for every attempt
//!     .with(client::retry(3))
//!     .with(client::timeout(Duration::from_secs(10))) // per attempt and per hop
//!     .with(client::redirects(5)) // before every credential: each hop is given it, or not
//!     .with(client::bearer("mF_9.B5f-4.1JqM"))
//!     .build();
//! let api = Api::client_with(http, "http://localhost:8080")?;
//! # Ok(())
//! # }
//! ```

use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;

use http::header::COOKIE;
use http::header::GetAll;
use http::{Extensions, HeaderValue};
use reqwest::{Request, Response};
use reqwest_middleware::{Middleware, Next};

use crate::__private::client::ApiOrigin;
use crate::auth::Added;
use crate::auth::{Outgoing, is_token68};
use crate::{Basic, BasicCredential, Bearer, ClientScheme, Route};

mod builder;
mod follow;
mod redirects;
mod request;
mod retry;
mod served;
pub(crate) mod time;
mod token;
mod trace;

pub(crate) use builder::Chain;
pub use builder::{Builder, Contract, builder};
pub use follow::{Followed, Following, Reconnect, follow};
pub use redirects::redirects;
pub(crate) use request::{CallTimeout, HeadTimedOut, KeepsDeadline, calls_timeout};
pub use request::{on_request, request_id, timeout, user_agent};
pub use retry::{Attempt, Retry, Retrying, retry};
pub use served::Served;
pub use token::{TokenSource, bearer_from};
pub use trace::trace;

/// Sends `Authorization: Bearer <token>` on the requests whose [`Route`] takes [`Bearer`].
///
/// It sends it to the api's own origin, and on no other request: a route with `#[auth(none)]`, a request that did not
/// come from the client of a contract and carries no `Route`, as one sent to another host through the same
/// `ClientWithMiddleware`, or a hop of [`redirects`] to another origin, never gets the token. A token that expires
/// comes from a source, with [`bearer_from`].
///
/// The header is marked sensitive, so that a log of the request does not show it. The token is an RFC 6750
/// `b64token`, letters, digits, `-._~+/` and `=` at its end, which is all a server of a contract reads: any other, as
/// one with a space or a line break, fails each call that would send it, with an error that does not show it, rather
/// than a 401 that would look like an expired token.
///
/// ```no_run
/// # use quoll::client;
/// # quoll::api! {
/// #     pub api Api = "/api";
/// #     #[auth(Bearer)]
/// #     pub group Notes { GET "/notes/{id}" => get(id: i64) -> String; }
/// # }
/// # async fn run() -> quoll::Result<()> {
/// let api = client::builder()
///     .with(client::bearer("mF_9.B5f-4.1JqM"))
///     .build::<Api>("http://localhost:8080")?;
///
/// let note = api.notes().get(1).await?;
/// # Ok(())
/// # }
/// ```
pub fn bearer(token: impl Into<String>) -> impl Middleware {
    key::<Bearer>(token.into())
}

/// Sends `Authorization: Basic <base64 of user:password>` on the requests whose [`Route`] takes [`Basic`], and on no
/// other, as [`bearer`] sends its token.
///
/// The header is marked sensitive. A user with a `:`, or a user or a password with a control character, which the
/// server would not read, fails each call that would send them, with an error that shows neither.
///
/// ```no_run
/// # use quoll::client;
/// # quoll::api! {
/// #     pub api Api = "/api";
/// #     #[auth(Basic)]
/// #     pub group Admin { GET "/admin/stats" => stats() -> String; }
/// # }
/// # async fn run() -> quoll::Result<()> {
/// let api = client::builder()
///     .with(client::basic("ana", "secret"))
///     .build::<Api>("http://localhost:8080")?;
///
/// let stats = api.admin().stats().await?;
/// # Ok(())
/// # }
/// ```
pub fn basic(user: impl Into<String>, password: impl Into<String>) -> impl Middleware {
    key::<Basic>(BasicCredential {
        user: user.into(),
        password: password.into(),
    })
}

/// Sends the credential of the scheme `S`, as its [`ClientScheme::write`] writes it from `secret`.
///
/// It writes it on the requests whose [`Route`] takes `S`, to the api's own origin, and on no other, as [`bearer`]
/// sends its token. Each header written is marked sensitive. A credential the server would not read, an
/// [`Unsendable`](crate::auth::Unsendable), fails the call before it is sent, with an error that does not show it.
/// [`bearer`] is `key::<Bearer>`, and [`basic`] is `key::<Basic>`.
///
/// A scheme the contract declares is sent where it travels:
///
/// - `scheme Key = header "X-Api-Key";`: in the header, marked sensitive;
/// - `scheme Session = cookie "session";`: as the cookie `session`, after the cookies the request already has, all in
///   one `Cookie` header; reqwest adds the cookies of its jar only to a request with no `Cookie` header, so none of
///   them is sent to a route that takes the scheme;
/// - `scheme Token = query "token";`: as the key `token` of the query, after the route's own. On the way back, `key`
///   takes that pair back out of the URL of the answer and of a reqwest error, so that no middleware before it, the
///   closure of [`retry`], the call's error nor a log of any of them sees it; the route's own pairs stay. A middleware
///   placed after `key` that wraps the reqwest error in a type of its own, as reqwest-retry's
///   `RetryTransientMiddleware` wraps it in a `RetryError`, is out of its reach: that error keeps the key. Give such a
///   middleware before `key`;
/// - `scheme Login = openid "...";`: in `Authorization: Bearer`.
///
/// A route is told by the scheme's type, not its name: two contracts that each declare a `Key`, called through one
/// `ClientWithMiddleware`, each get their own. A value the server would not read fails each call that would send it,
/// with an error that does not show it: an empty one; in a header, one with a control character, or a space or a tab
/// at either end; in a cookie, one with a character other than an ASCII letter, digit or sign, or with `"`, `,`, `;`
/// or `\`; for OpenID Connect, a token that is not a `b64token`. A scheme of the application's own writes its own
/// format: [`ClientScheme`] shows one.
///
/// The key of a header scheme is a header of its own, which reqwest, as curl and `fetch`, keeps on a redirect it
/// follows to another host: it strips only `Authorization`, `Cookie` and `Proxy-Authorization` there. [`redirects`]
/// is the way to follow redirects without the key: on a reqwest client that follows none, it follows each hop itself,
/// through the middleware after it, and `key` sends the key to the api's own origin only.
///
/// In a browser, the browser follows redirects itself, below every middleware. On a hop to another origin, a current
/// browser drops only `Authorization`, and an older one may not drop it: the key of a header scheme reaches that
/// origin when it allows the header by CORS. So any credential goes only to an api whose redirects stay on its own
/// origin.
///
/// In a browser too, the key of a query scheme stays in the answer's URL, which a middleware before `key` sees, and
/// the error of a failed call still never shows it. The key of a cookie scheme fails each call before it is sent: the
/// browser sends the cookies the server set, and none that a page writes, so the server sets the cookie and the page
/// gives no `key` for it.
///
/// ```no_run
/// # use quoll::client;
/// quoll::api! {
///     pub api Api = "/api";
///
///     /// The key of an operator's scripts.
///     pub scheme Key = header "X-Api-Key";
///
///     #[auth(Key)]
///     pub group Admin {
///         GET "/admin/stats" => stats() -> String;
///     }
/// }
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let api = client::builder()
///     .with(client::redirects(5))
///     .with(client::key::<Key>("k-1"))
///     .build::<Api>("http://localhost:8080")?;
///
/// let stats = api.admin().stats().await?;
/// # Ok(())
/// # }
/// ```
pub fn key<S: ClientScheme>(secret: impl Into<S::Secret>) -> impl Middleware {
    let secret = secret.into();

    helper(Rank::Credential, move |mut request, extensions, next| {
        if !own_route(&request, extensions).is_some_and(Route::takes::<S>) {
            return next.run(request, extensions);
        }

        let written = {
            let url = request.url();
            let body = request.body().and_then(reqwest::Body::as_bytes);
            let mut outgoing = Outgoing::new(request.method(), url.path(), url.query(), body);

            S::write(&secret, &mut outgoing).map(|()| outgoing.added)
        };

        #[cfg(browser)]
        let written = written.and_then(sent_by_a_browser);

        match written {
            Ok(added) if added.query.is_empty() => {
                apply(&mut request, added);
                next.run(request, extensions)
            }
            Ok(added) => {
                let pairs = added.query.clone();

                apply(&mut request, added);
                Box::pin(async move { taken_back(next.run(request, extensions).await, &pairs) })
            }
            Err(unsendable) => {
                Box::pin(async move { Err(reqwest_middleware::Error::middleware(unsendable)) })
            }
        }
    })
}

/// What a scheme wrote, unless it holds a cookie. A browser drops a `Cookie` header that a page writes, a forbidden
/// header of fetch, and sends the cookies it keeps instead: the call would go without the credential.
#[cfg(browser)]
fn sent_by_a_browser(added: Added) -> Result<Added, crate::auth::Unsendable> {
    if added.cookies.is_empty() {
        return Ok(added);
    }

    Err(crate::auth::Unsendable::new(
        "a browser sends the cookies the server set, and no `Cookie` that a page writes: let the server set this one, and give no `key` for its scheme",
    ))
}

/// Puts on `request` what a scheme wrote.
fn apply(request: &mut Request, added: Added) {
    let Added {
        headers,
        cookies,
        query,
    } = added;

    for (name, value) in &headers {
        request.headers_mut().insert(name, value.clone());
    }

    for pair in cookies {
        let cookies = merged(request.headers().get_all(COOKIE), &pair);

        request.headers_mut().insert(COOKIE, cookies);
    }

    for (key, value) in query {
        set_query_pair(request, &key, &value);
    }
}

/// `outcome` without the `pairs` that [`key`] added to the query: out of the URL of the answer, and of each reqwest
/// error the error holds, as the rest of the chain and its middleware give them. The route's own pairs stay as they
/// were written, and the error stays reqwest's.
fn taken_back(
    outcome: reqwest_middleware::Result<Response>,
    pairs: &[(String, String)],
) -> reqwest_middleware::Result<Response> {
    let mut error = match outcome {
        Ok(response) => return Ok(answer_without(response, pairs)),
        Err(error) => error,
    };

    error_without(&mut error, pairs);
    Err(error)
}

/// `response`, its URL without `pairs`. reqwest keeps the URL in a private field: the answer goes through
/// `http::Response`, which keeps its extensions, the connection of a `101` among them, and comes back with the URL
/// given by [`ResponseBuilderExt::url`](reqwest::ResponseBuilderExt::url).
#[cfg(not(browser))]
fn answer_without(response: Response, pairs: &[(String, String)]) -> Response {
    let mut url = response.url().clone();

    if !without_pairs(&mut url, pairs) {
        return response;
    }

    let (mut parts, body) = http::Response::<reqwest::Body>::from(response).into_parts();
    let marked = reqwest::ResponseBuilderExt::url(http::Response::builder(), url)
        .body(())
        .expect("a builder given only a URL builds a response");

    parts.extensions.extend(marked.into_parts().0.extensions);
    Response::from(http::Response::from_parts(parts, body))
}

/// `response` as it is. In a browser, reqwest's answer holds the browser's, and it has no way to build one with
/// another URL: the URL of the answer keeps the key, and a middleware before `key` sees it there. The URL of an error
/// is still taken back, by [`error_without`].
#[cfg(browser)]
fn answer_without(response: Response, _pairs: &[(String, String)]) -> Response {
    response
}

/// Takes `pairs` out of the URL of each reqwest error `error` holds: itself, and in a middleware's error a reqwest error
/// or a `reqwest_middleware::Error`, as `reqwest_middleware::Error::middleware` wraps them.
fn error_without(error: &mut reqwest_middleware::Error, pairs: &[(String, String)]) {
    let inner = match error {
        reqwest_middleware::Error::Reqwest(error) => {
            if let Some(url) = error.url_mut() {
                without_pairs(url, pairs);
            }
            return;
        }
        reqwest_middleware::Error::Middleware(inner) => inner,
    };

    if let Some(url) = inner
        .downcast_mut::<reqwest::Error>()
        .and_then(reqwest::Error::url_mut)
    {
        without_pairs(url, pairs);
    } else if let Some(error) = inner.downcast_mut::<reqwest_middleware::Error>() {
        error_without(error, pairs);
    }
}

/// Takes each of `pairs` out of the query of `url`, each other pair kept as it was written; whether one was there.
fn without_pairs(url: &mut reqwest::Url, pairs: &[(String, String)]) -> bool {
    let Some(query) = url.query() else {
        return false;
    };
    let added = |segment: &&str| {
        url::form_urlencoded::parse(segment.as_bytes())
            .next()
            .is_some_and(|(name, value)| {
                pairs
                    .iter()
                    .any(|(key, secret)| *key == name && *secret == value)
            })
    };

    if !query.split('&').any(|segment| added(&segment)) {
        return false;
    }

    let kept: Vec<&str> = query.split('&').filter(|segment| !added(segment)).collect();
    let kept = kept.join("&");

    url.set_query((!kept.is_empty()).then_some(kept.as_str()));
    true
}

/// Puts `name=value` at the end of the request's query, in the place of any value of `name` it has: a call of a
/// route has none, as its query never holds the key, but the URL of a redirect may.
fn set_query_pair(request: &mut Request, name: &str, value: &str) {
    let url = request.url_mut();

    if url.query_pairs().any(|(key, _)| key == name) {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(key, _)| key != name)
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();

        url.query_pairs_mut().clear().extend_pairs(kept);
    }

    url.query_pairs_mut().append_pair(name, value);
}

/// The cookies of `headers`, each header's value as it is, then `pair`, joined with `; ` as one `Cookie` header, marked
/// sensitive.
fn merged(headers: GetAll<'_, HeaderValue>, pair: &str) -> HeaderValue {
    let mut cookies: Vec<u8> = Vec::new();

    for value in headers {
        let value = value.as_bytes().trim_ascii();

        if !value.is_empty() {
            cookies.extend_from_slice(value);
            cookies.extend_from_slice(b"; ");
        }
    }
    cookies.extend_from_slice(pair.as_bytes());

    let mut value = HeaderValue::from_bytes(&cookies).expect(
        "header values and a cookie pair, which hold no control character, make a header value",
    );
    value.set_sensitive(true);
    value
}

/// `Bearer <token>`, marked sensitive, or `None` for a token that is not a `b64token`, which no server of a contract
/// reads.
fn bearer_header(token: &str) -> Option<HeaderValue> {
    let mut value = is_token68(token)
        .then(|| HeaderValue::try_from(format!("Bearer {token}")).ok())
        .flatten()?;

    value.set_sensitive(true);
    Some(value)
}

/// The [`Route`] of a request of a contract to its api's own origin, or `None` for any other request: one that did not
/// come from the client of a contract, or a hop of [`redirects`] to another origin.
fn own_route<'a>(request: &Request, extensions: &'a Extensions) -> Option<&'a Route> {
    let origin = extensions.get::<ApiOrigin>()?;

    if origin.0 != request.url().origin() {
        return None;
    }

    extensions.get::<Route>()
}

/// What a middleware's call returns: the answer of the rest of the chain. reqwest-middleware's future is `Send`
/// natively, and not on wasm32, where what the browser gives is not: the futures that quoll returns are `Send` on both,
/// as they wrap that one. The condition is reqwest-middleware's own, `target_arch = "wasm32"`, rather than the cfg
/// `browser`, reqwest's, which `build.rs` writes.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Handled<'a> =
    Pin<Box<dyn Future<Output = reqwest_middleware::Result<Response>> + Send + 'a>>;
#[cfg(target_arch = "wasm32")]
pub(crate) type Handled<'a> =
    Pin<Box<dyn Future<Output = reqwest_middleware::Result<Response>> + 'a>>;

/// A helper of quoll's, ranked: a closure given the signature reqwest-middleware takes, for every lifetime of its
/// request.
fn helper<F>(rank: Rank, handle: F) -> Helper
where
    F: for<'a> Fn(Request, &'a mut Extensions, Next<'a>) -> Handled<'a> + Send + Sync + 'static,
{
    Helper::new(rank, handle)
}

/// Where a helper of quoll's goes among the others a [`Builder`] is given, from the first, which sees the request
/// first, to the last: the order the helpers work in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rank {
    /// [`trace`]: one span around the whole call.
    Trace,
    /// [`user_agent`].
    UserAgent,
    /// [`request_id`]: before `retry`, one id for every attempt of a call.
    RequestId,
    /// [`retry`].
    Retry,
    /// [`timeout`]: a deadline per attempt and per hop.
    Timeout,
    /// [`redirects`]: before every credential, so that each hop is given it, or not.
    Redirects,
    /// [`bearer`], [`bearer_from`], [`basic`], [`key`] and [`on_request`], in the order they are given.
    Credential,
}

/// What each helper of quoll's returns, behind an `impl Middleware`: its middleware, and its rank, by which a
/// [`Builder`] tells it from a middleware of the application's.
pub(crate) struct Helper {
    pub(crate) rank: Rank,
    inner: Box<dyn Middleware>,
}

impl Helper {
    fn new(rank: Rank, inner: impl Middleware) -> Self {
        Self {
            rank,
            inner: Box::new(inner),
        }
    }
}

/// The signature reqwest-middleware's `Middleware` has, as the `async-trait` it is written with spells it out: the
/// future of the middleware inside is passed on as it is, with no box of its own.
impl Middleware for Helper {
    fn handle<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        request: Request,
        extensions: &'life1 mut Extensions,
        next: Next<'life2>,
    ) -> Handled<'async_trait>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.inner.handle(request, extensions, next)
    }
}

/// Why a middleware fails a call: a credential that cannot be sent as it is, whose message does not show it, or a
/// redirect not followed.
#[derive(Debug)]
struct Failure(Cow<'static, str>);

impl Failure {
    fn new(message: impl Into<Cow<'static, str>>) -> Self {
        Self(message.into())
    }

    /// The error of reqwest-middleware that fails the call with `message`.
    fn fail(message: impl Into<Cow<'static, str>>) -> reqwest_middleware::Error {
        reqwest_middleware::Error::middleware(Self::new(message))
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_joins_every_cookie_the_request_had_in_one_header() {
        let mut headers = http::HeaderMap::new();
        headers.append(COOKIE, HeaderValue::from_static("theme=dark"));
        headers.append(COOKIE, HeaderValue::from_static("lang=fr; tz=utc"));
        headers.append(
            COOKIE,
            HeaderValue::from_bytes(b"name=caf\xe9").expect("a header value"),
        );

        let value = merged(headers.get_all(COOKIE), "session=s-1");

        assert_eq!(
            value.as_bytes(),
            b"theme=dark; lang=fr; tz=utc; name=caf\xe9; session=s-1"
        );
        assert!(value.is_sensitive());
    }

    #[test]
    fn a_query_key_takes_the_place_of_one_a_redirect_kept() {
        let url = reqwest::Url::parse("http://localhost/api/token?page=2&token=old&q=a+b")
            .expect("a url");
        let mut request = Request::new(http::Method::GET, url);

        set_query_pair(&mut request, "token", "new");
        assert_eq!(request.url().query(), Some("page=2&q=a+b&token=new"));

        let url = reqwest::Url::parse("http://localhost/api/token?q=a%20b").expect("a url");
        let mut request = Request::new(http::Method::GET, url);

        set_query_pair(&mut request, "token", "new");
        assert_eq!(request.url().query(), Some("q=a%20b&token=new"));
    }

    #[test]
    fn a_cookie_alone_is_the_header() {
        let headers = http::HeaderMap::new();

        assert_eq!(
            merged(headers.get_all(COOKIE), "session=s-1"),
            "session=s-1"
        );
    }
}
