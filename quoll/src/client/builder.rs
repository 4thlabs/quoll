//! The builder of a client: the helpers of quoll in the order they work in, any other middleware where it is given,
//! and the reqwest client under them.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

#[cfg(not(browser))]
use reqwest::redirect::Policy;
use reqwest_middleware::{ClientWithMiddleware, Middleware};
use sync_wrapper::SyncWrapper;

use super::{Helper, KeepsDeadline, Rank, Retrying, Served, calls_timeout, redirects};
use crate::order::arrange;
use crate::{Error, Result};

/// The redirects a builder given a credential and no `redirects` follows: reqwest's own limit.
const REDIRECTS: usize = 10;

/// What configures the reqwest client of a [`Builder`], called once, by value: never shared, so that it need not be
/// `Sync`.
type Configure =
    SyncWrapper<Box<dyn FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send>>;

/// A builder of a client with no middleware yet, on a reqwest client with reqwest's defaults.
///
/// ```no_run
/// use quoll::client;
/// # quoll::api! {
/// #     pub api Api = "/api";
/// #     #[auth(Bearer)]
/// #     pub group Notes { GET "/notes/{id}" => get(id: i64) -> String; }
/// # }
///
/// # async fn run() -> quoll::Result<()> {
/// let api = client::builder()
///     .with(client::bearer("mF_9.B5f-4.1JqM"))
///     .with(client::retry(3))
///     .with(client::request_id())
///     .build::<Api>("http://localhost:8080")?;
///
/// let note = api.notes().get(1).await?;
/// # Ok(())
/// # }
/// ```
pub fn builder() -> Builder {
    Builder::default()
}

/// Builds the client of a contract, or a `ClientWithMiddleware`, from middleware and the settings of reqwest's
/// client.
///
/// It does what `reqwest_middleware::ClientBuilder` does, with the helpers of quoll put in the order they work in.
///
/// The middleware run in the order they are given, the first seeing the request first and the answer last, except
/// the helpers of quoll, which take their places among themselves in this order, whatever the order they are given
/// in:
///
/// 1. [`trace`](super::trace), one span around the whole call;
/// 2. [`user_agent`](super::user_agent);
/// 3. [`request_id`](super::request_id), before `retry`, so that every attempt of a call has one id;
/// 4. [`retry`](super::retry);
/// 5. [`timeout`](super::timeout), a deadline per attempt and per hop;
/// 6. [`redirects`](super::redirects), before every credential, so that each hop is given it or not;
/// 7. the credentials, [`bearer`](super::bearer), [`bearer_from`](super::bearer_from), [`basic`](super::basic) and
///    [`key`](super::key), and [`on_request`](super::on_request), in the order they are given.
///
/// A middleware of the application's keeps its place: the helpers are sorted into the places they were given at, and
/// any other stays where it is. A middleware that adds a credential comes after `redirects`, as the helpers do. A
/// helper is told by its type: one wrapped in a middleware of the application's is a middleware of the application's.
///
/// Given a credential, `bearer`, `bearer_from`, `basic`, `key` or `on_request`, and no `redirects`, the builder adds
/// `redirects(10)` itself, reqwest's own limit, so that redirects are still followed, but each hop through the
/// credentials: reqwest's own policy follows them below every middleware, with the headers of the first request, and
/// keeps the key of a header scheme, or what `on_request` adds, on a hop to another origin. A `redirects(n)` given is
/// kept as it is.
///
/// ```no_run
/// use quoll::client;
/// use reqwest::Request;
/// # quoll::api! { pub api Api = "/api"; pub group Notes { GET "/notes" => list() -> String; } }
///
/// # fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let sign = client::on_request(|request: &mut Request, _: &quoll::Route| {
///     request.headers_mut().insert("X-Signature", http::HeaderValue::from_static("s-1"));
/// });
/// let proxy = reqwest::Proxy::all("http://proxy.example.com:3128")?;
///
/// // `redirects` runs before `sign`, and `request_id` before `retry`.
/// let api = client::builder()
///     .http(move |http| http.proxy(proxy))
///     .with(sign)
///     .with(client::retry(3))
///     .with(client::request_id())
///     .with(client::redirects(5))
///     .build::<Api>("http://localhost:8080")?;
/// # Ok(())
/// # }
/// ```
#[derive(Default)]
pub struct Builder {
    http: Vec<Configure>,
    middleware: Vec<(Option<Rank>, Arc<dyn Middleware>)>,
}

impl Builder {
    /// Adds `middleware`: a helper of quoll's, at the place its kind works at, or any other, at the place it is given.
    pub fn with<M: Middleware>(mut self, middleware: M) -> Self {
        let any = &middleware as &dyn Any;
        let rank = match any.downcast_ref::<Helper>() {
            Some(helper) => Some(helper.rank),
            None => any.is::<Retrying>().then_some(Rank::Retry),
        };

        self.middleware.push((rank, Arc::new(middleware)));
        self
    }

    /// Configures the reqwest client under the middleware, with `configure`, given its `reqwest::ClientBuilder`: a
    /// proxy, TLS, a pool. Each closure given is called in turn, when the client is built.
    ///
    /// With [`redirects`](super::redirects), given or added for a credential, the reqwest client follows no
    /// redirect, whatever `configure` sets: `redirects` follows them itself. Without it, the client follows them as
    /// reqwest does, ten at most.
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// use quoll::client;
    ///
    /// # fn run() -> quoll::Result<()> {
    /// let http = client::builder()
    ///     .http(|http| http.pool_idle_timeout(Duration::from_secs(30)))
    ///     .build_http()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn http<F>(mut self, configure: F) -> Self
    where
        F: FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + 'static,
    {
        self.http.push(SyncWrapper::new(Box::new(configure)));
        self
    }

    /// Builds a client of the api `A` served at `served`, its URL as `"http://localhost:8080"` or `&url`, sending its
    /// requests through the middleware: what `Api::client_with` gives from the `ClientWithMiddleware` of
    /// [`build_http`](Self::build_http).
    ///
    /// With the feature `in-process`, `served` may be `&server`, a `server::InProcess`: its middleware, which answers
    /// each request in the process, goes last in the chain, after every middleware given, whatever their order. With
    /// no [`redirects`](super::redirects) given, the chain gets `redirects(10)`, so that the client follows redirects
    /// as reqwest does over the network.
    ///
    /// # Errors
    ///
    /// When reqwest cannot build its client, or the URL of `served` is not an `http` or `https` URL with no query.
    pub fn build<A: Contract>(self, served: impl Served) -> Result<A::Client> {
        let http = self.chained()?.ending_at(&served);

        A::client_with(http, served.url())
    }

    /// Builds the `ClientWithMiddleware`, which `Api::client_with` takes: one for the clients of several contracts,
    /// which then share its connections.
    ///
    /// # Errors
    ///
    /// When reqwest cannot build its client, as when its TLS cannot be set up.
    pub fn build_http(self) -> Result<ClientWithMiddleware> {
        Ok(self.chained()?.built())
    }

    /// The chain of the middleware in their places, on the reqwest client.
    fn chained(self) -> Result<Chain> {
        let given = |wanted: Rank| {
            self.middleware
                .iter()
                .any(|(rank, _)| *rank == Some(wanted))
        };
        let follows = given(Rank::Redirects);
        let credentials = given(Rank::Credential);
        let bounded = given(Rank::Timeout);

        let ranked = self
            .middleware
            .into_iter()
            .map(|(rank, middleware)| (rank, (rank, middleware)))
            .collect();
        let mut chain = arrange(ranked);

        if credentials && !follows {
            added(&mut chain, Rank::Redirects, Arc::new(redirects(REDIRECTS)));
        }

        // The deadline a call gives itself, kept for each attempt and each hop.
        if !bounded {
            added(&mut chain, Rank::Timeout, Arc::new(calls_timeout()));
        }

        let mut http = reqwest::Client::builder();

        for configure in self.http {
            http = (configure.into_inner())(http);
        }

        // A browser follows redirects itself, below every middleware, and reqwest has no policy there.
        #[cfg(not(browser))]
        if credentials || follows {
            http = http.redirect(Policy::none());
        }

        let http = http.build().map_err(|error| {
            Error::misuse("the http client cannot be built", Some(Box::new(error)))
        })?;

        // The chain holds a `timeout`, given or added: a call's deadline is kept for each attempt, which the call
        // knows before it is sent.
        Ok(Chain {
            http,
            placed: chain,
            keeps_deadline: true,
        })
    }
}

/// The middleware of a client in their places, on its reqwest client: the chain of a [`Builder`], or the empty one of
/// `Api::client`.
pub(crate) struct Chain {
    http: reqwest::Client,
    placed: Vec<Placed>,
    /// Whether the chain holds a `timeout`, which keeps the deadline a call gives itself for each attempt.
    keeps_deadline: bool,
}

impl Chain {
    /// The empty chain of `Api::client`, on `http`.
    pub(crate) fn bare(http: reqwest::Client) -> Self {
        Self {
            http,
            placed: Vec::new(),
            keeps_deadline: false,
        }
    }

    /// The chain of a client of the api at `served`. For a server in the process, its middleware goes last, whatever
    /// the middleware before, so that a request never reaches the network; and with no `redirects`, the chain gets
    /// `redirects(10)` at its place, so that it follows redirects as reqwest does over the network.
    pub(crate) fn ending_at(self, served: &impl Served) -> ClientWithMiddleware {
        #[cfg(feature = "in-process")]
        if let Some(server) = served.server() {
            return self.ending_at_server(server);
        }

        #[cfg(not(feature = "in-process"))]
        let _ = served;

        self.built()
    }

    /// The chain with `server`, the middleware of a server in the process, last, after `redirects`.
    #[cfg(feature = "in-process")]
    fn ending_at_server(mut self, server: Arc<dyn Middleware>) -> ClientWithMiddleware {
        let follows = self
            .placed
            .iter()
            .any(|(rank, _)| *rank == Some(Rank::Redirects));

        if !follows {
            added(
                &mut self.placed,
                Rank::Redirects,
                Arc::new(redirects(REDIRECTS)),
            );
        }

        self.placed.push((None, server));
        self.built()
    }

    /// The `ClientWithMiddleware` of the chain as it is.
    fn built(self) -> ClientWithMiddleware {
        let mut built = reqwest_middleware::ClientBuilder::new(self.http);

        if self.keeps_deadline {
            built = built.with_init(reqwest_middleware::Extension(KeepsDeadline));
        }

        self.placed
            .into_iter()
            .fold(built, |built, (_, middleware)| built.with_arc(middleware))
            .build()
    }
}

/// A middleware in its place in the chain, with its rank when it is a helper of quoll's.
type Placed = (Option<Rank>, Arc<dyn Middleware>);

/// Puts `middleware`, a helper the builder adds of its own, of `rank`, into `chain`, arranged already: before the first
/// helper ranked after it, else after the last helper, else at the end. Added before the chain is arranged, it would
/// take a place of its own, and move the helpers given after a middleware of the application's before it.
fn added(chain: &mut Vec<Placed>, rank: Rank, middleware: Arc<dyn Middleware>) {
    let after = chain
        .iter()
        .position(|(placed, _)| placed.is_some_and(|placed| placed > rank));
    let last = chain.iter().rposition(|(placed, _)| placed.is_some());
    let at = after.or(last.map(|last| last + 1)).unwrap_or(chain.len());

    chain.insert(at, (Some(rank), middleware));
}

/// Shows how many middleware and settings it holds, which have no `Debug` of their own.
impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("http", &self.http.len())
            .field("middleware", &self.middleware.len())
            .finish()
    }
}

/// The api of a contract, of which [`Builder::build`] builds a client: `quoll::api!` implements it on the api's type,
/// `Api`, with the feature `client`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not the api of a contract, of which `client::Builder::build` builds a client",
    label = "not the api of a contract",
    note = "the api is the type `quoll::api!` names after `api`, as `Api` in `pub api Api = \"/api\";`, and it has a client when `quoll` has the feature `client`"
)]
pub trait Contract {
    /// The client of the api, `ApiClient`.
    type Client;

    /// A client of the api served at `url`, sending its requests through `http`: what `Api::client_with` does.
    ///
    /// # Errors
    ///
    /// When `url` is not an `http` or `https` URL with no query.
    fn client_with(http: ClientWithMiddleware, url: &str) -> Result<Self::Client>;
}
