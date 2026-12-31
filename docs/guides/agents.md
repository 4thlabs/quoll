# Agents

`quoll::tools` gives the routes of a contract to an LLM agent, as tools. It reads them from `Api::openapi()` and
calls them on the server's own router, in the same process. So a tool is always its route: the same arguments, the
same authentication, the same errors.

Two ways to use it:

- **An LLM API**: `definitions()` writes the tool list for the Messages API or OpenAI's, and `call()` runs the tool
  calls the model asks for.
- **MCP**: `.mcp("/mcp")` serves the tools on the server, for ChatGPT, Claude.ai, Claude Code or the Messages API's
  MCP connector. `.stdio()` serves them on stdin and stdout, for an agent that runs the app's command line. Both need
  the feature `mcp`.

```toml
[dependencies]
quoll = { git = "https://github.com/4thlabs/quoll", tag = "v0.20.0", features = ["mcp"] }
```

`definitions()` and `call()` need only the feature `server`.

## Routes as tools

```rust
use quoll::tools::{Format, Tools};
use quoll::{Authenticate, Bearer, Error, Response, Result};
use serde_json::json;

quoll::api! {
    /// Notes, kept per user.
    pub api Api = "/api";

    #[auth(Bearer)]
    pub group Notes {
        /// A note of the caller, by its id.
        GET "/notes/{id}" => get(id: i64) -> String;
        /// Removes a note.
        DELETE "/notes/{id}" => remove(id: i64);
    }
}

struct App;

impl Authenticate<Bearer> for App {
    type Caller = String;

    async fn authenticate(&self, token: String) -> Result<String> {
        match token.as_str() {
            "ana-token" => Ok("ana".into()),
            _ => Err(Error::unauthorized("unknown or expired token")),
        }
    }
}

impl NotesServer for App {
    async fn get(&self, user: &String, id: i64) -> Result<Response<String>> {
        Ok(Response::new(format!("note {id} of {user}")))
    }

    async fn remove(&self, _user: &String, _id: i64) -> Result<Response<()>> {
        Ok(Response::new(()))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let api = Api::router(ApiServices { notes: App });
    let tools = Tools::new(Api::openapi(), api).all().without(["notes_remove"])?;

    let list = serde_json::to_value(tools.definitions(Format::Anthropic))?;

    assert_eq!(
        list,
        json!([{
            "name": "notes_get",
            "description": "A note of the caller, by its id.",
            "input_schema": {
                "type": "object",
                "properties": { "id": { "type": "integer", "format": "int64" } },
                "required": ["id"],
            },
        }])
    );

    // What the handlers of `App` receive: a user's name.
    let tools = tools.with_caller::<App, Bearer>("ana".into());
    let output = tools.call("notes_get", json!({ "id": 3 })).await;

    assert_eq!(output.text(), r#""note 3 of ana""#);
    assert!(!output.is_error());
    Ok(())
}
```

`Tools::new` exposes nothing. Then each step narrows or widens the list:

- `.all()` exposes every route.
- `.only(names)` exposes the operations and groups it names: `notes_get`, or the group's tag, `Notes`.
- `.without(names)` hides them.
- `.read_only()` keeps the `GET` and `HEAD` routes.

A name names one thing, the first that has it: a tool's name, then an operation id, then a group.

`.only` and `.without` return a `Result`. A name that matches nothing is an error that names it, with the closest
name:

```rust
# use quoll::tools::Tools;
# quoll::api! {
#     pub api Api = "/api";
#     pub group Auth {
#         POST "/token" => token(login: String) -> String;
#     }
# }
# struct App;
# impl AuthServer for App {
#     async fn token(&self, _login: String) -> quoll::Result<quoll::Response<String>> {
#         Ok(quoll::Response::new(String::new()))
#     }
# }
let api = Api::router(ApiServices { auth: App });
let error = Tools::new(Api::openapi(), api)
    .all()
    .without(["auth_tokn"])
    .unwrap_err();

assert_eq!(
    error.to_string(),
    "no operation or group of the document is named `auth_tokn` (did you mean `auth_token`?)"
);
```

A route that takes or returns bytes, `Bytes` or `ByteStream`, is never a tool: `.all()` leaves it out, and `.only`
naming it, or a group of such routes alone, is the same error, with the reason.

## What a tool is

- **Its name** is the route's operation id, `notes_get`. An id with a character outside `A-Z`, `a-z`, `0-9`, `_` and
  `-`, or longer than 64 characters, is written in that grammar, which OpenAI's Chat Completions takes, and a name
  taken twice gets `_2`.
- **Its description** is the route's `///` doc, as the OpenAPI document holds it: its first paragraph, then the rest.
  A route with no doc is described as `GET /api/notes/{id}`, which tells a model little. Write a doc on each route you
  expose.
- **Its arguments** are one JSON object. The path, query and header parameters keep their names, and each field of a
  query struct is an argument of its own. A query struct that takes other keys beside its fields, with a
  `#[serde(flatten)]` map, is one argument, an object of its fields and its other keys. The body is the argument
  `body`. The fixed fields of a body, `#[body("kind" = "a")]`, are no part of it: the call writes them, as the
  client does. Nor is a header that a scheme of the route reads, as an app's own scheme's header, or `Origin` and
  `Sec-Fetch-Site` on a cookie route: the call always gives the caller's. Nor is a header that `.from_request` names,
  as [Headers from the caller's request](#headers-from-the-callers-request) says.
- **A name the tool's schema cannot hold** is written in its grammar, as the Messages API takes a key: each character
  outside `A-Z`, `a-z`, `0-9`, `_`, `.` and `-` is `_`, and 64 characters at most. `filter[name]` is the argument
  `filter_name_`, and the request still sends `filter[name]`.
- **A name taken twice** gets the suffix of its place: `__path`, `__query` or `__header`. A query struct with a field
  `id`, on a route with a path parameter `id`, gives `id` and `id__query`, and a third `id` in the query
  `id__query_2`. `body` and the window of a stream keep their names, and the other argument gets the suffix.

The tools of a model's API take the same arguments, written as their JSON text or as a value: `call()` reads a string
as the object it holds.

## Calling tools from an LLM API

`definitions(format)` writes the tool list, which serializes as JSON:

| `Format`     | For                                         |
| ------------ | ------------------------------------------- |
| `Anthropic`  | the `tools` of the Messages API             |
| `OpenAi`     | the `tools` of OpenAI's Responses API       |
| `OpenAiChat` | the `tools` of OpenAI's Chat Completions    |

The OpenAI formats write `"strict": false`, as the schemas of a contract do not follow strict mode's rules.

`call(name, arguments)` sends the route's request to the router and gives an `Output`.
[Whom a call is made for](#whom-a-call-is-made-for) says how it gets its caller.

The request is the one the contract's client sends for the same values: the client's own writer writes it from the
arguments.

- A `null` or a missing argument is a `None`. A query key or a header is left out, and a JSON body is `null`. The
  route answers for it, as it answers the client: an `Option<T>` body takes it, and another type refuses it with its
  400.
- An integral number is the integer it stands for: `3.0` is written `3`, as JSON Schema counts it an integer.
- A number or a boolean is its text where the route reads text: a path, a header or a text body. `42` is `42`.
- What the client refuses to write is the model's mistake, with the client's reason. That is a path argument that is
  missing, empty, `.` or `..`, a header with a line break or a blank at either end, a query value that nests an
  object, or a joined value that holds its separator.

The `Output` holds the answer:

- `text()` is the answer's body, the route's JSON or its problem;
- `is_error()` is whether the call failed, an error status included;
- `status()` is the route's status, or `None` when the model erred and no route was called: an unknown tool,
  arguments that serde cannot write as JSON or that are not an object, a window that is not a number, a text body that is `null`, a list or an object,
  or what the client refuses to write. Give the text back to the model either way: it says what to fix.

A route that [panics](server.md#a-panic) is a call that failed, with its 500. A stream that panics gives the items it
sent and how it ended. Over MCP, the agent gets the same answer.

A tool that is not exposed answers word for word like one that does not exist, `Unknown tool: notes_remove`.

The arguments are an object, its JSON text, or `null` for none, as an MCP call with no arguments.

The future that `call()` returns is `Send` and `'static`: it holds nothing it was given, so it can be spawned.

## Whom a call is made for

A call given no one is sent with no credential. A public route answers it, an optional one answers with no
caller, and a protected one answers its 401.

Two steps give the calls a caller. Each returns a copy: the tools it is called on do not change.

### A caller

`with_caller::<Service, Scheme>(caller)` gives what the handlers of a service receive for a scheme. It is for the calls
that the app's own code makes, as in a job, a test or a handler of the contract. It needs no request and no credential:

```rust
use quoll::tools::Tools;
use quoll::{Authenticate, Bearer, Error, Response, Result};
use serde_json::json;

quoll::api! {
    pub api Api = "/api";

    pub scheme Key = header "X-Api-Key";

    pub group Health {
        /// Whether the server answers.
        GET "/health" => check() -> String;
    }

    #[auth(Bearer)]
    pub group Notes {
        /// A note of the caller, by its id.
        GET "/notes/{id}" => get(id: i64) -> String;
        /// Who runs the server.
        #[auth(Key)]
        GET "/operator" => operator() -> String;
    }
}

struct User {
    name: String,
}

struct Operator {
    name: String,
}

struct App;

impl Authenticate<Bearer> for App {
    type Caller = User;

    async fn authenticate(&self, _token: String) -> Result<User> {
        Err(Error::unauthorized("unknown or expired token"))
    }
}

impl Authenticate<Key> for App {
    type Caller = Operator;

    async fn authenticate(&self, _key: String) -> Result<Operator> {
        Err(Error::unauthorized("unknown key"))
    }
}

impl NotesServer for App {
    async fn get(&self, user: &User, id: i64) -> Result<Response<String>> {
        Ok(Response::new(format!("note {id} of {}", user.name)))
    }

    async fn operator(&self, operator: &Operator) -> Result<Response<String>> {
        Ok(Response::new(operator.name.clone()))
    }
}

struct Probe;

impl HealthServer for Probe {
    async fn check(&self) -> Result<Response<String>> {
        Ok(Response::new("ok".into()))
    }
}

#[tokio::main]
async fn main() {
    let api = Api::router(ApiServices {
        health: Probe,
        notes: App,
    });
    let tools = Tools::new(Api::openapi(), api).all();

    // A public route needs no one.
    let output = tools.call("health_check", json!({})).await;

    assert_eq!(output.text(), r#""ok""#);

    // A user, once, for any number of calls.
    let user = User { name: "ana".into() };
    let anas = tools.with_caller::<App, Bearer>(user);
    let output = anas.call("notes_get", json!({ "id": 3 })).await;

    assert_eq!(output.text(), r#""note 3 of ana""#);

    // A caller is not always a user.
    let operator = Operator { name: "ops".into() };
    let operators = tools.with_caller::<App, Key>(operator);
    let output = operators.call("notes_operator", json!({})).await;

    assert_eq!(output.text(), r#""ops""#);
}
```

`Service` is the type of the service given to `ApiServices`, or `Self` in its own handlers. `caller` is its
`Authenticate<Scheme>::Caller`, which the compiler checks. It need not be `Clone`.

- **It opens the routes of that service and that scheme alone.** A route of another service answers its 401, even when
  the `Caller` of both has the same type. A service is known by its type: two values of one type, given to two groups,
  are one service. A second step gives another service or another scheme its caller beside the first. A second caller
  for the same two replaces the first.
- **No credential is read.** `authenticate` does not run, and neither does the origin check of a cookie. On
  `#[auth(A | B)]`, the first scheme given a caller gives it. The scopes of the route are still checked, with their
  403.
- **A `#[cache]` route whose caller is given neither reads nor fills its cache.** The cache tells users apart by their
  credential, which the call does not have. Any other call uses the cache, and a write still forgets the answers of its
  group.
- **Tools given a caller in a handler** keep the `RequestId` of its request, in a task that it spawns afterwards too.
  They do not keep its deadline: what awaits the call bounds it.

**Give the caller for each request.** Tools given a caller as a server starts make every user of that server that
caller. The one exception is [`.stdio()`](#mcp-over-stdio): its process serves one user.

The MCP endpoint serves many people, each with their own credential. So `.mcp(path)` refuses tools given a caller, by
this step or the next.

### A request

`for_request(&parts)` gives the head of the request of the user the agent acts for, `http::request::Parts`, as an axum
handler takes it:

```rust
use axum::Extension;
use http::request::Parts;
use quoll::tools::Tools;
use serde_json::json;

/// An axum handler: the agent acts for the user who sends the request.
async fn chat(Extension(tools): Extension<Tools>, request: Parts) -> String {
    let tools = tools.for_request(&request);

    tools.call("notes_get", json!({ "id": 3 })).await.into_text()
}
```

The route reads it as it would read the user's own request, by the rule of the MCP endpoint:

- the credentials of the route's own schemes, each once: `Authorization`, a header scheme's header, and the whole
  `Cookie` as the caller sent it, and a query scheme's key from the URI's query. A route gets none of a scheme it does
  not take, and a route with no `#[auth]` none at all;
- `Host`, or the URI's authority when there is none, as over HTTP/2, `Origin` and `Sec-Fetch-Site`, so that a cookie
  route's origin check holds;
- the extensions of the request, but the paths and the path parameters axum matched for it, the path it is nested
  under and the span of `server::trace`, in which the caller's route names its operation.

No other header is passed on. A header argument of the route wins over the caller's header of its name, except
`Origin` and `Sec-Fetch-Site` on a cookie route: its origin check reads the caller's.

A header a scheme of the route reads is never fixed: the macro refuses it for quoll's schemes and the contract's.
For an app's own scheme, the tools bridge drops it and passes the caller's.

The credentials are the caller's alone. The model can write a scheme's key in a query struct that takes any key,
with a flattened map: the call takes it out of the request before it adds the caller's. A header that a scheme of
the route reads is no argument of its tool.

The call so gets the request's `RequestId`, and ends by the deadline of its `server::timeout`, as
[The time bound of a call](#the-time-bound-of-a-call) says. Tools kept after their request keep its deadline, which has
passed: each later call answers a 503 at once, without sending anything.

`with_caller` and `for_request` hold together, in either order. A route whose caller is given takes it, and any other
reads the request. The call gets the request's own `RequestId`, or the one that `with_caller` keeps when the request
has none.

### Headers from the caller's request

A header parameter of a route is an argument of its tool, as it is an argument of the client's method: the model
chooses it on each call, as the `If-Match` of a note it has read. Some headers are not the model's to choose: they
come with the caller, as the run an agent works for, which the agent's MCP config writes in each of its requests.
`.from_request(names)` names them:

```rust
# use quoll::tools::Tools;
# use quoll::{Response, Result, Text};
quoll::api! {
    pub api Api = "/api";

    pub group Tasks {
        /// Reports the progress of the run.
        POST "/report" => report(header("X-Run") run: String, text: Text) -> String;
    }
}

# struct App;
# impl TasksServer for App {
#     async fn report(&self, run: String, text: Text) -> Result<Response<String>> {
#         Ok(Response::new(format!("{run}: {}", text.0)))
#     }
# }
# fn main() -> std::result::Result<(), quoll::tools::Error> {
# let api = Api::router(ApiServices { tasks: App });
let tools = Tools::new(Api::openapi(), api)
    .all()
    .from_request(["X-Run"])?;
# Ok(())
# }
```

- The header is no argument of any tool: the model does not see it.
- A call gives the route the values of the request it is made for: the header of the MCP request, or of the head
  that `for_request` gives. What the arguments or a fixed header of the contract write there is taken out first.
- A request without the header, or no request, as over stdio or with `with_caller` alone, gives the route a request
  without it, which the route answers as over HTTP: a required header gets its 400.
- The route, its server, its client and the OpenAPI document do not change.

A name that is no header parameter of a route, or a header that a scheme reads, which the call passes on already, is
an error that names it, with the closest header for an unknown one. A name is read without case, as HTTP reads it.

## Streams

A route that streams, `Events` or `JsonLines`, is read for a window: a tool call returns one result. The model sets
the window with two arguments, which its schema gives:

- `max_items`, the most items to read, 20 by default;
- `max_seconds`, how long to read, 5 by default.

The answer is `{ "items": [...], "ended": false }`. `ended` is whether the call saw the stream reach its end: a window
that its last item fills before the end comes says `false`. A stream that fails adds the `problem` it ended with, and
is an error. An `event: problem` whose data is not a JSON object is an item, as the client reads it, and the stream
goes on.

The window is the call's end, as [The time bound of a call](#the-time-bound-of-a-call) says: it starts with the
call, and the route's head is in it.

The app sets the ceiling of both, which the schema gives as their `maximum`. A larger argument is cut to it:

```rust
# use std::time::Duration;
# use quoll::tools::Tools;
# quoll::api! {
#     pub api Api = "/api";
#     pub group Health {
#         GET "/health" => check() -> String;
#     }
# }
# struct App;
# impl HealthServer for App {
#     async fn check(&self) -> quoll::Result<quoll::Response<String>> {
#         Ok(quoll::Response::new("ok".into()))
#     }
# }
# let api = Api::router(ApiServices { health: App });
let tools = Tools::new(Api::openapi(), api)
    .all()
    .stream_limits(50, Duration::from_secs(10));
```

The ceiling is 100 items and 30 seconds by default. `max_items` 0 is read as 1, and a wait of more than 59 s is cut
to 59 s.

## The time bound of a call

A call's end and its output's shape are each decided once, over MCP and through `call()` alike.

1. **The end**, before anything is sent:
   - a stream tool ends with its window, and by the deadline of the request that `for_request` gives too, the earlier
     wins;
   - a tool that is no stream ends by the deadline of its request's `server::timeout`. Over HTTP, it counts from the
     MCP request's start;
   - for no request, a tool that is no stream has no end.

   An end already past sends nothing. The call gives the end's own answer: the deadline's 503, or for
   `max_seconds: 0` an empty window.
2. **The shape**, from the route's head alone:
   - a 204 is done, `{ "items": [], "ended": true }` for a stream tool;
   - a 4xx or a 5xx is an error, with its body;
   - a stream tool's success of its stream's type is a window. JSON Lines is read as the client reads it:
     `application/jsonl`, `application/x-ndjson`, `application/x-jsonlines` or `application/json`;
   - a stream tool's other answer is an error that says it is not its stream, and its body is not read;
   - a tool that is no stream gives its answer.
3. **The cut** only fills the shape:
   - a window gives the items read, with `"ended": false`;
   - an error gives its status and the body read by then;
   - a call whose route has not answered yet gives the end's own answer: `{ "items": [], "ended": false }`, with no
     `status()`, at a window's end, or the deadline's 503.

A body that is always ready cannot hold a call past its end. Each progress notification is sent before the end too: a
client over HTTP that reads them slowly gets fewer items.

## The MCP endpoint

```rust,no_run
# use quoll::tools::Tools;
# use quoll::{Authenticate, Bearer, Error, Response, Result, server};
# quoll::api! {
#     /// Notes, kept per user.
#     pub api Api = "/api";
#     #[auth(Bearer)]
#     pub group Notes {
#         /// A note of the caller, by its id.
#         GET "/notes/{id}" => get(id: i64) -> String;
#     }
# }
# struct App;
# impl Authenticate<Bearer> for App {
#     type Caller = String;
#     async fn authenticate(&self, token: String) -> Result<String> {
#         Ok(token)
#     }
# }
# impl NotesServer for App {
#     async fn get(&self, user: &String, id: i64) -> Result<Response<String>> {
#         Ok(Response::new(format!("note {id} of {user}")))
#     }
# }
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let api = Api::router(ApiServices { notes: App });
    let tools = Tools::new(Api::openapi(), api.clone()).all();

    server::builder()
        .with(server::request_id())
        .with(server::timeout(std::time::Duration::from_secs(10)))
        .serve("0.0.0.0:8080", api.merge(tools.mcp("/mcp")?))
        .await?;
    Ok(())
}
```

`.mcp(path)` gives a router to merge at the root of the server, beside the api. It serves MCP's Streamable HTTP
transport at `path`:

- **Stateless**: no session, so any instance of the server answers any message.
- **In server-sent events**: a stream sends one progress notification per item it reads, when the client asks for
  progress.
- **The route sees the MCP request**, read as `for_request` reads its request: its credentials for the route's
  schemes, the key of a query scheme from the endpoint's URL included, and a clone of each of its extensions, the
  `RequestId` included. Its `Host` is the MCP request's, or the authority of its URI over HTTP/2, which sends no
  `Host`. The layers of the server run once, on the MCP request.
- **The body is bounded**: a message is read whole, up to the server's `server::body_limit` and 4 MiB at most, and a
  larger one is answered 413.
- **The deadline holds**: a call ends as [The time bound of a call](#the-time-bound-of-a-call) says. A tool that is
  no stream ends by the server's `server::timeout`, counted from the MCP request's start, and its 503 is an error of
  the tool. A stream tool ends with its window alone.
- **Paths**: the paths and the path parameters axum matched for the MCP request, and the path it is nested under,
  are left out, so that a layer of the api sees the route's own, `/api/notes/{id}`.
- **Instructions**: `initialize` gives the api's doc, the document's `info.description`, as the endpoint's
  `instructions`, which a client gives its model. Write there what an agent should know of the api as a whole.
- **Hints**: `GET` and `HEAD` are read only, `DELETE` destructive, and `GET`, `HEAD`, `PUT` and `DELETE` idempotent.
  A `POST`, a `PUT` or a `PATCH` says nothing of what it destroys, which MCP reads as destructive, so that a client
  asks before it overwrites.

`.mcp` returns a `Result`. It refuses a path that does not start with `/`, a path with a parameter, and a path that
holds a character a request does not name as it is: a space, a `?`, a `#`, a `%` or a `"`. It refuses tools given a
caller too.

Behind a reverse proxy, keep the `Host` and the path: the proxy forwards `https://notes.example.com/mcp` to the
server's `/mcp`, with the client's `Host`. quoll reads no `X-Forwarded-*` header. A proxy that strips a prefix or
rewrites `Host` gives OAuth's metadata a URL the client refuses, and sign-in fails.

The endpoint checks no `Host`: a public server is called by its own name.

### Beside a server in process

An app that serves its api [in the process](server.md#in-process) serves the tools of the same router to the agents
of the machine on a port of 127.0.0.1, spawned on `server.runtime()`. The agent and the app then share the router's
state. Any program of the machine can call that port: an app whose data is sensitive protects its routes with
`#[auth(Bearer)]`, and refuses the pages of a browser with [`allowed_origins`](#the-origin-of-a-page) given no
origin.

## Signing in

An MCP client signs its user in with OAuth when an exposed route takes an `openid` scheme:

```rust
use quoll::tools::Tools;
use quoll::{Authenticate, Response, Result, Scoped, test};
use serde_json::{Value, json};

quoll::api! {
    /// Notes, kept per user.
    pub api Api = "/api";

    pub scheme Login = openid "https://accounts.example.com/.well-known/openid-configuration";

    #[auth(Login, scopes("notes.read"))]
    pub group Notes {
        /// A note of the caller, by its id.
        GET "/notes/{id}" => get(id: i64) -> String;
    }
}

/// A user, with the scopes of their token.
struct User {
    name: String,
    scopes: Vec<String>,
}

impl Scoped for User {
    fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|own| own == scope)
    }
}

struct App;

impl Authenticate<Login> for App {
    type Caller = User;

    async fn authenticate(&self, _token: String) -> Result<User> {
        // The app checks the provider's token: its signature, its audience and its expiry.
        Ok(User {
            name: "ana".into(),
            scopes: vec!["notes.read".into()],
        })
    }
}

impl NotesServer for App {
    async fn get(&self, user: &User, id: i64) -> Result<Response<String>> {
        Ok(Response::new(format!("note {id} of {}", user.name)))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let api = Api::router(ApiServices { notes: App });
    let mcp = Tools::new(Api::openapi(), api.clone()).all().mcp("/mcp")?;
    let url = test::spawn(api.merge(mcp)).await;

    let metadata = reqwest::get(format!("{url}/.well-known/oauth-protected-resource/mcp"))
        .await?
        .text()
        .await?;

    assert_eq!(
        serde_json::from_str::<Value>(&metadata)?,
        json!({
            "resource": format!("{url}/mcp"),
            "authorization_servers": ["https://accounts.example.com"],
            "scopes_supported": ["notes.read"],
            "bearer_methods_supported": ["header"],
            "resource_name": "quoll-guides",
        })
    );
    Ok(())
}
```

`.mcp("/mcp")` serves RFC 9728's metadata, at `/.well-known/oauth-protected-resource/mcp`. A client reads it to find
where to sign its user in.

- `authorization_servers` is the issuer: the scheme's URL without `/.well-known/openid-configuration`. `.mcp` refuses
  a scheme whose URL does not end that way, as it names no issuer.
- `scopes_supported` holds the scopes of the exposed routes. `resource_name` is the document's `info.title`, the
  contract crate's name.
- The URL is `https://` and the request's `Host`, or `http://` for a loopback host, `localhost` or `127.0.0.1`.

A `tools/call` of a route that takes the scheme, is not optional, and carries no credential of the route's schemes
is answered `401`, with
`WWW-Authenticate: Bearer resource_metadata="https://notes.example.com/.well-known/oauth-protected-resource/mcp", scope="notes.read"`.
The client then signs its user in and sends the call again with the token. Everything else passes without a
credential: the handshake, the tool list and the public tools. A request whose `Accept` or `Content-Type` MCP
refuses gets rmcp's `406` or `415` first: signing in would not change it.

A call with a credential goes to the route, which answers it. A token the route refuses is the route's 401, as an
error of the tool, with the same challenge in the result's `_meta["mcp/www_authenticate"]`, which ChatGPT reads. A
tool that is public or takes the scheme carries `_meta.securitySchemes`, `noauth` or `oauth2` with its scopes, which
ChatGPT reads too.

quoll checks the token as the scheme's `Authenticate` does: the provider and its tokens are the app's.

## The origin of a page

MCP's transport says that a server must check the `Origin` header, against DNS rebinding. The endpoint does not, by
default:

- Claude's own testing page warns that a strict check refuses Anthropic's requests, and the origins that Claude.ai and
  ChatGPT send are not known;
- after a DNS rebinding, the attacker's page holds no token of the user's and gets none of the user's cookies. It
  reaches only the routes that need no credential, which it reaches on the api itself.

An app that wants the check lists the pages that may call the endpoint:

```rust
# use quoll::tools::Tools;
# quoll::api! {
#     pub api Api = "/api";
#     pub group Health {
#         GET "/health" => check() -> String;
#     }
# }
# struct App;
# impl HealthServer for App {
#     async fn check(&self) -> quoll::Result<quoll::Response<String>> {
#         Ok(quoll::Response::new("ok".into()))
#     }
# }
# let api = Api::router(ApiServices { health: App });
let tools = Tools::new(Api::openapi(), api)
    .all()
    .allowed_origins(["https://claude.ai", "https://inspector.example.com"])?;
# Ok::<(), quoll::server::InvalidOrigin>(())
```

- A request with no `Origin`, from Claude Code, the Messages API or any server, passes.
- A listed `Origin` passes. To keep Claude.ai's browser client, list `https://claude.ai`.
- Any other gets a `403` problem, `the origin `https://evil.example` is not allowed to call this MCP endpoint`,
  before anything else, the 401 included.
- An empty list refuses every browser: `allowed_origins(Vec::<&str>::new())`.

The origins are written as `server::cors` takes them, `https://host` or `https://host:port`, and the same error refuses
a mistake at start-up: `https://claude.ai/` is not an origin. `https://*.example.com` lets in the subdomains of
`example.com`, at any depth, but not `https://example.com` itself, which is listed on its own. A page of another
origin also needs `server::cors` to list it, as its JSON request needs a preflight. The Origin check does not apply to
the metadata of OAuth, which a page reads only when `server::cors` lists it.

A cookie route keeps its own origin check, whatever the list: a call that sends a cookie from another site is the
route's 403.

## MCP over stdio

An agent can start the app's command line as a child process, and speak MCP on its stdin and stdout. Only that agent
reaches it.

```rust,no_run
# use quoll::{Authenticate, Error, Response, Result};
use quoll::Bearer;
use quoll::tools::Tools;

# quoll::api! {
#     pub api Api = "/api";
#     #[auth(Bearer)]
#     pub group Notes {
#         /// A note of the caller, by its id.
#         GET "/notes/{id}" => get(id: i64) -> String;
#     }
# }
# struct User {
#     name: String,
# }
# struct App;
# impl Authenticate<Bearer> for App {
#     type Caller = User;
#     async fn authenticate(&self, _token: String) -> Result<User> {
#         Err(Error::unauthorized("unknown or expired token"))
#     }
# }
# impl NotesServer for App {
#     async fn get(&self, user: &User, id: i64) -> Result<Response<String>> {
#         Ok(Response::new(format!("note {id} of {}", user.name)))
#     }
# }
# /// The user who signed in on this machine.
# fn signed_in() -> User {
#     User { name: "ana".into() }
# }
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // stdout carries MCP alone: the logs go to stderr.
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stderr()))
        .init();

    let api = Api::router(ApiServices { notes: App });
    let tools = Tools::new(Api::openapi(), api).all();

    tools.with_caller::<App, Bearer>(signed_in()).stdio().await?;
    Ok(())
}
```

The agent's configuration names the command. For Claude Code:

```bash
claude mcp add notes -- notes-server --stdio
```

- **The caller** is the one its tools were given, [by either step](#whom-a-call-is-made-for). With none, a public route
  answers, and a protected one answers its 401.
- **It holds for the life of the process.** `with_caller` runs no `authenticate`, so a revoked token does not stop a
  running process. One process serves one user.
- **A refused call** is an error of the tool, the route's 401 or 403. The server goes on.
- **The rest is the MCP endpoint's**: the instructions, the tool list and its hints, the progress and the window of a
  stream, and cancellation. What only HTTP has does not apply: `allowed_origins`, the sign-in, the 4 MiB
  limit and the layers of the server. A message is 16 MiB at most. A call has no deadline but the one `for_request`
  gives.
- **The streams are the server's** until the process ends. Nothing else reads stdin or writes to stdout, not even a
  `println!`. A server whose future is dropped may still write answers, and take one read of stdin.
- **The end**: the future ends with `Ok(())` once the agent closes stdin. A call still running gets 5 s first, and every
  answer is written. The future waits for an agent that does not read its answers, which stay in memory. Dropping the
  future ends that wait.
- **An agent gone** ends the future with `Ok(())` too: a read of stdin finds it reset, or an answer finds stdout closed.
- **The errors**: any other stdin that cannot be read or stdout that cannot be written, or a first message that is an
  answer, is an `io::Error`.
- **The exit**: once the future has ended or is dropped, as in a `select!` with Ctrl-C, the process can exit at once.

The notes example has both: its server serves `/mcp`, and `notes-server --stdio` serves stdio alone, as its demo user.
