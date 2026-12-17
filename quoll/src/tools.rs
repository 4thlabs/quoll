//! The routes of a contract as tools for LLM agents: [`Tools`], read from the OpenAPI document `Api::openapi()` gives,
//! each call sent to the api's own router, in the same process.
//!
//! One tool per route of the contract, which the server's own authentication and authorization guard as they guard
//! the page:
//!
//! - **Its name** is the route's operation id, `notes_get`, and its description the route's `///`, or `GET
//!   /api/notes/{id}` when it has none. An id's characters outside `[A-Za-z0-9_-]` are written `_`, 64 at most, as
//!   OpenAI's Chat Completions takes a name, and a name taken twice gets `_2`.
//! - **Its input** is one JSON object: each path, query and header parameter by its name, and `body` for the route's
//!   body, each with the schema of the document, the schemas it refers to under `$defs`. A body's fixed fields,
//!   `#[body("kind" = "a")]`, are no part of it: the call writes them. Nor is a header that a scheme of the route
//!   reads, nor one that [`Tools::from_request`] names, which the call takes from the caller. A name's characters outside `[A-Za-z0-9_.-]` are written `_`, 64
//!   at most, as the Messages API takes a key: `filter[name]` is `filter_name_`. A parameter whose name is taken, as
//!   `body` on a route with a body, or by another parameter, is named with its place after two underscores:
//!   `id__query`, then `id__query_2`.
//! - **Its hints**, over MCP, come from the method: `GET` and `HEAD` read only, `DELETE` destructive, and `GET`,
//!   `HEAD`, `PUT` and `DELETE` idempotent. A `POST`, a `PUT` or a `PATCH` says nothing of what it destroys, which MCP
//!   reads as destructive.
//! - **A call** is the route's HTTP request, written by the contract's own client from the arguments, as it writes
//!   the same values: a `null` or a missing argument is a `None`, which the route answers for, and an integral
//!   number, `3.0`, is the integer `3`. It is sent to the router with the credentials of the route's own schemes that
//!   the caller's request carries, each once: `Authorization`, a header scheme's header, the whole `Cookie`, and a
//!   query scheme's key from its URL; with `Host`, or the authority of an HTTP/2 request, `Origin` and
//!   `Sec-Fetch-Site`. Those credentials are the caller's alone: a scheme's key that the arguments write, as a
//!   flattened map can, is taken out of the request first, and so are a cookie route's `Origin` and `Sec-Fetch-Site`,
//!   which its origin check reads. An answer of the route is the call's [`Output`], its body as text, an error from
//!   400 on. A call never fails: an unknown tool, arguments that are not an object, or a value the client refuses to
//!   write, as a path segment `..`, are an [`Output`] too, which tells the model what it did wrong.
//! - **A stream**, `Events<T>` or `JsonLines<T>`, gives the items sent within a window, `{"items": [...], "ended":
//!   false}`, `ended` being whether the stream reached its end, as far as the call saw: a window its last item fills
//!   before the end comes says `false`. The tool takes `max_items`, 20 by default, and `max_seconds`, 5 by default,
//!   under a ceiling that [`Tools::stream_limits`] sets.
//! - **A route of bytes**, whose body is `Bytes` or whose result is `Bytes` or a `ByteStream`, is never a tool.
//!
//! # The time bound of a call
//!
//! A call's end and its output's shape are each decided once:
//!
//! 1. **The end**, before anything is sent: a stream tool's window, `max_seconds`, and the deadline of the request
//!    that [`Tools::for_request`] gives too, the earlier wins; a tool that is no stream, that deadline, over HTTP
//!    counted from the MCP request's start; for no request, a tool that is no stream has none. An end already past
//!    sends nothing, and the call gives the end's own answer: the deadline's 503, or for `max_seconds: 0` an empty
//!    window.
//! 2. **The shape**, from the route's head alone: a 204 is done, a stream tool's `{"items": [], "ended": true}`; a 4xx
//!    or a 5xx is an error, its body read; a stream tool's success of its stream's type is a window; a stream tool's
//!    other answer is an error that says it is not its stream, its body unread; a tool that is no stream gives its
//!    answer.
//! 3. **The cut** only fills the shape: a window gives its items with `"ended": false`, an error its status and the
//!    body read by then, and a call whose route has not answered yet gives the end's own answer, the window's
//!    `{"items": [], "ended": false}` with no [`status`](Output::status), or the deadline's 503.
//!
//! A body always ready cannot hold a call past its end, and each progress notification is sent before it: a client of
//! MCP over HTTP that reads them slowly gets fewer items.
//!
//! # Whom a call is made for
//!
//! A call given no one is sent with no credential: a public route answers it, and a protected one answers its 401. Two
//! steps give the calls a caller, each a copy of the tools:
//!
//! - [`Tools::with_caller`] gives what the handlers of a service receive, its `Caller`, for the calls that the app's
//!   own code makes, as in a job, a test or a handler of the contract. No credential is read.
//! - [`Tools::for_request`] gives the head of the user's request, as an axum handler takes it: its routes
//!   authenticate it.
//!
//! Give the caller for each request: tools given one as a server starts make every user of that server that caller.
//! The one exception is `Tools::stdio`, whose process serves one user.
//!
//! # Exposing
//!
//! Nothing is exposed until the app says so: [`Tools::only`] names the routes or the groups to expose, and
//! [`Tools::all`] exposes every one; [`Tools::without`] and [`Tools::read_only`] narrow either.
//!
//! An app that runs its own LLM loop gives the model [`Tools::definitions`] and runs each call with
//! [`Tools::call`]. The feature `mcp` serves the tools as MCP: on the server's own router, with `Tools::mcp`, or on
//! stdin and stdout, for an agent that runs the app's command line, with `Tools::stdio`.
//!
//! ```
//! use quoll::tools::{Format, Tools};
//! use quoll::{Authenticate, Bearer, Error, Response, Result};
//!
//! quoll::api! {
//!     pub api Api = "/api";
//!
//!     #[auth(Bearer)]
//!     pub group Notes {
//!         /// The text of a note.
//!         GET "/notes/{id}" => get(id: i64) -> String;
//!     }
//! }
//!
//! struct App;
//!
//! impl Authenticate<Bearer> for App {
//!     type Caller = String;
//!
//!     async fn authenticate(&self, token: String) -> Result<String> {
//!         match token.as_str() {
//!             "mF_9.B5f-4.1JqM" => Ok("ana".into()),
//!             _ => Err(Error::unauthorized("unknown or expired token")),
//!         }
//!     }
//! }
//!
//! impl NotesServer for App {
//!     async fn get(&self, user: &String, id: i64) -> Result<Response<String>> {
//!         Ok(Response::new(format!("note {id} of {user}")))
//!     }
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> std::result::Result<(), quoll::tools::Error> {
//! let api = Api::router(ApiServices { notes: App });
//! let tools = Tools::new(Api::openapi(), api).only(["Notes"])?;
//!
//! let definitions = serde_json::to_value(tools.definitions(Format::Anthropic)).unwrap();
//!
//! assert_eq!(definitions[0]["name"], "notes_get");
//! assert_eq!(definitions[0]["description"], "The text of a note.");
//!
//! // What the handlers of `App` receive: a user's name.
//! let anas = tools.with_caller::<App, Bearer>("ana".into());
//! let output = anas.call("notes_get", serde_json::json!({ "id": 3 })).await;
//!
//! assert_eq!(output.text(), r#""note 3 of ana""#);
//! assert!(!output.is_error());
//!
//! let output = tools.call("notes_get", serde_json::json!({ "id": 3 })).await;
//!
//! assert!(output.is_error());
//! assert_eq!(output.status(), Some(http::StatusCode::UNAUTHORIZED));
//! # Ok(())
//! # }
//! ```

mod call;
mod catalog;
mod definitions;
mod error;
mod json;
#[cfg(feature = "mcp")]
mod mcp;
mod output;
mod window;

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use serde::Serialize;

use self::call::{Caller, Delivery, NoProgress};
use self::catalog::{Catalog, Exposed, Tool};
use self::window::Limits;
use crate::openapi::Document;
use crate::{Authenticate, ServerScheme};

pub use definitions::{Definitions, Format};
pub use error::{Error, ErrorKind};
pub use output::Output;

/// The routes of a contract as tools for LLM agents, read from its OpenAPI document and called on its router, as the
/// [module](self) says.
///
/// A cheap handle: a clone shares the document read, and each step gives the tools it narrows.
#[derive(Clone)]
pub struct Tools {
    catalog: Arc<Catalog>,
    router: Router,
    chosen: Chosen,
    limits: Limits,
    /// Whom each call is made for, which [`Tools::with_caller`] and [`Tools::for_request`] give: no one until they do.
    caller: Option<Arc<Caller>>,
    /// The origins the MCP endpoint allows, which [`Tools::allowed_origins`] sets.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(dead_code, reason = "only the MCP endpoint checks an `Origin`")
    )]
    origins: Option<crate::server::Origins>,
}

/// Which routes the steps expose.
#[derive(Debug, Clone, Default)]
struct Chosen {
    all: bool,
    only: BTreeSet<usize>,
    without: BTreeSet<usize>,
    read_only: bool,
}

impl Tools {
    /// The tools of `document`, `Api::openapi()`, each called on `router`, the router `Api::router` gives: none is
    /// exposed yet.
    ///
    /// The router is the api's own, without the layers of a [`server::Builder`](crate::server::Builder): a call of
    /// the MCP endpoint goes through those, and each tool call then goes to the route.
    pub fn new(document: Document, router: Router) -> Self {
        Self {
            catalog: Arc::new(Catalog::read(document, Vec::new())),
            router,
            chosen: Chosen::default(),
            limits: Limits::default(),
            caller: None,
            origins: None,
        }
    }

    /// Exposes the routes `names` names: each a tool's name or an operation id, `notes_get`, or a group, `Notes`, all
    /// its routes. A name names one thing, the first that has it: a tool's name, then an operation id, then a group,
    /// then a route of bytes. So `notes_cr_er` is the tool of that name, though another route's id, `notes_créer`,
    /// is written so too.
    ///
    /// # Errors
    ///
    /// An [`Error`] of [`ErrorKind::UnknownTool`] that names every name of `names` that is neither an operation nor a
    /// group of the document, with the closest one, and every route of bytes it names, which is never a tool, or
    /// group of routes of bytes alone.
    pub fn only(mut self, names: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self, Error> {
        let found = self.catalog.find(names, true)?;

        self.chosen.only.extend(found);
        Ok(self)
    }

    /// Exposes every route but the routes of bytes.
    #[must_use]
    pub fn all(mut self) -> Self {
        self.chosen.all = true;
        self
    }

    /// Exposes none of the routes `names` names, operation ids or groups, as [`only`](Self::only) reads them, whatever
    /// the other steps say.
    ///
    /// # Errors
    ///
    /// An [`Error`] of [`ErrorKind::UnknownTool`] that names every name of `names` that is neither an operation nor a
    /// group of the document, with the closest one.
    pub fn without(
        mut self,
        names: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Self, Error> {
        let found = self.catalog.find(names, false)?;

        self.chosen.without.extend(found);
        Ok(self)
    }

    /// Exposes the routes of `GET` and `HEAD` alone, of those the other steps expose.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.chosen.read_only = true;
        self
    }

    /// Gives the routes the headers `names` names from the caller's request, never from the model: the MCP request
    /// of the endpoint, or the head that [`for_request`](Self::for_request) gives.
    ///
    /// Each name is a header parameter of a route, `header("X-Flow-Run") run: String`, which is then no argument of
    /// its tool. A call sends the route the caller's values of it, as it sends a scheme's credential: what the
    /// arguments or the contract's fixed headers write there is taken out first. A request without it, or no request,
    /// as over stdio or with [`with_caller`](Self::with_caller) alone, gives the route none, and the route answers as
    /// it answers a request without the header. A header given from the request is a
    /// value of the caller's context that the model must not choose, as the run an agent works for, which the agent's
    /// MCP config writes in each request. The route, its server, its client and its document are unchanged.
    ///
    /// ```
    /// use quoll::tools::{Format, Tools};
    /// use quoll::{Response, Result, Text};
    ///
    /// quoll::api! {
    ///     pub api Api = "/api";
    ///
    ///     pub group Tasks {
    ///         /// Reports the progress of the run.
    ///         POST "/report" => report(header("X-Run") run: String, text: Text) -> String;
    ///     }
    /// }
    ///
    /// struct App;
    ///
    /// impl TasksServer for App {
    ///     async fn report(&self, run: String, text: Text) -> Result<Response<String>> {
    ///         Ok(Response::new(format!("{run}: {}", text.0)))
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> std::result::Result<(), quoll::tools::Error> {
    /// let api = Api::router(ApiServices { tasks: App });
    /// let tools = Tools::new(Api::openapi(), api)
    ///     .all()
    ///     .from_request(["X-Run"])?;
    ///
    /// let definitions = serde_json::to_value(tools.definitions(Format::Anthropic)).unwrap();
    ///
    /// assert_eq!(definitions[0]["input_schema"]["required"], serde_json::json!(["body"]));
    ///
    /// let (mut caller, ()) = http::Request::new(()).into_parts();
    ///
    /// caller.headers.insert("x-run", "run-12".parse().unwrap());
    ///
    /// let arguments = serde_json::json!({ "body": "done", "X-Run": "run-13" });
    /// let output = tools.for_request(&caller).call("tasks_report", arguments).await;
    ///
    /// assert_eq!(output.text(), r#""run-12: done""#);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// An [`Error`] of [`ErrorKind::InvalidHeader`] that names every name of `names` that is no header parameter of a
    /// route of the document, with the closest one, and every header a scheme of a route reads, whose credential a call
    /// takes from its caller already.
    pub fn from_request(
        mut self,
        names: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Self, Error> {
        let mut from_request = self.catalog.from_request.clone();

        for header in self.catalog.headers(names)? {
            if !from_request.contains(&header) {
                from_request.push(header);
            }
        }

        let document = self.catalog.document.clone();

        // The document is read again in the same order: the steps' indices still name the same tools.
        self.catalog = Arc::new(Catalog::read(document, from_request));
        Ok(self)
    }

    /// The ceiling of a stream tool's window: the most items it reads, and the longest it waits for them, 100 items
    /// and 30 s by default.
    ///
    /// A tool's `max_items` and `max_seconds` are cut to them, and its schema says so. A `max_items` of 0 is read as
    /// 1, and a wait of more than 59 s is cut to 59 s, under the 60 s that MCP clients wait for a first byte.
    /// `max_items` has no ceiling of its own: the result, written once the window has ended, grows with it.
    #[must_use]
    pub fn stream_limits(mut self, max_items: usize, max_wait: Duration) -> Self {
        self.limits = Limits::new(max_items, max_wait);
        self
    }

    /// The definitions of the exposed tools, in the order of the document, as the API of `format` takes them in its
    /// request.
    ///
    /// ```
    /// use quoll::tools::{Format, Tools};
    ///
    /// quoll::api! {
    ///     pub api Api = "/api";
    ///
    ///     pub group Health {
    ///         /// Whether the server answers.
    ///         GET "/health" => check() -> String;
    ///     }
    /// }
    ///
    /// # struct App;
    /// # impl HealthServer for App {
    /// #     async fn check(&self) -> quoll::Result<quoll::Response<String>> {
    /// #         Ok(quoll::Response::new("ok".into()))
    /// #     }
    /// # }
    /// # fn main() {
    /// let tools = Tools::new(Api::openapi(), Api::router(ApiServices { health: App })).all();
    /// let request = serde_json::json!({
    ///     "model": "claude-opus-5-5",
    ///     "max_tokens": 1024,
    ///     "tools": tools.definitions(Format::Anthropic),
    ///     "messages": [{ "role": "user", "content": "Is the server up?" }],
    /// });
    ///
    /// assert_eq!(request["tools"][0]["name"], "health_check");
    /// assert_eq!(request["tools"][0]["description"], "Whether the server answers.");
    /// # }
    /// ```
    pub fn definitions(&self, format: Format) -> Definitions {
        Definitions::new(format, self.exposed().iter(), self.limits)
    }

    /// The tools, each call made with `caller`: what the handlers of the service `A` receive for the scheme `S`. The
    /// app's own code makes the call, so that it needs no request and no credential. The tools it is called on do not
    /// change, so that a server makes some for each user.
    ///
    /// `A` is the type of the service given to the api's services, `ApiServices`, and `caller` its
    /// [`Caller`](crate::Authenticate::Caller) for `S`, which need not be `Clone`. The caller opens the routes of that
    /// service and that scheme alone: any other answers as it does with none given. A service is known by its type:
    /// two values of one type, given to two groups, are one service. A second caller for the same two replaces the
    /// first. One for another service or another scheme is given beside it.
    ///
    /// - A route whose caller is given reads no credential: `authenticate` does not run, nor does the origin check of
    ///   a cookie. On `#[auth(A | B)]`, the first scheme given one gives it. The route's scopes are still checked,
    ///   with their 403.
    /// - A `#[cache]` route whose caller is given neither reads nor fills its cache, whose key is the credential. A
    ///   write still forgets its group's answers.
    /// - Tools given a caller in a handler keep the `RequestId` of its request, in a task that it spawns afterwards
    ///   too, and not its deadline: what awaits the call bounds it.
    ///
    /// Give the caller for each request: tools given one as a server starts make every user of that server that
    /// caller. The one exception is `Tools::stdio`, whose process serves one user, given once: a revoked token does
    /// not stop it, as `authenticate` does not run. The MCP endpoint refuses tools given a caller.
    ///
    /// ```
    /// # use quoll::{Authenticate, Bearer, Error, Response, Result};
    /// use quoll::tools::Tools;
    ///
    /// # quoll::api! {
    /// #     pub api Api = "/api";
    /// #
    /// #     #[auth(Bearer)]
    /// #     pub group Notes {
    /// #         /// The text of a note.
    /// #         GET "/notes/{id}" => get(id: i64) -> String;
    /// #     }
    /// # }
    /// /// A user, which the handlers of the service `App` receive.
    /// struct User {
    ///     name: String,
    /// }
    ///
    /// # struct App;
    /// # impl Authenticate<Bearer> for App {
    /// #     type Caller = User;
    /// #     async fn authenticate(&self, _token: String) -> Result<User> {
    /// #         Err(Error::unauthorized("unknown or expired token"))
    /// #     }
    /// # }
    /// # impl NotesServer for App {
    /// #     async fn get(&self, user: &User, id: i64) -> Result<Response<String>> {
    /// #         Ok(Response::new(format!("note {id} of {}", user.name)))
    /// #     }
    /// # }
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let tools = Tools::new(Api::openapi(), Api::router(ApiServices { notes: App })).all();
    ///
    /// let anas = tools.with_caller::<App, Bearer>(User { name: "ana".into() });
    /// let output = anas.call("notes_get", serde_json::json!({ "id": 3 })).await;
    ///
    /// assert_eq!(output.text(), r#""note 3 of ana""#);
    /// # }
    /// ```
    #[must_use]
    pub fn with_caller<A: Authenticate<S>, S: ServerScheme>(&self, caller: A::Caller) -> Self {
        let mut given = self.caller.as_deref().cloned().unwrap_or_default();

        given.give::<A, S>(caller);
        self.called_by(given)
    }

    /// The tools, each call made for the request whose head is `request`, the head of the user's own request, as an
    /// axum handler takes it with `Parts`: its routes authenticate it. The tools it is called on do not change, so
    /// that a server makes one per request.
    ///
    /// The route reads `request` as the MCP endpoint reads its request: the credentials of its own schemes, a query
    /// scheme's key from the URI's query included, its `Host`, or the URI's authority when it has none, as over
    /// HTTP/2, its `Origin` and its `Sec-Fetch-Site`, and its extensions but the paths and the path parameters axum
    /// matched and the span of `server::trace`: the route is its own operation. A call so gets the request's
    /// `RequestId`, and ends by the deadline of its `server::timeout`, as [the time bound of a
    /// call](self#the-time-bound-of-a-call) says.
    ///
    /// A caller that [`with_caller`](Self::with_caller) gives, before or after, stays given, and its routes read none
    /// of the request's credentials. The `RequestId` is the request's own, or the one that `with_caller` keeps when
    /// the request has none. A second request replaces the first. A request that a tool call made, as a layer of the
    /// api's router sees it, keeps the caller given to that call.
    ///
    /// Tools kept after their request, as in a loop in the background, keep its deadline, which has passed, so that
    /// each later call answers a 503 at once.
    ///
    /// ```
    /// use axum::Extension;
    /// use http::request::Parts;
    /// use quoll::tools::Tools;
    ///
    /// /// An axum handler, whose user the agent acts for.
    /// async fn chat(Extension(tools): Extension<Tools>, request: Parts) -> String {
    ///     let tools = tools.for_request(&request);
    ///
    ///     tools.call("notes_get", serde_json::json!({ "id": 3 })).await.into_text()
    /// }
    /// # let _: axum::Router = axum::Router::new().route("/chat", axum::routing::post(chat));
    /// ```
    #[must_use]
    pub fn for_request(&self, request: &http::request::Parts) -> Self {
        let caller = match &self.caller {
            Some(given) => given.with_request(request),
            None => Caller::of(request),
        };

        self.called_by(caller)
    }

    /// These tools, each call made for `caller`.
    fn called_by(&self, caller: Caller) -> Self {
        Self {
            caller: Some(Arc::new(caller)),
            ..self.clone()
        }
    }

    /// Calls the exposed tool `name` with `arguments`, its input, for the caller that
    /// [`with_caller`](Self::with_caller) gives, the request that [`for_request`](Self::for_request) gives, or no one:
    /// a public route needs none, and a protected one answers its 401.
    ///
    /// `arguments` is an object, `{"id": 3}`, its JSON text, as OpenAI gives a call's `arguments`, or `null` for none,
    /// as an MCP call with no arguments. The future it gives holds none of what it is given, and is `Send`.
    ///
    /// The call never fails: a tool that is not exposed answers as one that does not exist, and a mistake of the
    /// model's answers with what it must write instead, each an [`Output`] that [`is_error`](Output::is_error) and
    /// with no [`status`](Output::status). The mistakes are those [`Output::status`] lists: arguments that are not an
    /// object, a window that is not a number, a text body that is `null`, a list or an object, and a value the
    /// contract's client refuses to write.
    ///
    /// ```
    /// use quoll::tools::Tools;
    ///
    /// quoll::api! {
    ///     pub api Api = "/api";
    ///
    ///     pub group Health {
    ///         /// Whether the server answers.
    ///         GET "/health" => check() -> String;
    ///     }
    /// }
    ///
    /// # struct App;
    /// # impl HealthServer for App {
    /// #     async fn check(&self) -> quoll::Result<quoll::Response<String>> {
    /// #         Ok(quoll::Response::new("ok".into()))
    /// #     }
    /// # }
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let tools = Tools::new(Api::openapi(), Api::router(ApiServices { health: App })).all();
    /// let output = tools.call("health_check", serde_json::json!({})).await;
    ///
    /// assert_eq!(output.text(), r#""ok""#);
    /// # }
    /// ```
    pub fn call(
        &self,
        name: &str,
        arguments: impl Serialize,
    ) -> impl Future<Output = Output> + Send + 'static {
        let tool = catalog::named(self.exposing(), name).cloned();
        let arguments = serde_json::to_value(arguments);
        let caller = self.caller.clone().unwrap_or_default();
        let router = self.router.clone();
        let limits = self.limits;
        let name = name.to_owned();

        async move {
            let Some(tool) = tool else {
                return Output::unknown_tool(&name);
            };
            let arguments = match arguments {
                Ok(arguments) => arguments,
                Err(error) => return Output::not_written(&name, &error),
            };
            let arguments = match call::arguments(&name, arguments) {
                Ok(arguments) => arguments,
                Err(mistake) => return mistake,
            };

            let delivery = Delivery::Answer;

            call::run(
                router,
                &tool,
                arguments,
                &caller,
                limits,
                delivery,
                &mut NoProgress,
            )
            .await
        }
    }

    /// The exposed tools, in the order of the document.
    fn exposed(&self) -> Exposed {
        self.exposing().collect()
    }

    /// The exposed tools, in the order of the document, as they are found.
    fn exposing(&self) -> impl Iterator<Item = &Arc<Tool>> {
        self.catalog
            .tools
            .iter()
            .enumerate()
            .filter(|(index, tool)| self.exposes(*index, tool))
            .map(|(_, tool)| tool)
    }

    /// Whether the steps expose `tool`, the `index`th of the document.
    fn exposes(&self, index: usize, tool: &Tool) -> bool {
        let chosen = &self.chosen;

        (chosen.all || chosen.only.contains(&index))
            && !chosen.without.contains(&index)
            && (tool.read_only() || !chosen.read_only)
    }
}

impl fmt::Debug for Tools {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let exposed = self.exposed();
        let exposed: Vec<&str> = exposed.iter().map(|tool| tool.name.as_str()).collect();

        f.debug_struct("Tools")
            .field("exposed", &exposed)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}
