# The server

With the feature `server`, a contract gives one trait per group, which a service implements. It also gives
`Api::router`, which builds the `axum::Router` of the api. `quoll::server::builder()` serves that router with its
layers.

## A server

```rust,no_run
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::header::LOCATION;
use quoll::{Created, Error, Response, Result, server};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub id: i64,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NewNote {
    pub title: String,
}

quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        GET    "/notes/{id}" => get(id: i64) -> Note;
        POST   "/notes"      => create(note: NewNote) -> Created<Note>;
        DELETE "/notes/{id}" => remove(id: i64);
    }
}

/// The notes, and the id of the next one: never one a note had, removed or not.
#[derive(Debug, Default)]
struct Store {
    last_id: i64,
    notes: BTreeMap<i64, Note>,
}

/// The service: its state is its own fields, shared by its clones.
#[derive(Debug, Clone, Default)]
struct App {
    store: Arc<Mutex<Store>>,
}

impl NotesServer for App {
    async fn get(&self, id: i64) -> Result<Response<Note>> {
        let store = self.store.lock().expect("no handler panics while holding the lock");

        store
            .notes
            .get(&id)
            .cloned()
            .map(Response::new)
            .ok_or_else(|| Error::not_found("no such note"))
    }

    async fn create(&self, note: NewNote) -> Result<Response<Note>> {
        let mut store = self.store.lock().expect("no handler panics while holding the lock");

        store.last_id += 1;

        let note = Note {
            id: store.last_id,
            title: note.title,
        };
        let location = format!("/api/notes/{}", note.id);

        store.notes.insert(note.id, note.clone());
        Ok(Response::new(note).header(LOCATION, location))
    }

    async fn remove(&self, id: i64) -> Result<Response<()>> {
        let mut store = self.store.lock().expect("no handler panics while holding the lock");

        store.notes.remove(&id);
        Ok(Response::new(()))
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    // Every line the subscriber writes goes through `Scrubbed`, which takes the secrets out of it.
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
        .init();

    let router = Api::router(ApiServices {
        notes: App::default(),
    });

    server::builder()
        .with(server::request_id())
        .with(server::trace())
        .with(server::timeout(Duration::from_secs(10)))
        .with(server::body_limit(1 << 20))
        .serve("0.0.0.0:8080", router)
        .await
}
```

[Logs](#logs) says what `Scrubbed` takes out of each line.

## Services

- A group `Notes` gives the trait `NotesServer`, with one handler per route. An implementation writes `async fn`.
- A handler takes the route's arguments in the contract's order. It returns a `quoll::Result` of a `quoll::Response`
  of the route's result: `Ok(Response::new(note))`. For a `Created<T>` or an `Accepted<T>`, that result is the `T`,
  and the contract gives the status. The response carries the headers that the handler sends,
  `.header(LOCATION, location)`: [Responses](#responses) says how.
- A handler of a route that takes a credential receives the caller after `&self`: see
  [Authentication](authentication.md).
- One type may implement the traits of several groups.
- A service is `Send + Sync + 'static`. The router holds it in an `Arc`, and its state is its own fields: there is no
  axum `State`.

`ApiServices` has one field per group, named after it in snake case: `notes` for `Notes`. A field left out does not
compile, and neither does a service that does not implement its group's trait:

```rust
use quoll::{Response, Result};

quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        GET "/notes" => list() -> Vec<String>;
    }

    pub group Admin {
        GET "/admin/stats" => stats() -> u64;
    }
}

/// One type serves both groups.
#[derive(Debug, Clone)]
struct App;

impl NotesServer for App {
    async fn list(&self) -> Result<Response<Vec<String>>> {
        Ok(Response::new(vec!["Milk".into()]))
    }
}

impl AdminServer for App {
    async fn stats(&self) -> Result<Response<u64>> {
        Ok(Response::new(1))
    }
}

let router = Api::router(ApiServices {
    notes: App,
    admin: App,
});
```

## Responses

A handler returns a `quoll::Response` of the route's value: `Note` for `-> Note`, `-> Created<Note>` and
`-> Accepted<Note>`, `()` for a route with no result, and the stream for a stream.

- `Response::new(value)` answers the status the contract says: 200, 201 for `Created<T>`, 202 for `Accepted<T>`, 204
  for no result.
- `.header(name, value)` adds a header, after those of the same name: an `ETag`, a `Location`, a `Cache-Control`. A
  handler's header replaces a header of that name that quoll puts, such as a stream's `Cache-Control`.
- `.with_status(Status::...)` answers another success or a redirection in place of the contract's status. For
  example: a `PUT` that answers 201 when it creates and 200 when it replaces, a 304 Not Modified, or a 206.
  `quoll::Status` holds only a `2xx` or a `3xx`, so an error's status does not compile there. An error is an
  `Err(quoll::Error)`: see [Errors](errors.md).
- `Status::NO_CONTENT` and `Status::RESET_CONTENT`, a 204 and a 205, say there is no body. They go on a value that
  may be empty:
  - `()`, an `Option<T>` such as `Response::new(None)`, a `Text`, `Bytes` or a stream;
  - the `()` or the `Option<T>` of a `Created` or an `Accepted`, which answers JSON: `-> Accepted<()>` or
    `-> Created<Option<Note>>`.

  The client reads them as `()`, `None`, empty, or a stream that ends at once. On a value that must be there, such as
  the `Note` of `-> Note`, `-> Created<Note>` or `-> Accepted<Note>`, they do not compile: write an `Option<Note>`.
- `Status::NO_CONTENT` and `Status::RESET_CONTENT` are constants of type `quoll::NoContent`, not `Status`, so that
  one `if` cannot pick between a 201 and a 204. A handler that answers either one, depending on whether it creates or
  replaces, calls `with_status` in each branch. `NoContent::try_from(status)` gives a `NoContent` from the status of
  another API's answer.
- A 204, a 205 or a 304 is sent without a body, because HTTP has none for them: the value of the `Response` is not
  sent.
- quoll answers 500 for a name or a value that is not valid in a header, and logs it without the value. It does the
  same for a `Content-Type`, a `Content-Length` or a `Transfer-Encoding`, which quoll writes from the route's
  result. A `ByteStream` gives its length with `with_length`: see [A length](contract.md#a-length).

The OpenAPI document describes the contract's status and none of these headers.

```rust
use http::header::{ETAG, LOCATION};
use quoll::{Created, Response, Result, Status};

quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        GET  "/notes/{id}" => get(id: i64, header("If-None-Match") seen: Option<&str>) -> String;
        PUT  "/notes/{id}" => put(id: i64, title: String) -> String;
        POST "/notes"      => create(title: String) -> Created<i64>;
    }
}

#[derive(Debug, Default)]
struct App;

impl NotesServer for App {
    async fn get(&self, id: i64, seen: Option<String>) -> Result<Response<String>> {
        let tag = format!("\"{id}\"");
        let response = Response::new("Milk".to_owned()).header(ETAG, tag.as_str());

        if seen.as_deref() == Some(tag.as_str()) {
            return Ok(response.with_status(Status::NOT_MODIFIED));
        }

        Ok(response)
    }

    async fn put(&self, id: i64, title: String) -> Result<Response<String>> {
        let response = Response::new(title);

        if id > 100 {
            return Ok(response.with_status(Status::CREATED));
        }

        Ok(response)
    }

    async fn create(&self, _title: String) -> Result<Response<i64>> {
        let id = 7;

        Ok(Response::new(id).header(LOCATION, format!("/api/notes/{id}")))
    }
}
# let _ = Api::router(ApiServices { notes: App });
```

## Cached answers

`#[cache(fresh = 30s, stale = 5min, capacity = 1000)]` on a `GET` route keeps its answers on the server. The handler
does not change: the router calls it once per key, then serves its answer to the next readers.

- `fresh` is how long an answer is served as it is. `stale`, 0 by default, is how long after that it is served at
  once while the handler runs again to replace it. A duration is an integer and its unit: `ms`, `s`, `min`, `h` or `d`.
- `capacity`, 10 000 by default, bounds the number of keys the route keeps.
- The key is the request's credential and the route's arguments. Requests with the same credential, or with none,
  share an answer; two credentials never do. A route with no authentication shares its answers between all callers. Each argument implements `Clone`, `Eq`, `Hash`, `Send` and
  `Sync`, and so does the credential of a scheme of the application's.
- The request is authenticated at each request, before the cache is read.
- An agent's tool call whose caller the app gives neither reads nor fills the cache: see [Agents](agents.md#a-caller).
- A `2xx` is kept. Any other answer goes to the requests that waited for it, and the next request runs the handler
  again. An answer with a `Set-Cookie` is never kept.
- When a stale answer is reloaded, a `4xx` or an answer with a `Set-Cookie` replaces it: the next request runs the
  handler. A `5xx` is a failure: the stale answer is still served until `stale` ends.
- The readers of one key share one run of the handler. The run keeps going when its request is cancelled. It is
  bounded from its own start by the shortest `server::timeout`, or by 60 s when no `server::timeout` of quoll's is
  set: another timeout layer, such as tower-http's `TimeoutLayer`, is not seen. Past its bound, the route answers
  503. Each request keeps its own timeout while it waits: a request that times out gets its 503, and the run goes on,
  its answer kept.
- A run logs its failure once, at `ERROR`, in the span of the request that asked it: a 5xx, a run past its bound, or
  a panic of the handler, answered 500.
- A route of the group with another method than `GET`, `HEAD` and `OPTIONS` is a write: as it ends, the group's
  cached answers are forgotten, for every caller, unless it was refused with a `4xx`. A write that fails with a `5xx`,
  or is cut before it ends by `server::timeout` or by a client that hangs up, forgets them too, since it may have made
  its change.

```rust
use quoll::{Bearer, Created, Response, Result};

quoll::api! {
    pub api Api = "/api";

    #[auth(Bearer)]
    pub group Stats {
        /// Costly, and the same for a while.
        #[cache(fresh = 30s, stale = 5min)]
        GET "/stats/{day}" => day(day: String) -> u64;
        /// Forgets the answers of `day`, for every caller.
        POST "/visits" => visit(page: String) -> Created<u64>;
    }
}

#[derive(Debug, Default)]
struct App;

impl quoll::Authenticate<Bearer> for App {
    type Caller = String;

    async fn authenticate(&self, token: String) -> Result<String> {
        Ok(token)
    }
}

impl StatsServer for App {
    async fn day(&self, _caller: &String, day: String) -> Result<Response<u64>> {
        Ok(Response::new(day.len() as u64))
    }

    async fn visit(&self, _caller: &String, _page: String) -> Result<Response<u64>> {
        Ok(Response::new(1))
    }
}
# let _ = Api::router(ApiServices { stats: App });
```

The other values an app keeps, the answers of another API or of a database, are fields of its state: see
[Caching](../cache.md).

## Layers

`server::builder()` takes quoll's layers, and any tower layer, with `with`:

| Layer                   | What it does                                                                         |
| ----------------------- | ------------------------------------------------------------------------------------ |
| `server::request_id()`  | keeps the caller's `X-Request-Id` or makes one, and sends it back                    |
| `server::trace()`       | a tracing span per request, with its operation and its id, and a line per answer     |
| `server::cors(origins)?`| CORS for the pages of the origins given                                              |
| `server::compression()` | gzip, brotli and zstd answers, as the caller accepts, but not streams               |
| `server::timeout(d)`    | a handler that takes longer than `d` answers 503                                     |
| `server::body_limit(n)` | a body larger than `n` bytes answers 413                                             |

Each one answers its errors as RFC 9457 problems, like handlers.

The builder puts quoll's layers in the order they work in, whatever order they are given in. From the outermost:

1. `request_id`;
2. `trace`;
3. `cors`;
4. `compression`;
5. `timeout`;
6. `body_limit`.

So a request gets its id, then its span. A 503 of `timeout` or a 413 of `body_limit` is traced, and carries the id and
the CORS headers. Any other layer keeps the place it is given, and the first one given is the outermost.

```rust
use quoll::server;

fn served(router: axum::Router) -> Result<axum::Router, server::InvalidOrigin> {
    let router = server::builder()
        .with(server::cors(["https://app.example.com", "http://localhost:5173"])?)
        .with(server::compression())
        .with(server::request_id())
        .into_router(router);

    Ok(router)
}
```

`https://*.example.com` stands for the subdomains of `example.com`, at any depth: `https://app.example.com` and
`https://a.b.example.com`. It does not include `example.com` itself, which is listed apart. The scheme and the port
are kept: `http://app.example.com` and `https://app.example.com:8443` are refused, and `https://*.example.com:8443`
stands for the subdomains on that port. The `*` is the whole leftmost label, once.

```rust
use quoll::server;

fn served(router: axum::Router) -> Result<axum::Router, server::InvalidOrigin> {
    let router = server::builder()
        .with(server::cors(["https://example.com", "https://*.example.com"])?)
        .into_router(router);

    Ok(router)
}
```

A pattern trusts every host under its domain. quoll has no list of public suffixes, so `https://*.github.io` or
`https://*.vercel.app` trusts every site of those hosts, other people's included. A pattern also trusts a subdomain
whose DNS record points to a service that someone else took over, or a host that serves your users' own content.
When the hosts are few, list them.

`cors` returns a `server::InvalidOrigin` for what is not an origin, such as `*`, `https://example.com/app` or
`https://app-*.example.com`, and for a pattern that is too wide: `https://*.com` and `http://*.localhost:5173`, whose
domain is one label. It allows no credentials: a page of another origin sends a token or a key in a header. Such a
page reads `Location`, `WWW-Authenticate`, `Retry-After`, `Allow` and `X-Request-Id` in an answer, beside the headers
that every page reads.

The docs of each helper, under `quoll::server`, say in full what it does: which ids `request_id` keeps, what `trace`
logs and at which level, and what `compression` leaves out.

### An application's own layer

Any tower layer goes to `with`, such as one of axum's `middleware::from_fn`. The answer of each route carries its
`quoll::Route`, which a layer reads:

```rust
use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response;
use quoll::{Route, server};

/// Prints the operation of each answer that a route made.
async fn log_operation(request: Request, next: Next) -> Response {
    let response = next.run(request).await;

    if let Some(route) = response.extensions().get::<Route>() {
        println!("{} answered {}", route.operation_id(), response.status());
    }

    response
}

fn served(router: axum::Router) -> axum::Router {
    server::builder()
        .with(server::request_id())
        .with(middleware::from_fn(log_operation))
        .into_router(router)
}
```

An answer that no route made carries no `Route`: the 404 of a path that is no route, the 405 of a route's path with
another method, a file of [the page](#the-page), a 503 of `timeout`, or an early 413 of `body_limit`.

### The request id

A handler reads the id of its request with `server::RequestId::current()`, to pass it on or log it beside an error.
It is `None` outside a handler's future: in a task the handler spawns, in the stream it returns, or with no
`request_id()` layer.

```rust
use quoll::server::RequestId;

fn request() -> String {
    RequestId::current().map_or_else(|| "none".to_owned(), |id| id.to_string())
}

assert_eq!(request(), "none");
```

## Serving

- `.serve(address, router)` binds an address and serves: `"0.0.0.0:8080"`, a `String`, or a `SocketAddr`.
- `.serve_on(listener, router)` serves a listener that is already bound: a `TcpListener` on port 0, or a
  `UnixListener`.
- `.into_router(router)` gives the router with its layers, for an application that serves it itself, or for
  [a test](testing.md).

`serve`, `serve_on` and [`test::spawn`](testing.md) set `TCP_NODELAY` on each connection whose stream is tokio's
`TcpStream`: a small write, such as an event of a stream, is sent at once. A listener whose stream wraps a TCP
stream, such as TLS, sets the option itself, on the accepted `TcpStream`. A router served otherwise, with
`axum::serve`, does not get it.

`serve` and `serve_on` return an `std::io::Result<()>`. It is an error when the address cannot be bound, or when the
signals cannot be listened to.

```rust,no_run
use quoll::server;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let router = axum::Router::new();
    let listener = tokio::net::UnixListener::bind("/run/notes/api.sock")?;

    server::builder()
        .with(server::trace())
        .serve_on(listener, router)
        .await
}
```

### A client that stops reading

`serve`, `serve_on` and `test::spawn` cut a connection once 60 s have passed with no write of an answer that its
socket takes, as nginx's `send_timeout` does. Without it, a client that stops reading, such as a stalled tab or
proxy, would hold its connection and the handler's stream for ever.

- The clock runs only while a write waits. It starts once the kernel's buffers are full, and stops when the socket
  takes bytes again.
- The kernel says there is room in large steps, once a good part of its send queue has drained, not at each byte the
  client reads. A reader is kept when it frees a good part of the queue within the bound. On a real link the queue
  follows the link's rate and stays small. On loopback it can grow to several MiB.
- A stream with nothing to send runs no clock. The keep-alive comments of an `Events` are too small to fill the
  buffers.
- Every answer of an HTTP/1 connection is bounded, which is what quoll serves: its head, a large body and a stream
  alike, and an upgraded connection. A stream of HTTP/2, which an application gets by turning on axum's `http2`, is
  not bounded: it waits on its flow-control window, not on the socket.
- The cut ends the connection, as a disconnection does. The handler's stream is dropped at its next `.await`, and the
  client reads an error. A tokio `TcpStream` is reset, so that the kernel frees what it holds for the client at once.
- Each cut is logged once at `INFO`, with the client's address.

`.send_timeout(duration)` sets the bound, and `.without_send_timeout()` leaves such a connection open. A router served
with `axum::serve` has no bound.

```rust,no_run
use std::time::Duration;

use quoll::server;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let router = axum::Router::new();

    server::builder()
        .send_timeout(Duration::from_secs(30))
        .serve("0.0.0.0:8080", router)
        .await
}
```

## The page

`.page(dir)` serves the page that `cargo quoll build` bundles, from its directory. The page and the api then share
one origin. The page calls `/api/...` with no CORS, and a cookie scheme works as it is.

```rust,no_run
use quoll::server;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let router = axum::Router::new();

    server::builder()
        .page("web/dist")
        .serve("0.0.0.0:8080", router)
        .await
}
```

The server reads the directory at each request. A relative path is relative to the directory the server runs in. A
new page is deployed without a new build of the server. `serve` and `serve_on` refuse to start when the directory has
no `index.html`. `.page(dir)` replaces any fallback the router has.

The files are served by tower-http's `ServeDir`, as in axum's own example. quoll adds thin layers around it.

What the server answers, for a path outside the api's prefix:

- A file of that path in the directory is sent, with the content type of its extension. `/` sends `index.html`.
- A directory that holds an `index.html` sends it, as a page of a multi-page build does. `/docs` without its final `/`
  is a 307 to `/docs/`, with the same query.
- A directory that holds no `index.html`, as Vite's `assets/`, is no file, with or without its final `/`, and is never
  redirected: it is answered as the next two points say. An application's layer that removes a final `/` only has to
  leave alone the directories that hold an `index.html`.
- Otherwise, a `GET` or a `HEAD` whose `Accept` holds `text/html` gets `index.html`, with `Vary: Accept`. A browser
  sends that `Accept` when it loads a page, so the page's router shows the path: `/notes/3`, or `/users/jane.doe`
  after F5. A script, a style, an image or a `fetch` does not send it: `*/*` alone does not count.
- Everything else is a problem 404. A missing script is a 404, not `index.html` read as a script.
- Under `/.well-known/`, a missing file is always a 404: programs read those files, not browsers. The path is decoded
  first, so `/%2Ewell-known/` is the same directory.

A path under the api's prefix that is no route answers a problem 404. It never reaches the page. `HEAD` gets the
headers alone. A method other than `GET` and `HEAD` is a problem 405. A file the server cannot read, as one of the wrong
permissions, is no file: it gets `index.html` or a 404, as `ServeDir` does.

What the server never sends:

- A hidden file or directory, whose name begins with a `.`: `/.env`, `/.git/config` or `/.vite/manifest.json`. Only
  `/.well-known/` is served.
- A file outside the directory. A path with `..` answers a problem 404.
- A symbolic link whose target is outside the directory, or hidden. Before `ServeDir` reads a file, the server finds
  the file `ServeDir` will open, as `ServeDir` does: a directory's `index.html`, or the file of the path whatever its
  final `/`. It then checks the real path of that file and of each compressed copy of it, without opening them. A
  directory that is such a link is refused too, whatever it holds. A short name of Windows, `GIT~1`, is refused the
  same way. A link swapped in between that check and the read is not seen. Only someone who can write in the
  directory can do that.
- A path with an empty segment, `//evil.example`. `ServeDir` would redirect it to `//evil.example/`, which a browser
  reads as another host.
- A file whose time no HTTP date holds, before 1970 or from the year 10000. It answers a problem 500 that names it,
  as `ServeDir` cannot date it. Touch the file to fix it.

The headers of a file:

- `X-Content-Type-Options: nosniff` and `Vary: Accept-Encoding` are set on every answer of the page, its errors
  too.
- A file Vite names by its hash, like `assets/index-BXa3kD9f.js`, never changes under its name. It is
  `Cache-Control: public, max-age=31536000, immutable`. `index.html` and every other file are `no-cache`: the browser
  checks them again before each use.
- `Last-Modified` answers `If-Modified-Since` with a 304. `Range` gets a part of the file. There is no `ETag`.
- `index.html` is checked again by its `Last-Modified`, as every other file. A build that fixes the times of its
  files, with `SOURCE_DATE_EPOCH`, must give `index.html` a new time, `touch dist/index.html`. Otherwise a browser
  keeps the `index.html` of the last deployment, as the server answers its `If-Modified-Since` with a 304. A restart
  of the server does not change that.
- A compressed copy beside a file, `app.js.br`, `app.js.gz` or `app.js.zst`, is sent in its place when the request
  accepts its coding. Vite does not write these copies by default.

### Vite's manifest

Turn on `build.manifest` in `vite.config.ts`, as the notes example does:

```typescript
export default defineConfig({
  build: { manifest: true },
});
```

Vite then writes `.vite/manifest.json`, which names every file it hashed. A file is kept a year when its name has the
shape of a hash and the manifest names it, or names the file it is the `.map` of. The shape is a `-`, then eight
letters, digits, `-` or `_`, then a `.`. The server reads the manifest again when it changes, at each deployment. The
manifest is hidden, so it is never sent.

Without a manifest, the server guesses from the name alone. The file must be under `assets/`, and its eight
characters must hold at least one digit. A name written by hand, like `assets/logo-Darkmode.svg`, has no digit there
and is not taken. But about a quarter of Vite's hashes hold no digit either: without the manifest, those files are
`no-cache`, and the browser checks them again for nothing.

### The api's 404

The api's router answers a problem 404 for any path under its prefix that no route serves, with or without a page. A
path that a route serves keeps axum's 405 for another method. A path outside the prefix gets axum's 404 when there is
no page.

- An api with no prefix, `""`, has no such 404. Every path that is no route goes to the page.
- Two apis of the same prefix cannot be merged with `Router::merge`: axum panics on their two fallbacks. Give each
  api its own prefix. Two apis with different prefixes merge.
- A router nested with `Router::nest` loses the 404 of its prefix. Its unknown paths get the outer router's fallback.

### A release

A release is two things: the server's binary, from `cargo build --release`, and the page's directory, `web/dist`, from
`cargo quoll build`. Deploy both. Run the server from the directory that holds `web/dist`, or give `.page` an absolute
path.

The notes server serves its page when `NOTES_PAGE` names the directory: `NOTES_PAGE=web/dist`. `cargo quoll dev` does
not set it: Vite serves the page there, and proxies `/api` to the server.

## Shutdown

A server serves until Ctrl-C, or until `SIGTERM` on Unix, which `docker stop` and Kubernetes send. Once told to stop,
it accepts no more connections, and waits for the requests it serves to end. It waits 5 s, or what `.grace(duration)`
says, or until a second Ctrl-C or `SIGTERM`. Then it logs at `WARN` that connections were left open, and returns `Ok`.
Those connections end with the runtime, when `main` returns.

The streams in flight:

- An `Events` stream ends at once, after the event it is sending, with no `event: problem`. Its client, and any proxy
  between, reads a clean end, the same as when the handler's stream ends. An `EventSource` connects again after it:
  see [the TypeScript guide](typescript.md#events-with-a-cookie).
- A `JsonLines` or a `ByteStream` is not ended. It runs on until the grace has passed, and is then cut. Its client
  reads that as an error. A clean end would make a finite one with no length look complete. A `ByteStream` with a
  length is read as cut either way.

What a stream should say about a stop is an open question: [#70](https://github.com/4thlabs/quoll/issues/70). A router
served by `axum::serve` itself, or by `quoll::test::spawn`, leaves its streams to run until their connection closes.

`.shutdown(signal)` stops the server when a future ends, in place of the signals. The future may be a channel in a
test, or `std::future::pending()` for a server that is never told to stop.

```rust
use std::time::Duration;

use quoll::server;
use tokio::sync::oneshot;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let (stop, stopped) = oneshot::channel::<()>();

    let served = tokio::spawn(
        server::builder()
            .shutdown(async move {
                let _ = stopped.await;
            })
            .grace(Duration::from_secs(1))
            .serve_on(listener, axum::Router::new()),
    );

    stop.send(()).expect("the server waits for the signal");
    served.await.expect("the server does not panic")
}
```

Once a server has listened to Ctrl-C and `SIGTERM`, tokio keeps handling them: the process does not get their default
action back when the server returns.

## In process

A desktop app, or a command line, that holds its server needs no port. A port of localhost is open to every process
of the user, and to the pages of a browser. `.in_process(router)` serves the router in the process, in the place of an
address. The contract's client takes the server in the place of its URL: `Api::client(&server)`, or
`client::builder().build::<Api>(&server)`.

It needs the feature `in-process`, which turns on `server` and `client`. It does not build for wasm32: an app that
also builds for a browser turns it on for the other targets alone.

```toml
[target.'cfg(not(target_arch = "wasm32"))'.dependencies]
quoll = { git = "https://github.com/4thlabs/quoll", tag = "v0.20.0", features = ["in-process"] }
```

```rust
use std::time::Duration;

use quoll::{Response, Result, client, server};

quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        GET "/notes" => list() -> Vec<String>;
    }
}

struct App;

impl NotesServer for App {
    async fn list(&self) -> Result<Response<Vec<String>>> {
        Ok(Response::new(vec!["Milk".into()]))
    }
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let router = Api::router(ApiServices { notes: App });
    let server = server::builder()
        .with(server::request_id())
        .grace(Duration::from_secs(2))
        .in_process(router)?;

    let api = Api::client(&server)?;

    assert_eq!(api.notes().list().await?, ["Milk"]);

    let traced = client::builder()
        .with(client::trace())
        .build::<Api>(&server)?;

    assert_eq!(traced.notes().list().await?, ["Milk"]);

    server.stop().await;
    Ok(())
}
```

`in_process` makes a tokio runtime of its own, whose threads are named `quoll-in-process`. Its only error is a runtime
that cannot be made. `.in_process_on(handle, router)` serves on a runtime of the app's instead, as `serve_on` stands
beside `serve`, and cannot fail:

```rust
use quoll::server;
use tokio::runtime::Handle;
# use quoll::{Response, Result};
# quoll::api! {
#     pub api Api = "/api";
#     pub group Notes {
#         GET "/notes" => list() -> Vec<String>;
#     }
# }
# struct App;
# impl NotesServer for App {
#     async fn list(&self) -> Result<Response<Vec<String>>> {
#         Ok(Response::new(vec!["Milk".into()]))
#     }
# }
# fn router() -> axum::Router {
#     Api::router(ApiServices { notes: App })
# }

# #[tokio::main]
# async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
let server = server::builder().in_process_on(Handle::current(), router());
let api = Api::client(&server)?;

assert_eq!(api.notes().list().await?, ["Milk"]);

server.stop().await;
# Ok(())
# }
```

Each call runs on the server's runtime, never on the caller's threads: the handler, and the stream of its answer. The
chunks of a stream wait for the caller, 16 at most.

The caller needs no tokio runtime. A desktop app awaits its calls on its own executor, with their deadlines, their
retries and `client::follow`. It does not enter `server.runtime()` for them, as that runtime ends with the server.

What applies in process, as over HTTP:

- The layers of the builder, quoll's and the app's, and its page.
- The middleware of the client. The server's own goes last in the chain, whatever the order they are given in.
- The client's deadlines, `client::timeout` and `Call::timeout`, which fail a slow call with `ErrorKind::Timeout`.
- Redirects, which the client follows ten times at most, or as `client::redirects(n)` says. A redirect to another
  origin fails the call: the server answers its own URL alone.
- A call given up stops its handler, and an answer dropped stops its stream. A handler or a stream that panics is an
  error of the call.

What does not apply:

- `.shutdown(signal)`, Ctrl-C and `SIGTERM`: the app stops the server itself.
- `.send_timeout(duration)`: there is no socket.
- The check that the page's directory holds an `index.html`. Its files are served all the same.
- The settings of reqwest's own client, such as its proxy, its TLS and its redirect policy: `client::redirects(n)`
  bounds the redirects.
- A route `-> TcpTunnel`. A tunnel needs a connection, and its call fails with an error that says so.

### The stop

`server.stop().await` stops the server with the builder's grace, 5 s unless `.grace(duration)` says otherwise. A call
that begins after it fails with an error of `ErrorKind::Middleware`, which `client::retry` does not try again. The
`Events` in flight end at once, as on a [shutdown](#shutdown). The other calls and streams are waited for up to the
grace, then cut, which is logged at `WARN`. The server's own runtime then ends. A runtime given is left running. A
stop that is given up once it has begun, by a timeout or a `select!`, still cuts at the end of the grace.

Await the stop outside the server's own runtime, on the app's executor or in `main`. A task spawned on
`server.runtime()` that awaits it is cut with that runtime, so the code after the stop may not run. With
`in_process_on`, the runtime is the app's and goes on, so the task does too.

The server lives as long as its last holder: the server itself, a client of it, or the body of an answer. Dropped
with no stop, it cuts every call and every stream at once, with no grace. The drop never waits, so it may happen
anywhere, on a thread of a tokio runtime too.

### Beside the server

A task of the app's runs on `server.runtime()`, the server's runtime, once the server is made: a job that the app
starts, or the [MCP endpoint](agents.md#beside-a-server-in-process) of the same router, for the agents of the machine.

```rust
use quoll::server;
# use quoll::{Response, Result};
# quoll::api! {
#     pub api Api = "/api";
#     pub group Notes {
#         GET "/notes" => list() -> Vec<String>;
#     }
# }
# struct App;
# impl NotesServer for App {
#     async fn list(&self) -> Result<Response<Vec<String>>> {
#         Ok(Response::new(vec!["Milk".into()]))
#     }
# }
# fn router() -> axum::Router {
#     Api::router(ApiServices { notes: App })
# }

# fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
let server = server::builder().in_process(router())?;
let api = Api::client(&server)?;

// A job of the app's, on the server's threads, which calls the server.
let job = server.runtime().spawn(async move { api.notes().list().await });

assert_eq!(server.runtime().block_on(job)??, ["Milk"]);
# Ok(())
# }
```

A client of the same server keeps it running as long as it is held. A task on `server.runtime()` that holds one, or
state of the router that holds one, keeps the server running until `stop`: the task holds the server, which holds the
runtime that runs the task, so that with no stop the server's own runtime never ends.

## Logs

quoll logs through `tracing`. The errors it logs are fields, with their sources, as they were returned: a 500's cause,
a cached value's failure, a client's call. A key that `client::key` adds is not in them, because each scheme keeps
its own secret out, unless a middleware after `key` wraps the error in a type of its own. Any other secret written in
a log is the writer's to take out: a password in a DSN, a token in another API's text, a key in the app's own URL.

`quoll::log::Scrubbed` is that writer. The app gives it to its subscriber, as in the example above:

```rust
tracing_subscriber::fmt()
    .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
    .init();
```

- The fmt layer writes each event in one write, and `Scrubbed` scrubs it whole: the event's fields, its message and
  the fields of its spans. That holds in every format: full, compact, pretty and JSON, with ANSI colours or not.
- The writer replaces the bytes of each secret with `REDACTED` where they are, and writes every other byte as it is.
  A mask never covers a quote, a backtick, a backslash or a control byte, ESC and the line's end included, except
  inside a value it masks whole: the escapes of a quoted value, a container. So a JSON line still parses, and an ANSI
  line keeps its codes.
  Bytes that are not UTF-8 pass through.
- The userinfo of each URL, of any scheme, is masked, and its host stays:
  `postgres://app:hunter2@db:5432/notes` shows as `postgres://REDACTED:REDACTED@db:5432/notes`.
- The value of a sensitive name is masked wherever it is written: in a URL's query or fragment, a hash route
  included (`#/callback?access_token=REDACTED&state=s1`), in logfmt (`token=REDACTED`), in a JSON member
  (`"password":"REDACTED"`) and in a `Debug` (`password: "REDACTED"`). Every other pair stays:
  `?city=paris&api_key=REDACTED`. The names are compared in any case. They are `access_token`, `api_key`,
  `api-key`, `apikey`, `auth`, `authorization`, `awsaccesskeyid`, `client_secret`, `cookie`, `id_token`, `key`,
  `passwd`, `password`, `proxy-authorization`, `pwd`, `refresh_token`, `secret`, `set-cookie`, `sig`, `signature`,
  `token`, `x-amz-credential`, `x-amz-security-token`, `x-amz-signature`, `x-api-key`, `x-goog-credential` and
  `x-goog-signature`.
- A name is parts of letters, digits, `_` and `-`, joined by `.` or `::` or in `[...]`, with blanks before its `=` or
  `:`. It is sensitive when it is listed, or when its last part is, the indices of an array aside:
  `db.password=REDACTED`, `?user[password][0]=REDACTED`, and `password = "REDACTED"` as TOML writes it. The app's own
  keys may be compound too: `user.pin`, `filter[token]`. A key matches a name written as it is, its joiners included,
  or one that ends with it after a `.`, a `::` or a `[`: `user.pin` masks `user.pin` and `a.user.pin`.
- `key`, `auth` and `sig` also name fields that are no secret, such as `key=user:42`. They are masked only in a query
  or a fragment. A member of a JSON line whose value is not a string, `"token":12345`, is kept.
- After an `authorization` or a `proxy-authorization` name, a scheme of IANA's registry stays with its blanks, such as
  `Basic`, `Bearer`, `Digest` or `Negotiate`, and the credential after it is masked: `authorization: Basic REDACTED`.
  Any other word is masked with the credential: `authorization: permission denied` shows as `authorization: REDACTED`.
  The credential is read as any value is, quoted or around ANSI codes: `authorization: Bearer "REDACTED"`.
  Parameters that are not quoted, as `Digest` writes them, are masked up to the end of their field:
  `authorization: Digest REDACTED`. A cookie that is not quoted is masked whole, and so is a `set-cookie`, its
  attributes with it: `cookie: REDACTED`, `set-cookie: REDACTED`. A `"` in it, or a pair's value in `'` or a
  backtick, masks it up to the end of its field.
- A `Bearer` token shows as `Bearer REDACTED`. `Bearer`, written so, masks the word after it, but a `name=value`:
  `Bearer token expired` shows as `Bearer REDACTED expired`. Written in another case, the token is masked after an
  `authorization` name, as in `"authorization":"bearer …"`. Elsewhere it is masked when it looks like one: it holds a
  digit or one of `-._~+/=`, or is 16 characters long or more. So `bearer token expired`, `realm="api"` and
  `bearer status=500` stay as they are.
- The writer reads the strings of a line first, at each level of escaping, so that a JSON line in a JSON string is
  read as one. A value in quotes is masked whole, up to its own closing quote, its blanks and its escapes with it:
  `password: "correct horse battery staple"` shows as `password: "REDACTED"`, `{"password":"ab\"cd"}` as
  `{"password":"REDACTED"}`, `password='ab\'cd'` as `password='REDACTED'`, and a backtick value as
  ``password=`REDACTED` ``. A quote after a letter, `b"REDACTED"`, after a raw string's `r#`, `r#"REDACTED"#`, or
  after a `&`, `&"REDACTED"`, opens the value as it would alone. A quote that closes the string the name is in opens
  no value:
  `detail="expected password: " user=ana` and `Foo { hint: "password:", user: "ana" }` stay as they are, while
  `he said "hi password="!Secret1"` shows as `he said "hi password="REDACTED"`.
- A value that is a container is masked whole, up to the bracket that closes its first: a list, an object, a tuple,
  `<...>`, or a wrapper such as `Some(...)` or `Secret { ... }`. `password: Secret { inner: "x", n: 1 }` shows as
  `password: REDACTED`. A bracket in a string of the container, in `"`, `'` or a backtick, does not count, and a
  container that never closes is masked up to the end of the string it is in. As a member of a JSON line, it shows
  as a string, so that the line still parses: `{"password":["a","b"]}` shows as `{"password":"REDACTED"}`. Debug's
  `None` stays.
- Any other value is masked at least up to a quote, a backslash, a space, a control byte, or one of
  `' & # ; , < > ) ] } |`, so that the writer never eats the field after it. A credential with no scheme is masked
  whole, `authorization=REDACTED` for a JWT, and so is a cookie, its pairs joined by `;`.
- After a port, an `@` in the path reads as the end of a password: `http://localhost:3000/@ana` shows as
  `http://REDACTED:REDACTED@ana`. An `@` in the query, `?email=ana@x.example`, ends no password.

### What the writer misses

In these cases, part of a secret reaches the log.

- A value that is not quoted shows its part after a byte that ends it: `password=ab,cd` shows as
  `password=REDACTED,cd`.
- A member of a JSON line whose value is a number is kept: `"token":12345`.
- A quoted value ends at its first closing quote, a word after it or not: `password: "a"b c"` shows as
  `password: "REDACTED"b c"`.
- A value written over several lines, as `{:#?}` writes a container, is masked up to the end of its first line: the
  members on the lines after it stay, such as `inner: "x"`.
- `key`, `auth` and `sig` after an `&` that JSON escapes, `\u0026key=abc`, are no pair of a query: they stay.
- A key of the app is matched with its own joiners: `user.pin` masks `a.user.pin`, but not `user::pin` nor
  `user[pin]`.

In these, the writer masks text that is no secret:

- prose with a blank before its `:`: `invalid token : expired` shows as `invalid token : REDACTED`;
- a field whose last part is listed, `?filter[key]=REDACTED`, and a tracing target whose last part is listed, which
  masks the first word of the message: `oauth2::token: REDACTED the token`;
- a word in quotes before a `:`: `expected "token": got nothing` shows as `expected "token": REDACTED nothing`;
- after a name, an apostrophe that opens no value: `password: 'til tomorrow, status=500` shows as
  `password: 'REDACTED`;
- the fields after parameters that are not quoted, in the same string: `authorization: Digest a="b" status=500`
  shows as `authorization: Digest REDACTED`;
- after a name, a quoted text that begins with a blank, when a later quote is followed by a blank:
  `Foo { a: "token: ", b: 1, c: " d" }` shows as `Foo { a: "token: "REDACTED" d" }`;
- the attributes of a `set-cookie`, masked with its cookie;
- the host of a URL whose user is a sensitive name, masked as its value: `https://token:abc@h/p` shows as
  `https://REDACTED:REDACTED`;
- a container that never closes, up to the end of the string it is in: an apostrophe in it, `password: [it's]`,
  opens a string that its `]` is part of.

The app keeps the headers it logs out of these cases when it marks them sensitive with `HeaderValue::set_sensitive`,
so that their `Debug` shows `Sensitive`. quoll's client marks the ones it adds. Outside a JSON line, the writer masks
that word too: `"authorization": REDACTED`.

The app adds its own keys with `Scrubbed::with_keys`, which takes them by value, such as names read from its config.
The writer keeps them once, and `to` makes the writer of each event, which shares them:

```rust
let keys = vec![String::from("session_id")];
let scrubbed = quoll::log::Scrubbed::with_keys(std::io::sink(), keys);

tracing_subscriber::fmt()
    .with_writer(move || scrubbed.to(std::io::stdout()))
    .init();
```

### What stays the app's

As with every framework, what does not go through the writer is the app's to keep clean:

- A secret under a name that is not in the list, and not added with `with_keys`, and the cases of
  [What the writer misses](#what-the-writer-misses).
- What is written elsewhere: `eprintln!`, the app's own response bodies, and another layer, such as an OpenTelemetry
  or a Sentry exporter. Their own pipelines redact, like the OpenTelemetry Collector's `redaction` processor. The span
  of `client::trace` records a failure's messages in `error.message` and `error.cause_chain` as they came, and an
  exporter sends them past the writer.
- A panic, which the default hook writes to stderr. quoll installs no hook. A hook of the app's own sends panics
  through `tracing`, and so through the writer:

  ```rust
  std::panic::set_hook(Box::new(|panic| {
      tracing::error!(panic = %panic, "a thread panicked");
  }));
  ```

  The `tracing-panic` crate gives such a hook, with the backtrace.

## Errors

A handler returns a `quoll::Error`. The server answers it with its status and an RFC 9457 problem, like
`Error::not_found("no such note")` above. `Error::internal(cause)` logs its cause and answers a bare 500.
[Errors](errors.md) says what each error answers.

An error carries headers, which the server sends with its status. `.retry_after(Duration::from_secs(30))` on a 429
answers `Retry-After: 30`, and `.with_header(name, value)` adds any other, like a `WWW-Authenticate` on a 401.
[Headers](errors.md#headers) says which headers are refused.

A problem can carry its own `type` and extension members, so that a client tells two errors of one status apart:
[A problem's type and members](errors.md#a-problems-type-and-members).

### A panic

When the app's code panics, the server goes on:

- A panic of a handler or of an `authenticate` is answered 500. A cached route whose handler panics serves its stale
  answer when it has one: [Cached answers](#cached-answers).
- A panic of a stream, once its 200 is sent, ends the stream as an item that fails does:
  [Streams](contract.md#streams) says how each kind ends.
- The answer never holds the panic's message. The panic hook writes it, as
  [What stays the app's](#what-stays-the-apps) says, and quoll logs at `ERROR` that the code of the route panicked.
- A `Drop` of the app's must not panic: quoll does not catch it as it drops a stream or a handler. The connection is
  closed, and an agent over MCP gets no answer. One that panics while another panic unwinds ends the process: take a
  lock there without `expect`, as that panic may have poisoned it.
- A layer that the app puts around the router sees the 500, not the panic. A layer that reports panics no longer gets
  those of a route: report them from the panic hook. A test that calls the router gets the 500 too.
- A panic of such a layer is not caught: an agent over MCP gets no answer. Nor is any panic when the app is built
  with `panic = "abort"`, which ends the process.
