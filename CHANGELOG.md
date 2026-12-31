# Changelog

The notable changes of each version of quoll. The format follows [Keep a Changelog](https://keepachangelog.com/).

quoll follows [semantic versioning](https://semver.org/). While its major version is 0:

- a minor version, 0.9.0 to 0.10.0, may break the API;
- a patch version, 0.9.0 to 0.9.1, never does;
- `rust-version`, the oldest Rust that builds quoll, is raised only in a minor version.

quoll is used from git, at a version's tag:

```toml
[dependencies]
quoll = { git = "https://github.com/4thlabs/quoll", tag = "v0.20.0" }
```

## [Unreleased]

### Fixed

- A tool call in a handler behind `server::timeout`, whose route's body is always ready, gives its output at the
  deadline: the layer no longer drops the handler first ([#219](https://github.com/4thlabs/quoll/issues/219)).

## [0.20.0] - 2026-12-31

### Added

- **A server in process**: `server::Builder::in_process` and `in_process_on` serve a router that `Api::client(&server)`
  calls with no port, behind the feature `in-process` ([#225](https://github.com/4thlabs/quoll/issues/225)).
- **The nsh example**, `examples/nsh`: an app in Rust, native and web from one source, and one binary, `list serve` or
  `list window` on a server in process, with its guide [An app in nsh](docs/guides/nsh.md) ([#223](https://github.com/4thlabs/quoll/issues/223)).

### Changed

- **Breaking: `Api::client` and `client::Builder::build`** take an `impl client::Served`, not `&str`: write `&*url` for a
  type that derefs to `str` or a generic `&U`, and a closure for a `fn(&str)` ([#225](https://github.com/4thlabs/quoll/issues/225)).

## [0.19.0] - 2026-12-28

### Added

- **The client in a browser**: it builds and runs on `wasm32-unknown-unknown`, for a page written in Rust, with the same
  API and `Send` futures ([#154](https://github.com/4thlabs/quoll/issues/154)).

### Fixed

- **A deadline of `Duration::MAX` on a stream route** no longer panics, in `client::timeout` or a call's `.timeout`
  ([#154](https://github.com/4thlabs/quoll/issues/154)).

## [0.18.0] - 2026-12-17

### Added

- **Headers from the caller's request**: `Tools::from_request(names)` gives the routes headers of the MCP request or
  of the one `for_request` gives, which are no arguments of the tools ([#216](https://github.com/4thlabs/quoll/issues/216)).

## [0.17.0] - 2026-12-10

### Added

- **MCP over stdio**: `Tools::stdio()`, with the feature `mcp`, for an agent that runs the app's command line as a child
  process ([#203](https://github.com/4thlabs/quoll/issues/203), [#210](https://github.com/4thlabs/quoll/issues/210)).

### Changed

- **Breaking: a tool call is given its `Caller`**: `Tools::with_caller::<App, Bearer>(user)` needs no request and no
  credential, and `Tools::for_request(&parts)` takes the head of one ([#205](https://github.com/4thlabs/quoll/issues/205)).

  | v0.16.0 | After |
  |---|---|
  | `tools.call(name, args, &parts)`, in an axum handler | `tools.for_request(&parts).call(name, args)` |
  | `tools.call(name, args, &head_of_an_empty_request)` | `tools.call(name, args)` |
  | a head made to hold a token | `tools.with_caller::<App, Bearer>(user).call(name, args)` |
  | `tools.mcp(path)` | unchanged |

  On the old calls, rustc advises to `remove the extra argument`. That is right for a public route alone: a protected
  one then answers 401.

### Fixed

- **A route that panics answers a 500**, and a stream that panics ends as for an item that fails, over HTTP and MCP
  ([#209](https://github.com/4thlabs/quoll/issues/209)).

## [0.16.0] - 2026-12-05

### Added

- **Routes as tools for agents**: `quoll::tools::Tools` gives an LLM API's tool list and calls, and with the feature
  `mcp`, `.mcp("/mcp")` serves them as MCP, with OAuth sign-in ([#160](https://github.com/4thlabs/quoll/issues/160)).

### Changed

- **Breaking: a quoll-cache follower is told what a read gets**: `Changes::next()` gives `Ok` with the value served,
  even while its key fails, and `Err` only once no value is served ([#196](https://github.com/4thlabs/quoll/issues/196)).

### Fixed

- **A query struct with a `#[serde(flatten)]` map is one form parameter in the OpenAPI document**, where its other
  keys were lost ([#160](https://github.com/4thlabs/quoll/issues/160)).
- **A chunked body under two `server::body_limit` layers stops at the smaller**, as a declared `Content-Length`
  already did, where the inner one replaced the outer ([#160](https://github.com/4thlabs/quoll/issues/160)).

## [0.15.0] - 2026-12-04

### Changed

- **Breaking: `server::cors(["https://*.example.com"])` allows the subdomains of `example.com`**, at any depth, where it matched
  nothing; `https://*.com`, `https://app-*.example.com` and the other dead forms fail at start-up ([#188](https://github.com/4thlabs/quoll/issues/188)).
- **Breaking: a `warm()` key of quoll-cache whose load fails with no value kept is tried again at its wait**, with no reader; an
  `Expiry` whose policy for `None` is not warm opts out ([#189](https://github.com/4thlabs/quoll/issues/189)).

## [0.14.0] - 2026-12-04

### Added

- **Many calls at once, in the client guide**: a `buffer_unordered` fan-out of calls that borrow their arguments,
  `Send`, with the calls collected first ([#150](https://github.com/4thlabs/quoll/issues/150)).
- **`#[cache(fresh = 30s, stale = 5min, capacity = 1000)]` on a `GET` route**: its answers kept on the server, keyed by
  credential and arguments, forgotten by the group's writes; `BasicCredential: Hash` ([#155](https://github.com/4thlabs/quoll/issues/155)).
- **`quoll-cache` reads with their own load**: `cache.get_with(key, load)` runs `load` for the load the read asks,
  and drops it unpolled otherwise; the caller logs its failure ([#155](https://github.com/4thlabs/quoll/issues/155)).

### Changed

- **Breaking: a followed `quoll-cache` key loads and stays whatever its state**: never loaded, failed, invalidated or
  past the bound; `Expiry::policy` takes `Option<&V>` ([#180](https://github.com/4thlabs/quoll/issues/180)).
- **A failing `quoll-cache` key is retried within 10 minutes**: its wait doubles up to `fresh` or 10 minutes, whichever
  is shorter, and an invalidation keeps it ([#180](https://github.com/4thlabs/quoll/issues/180)).
- **`quoll-cache` hits under threads**: the keys are split into shards, one per 64 keys of capacity and 16 at most; a
  new key evicts the least recently read of its shard, row 19 ([#165](https://github.com/4thlabs/quoll/issues/165)).
- **`client::request_id()`**: its id is made as the server's, which cannot fail, and `uuid` leaves quoll's
  dependencies ([#173](https://github.com/4thlabs/quoll/issues/173)).
- **The 400 of a path value not of its type**: its detail is quoll's, as a header's is, and names the parameter and
  what it expects ([#173](https://github.com/4thlabs/quoll/issues/173)).

### Fixed

- **`Scrubbed` masks a single-quoted value in a JSON line**: `{"message":"login with password='REDACTED'"}`
  ([#162](https://github.com/4thlabs/quoll/issues/162)).
- **`Scrubbed` reads a name with blanks before its `=` or `:`**: `password = "REDACTED"`, `"token" : "REDACTED"`
  ([#162](https://github.com/4thlabs/quoll/issues/162)).
- **`Scrubbed` masks a quoted value whole, at any depth of escaping**: `password: "REDACTED"`,
  `{"password":"REDACTED"}`, a JSON line in a JSON string ([#162](https://github.com/4thlabs/quoll/issues/162)).
- **`Scrubbed` reads compound names**: `db.password`, `?user[password]=`, `http::header::authorization`, and
  `with_keys` takes `user.pin` ([#162](https://github.com/4thlabs/quoll/issues/162)).
- **`Scrubbed` masks credential headers**: `authorization: Basic REDACTED`, `authorization: REDACTED` for an unknown
  scheme, `x-api-key`, `cookie`, and `set-cookie: REDACTED` whole ([#162](https://github.com/4thlabs/quoll/issues/162)).
- **`Scrubbed` masks a sensitive list, object or wrapper whole**: `password: REDACTED` for `Some(..)`, `[..]` or
  `Secret { .. }`, `"REDACTED"` in a JSON line, and backtick values ([#162](https://github.com/4thlabs/quoll/issues/162)).

## [0.13.0] - 2026-12-03

### Added

- **`quoll-cache`**: values loaded once for every reader, fresh then stale, warm, refreshed by event, with `Tags`;
  `Cache::builder()`, and `?` into a `quoll::Error`, now `Clone` ([#156](https://github.com/4thlabs/quoll/issues/156)).
- **`quoll::log::Scrubbed`**: masks URL userinfo, sensitive values and `Bearer` tokens as `REDACTED` in every log line,
  in place; add `.with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))` ([#156](https://github.com/4thlabs/quoll/issues/156)).
- **Known limits of `Scrubbed`**: single quotes in JSON, escapes in a JSON value, spaces in a quoted value, spaced
  names, `with_keys` names beyond `[A-Za-z0-9_-]`, Basic, API-key and cookie headers ([#162](https://github.com/4thlabs/quoll/issues/162)).

### Changed

- **Breaking: errors are kept as given**: v0.12.0 stripped the URLs of reqwest's errors; now `client::key` takes its
  query key back out on the way up, and the logs are scrubbed by the app's writer ([#156](https://github.com/4thlabs/quoll/issues/156)).
- **The `Display` of an internal error shows its status**: `internal error (500)`, or `internal error (502)` for a
  cached value's load ([#156](https://github.com/4thlabs/quoll/issues/156)).
- **`quoll-cache` never panics on what a caller does**: `max_capacity(0)` keeps nothing, a zero `fresh` is not warm,
  a warm reload waits 100 ms at least, `get` with no runtime is an `Error` ([#161](https://github.com/4thlabs/quoll/issues/161)).
- **A followed value is warm, and `Changes` tells failures**: `Changes::next()` gives `Option<Result<V, Error>>`, the
  state first, then each change, the first failure of a row and the recovery ([#163](https://github.com/4thlabs/quoll/issues/163)).
- **`quoll-cache` follows one model**, in `docs/cache.md`: a value usable for no time is kept expired, the bound holds
  as each load ends, a warm `retry(ZERO)` waits 100 ms, and no `Drop` is caught ([#167](https://github.com/4thlabs/quoll/issues/167)).

## [0.12.0] - 2026-11-26

### Changed

- **Schemes by side**: `Scheme` keeps `NAME`, `ServerScheme` reads and `ClientScheme` writes; `client::key::<S>` sends
  any scheme, and `quoll::auth` reads `Authorization` ([#151](https://github.com/4thlabs/quoll/issues/151)).

Migration: keep `NAME` in `impl Scheme` and move `Credential`, `CHALLENGE`, `read` and `openapi` to
`impl ServerScheme`. An api or a `quoll::group!` with both sides also needs `impl ClientScheme`, which replaces the
`on_request` that sent the credential, or `#[client(none)]`. A declared scheme has only the sides of its api: a
`quoll::group!` with both sides that takes one of a `#[server(none)]` api writes `#[server(none)]`, one of a
`#[client(none)]` api writes `#[client(none)]`, and `client::key` takes no scheme of a `#[client(none)]` api.

## [0.11.0] - 2026-11-26

### Added

- **`cargo quoll dev`**: `env` and `args` for a server, and `env` for `web.dev`, in the workspace's config
  ([#138](https://github.com/4thlabs/quoll/issues/138)).
- **Error headers**: `Error::with_header` and `Error::retry_after`, sent with the error and read back by the client;
  `server::cors` exposes `Retry-After` and `Allow` ([#139](https://github.com/4thlabs/quoll/issues/139)).
- **Problem type and members**: `Error::with_type` and `Error::with_member`, the RFC 9457 `type` and extension members
  of a handler's problem ([#140](https://github.com/4thlabs/quoll/issues/140)).

### Changed

- An error's `Debug` names its headers and members, never their values.

### Fixed

- `.page(dir)` redirects only a directory that holds an `index.html`: Vite's `assets/` no longer loops with a
  trailing-slash rule ([#137](https://github.com/4thlabs/quoll/issues/137)).

## [0.10.0] - 2026-11-25

### Added

- **Error kinds**: `error.kind()`, a `quoll::ErrorKind` that tells a status from a refused connection, a timeout, a body
  cut short or an answer that does not read ([#126](https://github.com/4thlabs/quoll/issues/126)). `Error::failed`
  builds one for a fake, and `client::Attempt::kind()` gives it to a rule of `retry`.
- **`client::follow`**: follows a stream route again when it ends or fails, with a backoff, as `Followed` states
  ([#127](https://github.com/4thlabs/quoll/issues/127)).
- **One-sided contracts**: `#[server(none)]` and `#[client(none)]` leave out a side whatever `quoll`'s features
  ([#129](https://github.com/4thlabs/quoll/issues/129)).
- **`TcpTunnel`**: a route `-> quoll::TcpTunnel` opens a raw tunnel on its connection, as Docker's `exec`
  ([#124](https://github.com/4thlabs/quoll/issues/124)).
- **`send_timeout`**: the server cuts a connection whose client stops reading, after 60 s by default
  ([#128](https://github.com/4thlabs/quoll/issues/128)).

### Changed

- `serve`, `serve_on` and `test::spawn` cut a stalled client after 60 s; `.without_send_timeout()` keeps the old
  behaviour. quoll needs tokio 1.50 or later.
- `client::trace` records `error.type` on its span.
- An `event: problem` whose data is not a problem is skipped as a `Decode` item, and the stream goes on.
- `client::retry` tries an idempotent request again after any `Closed` failure.
- rustc's messages name quoll's `Status` type `quoll::Status`.

### Fixed

- A contract built with neither feature no longer leaves the import of an argument's type unused
  ([#129](https://github.com/4thlabs/quoll/issues/129)).

## [0.9.2] - 2026-11-24

### Added

- **Borrowed arguments**: a `&` on an argument's type makes the client borrow it, `create(&note)` rather than
  `create(note.clone())`; the server still receives the owned type
  ([#119](https://github.com/4thlabs/quoll/issues/119)).

## [0.9.1] - 2026-11-24

### Added

- `ByteStream::with_length` sends a stream of a known size with its `Content-Length`
  ([#115](https://github.com/4thlabs/quoll/issues/115)).

### Changed

- The server sets `TCP_NODELAY` on every connection, so that a small write is no longer held back
  ([#114](https://github.com/4thlabs/quoll/issues/114)).

## [0.9.0] - 2026-11-23

The first release. One contract gives an axum server, a reqwest client and an OpenAPI 3.1 document. `cargo quoll`
keeps a frontend in sync with it. It needs Rust 1.91 or later.

### Added

- **The contract**: `quoll::api!`, a route table checked at compile time.
  - Methods, paths and queries, read by name: path and query parameters, query structs, headers and a body in JSON,
    `Form`, `Text` or `Bytes`.
  - Results with their status: a value, `Created`, `Accepted`, no content, and the streams `Events`, `JsonLines` and
    `ByteStream`.
  - Groups, each with its own trait, and large apis split across modules with `quoll::group!`.
  - Authentication schemes: `Bearer`, `Basic`, and keys in a header, a cookie or the query, with alternatives and
    optional credentials.
  - Fixed headers with `#[header]`, and fixed fields of a body with `#[body]`.
  - Errors as RFC 9457 problems, or in the shape of another API's errors with `#[error(E)]`.
  - A mistake is a compile error on the token at fault, with a message that says what to write instead.
- **The server**, behind the feature `server`.
  - One trait per group, served on an `axum::Router` by `server::builder()`, until Ctrl-C or `SIGTERM`.
  - `Authenticate<S>` turns a credential into the caller each handler receives.
  - Layers: `request_id`, `trace`, `cors`, `compression`, `timeout` and `body_limit`, put in the order they work in.
  - `quoll::test` serves a router on a port of its own, for a test. It comes with the feature `server`, and a test
    that calls the router with the real client also needs the feature `client`.
- **The client**, behind the feature `client`.
  - One method per route, built by `client::builder()` on reqwest-middleware.
  - Middleware: credentials, tokens that expire, `retry`, `timeout`, `redirects`, `trace`, `request_id`,
    `user_agent` and `on_request`.
  - A fake of each group, for the tests of code that calls an api.
  - Contracts of APIs that quoll did not write, such as the Docker Engine API, over TCP or a Unix socket.
- **The OpenAPI document**: `Api::openapi()` gives the OpenAPI 3.1 document of a contract, with the schemas of its
  types and its `///` comments.
- **`cargo quoll`**, the crate `quoll-cli`.
  - `cargo quoll gen` writes the document and runs the generator the workspace names: orval, openapi-typescript or
    any other. `gen --check` fails when a committed document is out of date.
  - `cargo quoll build` runs `gen`, then the page's build.
  - `cargo quoll dev` runs the servers, the generator and the page's dev server. When a file changes, it writes the
    document again and restarts the servers it touches.
  - Its config is in the workspace's `Cargo.toml`, under `[workspace.metadata.quoll]`.
- **Serving the page**: `server::builder().page(dir)` serves a built page beside the api, on one origin. A page's
  router gets `index.html` for its paths, and the files Vite names by their hash are cached for a year.

[Unreleased]: https://github.com/4thlabs/quoll/compare/v0.20.0...HEAD
[0.20.0]: https://github.com/4thlabs/quoll/compare/v0.19.0...v0.20.0
[0.19.0]: https://github.com/4thlabs/quoll/compare/v0.18.0...v0.19.0
[0.18.0]: https://github.com/4thlabs/quoll/compare/v0.17.0...v0.18.0
[0.17.0]: https://github.com/4thlabs/quoll/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/4thlabs/quoll/compare/v0.15.0...v0.16.0
[0.15.0]: https://github.com/4thlabs/quoll/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/4thlabs/quoll/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/4thlabs/quoll/compare/v0.12.0...v0.13.0
[0.12.0]: https://github.com/4thlabs/quoll/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/4thlabs/quoll/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/4thlabs/quoll/compare/v0.9.2...v0.10.0
[0.9.2]: https://github.com/4thlabs/quoll/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/4thlabs/quoll/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/4thlabs/quoll/releases/tag/v0.9.0
