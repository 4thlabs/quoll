//! The server side of what `quoll::api!` writes: the routes of a group on an axum router, the caller authenticated and
//! the arguments read from a request, and the answers, streams among them, an error answered as an RFC 9457
//! problem.

use std::any::Any;
use std::borrow::Cow;
use std::error::Error as StdError;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, FromRequestParts, RawPathParams};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, on};
use futures_util::FutureExt;
use http::request::Parts;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::__private::content_type::{
    self, FORM, JSON, MULTIPART, OCTET_STREAM, PROBLEM, TEXT, TEXT_UTF8, media_type_value,
};
use crate::__private::fields::{self, Field};
use crate::__private::group::{BodyInfo, RouteInfo};
use crate::__private::known::{IsAccepted, IsBytes, IsCreated, IsForm, IsText};
use crate::__private::read::{Deserialized, Read};
use crate::__private::text;
use crate::error::Repr;
use crate::server::{body_limit, trace};
use crate::{Authenticate, Error, Result, Route, Scoped, ServerScheme};

mod cached;
mod caller;
mod stream;

pub use axum::routing::MethodFilter;
pub use cached::{Detached, Forget, RouteCache, write};
pub(crate) use caller::give;
pub use caller::{IsGiven, RouteCaller};
pub(crate) use stream::ended_on_stop;
pub use stream::{Written, byte_stream, events, json_lines};

/// The descriptor of a group served by `S`, a service implementing the group's server trait: how an api's router serves
/// a group it lists, reaching it by its descriptor alone. Generic over the service, as the group's impl bounds it by
/// the group's trait, which the api does not name for a group it lists, only for those of its block. Not bound on
/// `Served`, which the api checks on its own: the router's bound on a group with no server side is then no second
/// error where the api is written.
///
/// Its message shows where the router is called with a group that has no server side, which implements `Serve` for no
/// service. For a service that lacks the trait of a group that has one, rustc names that trait instead, the impl's
/// bound.
#[diagnostic::on_unimplemented(
    message = "the group has no server side, which no service can serve",
    label = "a service of a group with `#[server(none)]`",
    note = "remove `#[server(none)]` from the group's `quoll::group!`, or write it on the api, which then only calls its groups"
)]
pub trait Serve<S> {
    /// Adds the group's routes, served by `service`, to `router`, each with its route of `routes`, the table of the
    /// api that lists the group. Named so that no call of the application's, `serve`, takes it for a candidate.
    fn serve_group(router: Routes, service: S, routes: &'static [crate::Route]) -> Routes;
}

/// The routes of an api, which its groups add theirs to: the router of the routes that have no fixed field in their
/// body, and the routes that have, which [`Routes::finish`] serves once every group has added its own, as two of
/// them, from two groups, may share a method and a path.
#[derive(Default)]
pub struct Routes {
    router: Router,
    fielded: Vec<Fielded>,
    prefix: &'static str,
    paths: Vec<&'static str>,
}

impl std::fmt::Debug for Routes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routes")
            .field("fielded", &self.fielded.len())
            .finish_non_exhaustive()
    }
}

/// What a route does with a request, once it is the one that serves it.
type Endpoint = Arc<dyn Fn(axum::extract::Request) -> BoxFuture<Response> + Send + Sync>;

/// A future of an answer, boxed.
type BoxFuture<T> = std::pin::Pin<Box<dyn Future<Output = T> + Send>>;

/// The parameters of a request's path, percent-decoded, which [`Request::path`] gives.
#[derive(Debug)]
pub struct PathParams(RawPathParams);

impl PathParams {
    /// The parameter `name`, read from its text as a header is into `T`: an integer, a float, a `bool`, a `char`, a
    /// string, a UUID, a unit variant, or a newtype around one of them.
    ///
    /// # Errors
    ///
    /// A 400 when its text is not a `T`. A 500, logged, when `T` is not read from text, as a struct, or the path has
    /// no parameter `name`, which the route's own path always gives.
    pub fn read<T: DeserializeOwned>(&self, name: &'static str) -> Result<T> {
        // The route's own capture is the last of its name: a router it is nested in, under `/tenants/{id}`, lists its
        // own first.
        let text = self
            .0
            .iter()
            .filter_map(|(key, value)| (key == name).then_some(value))
            .last();

        text::from_text(text).map_err(|error| match error {
            text::TextError::Invalid(message) => Error::bad_request(format!(
                "the path parameter `{name}` is not valid: {message}"
            )),
            text::TextError::NotText(message) => Error::internal(format!(
                "the path parameter `{name}` cannot be read: {message}"
            )),
            text::TextError::Missing => Error::internal(format!(
                "the path has no parameter `{name}`, which its route reads"
            )),
        })
    }
}

/// A route with fixed fields in its body, `#[body(...)]`.
struct Fielded {
    route: &'static Route,
    fields: &'static [Field],
    format: Format,
    endpoint: Endpoint,
}

/// How a body with fixed fields is read: the format its fields are looked for in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// JSON.
    Json,
    /// A form, `Form<T>`.
    Form,
}

impl Format {
    /// The format of a route's `body` when it may hold fixed fields: its JSON or a form, not text or bytes.
    fn of(body: BodyInfo) -> Option<Self> {
        match body {
            BodyInfo::Of(JSON) => Some(Self::Json),
            BodyInfo::Of(FORM) => Some(Self::Form),
            BodyInfo::Of(_) | BodyInfo::Bytes | BodyInfo::None => None,
        }
    }

    /// Whether `body`, of this format, holds `fields`.
    ///
    /// # Errors
    ///
    /// The text of the format's error when the body does not read as a struct or a map of its fields' types.
    fn holds(self, body: &[u8], fields: &'static [Field]) -> std::result::Result<bool, String> {
        match self {
            Self::Json => {
                let mut deserializer = serde_json::Deserializer::from_slice(body);
                let held = fields::holds(&mut deserializer, fields)
                    .and_then(|held| deserializer.end().map(|()| held));

                held.map_err(|error| error.to_string())
            }
            // serde_html_form gathers a key given twice into one value, which no field's type reads.
            Self::Form if repeats_a_field(body, fields) => Ok(false),
            Self::Form => fields::holds(serde_html_form::Deserializer::from_bytes(body), fields)
                .map_err(|error| error.to_string()),
        }
    }

    /// Whether `headers` name this format's media type, whatever its parameters: the route that reads it says what
    /// it refuses of them, a charset other than UTF-8 for a form.
    fn is_named(self, headers: &HeaderMap) -> bool {
        match self {
            Self::Json => content_type::is_json(headers),
            Self::Form => content_type::is(headers, FORM, false),
        }
    }

    /// Whether `headers` say the body is of this format, as the route reads it.
    fn is_sent(self, headers: &HeaderMap) -> bool {
        match self {
            Self::Json => content_type::is_json(headers),
            Self::Form => content_type::is(headers, FORM, true),
        }
    }

    /// Its media type.
    const fn media_type(self) -> &'static str {
        match self {
            Self::Json => JSON,
            Self::Form => FORM,
        }
    }
}

impl Routes {
    /// No route yet, of an api with no prefix.
    pub fn new() -> Self {
        Self::default()
    }

    /// No route yet, of an api under `prefix`, `/api`, whose router answers a problem 404 for a path under it that
    /// no route serves.
    pub fn under(prefix: &'static str) -> Self {
        Self {
            prefix,
            ..Self::default()
        }
    }

    /// The router, with every route: a route with fixed fields alone on its method and path is served as any other,
    /// and the ones that share them by the one whose fields the body holds. Under a prefix, a path no route serves
    /// answers a problem 404, the prefix itself among them, so that a page served beside the api never answers there;
    /// a path a route serves keeps axum's 405 for another method.
    ///
    /// # Panics
    ///
    /// When axum refuses a route's method or its path, which the macro has checked it would not.
    pub fn finish(self) -> Router {
        let mut router = self.router;
        let mut fielded = self.fielded;

        if !self.prefix.is_empty() {
            let prefix = self.prefix;
            let slashed = format!("{prefix}/");
            let served = self.paths.contains(&slashed.as_str())
                || fielded.iter().any(|route| route.route.path() == slashed);

            // A wildcard among the routes would clash with a parameter of a route at its place, `/api/{id}`: a nested
            // router's fallback sits apart from the routes, under the prefix and every path below it, and stays when
            // `fallback_service` replaces the router's own. Its wildcard needs a segment, so `/api/` is a route.
            if !served {
                router = router.route(&slashed, any(no_route));
            }

            router = router.nest(prefix, Router::new().fallback(no_route));
        }

        while !fielded.is_empty() {
            let first = fielded.remove(0);
            let (method, path) = (first.route.method().clone(), first.route.path());
            let (mut shared, rest): (Vec<Fielded>, Vec<Fielded>) = fielded
                .into_iter()
                .partition(|other| *other.route.method() == method && other.route.path() == path);
            fielded = rest;

            let filter =
                MethodFilter::try_from(method).expect("the macro writes a method axum serves");

            if shared.is_empty() {
                let endpoint = first.endpoint;

                router = router.route(path, on(filter, move |request| endpoint(request)));
                continue;
            }

            shared.insert(0, first);

            let shared: Arc<[Fielded]> = shared.into();
            router = router.route(
                path,
                on(filter, move |request| pick(Arc::clone(&shared), request)),
            );
        }

        router
    }
}

/// The answer of a path under an api's prefix that no route serves.
async fn no_route() -> Response {
    Error::not_found("no route of the api serves this path").into_response()
}

/// Serves `request` by the one of `routes`, of one method and path, whose fields its body holds. The body is read
/// first, within the limit axum sets, as it picks the route, which then authenticates the request and reads it: so
/// the answer of a body of no route's, before, says nothing of the routes nor of their fields.
async fn pick(routes: Arc<[Fielded]>, request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let named: Vec<&Fielded> = routes
        .iter()
        .filter(|route| route.format.is_named(&parts.headers))
        .collect();

    let Some(first) = named.first() else {
        let mut media_types: Vec<String> = Vec::new();

        for route in routes.iter() {
            let media_type = format!("`{}`", route.format.media_type());

            if !media_types.contains(&media_type) {
                media_types.push(media_type);
            }
        }

        return unsupported(format!(
            "the body is read as {}: send it with one `Content-Type` of them",
            media_types.join(" or ")
        ))
        .into_response();
    };

    // A media type the routes read with a parameter they refuse, a form's charset, is refused by its first route.
    if !first.format.is_sent(&parts.headers) {
        return (first.endpoint)(http::Request::from_parts(parts, body)).await;
    }

    let bytes =
        match axum::body::Bytes::from_request(http::Request::from_parts(parts.clone(), body), &())
            .await
        {
            Ok(bytes) => bytes,
            Err(error) => return body_rejected(error.status(), error.body_text()).into_response(),
        };

    // A body that does not read as a route's fields is one that does not hold them: told apart, they would say the
    // types of the fields to a request that is not authenticated.
    let picked = named
        .iter()
        .find(|route| route.format.holds(&bytes, route.fields) == Ok(true));
    let Some(picked) = picked else {
        return Error::bad_request(
            "the body does not hold the fixed fields of any route of this method and path",
        )
        .into_response();
    };

    (picked.endpoint)(http::Request::from_parts(parts, Body::from(bytes))).await
}

/// The routes of one group, each served by the group's service.
pub struct Group<S> {
    routes: Routes,
    service: Arc<S>,
}

impl<S: Send + Sync + 'static> Group<S> {
    /// Starts adding the routes of `service` to `routes`.
    pub fn new(routes: Routes, service: S) -> Self {
        Self {
            routes,
            service: Arc::new(service),
        }
    }

    /// Serves `route`, which `info` describes, with `handler`, given the service and the request. An error it returns
    /// is answered as a problem; a 401 carries a `WWW-Authenticate` challenge for each scheme of `C`, the schemes the
    /// route takes, as RFC 9110 asks, and none on a route that takes no scheme, `()`. Every answer carries the route in
    /// its extensions, where a layer reads it, and the span of `server::trace` names its operation. A panic of
    /// `handler`, the app's `authenticate` among what it runs, is answered 500.
    ///
    /// A route whose body holds fixed fields, `#[body(...)]`, is served by itself when no other route has its method
    /// and path, else beside the ones that have, each body served by the route whose fields it holds.
    ///
    /// # Panics
    ///
    /// When axum refuses the route's method or its path, which the macro has checked it would not.
    pub fn route<C, F, Fut>(
        mut self,
        route: &'static Route,
        info: &'static RouteInfo,
        handler: F,
    ) -> Self
    where
        C: Challenges,
        F: Fn(Arc<S>, Request) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let endpoint = self.endpoint::<C, F, Fut>(route, handler);

        if let Some(format) = Format::of(info.body).filter(|_| !info.fields.is_empty()) {
            self.routes.fielded.push(Fielded {
                route,
                fields: info.fields,
                format,
                endpoint,
            });

            return self;
        }

        let method = MethodFilter::try_from(route.method().clone())
            .expect("the macro writes a method axum serves");

        self.routes.paths.push(route.path());
        self.routes.router = self
            .routes
            .router
            .route(route.path(), on(method, move |request| endpoint(request)));
        self
    }

    /// What `route` does with a request, by `handler`.
    fn endpoint<C, F, Fut>(&self, route: &'static Route, handler: F) -> Endpoint
    where
        C: Challenges,
        F: Fn(Arc<S>, Request) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let service = Arc::clone(&self.service);

        Arc::new(move |request: axum::extract::Request| {
            trace::record_route(request.extensions(), route);

            let answer = handler(Arc::clone(&service), Request::new(request));

            // The answer of an error is made inside the catch: to log the error runs its `Display`, the app's code.
            let answer = async move {
                answer
                    .await
                    .unwrap_or_else(|error| challenged::<C>(error.into_response()))
            };

            Box::pin(async move {
                let mut response = AssertUnwindSafe(answer)
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|panic| panicked(panic).into_response());

                response.extensions_mut().insert(route.clone());
                response
            })
        })
    }

    /// The routes, with the group's.
    pub fn finish(self) -> Routes {
        self.routes
    }
}

/// The error of a panic of the app's code, a 500 of the server's own, which logs as any other does. The message of the
/// panic, which `_panic` holds, is the panic hook's alone.
fn panicked(_panic: Box<dyn Any + Send>) -> Error {
    Error::internal("the code of the route panicked")
}

/// The schemes a route takes, whose challenges its 401 carries: `()` for none, a scheme, or a tuple of two to four
/// schemes for `#[auth(A | B)]`, whose challenges come in their order.
pub trait Challenges: 'static {
    /// Adds a `WWW-Authenticate` per scheme to the headers of a 401.
    fn challenge(headers: &mut HeaderMap);
}

impl Challenges for () {
    fn challenge(_headers: &mut HeaderMap) {}
}

impl<S: ServerScheme> Challenges for S {
    fn challenge(headers: &mut HeaderMap) {
        headers.append(header::WWW_AUTHENTICATE, S::CHALLENGE);
    }
}

/// A service that authenticates the credentials of the schemes `C`: a scheme, or a tuple of two to four schemes for
/// `#[auth(A | B)]`, which give one caller. The first scheme whose credential a request carries decides: a wrong one is
/// refused, and the next schemes are not tried.
pub trait Authenticates<C>: Send + Sync + 'static {
    /// The caller every scheme of `C` gives.
    type Caller: Send + Sync + 'static;

    /// The credential the request carries, of the first scheme that finds one.
    type Found: Send + 'static;

    /// The caller the app gave a tool call, with `Tools::with_caller`, for the first scheme of `C` given one; `None`
    /// when it gave none, as on a request of the network.
    fn given(request: &Parts) -> Option<Arc<Self::Caller>>;

    /// The credential of the first scheme of `C` the request carries; `None` when it carries none.
    ///
    /// # Errors
    ///
    /// The error of the first scheme whose credential is not well formed.
    fn find(request: &Parts) -> Result<Option<Self::Found>>;

    /// The caller `found` stands for, from the service's `authenticate` for its scheme.
    fn authenticate(&self, found: Self::Found)
    -> impl Future<Output = Result<Self::Caller>> + Send;
}

impl<A: Authenticate<S>, S: ServerScheme> Authenticates<S> for A {
    type Caller = A::Caller;
    type Found = S::Credential;

    fn given(request: &Parts) -> Option<Arc<A::Caller>> {
        caller::given::<A, S>(&request.extensions)
    }

    fn find(request: &Parts) -> Result<Option<S::Credential>> {
        S::read(request)
    }

    fn authenticate(&self, found: S::Credential) -> impl Future<Output = Result<A::Caller>> + Send {
        Authenticate::<S>::authenticate(self, found)
    }
}

/// The credential the schemes `Self` read, named without the service: a field of the key of a cached route, which the
/// macro writes as a struct. It is the [`Found`](Authenticates::Found) of each service that authenticates `Self`.
pub trait Credentials {
    /// The credential of the scheme, or of the first scheme of an alternative that the request carries.
    type Found;
}

impl<S: ServerScheme> Credentials for S {
    type Found = S::Credential;
}

/// The credential of one scheme of an alternative, or of the ones after it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Either<L, R> {
    /// The first scheme's.
    First(L),
    /// One of the next schemes'.
    Next(R),
}

/// Implements `Challenges` and `Authenticates` for a tuple of schemes: its first one, then the tuple of the others.
macro_rules! alternatives {
    ($first:ident, $rest:ty; $($scheme:ident),+) => {
        impl<$($scheme: ServerScheme),+> Credentials for ($($scheme,)+) {
            type Found = Either<<$first as Credentials>::Found, <$rest as Credentials>::Found>;
        }

        impl<$($scheme: ServerScheme),+> Challenges for ($($scheme,)+) {
            fn challenge(headers: &mut HeaderMap) {
                $(<$scheme as Challenges>::challenge(headers);)+
            }
        }

        impl<A, $($scheme: ServerScheme),+> Authenticates<($($scheme,)+)> for A
        where
            A: Authenticates<$first> + Authenticates<$rest, Caller = <A as Authenticates<$first>>::Caller>,
        {
            type Caller = <A as Authenticates<$first>>::Caller;
            type Found = Either<<A as Authenticates<$first>>::Found, <A as Authenticates<$rest>>::Found>;

            fn given(request: &Parts) -> Option<Arc<Self::Caller>> {
                <A as Authenticates<$first>>::given(request)
                    .or_else(|| <A as Authenticates<$rest>>::given(request))
            }

            fn find(request: &Parts) -> Result<Option<Self::Found>> {
                if let Some(found) = <A as Authenticates<$first>>::find(request)? {
                    return Ok(Some(Either::First(found)));
                }

                Ok(<A as Authenticates<$rest>>::find(request)?.map(Either::Next))
            }

            fn authenticate(&self, found: Self::Found) -> impl Future<Output = Result<Self::Caller>> + Send {
                async move {
                    match found {
                        Either::First(found) => <A as Authenticates<$first>>::authenticate(self, found).await,
                        Either::Next(found) => <A as Authenticates<$rest>>::authenticate(self, found).await,
                    }
                }
            }
        }
    };
}

alternatives!(S1, S2; S1, S2);
alternatives!(S1, (S2, S3); S1, S2, S3);
alternatives!(S1, (S2, S3, S4); S1, S2, S3, S4);

/// The caller of a route that takes a credential.
///
/// # Errors
///
/// A 401 when the request carries none.
pub fn required<T>(caller: Option<T>) -> Result<T> {
    caller.ok_or_else(|| {
        Error::unauthorized("the request carries no credential, which this route takes")
    })
}

/// Refuses a caller that lacks one of `scopes`, the scopes of a route's `#[auth(...)]`, every one of which it needs.
///
/// # Errors
///
/// A 403 that names the first scope the caller lacks.
pub fn authorize<C: Scoped + ?Sized>(caller: &C, scopes: &[&str]) -> Result<()> {
    match scopes.iter().find(|scope| !caller.has_scope(scope)) {
        Some(scope) => Err(Error::new(
            StatusCode::FORBIDDEN,
            format!("the caller lacks the scope `{scope}`, which this route takes"),
        )),
        None => Ok(()),
    }
}

/// A 401 with the challenges of the schemes `C`: a client knows so which credential to send. A 401 whose error gave
/// its own `WWW-Authenticate` keeps it in their place.
fn challenged<C: Challenges>(mut response: Response) -> Response {
    if response.status() == StatusCode::UNAUTHORIZED
        && !response.headers().contains_key(header::WWW_AUTHENTICATE)
    {
        C::challenge(response.headers_mut());
    }

    response
}

/// A request, from which a handler reads its caller, then its arguments: the path, the query, then the body.
pub struct Request {
    parts: Parts,
    body: Body,
}

impl Request {
    fn new(request: axum::extract::Request) -> Self {
        let (parts, body) = request.into_parts();

        Self { parts, body }
    }

    /// The caller the app gave the request, as [`caller`](Request::caller), or the one `service` makes of the
    /// credential of the schemes `C` it carries: a scheme, or a tuple of schemes of which the first one whose
    /// credential the request carries decides. Only the headers and the query are read: a request refused never has
    /// its body read.
    ///
    /// # Errors
    ///
    /// A 401 when the request carries no credential of `C`, or one that is not well formed; the error of `service`'s
    /// `authenticate` as it is, a 401 for a credential it does not know or a 500 for its own failure.
    pub fn authenticate<'a, C, A>(
        &self,
        service: &'a A,
    ) -> impl Future<Output = Result<RouteCaller<A::Caller>>> + Send + use<'a, C, A>
    where
        A: Authenticates<C>,
    {
        let caller = self.authenticate_optional::<C, A>(service);

        async move { required(caller.await?) }
    }

    /// The caller `service` makes of the credential of the schemes `C`, as [`authenticate`](Request::authenticate),
    /// or `None` when the request carries no credential: a route with `#[auth(..., optional)]`.
    ///
    /// # Errors
    ///
    /// A 401 for a credential that is not well formed; the error of `service`'s `authenticate` as it is.
    pub fn authenticate_optional<'a, C, A>(
        &self,
        service: &'a A,
    ) -> impl Future<Output = Result<Option<RouteCaller<A::Caller>>>> + Send + use<'a, C, A>
    where
        A: Authenticates<C>,
    {
        let caller = self
            .credential::<C, A>(service)
            .map(|found| self.caller::<C, A>(service, found));

        async move { caller?.await }
    }

    /// The caller of the route: the one the app gave the request for a scheme of `C`, a tool call's, or else the one
    /// `service` makes of `found`, the [`credential`](Request::credential) it carries; `None` with neither.
    ///
    /// # Errors
    ///
    /// The error of `service`'s `authenticate` as it is.
    pub fn caller<'a, C, A>(
        &self,
        service: &'a A,
        found: Option<A::Found>,
    ) -> impl Future<Output = Result<Option<RouteCaller<A::Caller>>>> + Send + use<'a, C, A>
    where
        A: Authenticates<C>,
    {
        // Read now, so that the future does not borrow the request, whose body is not `Sync`.
        let given = <A as Authenticates<C>>::given(&self.parts);

        async move {
            if let Some(given) = given {
                return Ok(Some(RouteCaller::Given(given)));
            }

            let Some(found) = found else {
                return Ok(None);
            };

            <A as Authenticates<C>>::authenticate(service, found)
                .await
                .map(|caller| Some(RouteCaller::Authenticated(caller)))
        }
    }

    /// The credential of the schemes `C` the request carries, `None` when it carries none, as `service` reads it: the
    /// part of the key of a cached route that its caller gives. Only the headers and the query are read, and nothing
    /// when the app gave the request its caller, which needs no credential.
    ///
    /// # Errors
    ///
    /// A 401 for a credential that is not well formed.
    pub fn credential<C, A>(&self, _service: &A) -> Result<Option<A::Found>>
    where
        A: Authenticates<C>,
    {
        if <A as Authenticates<C>>::given(&self.parts).is_some() {
            return Ok(None);
        }

        <A as Authenticates<C>>::find(&self.parts)
    }

    /// What a cached route's load keeps of this request: its span, its id and its bound.
    pub fn detached(&self) -> Detached {
        Detached::of(&self.parts)
    }

    /// The path's parameters, percent-decoded, which [`PathParams::read`] reads by name: a router the api's is nested
    /// in gives its own too.
    ///
    /// # Errors
    ///
    /// A 400 when a parameter is not UTF-8 once decoded. A 500 when the request was not routed through a path with
    /// parameters, as for a handler called outside the api's router.
    pub async fn path(&mut self) -> Result<PathParams> {
        RawPathParams::from_request_parts(&mut self.parts, &())
            .await
            .map(PathParams)
            .map_err(|error| rejected(error.status(), error.body_text()))
    }

    /// The query, read as serde_html_form reads a form into `T`: the struct the macro writes for the route, a field
    /// per key. An `Option` may be missing; an empty value, `?limit=`, is `None` for a number or a `bool` and `Some("")`
    /// for a string. A `Vec` takes every value of its key, and is empty when the key is missing.
    ///
    /// # Errors
    ///
    /// A 400 when the query does not read as `T`, or a value is not UTF-8 once decoded.
    pub fn query<T: DeserializeOwned>(&self) -> Result<T> {
        let query = self.parts.uri.query().unwrap_or_default();

        from_form(query.as_bytes(), "the query")
    }

    /// The header `name`, read from its text as a path parameter is, into `T`: an integer, a string, a unit variant,
    /// or an `Option` of one, which is `None` when the header is missing.
    ///
    /// # Errors
    ///
    /// A 400 when the header is missing and `T` is not an `Option`, given more than once, not UTF-8, or not a `T`.
    pub fn header<T: DeserializeOwned>(&self, name: &'static str) -> Result<T> {
        let mut values = self.parts.headers.get_all(name).iter();
        let value = values.next();

        if values.next().is_some() {
            return Err(Error::bad_request(format!(
                "the header `{name}` is given more than once, and this route reads one value"
            )));
        }

        let text = value
            .map(|value| std::str::from_utf8(value.as_bytes()))
            .transpose()
            .map_err(|_| Error::bad_request(format!("the header `{name}` is not UTF-8")))?;

        text::from_text(text).map_err(|error| match error {
            text::TextError::Missing => Error::bad_request(format!(
                "the request has no header `{name}`, which this route takes"
            )),
            text::TextError::Invalid(message) | text::TextError::NotText(message) => {
                Error::bad_request(format!("the header `{name}` is not valid: {message}"))
            }
        })
    }

    /// The body, read as the JSON of `T`, which holds the route's fixed `fields`.
    ///
    /// # Errors
    ///
    /// The read resolves to a 400 when the body does not hold the fields or is not the JSON of `T`, as a `T` with
    /// `#[serde(deny_unknown_fields)]` refuses them, a 415 when the request does not say it sends JSON or names more
    /// than one content type, and the status axum gives when the body cannot be read, as a 413 for one too large.
    pub fn json<T: Deserialized + Send + 'static>(self, fields: &'static [Field]) -> Read<T> {
        if fields.is_empty() {
            return Read::new(self.read_json());
        }

        Read::new(self.read_json_with(fields))
    }

    /// The body, read as JSON with its fixed fields: once for the fields, then into `T`, which ignores them.
    async fn read_json_with<T: DeserializeOwned>(self, fields: &'static [Field]) -> Result<T> {
        if !content_type::is_json(&self.parts.headers) {
            return Err(unsupported(format!(
                "the body is read as `{JSON}`: send it with one `Content-Type: {JSON}`"
            )));
        }

        let body = self.read().await?;
        check_fields(Format::Json.holds(&body, fields), fields)?;

        match axum::Json::<T>::from_bytes(&body) {
            Ok(axum::Json(value)) => Ok(value),
            Err(JsonRejection::JsonDataError(error)) => Err(Error::bad_request(error.body_text())),
            Err(error) => Err(body_rejected(error.status(), error.body_text())),
        }
    }

    /// The body, read as JSON, as [`Request::json`] reads it.
    async fn read_json<T: DeserializeOwned>(self) -> Result<T> {
        // axum reads the first `Content-Type` alone: a second one is refused here, as every other body refuses it.
        if self
            .parts
            .headers
            .get_all(header::CONTENT_TYPE)
            .iter()
            .nth(1)
            .is_some()
        {
            return Err(unsupported(format!(
                "the body is read as `{JSON}`: send it with one `Content-Type: {JSON}`"
            )));
        }

        let request = http::Request::from_parts(self.parts, self.body);

        match axum::Json::<T>::from_request(request, &()).await {
            Ok(axum::Json(value)) => Ok(value),
            Err(JsonRejection::JsonDataError(error)) => Err(Error::bad_request(error.body_text())),
            Err(JsonRejection::JsonSyntaxError(error)) => {
                Err(Error::bad_request(error.body_text()))
            }
            Err(error) => Err(body_rejected(error.status(), error.body_text())),
        }
    }

    /// The body, read as a form into the `T` of `Form<T>`, as the query is.
    ///
    /// # Errors
    ///
    /// The read resolves to a 415 when the request does not say it sends `application/x-www-form-urlencoded`, or names
    /// a charset other than UTF-8; a 400 when the form does not read as `T` or a value is not UTF-8 once decoded, and
    /// the status axum gives when the body cannot be read.
    pub fn form<F>(self, fields: &'static [Field]) -> Read<F>
    where
        F: IsForm + Send + 'static,
        F::Value: Deserialized,
    {
        Read::new(self.read_form(fields))
    }

    /// The body, read as a form, as [`Request::form`] reads it: once for its fixed fields, when it has some, then
    /// into `T`, which ignores them.
    async fn read_form<F>(self, fields: &'static [Field]) -> Result<F>
    where
        F: IsForm,
        F::Value: DeserializeOwned,
    {
        self.check_content_type(FORM, true)?;

        let body = self.read().await?;

        if fields.is_empty() {
            return from_form(&body, "the form").map(F::from_value);
        }

        check_utf8(&body, "the form")?;
        check_fields(Format::Form.holds(&body, fields), fields)?;

        parse_form(&body, "the form").map(F::from_value)
    }

    /// The body, read as UTF-8 text.
    ///
    /// # Errors
    ///
    /// The read resolves to a 415 when the request does not say it sends `text/plain`, or names a charset other than
    /// UTF-8; a 400 when the body is not UTF-8, and the status axum gives when the body cannot be read.
    pub fn text<T: IsText + Send + 'static>(self) -> Read<T> {
        Read::new(self.read_text())
    }

    /// The body, read as text, as [`Request::text`] reads it.
    async fn read_text<T: IsText>(self) -> Result<T> {
        self.check_content_type(TEXT, true)?;

        let body = self.read().await?;
        let text = String::from_utf8(body.into())
            .map_err(|_| Error::bad_request("the body is not UTF-8 text"))?;

        Ok(T::from_string(text))
    }

    /// The body, as its bytes, with the content type the request names.
    ///
    /// # Errors
    ///
    /// The read resolves to a 415 when the request names no content type, more than one, one that is not a media type,
    /// or one of the three a browser sends to another site without asking, and the status axum gives when the body
    /// cannot be read.
    pub fn bytes<B: IsBytes + Send + 'static>(self) -> Read<B> {
        Read::new(self.read_bytes())
    }

    /// The body, read as bytes, as [`Request::bytes`] reads it.
    async fn read_bytes<B: IsBytes>(self) -> Result<B> {
        let content_type = self.bytes_content_type()?;
        let body = self.read().await?;

        Ok(B::from_parts(body.into(), Cow::Owned(content_type)))
    }

    /// The content type of a body read as bytes, which may be any media type but those a page of another site posts
    /// without asking: a form, a form with files and text. A body without one is refused too, as a page sends bytes
    /// with none, a `fetch` of an `ArrayBuffer` or a `Blob` of no type, without asking either. So a route that reads
    /// bytes, as one that reads JSON, sees only what a page of its own site or a client other than a browser sends.
    fn bytes_content_type(&self) -> Result<String> {
        if let Some(media_type) = content_type::media_type(&self.parts.headers)
            && !content_type::is_cors_safelisted(media_type)
        {
            return Ok(media_type.to_owned());
        }

        Err(unsupported(format!(
            "the body is read as bytes: send it with one `Content-Type`, `{OCTET_STREAM}` when it has no other, but not `{FORM}`, `{MULTIPART}` or `{TEXT}`"
        )))
    }

    /// A 415 unless the request's one content type is `expected`, whatever its parameters, but a charset other than
    /// UTF-8 when `utf8` is set; a request without one, or with more than one, is refused too, as a JSON body is.
    ///
    /// The body is read as its type says, and no other. A form and text are among the types a browser sends to another
    /// site without asking it first (with no CORS preflight), so the check does not keep out what a page of another
    /// site posts: a route whose credential the browser adds on its own, a cookie, needs a defense of its own. A
    /// Bearer token is never added so.
    fn check_content_type(&self, expected: &str, utf8: bool) -> Result<()> {
        if content_type::is(&self.parts.headers, expected, utf8) {
            return Ok(());
        }

        let charset = if utf8 { "; charset=utf-8" } else { "" };

        Err(unsupported(format!(
            "the body is read as `{expected}`: send it with one `Content-Type: {expected}{charset}`"
        )))
    }

    /// The whole body, within the limit axum sets.
    async fn read(self) -> Result<axum::body::Bytes> {
        let request = http::Request::from_parts(self.parts, self.body);

        axum::body::Bytes::from_request(request, &())
            .await
            .map_err(|error| body_rejected(error.status(), error.body_text()))
    }
}

/// A 415, which says what to send instead.
fn unsupported(detail: String) -> Error {
    Error::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, detail)
}

/// `form`, the query or a body, read as serde_html_form reads a form into `T`; `what` names it in the errors.
fn from_form<T: DeserializeOwned>(form: &[u8], what: &str) -> Result<T> {
    check_utf8(form, what)?;

    parse_form(form, what)
}

/// `form`, read into `T` once [`check_utf8`] has checked it.
fn parse_form<T: DeserializeOwned>(form: &[u8], what: &str) -> Result<T> {
    serde_html_form::from_bytes(form)
        .map_err(|error| Error::bad_request(format!("{what} is not valid: {error}")))
}

/// A 400 unless `form` decodes as UTF-8: serde_html_form decodes a value that is not with U+FFFD in it, which would
/// reach the handler as text the caller never sent. `&` and `=` are ASCII, so the whole form decodes as UTF-8 when
/// each value does.
fn check_utf8(form: &[u8], what: &str) -> Result<()> {
    if percent_encoding::percent_decode(form)
        .decode_utf8()
        .is_err()
    {
        return Err(Error::bad_request(format!(
            "{what} is not UTF-8 once decoded"
        )));
    }

    Ok(())
}

/// Whether the form `body` gives one of `fields` more than once, its keys decoded as serde_html_form decodes them, a
/// `+` a space.
fn repeats_a_field(body: &[u8], fields: &[Field]) -> bool {
    let mut counts = vec![0_usize; fields.len()];

    for pair in body.split(|&byte| byte == b'&') {
        let key = pair.split(|&byte| byte == b'=').next().unwrap_or_default();
        let key: Vec<u8> = key
            .iter()
            .map(|&byte| if byte == b'+' { b' ' } else { byte })
            .collect();
        let key = percent_encoding::percent_decode(&key).collect::<Vec<u8>>();

        if let Some(index) = fields.iter().position(|field| field.name.as_bytes() == key) {
            counts[index] += 1;
        }
    }

    counts.into_iter().any(|count| count > 1)
}

/// A 400 unless the body holds the route's fixed `fields`, as `holds` says, or when it does not read as them.
fn check_fields(holds: std::result::Result<bool, String>, fields: &[Field]) -> Result<()> {
    match holds {
        Ok(true) => Ok(()),
        Ok(false) => Err(Error::bad_request(format!(
            "the body does not hold the fields this route fixes, each once: {}",
            shown(fields)
        ))),
        Err(error) => Err(Error::bad_request(format!(
            "the body is not valid: {error}"
        ))),
    }
}

/// The fields as a message shows them: `"stream": true, "n": 1`.
fn shown(fields: &[Field]) -> String {
    let fields: Vec<String> = fields
        .iter()
        .map(|field| format!("{:?}: {}", field.name, field.value))
        .collect();

    fields.join(", ")
}

/// What axum refused in a body: a 413 for one larger than its limit, said as `server::body_limit` says it but
/// with no number, as the limit axum enforced may be a route's own, or else as [`rejected`] says it.
fn body_rejected(status: StatusCode, text: String) -> Error {
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        return body_limit::too_large(None);
    }

    rejected(status, text)
}

/// What axum refused in a request: sent when the request is at fault, logged when it is not.
fn rejected(status: StatusCode, text: String) -> Error {
    if status.is_client_error() {
        return Error::new(status, text);
    }

    Error::internal(text)
}

/// A 200 with the JSON of what the handler returned, and its headers.
///
/// # Errors
///
/// The handler's error, or a 500 when its value cannot be written as JSON or a header it gave cannot be sent.
pub fn ok<T: Serialize>(result: Result<crate::Response<T>>) -> Result<Response> {
    let (given, value) = parts(result)?;

    with_headers(json(StatusCode::OK, &value)?, given)
}

/// A 201 with the JSON of what the handler created, and its headers, a `Location` among them when it says where the
/// value is read.
///
/// # Errors
///
/// The handler's error, or a 500 when its value cannot be written as JSON or a header it gave cannot be sent.
pub fn created<C>(result: Result<crate::Response<C::Value>>) -> Result<Response>
where
    C: IsCreated,
    C::Value: Serialize,
{
    let (given, value) = parts(result)?;

    with_headers(json(StatusCode::CREATED, &value)?, given)
}

/// A 202 with the JSON of what the handler accepted, and its headers.
///
/// # Errors
///
/// The handler's error, or a 500 when its value cannot be written as JSON or a header it gave cannot be sent.
pub fn accepted<A>(result: Result<crate::Response<A::Value>>) -> Result<Response>
where
    A: IsAccepted,
    A::Value: Serialize,
{
    let (given, value) = parts(result)?;

    with_headers(json(StatusCode::ACCEPTED, &value)?, given)
}

/// A 200 with the text the handler returned, `text/plain; charset=utf-8`, and its headers.
///
/// # Errors
///
/// The handler's error, or a 500 when a header it gave cannot be sent.
pub fn ok_text<T: IsText>(result: Result<crate::Response<T>>) -> Result<Response> {
    let (given, text) = parts(result)?;
    let content_type = HeaderValue::from_static(TEXT_UTF8);

    with_headers(
        answer_body(content_type, text.into_string().into_bytes()),
        given,
    )
}

/// A 200 with the bytes the handler returned, of their content type, and `X-Content-Type-Options: nosniff`: a browser
/// reads them only as that type says, so that bytes typed `application/octet-stream` are never run as a page. Then
/// the handler's headers.
///
/// # Errors
///
/// The handler's error, or a 500 when their content type is not a media type or a header it gave cannot be sent.
pub fn ok_bytes<B: IsBytes>(result: Result<crate::Response<B>>) -> Result<Response> {
    let (given, bytes) = parts(result)?;
    let (bytes, content_type) = bytes.into_parts();
    let content_type = media_type_value(content_type).map_err(|content_type| {
        Error::internal(format!(
            "the content type of a `Bytes`, {content_type:?}, is not a media type"
        ))
    })?;
    let mut response = answer_body(content_type, bytes);

    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );

    with_headers(response, given)
}

/// A 204, with no body, and the handler's headers.
///
/// # Errors
///
/// The handler's error, or a 500 when a header it gave cannot be sent.
pub fn no_content(result: Result<crate::Response<()>>) -> Result<Response> {
    let (given, ()) = parts(result)?;

    with_headers(StatusCode::NO_CONTENT.into_response(), given)
}

/// The headers and the body of what a handler returned.
///
/// # Errors
///
/// The handler's error, or a 500 when a header it gave was not one, which says which without its value.
pub(crate) fn parts<T>(result: Result<crate::Response<T>>) -> Result<(Given, T)> {
    let response = result?;

    if let Some(invalid) = response.invalid() {
        return Err(Error::internal(format!(
            "{invalid}: a handler's response holds a header that cannot be sent"
        )));
    }

    let (status, headers, body) = response.into_answer();

    Ok((Given { status, headers }, body))
}

/// What a handler gave its response beside its body: a status in place of the contract's, and headers.
#[derive(Debug)]
pub(crate) struct Given {
    status: Option<StatusCode>,
    headers: HeaderMap,
}

/// The headers quoll writes from a route's result, which a handler does not give.
const WRITTEN: [HeaderName; 3] = [
    header::CONTENT_TYPE,
    header::CONTENT_LENGTH,
    header::TRANSFER_ENCODING,
];

/// `response` with what a handler gave: its status, in place of the contract's, and its headers, each name in place
/// of what quoll put of that name, as a stream's `Cache-Control`, but the `X-Content-Type-Options: nosniff` of bytes,
/// which keeps a browser from running them as a page. A 204, a 205 or a 304 is answered with no body, and none of the
/// headers that describe one.
///
/// # Errors
///
/// A 500 for a header that quoll writes from the route's result: `Content-Type`, `Content-Length` or
/// `Transfer-Encoding`.
pub(crate) fn with_headers(mut response: Response, given: Given) -> Result<Response> {
    let Given { status, headers } = given;
    let nosniff = response
        .headers()
        .get(header::X_CONTENT_TYPE_OPTIONS)
        .cloned();

    if let Some(written) = WRITTEN.iter().find(|name| headers.contains_key(*name)) {
        return Err(Error::internal(format!(
            "a handler's response gives the header `{written}`, which quoll writes from the route's result"
        )));
    }

    let mut current: Option<HeaderName> = None;

    for (name, value) in headers {
        // A name comes with the first of its values alone: the next ones have none.
        match name {
            Some(name) => {
                response.headers_mut().insert(&name, value);
                current = Some(name);
            }
            None => {
                if let Some(name) = &current {
                    response.headers_mut().append(name, value);
                }
            }
        }
    }

    if let Some(nosniff) = nosniff {
        response
            .headers_mut()
            .insert(header::X_CONTENT_TYPE_OPTIONS, nosniff);
    }

    let Some(status) = status else {
        return Ok(response);
    };

    *response.status_mut() = status;

    if crate::no_content(status) || status == StatusCode::NOT_MODIFIED {
        for written in &WRITTEN {
            response.headers_mut().remove(written);
        }
        *response.body_mut() = Body::empty();
    }

    Ok(response)
}

fn json<T: Serialize>(status: StatusCode, value: &T) -> Result<Response> {
    let body = serde_json::to_vec(value).map_err(Error::internal)?;
    let content_type = [(header::CONTENT_TYPE, HeaderValue::from_static(JSON))];

    Ok((status, content_type, body).into_response())
}

/// A 200 with `body`, of `content_type`.
fn answer_body(content_type: HeaderValue, body: Vec<u8>) -> Response {
    let content_type = [(header::CONTENT_TYPE, content_type)];

    (StatusCode::OK, content_type, body).into_response()
}

/// The JSON of the RFC 9457 problem the server answers for this error, with its status, its `type` and its
/// extension members when it sends its detail; nothing is logged.
fn problem_json(error: &Error) -> (StatusCode, Vec<u8>) {
    let problem = error.answer();

    (problem.status, problem.to_json())
}

/// What the server answers for this error: the status and, when it is to be sent, the detail. Logs what is not
/// sent.
fn answer(error: &Error) -> (StatusCode, Option<&str>) {
    match &error.0.repr {
        Repr::Problem { status, detail, .. } if crate::is_error(*status) => (*status, Some(detail)),
        Repr::Problem { status, detail, .. } => {
            tracing::error!(%status, detail, "a handler's error has a status that is not an error, answered 500");

            (StatusCode::INTERNAL_SERVER_ERROR, None)
        }
        Repr::Internal { status, source } => {
            tracing::error!(
                error = &**source as &dyn StdError,
                "internal error, answered {}",
                status.as_u16()
            );

            (*status, None)
        }
        Repr::Upstream { status, .. } => {
            tracing::error!(%status, "another api answered an error, answered 502");

            (StatusCode::BAD_GATEWAY, None)
        }
        Repr::Failed {
            kind,
            message,
            source,
        } => {
            let answered = crate::error::problem::failed_status(*kind);
            let kind = kind.as_str();

            match source {
                Some(source) => tracing::error!(
                    error = &**source as &dyn StdError,
                    kind,
                    %answered,
                    "{message}"
                ),
                None => tracing::error!(kind, %answered, "{message}"),
            }

            (answered, None)
        }
    }
}

/// An error answered as an RFC 9457 problem, `application/problem+json`, with the headers it was given. An internal
/// error and one received from another API are logged through `tracing`, and their status alone is sent: 500 and
/// 502. A header the error was refused is logged, and the error answered without it.
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        // Logs what is not sent, which is all `answer` logs.
        let sent = answer(&self).1.is_some();

        refusal_logged(&self);

        let (status, body) = problem_json(&self);
        let content_type = [(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM))];
        let mut response = (status, content_type, body).into_response();

        if !sent {
            response.extensions_mut().insert(Logged);

            return response;
        }

        for (name, value) in self.headers() {
            response.headers_mut().append(name, value.clone());
        }

        response
    }
}

/// Logs at `WARN` the header `error` was refused, if it was: its name and why, never its value. The error is answered
/// all the same, without it, so that its caller still reads its status.
pub(crate) fn refusal_logged(error: &Error) {
    if let Some(refused) = error.refused_header() {
        tracing::warn!("{refused}: a handler's error is answered without it");
    }
}

/// Marks an answer whose error the crate has logged already, so that `server::trace` does not log it as an error
/// a second time.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Logged;

impl Logged {
    /// Whether `response` is a server error the crate has not logged yet, which its reader logs at `ERROR`: the one
    /// rule of `server::trace`, of a cached route and of a tool call.
    pub(crate) fn owed<B>(response: &http::Response<B>) -> bool {
        response.status().is_server_error() && response.extensions().get::<Self>().is_none()
    }
}

/// What `f` logs on this thread, and what it gives.
///
/// One subscriber serves every unit test, set once as the global default, and writes each event into the log of the
/// thread it happens on, if that thread captures one. A subscriber per call, set as the thread's default, would race:
/// tracing caches whether a callsite is enabled across every subscriber, and a test running beside another, with none,
/// may find it cached as disabled and log nothing.
#[cfg(test)]
pub(crate) fn logged_by<R>(f: impl FnOnce() -> R) -> (String, R) {
    use std::cell::RefCell;
    use std::sync::Once;

    thread_local! {
        /// What this thread logs, while it captures it.
        static CAPTURED: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    }

    /// Writes an event into the log its thread captures, or nowhere.
    struct ThreadLog;

    impl std::io::Write for ThreadLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            CAPTURED.with_borrow_mut(|captured| {
                if let Some(log) = captured {
                    log.extend_from_slice(bytes);
                }
            });

            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    static INSTALLED: Once = Once::new();

    INSTALLED.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_writer(|| ThreadLog)
            .with_ansi(false)
            .finish();

        tracing::subscriber::set_global_default(subscriber)
            .expect("no other subscriber is set in the unit tests");
    });

    CAPTURED.with_borrow_mut(|captured| *captured = Some(Vec::new()));

    let given = f();
    let log = CAPTURED
        .with_borrow_mut(Option::take)
        .expect("this thread captures its log");

    (String::from_utf8(log).expect("the log is text"), given)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::__private::group::Verb;
    use crate::__private::headers::RouteHeaders;

    /// What the descriptor says of a route of these tests: a `GET` with no body, no fixed header and no field.
    static PLAIN: RouteInfo = RouteInfo {
        id: "plain",
        function: "plain",
        method: Verb::Get,
        path: "",
        headers: &[],
        query: &[],
        schemes: &[],
        scheme_types: &[],
        scheme_infos: &[],
        streams: false,
        body: BodyInfo::None,
        fixed: RouteHeaders {
            own: &[],
            inherits: true,
            leaves: &[],
        },
        fields: &[],
        accept: None,
    };

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Search {
        page: u32,
        contains: Option<String>,
        limit: Option<u32>,
        #[serde(rename = "tag", default)]
        tags: Vec<String>,
    }

    fn query(text: &str) -> Result<Search> {
        let request = http::Request::builder()
            .uri(format!("/notes?{text}"))
            .body(Body::empty())
            .expect("the request is valid");

        Request::new(request).query()
    }

    #[test]
    fn a_query_reads_by_key() {
        let search = query("page=2&contains=milk%20jar&tag=a&tag=b").expect("a valid query");

        assert_eq!(
            search,
            Search {
                page: 2,
                contains: Some("milk jar".into()),
                limit: None,
                tags: vec!["a".into(), "b".into()],
            }
        );
    }

    #[test]
    fn a_missing_key_is_none_for_an_option_and_empty_for_a_vec() {
        let search = query("page=1").expect("a valid query");

        assert_eq!(search.contains, None);
        assert_eq!(search.tags, Vec::<String>::new());
        assert_eq!(
            query("contains=milk")
                .expect_err("`page` is needed")
                .status(),
            Some(StatusCode::BAD_REQUEST)
        );
    }

    #[test]
    fn an_empty_value_is_none_for_a_number_and_empty_for_a_string() {
        let search = query("page=1&contains=&limit=").expect("a valid query");

        assert_eq!(search.contains.as_deref(), Some(""));
        assert_eq!(search.limit, None);
    }

    #[test]
    fn a_value_that_is_not_its_type_is_a_bad_request() {
        let error = query("page=two").expect_err("`two` is not a number");

        assert_eq!(error.status(), Some(StatusCode::BAD_REQUEST));
    }

    #[test]
    fn a_value_that_is_not_utf8_is_a_bad_request() {
        let error = query("page=1&contains=%FF").expect_err("`%FF` is not UTF-8");

        assert_eq!(error.status(), Some(StatusCode::BAD_REQUEST));
    }

    /// What `answer` logs for `error`, and what it answers.
    fn logged(error: &Error) -> (String, StatusCode, Option<String>) {
        let (log, (status, detail)) = logged_by(|| {
            let (status, detail) = answer(error);

            (status, detail.map(str::to_owned))
        });

        (log, status, detail)
    }

    #[test]
    fn a_refused_type_or_member_is_logged_once_at_warn_without_its_value() {
        let (log, error) = logged_by(|| {
            Error::new(StatusCode::CONFLICT, "alpha is running")
                .with_type("a secret type")
                .with_member("status", "a secret value")
                .with_member("app", "alpha")
        });
        let (status, body) = problem_json(&error);
        let problem: serde_json::Value = serde_json::from_slice(&body).expect("JSON");

        assert_eq!(log.matches(" WARN ").count(), 2, "{log}");
        assert!(
            log.contains("a problem's type is not a URI: write an absolute one"),
            "{log}"
        );
        assert!(
            log.contains(
                "`status` is a member of every problem, which an extension member is not named as"
            ),
            "{log}"
        );
        assert!(
            log.contains("a handler's error is answered without it"),
            "{log}"
        );
        assert!(!log.contains("secret"), "{log}");
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(problem["type"], "about:blank");
        assert_eq!(problem["status"], 409);
        assert_eq!(problem["app"], "alpha");
    }

    #[test]
    fn an_internal_error_is_logged_and_not_sent() {
        let (log, status, detail) = logged(&Error::internal("the database is down"));

        assert!(log.contains("the database is down"), "{log}");
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(detail, None);
    }

    #[test]
    fn an_error_from_another_api_is_logged_with_its_status() {
        let (log, status, detail) = logged(&Error::upstream(
            StatusCode::NOT_FOUND,
            None,
            Some(Vec::new()),
            None,
        ));

        assert!(log.contains("404"), "{log}");
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(detail, None);
    }

    #[test]
    fn a_call_that_got_no_answer_is_logged_and_answers_its_status() {
        let error = Error::failed_from(
            crate::ErrorKind::Connect,
            "the call `notes_get` got no response",
            Some("connection refused".into()),
        );
        let (log, status, detail) = logged(&error);

        assert!(log.contains("`notes_get` got no response"), "{log}");
        assert!(log.contains("connection refused"), "{log}");
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(detail, None);
    }

    #[test]
    fn a_problem_is_sent_and_not_logged() {
        let (log, status, detail) = logged(&Error::not_found("no such note"));

        assert_eq!(log, "");
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(detail.as_deref(), Some("no such note"));
    }

    #[tokio::test]
    async fn a_parameter_beside_the_prefix_keeps_its_route_and_the_rest_its_404() {
        static NAMED: Route = Route {
            operation_id: "named",
            group: "Named",
            method: http::Method::GET,
            path: "/api/{name}",
            schemes: &[],
            scheme_types: &[],
            streams: false,
        };

        let router = Group::new(Routes::under("/api"), ())
            .route::<(), _, _>(&NAMED, &PLAIN, |_, _| async {
                Ok(Response::new(Body::empty()))
            })
            .finish()
            .finish();
        let url = crate::test::spawn(router).await;
        let status = |path: &'static str| {
            let url = url.clone();

            async move {
                let response = reqwest::get(format!("{url}{path}"))
                    .await
                    .expect("the server answers");

                (
                    response.status(),
                    response.headers().get(header::CONTENT_TYPE).cloned(),
                )
            }
        };

        assert_eq!(status("/api/ana").await.0, StatusCode::OK);

        for path in ["/api", "/api/", "/api/ana/more"] {
            let (status, content_type) = status(path).await;

            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(
                content_type.as_ref().map(HeaderValue::as_bytes),
                Some(PROBLEM.as_bytes())
            );
        }
    }

    #[tokio::test]
    async fn two_apis_of_two_prefixes_merge_each_with_its_404() {
        let first = Routes::under("/one").finish();
        let second = Routes::under("/two").finish();
        let elsewhere = Router::new().fallback(|| async { "the application's" });
        let url = crate::test::spawn(first.merge(second).merge(elsewhere)).await;

        for path in ["/one/nope", "/two/nope"] {
            let response = reqwest::get(format!("{url}{path}"))
                .await
                .expect("the server answers");

            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }

        let other = reqwest::get(format!("{url}/three"))
            .await
            .expect("the server answers");

        assert_eq!(other.text().await.expect("a text"), "the application's");
    }

    #[tokio::test]
    async fn an_error_received_from_another_api_answers_502_without_its_body() {
        static UPSTREAM: Route = Route {
            operation_id: "upstream",
            group: "Upstream",
            method: http::Method::GET,
            path: "/upstream",
            schemes: &[],
            scheme_types: &[],
            streams: false,
        };

        let router = Group::new(Routes::new(), ())
            .route::<(), _, _>(&UPSTREAM, &PLAIN, |_, _| async {
                Err(Error::upstream(
                    StatusCode::NOT_FOUND,
                    None,
                    Some(br#"{"detail":"the other api's secret"}"#.to_vec()),
                    Some("the other api's secret".to_owned()),
                ))
            })
            .finish()
            .finish();
        let url = crate::test::spawn(router).await;

        let response = reqwest::get(format!("{url}/upstream"))
            .await
            .expect("the server answers");
        let content_type = response.headers()[header::CONTENT_TYPE].clone();
        let status = response.status();
        let problem: serde_json::Value = response.json().await.expect("the body is JSON");

        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(content_type, "application/problem+json");
        assert_eq!(
            problem,
            serde_json::json!({ "type": "about:blank", "title": "Bad Gateway", "status": 502 })
        );
    }
}
