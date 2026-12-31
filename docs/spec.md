
# The REST contract

> [!NOTE]
> **Validated** by the maintainer on 2026-12-10.

A modern, type-safe REST toolkit for Rust: from a client for any API to the server behind your frontend. A REST contract written once in Rust, from which a macro generates a server on axum, a client on reqwest and an OpenAPI 3.1 document; the document feeds whatever generator of OpenAPI the frontend chooses, orval, openapi-typescript, hey-api, Kiota..., which `cargo quoll` runs. No UI. It takes the REST spec of the C++ Quoll, now [quoll-http](https://github.com/4thlabs/quoll-http), as its model.

Decided by the maintainer:

- **2026-11-18**:
  - the contract is one function-like macro, `quoll::api! { ... }`;
  - the contract says which authentication a route takes, `#[auth(Bearer)]`, and the server's handler receives the authenticated caller as a typed argument;
  - authentication is generic, through schemes;
  - no generated Rust is written to disk;
  - the client is built on reqwest-middleware.
- **2026-11-19**:
  - the crate is named `quoll`;
  - errors stay one `quoll::Error`, typed errors per route come later;
  - the items of a stream are typed in TypeScript through an extension and a `subscribe` helper;
  - an `i64` is a TypeScript `number`;
  - pagination by header comes later;
  - the error of `authenticate` answers its own status, not always 401;
  - a path parameter of a struct type is refused when it is called, until a `quoll::PathValue` derive refuses it at compile time;
  - a header read twice, an argument in two places, a query struct that is not a struct and a header that quoll or HTTP writes do not compile;
  - `Bytes` carries its content type;
  - a failure after the 200 ends an `Events` stream with an `event: problem`, and the client reads every event that has data, whatever its name;
  - a scheme gives its name and its challenge as `Scheme::NAME` and `Scheme::CHALLENGE`, its credential is `Send`, and `openapi` comes with the OpenAPI document;
  - `Basic` reads a `BasicCredential` and challenges with the realm `api`;
  - a declared scheme is written with its visibility, `pub scheme Key`;
  - in `Bearer | Key` the first credential the request carries decides;
  - a route needs all its scopes, and `optional` with `scopes` does not compile;
  - `key::<K>` sends any declared scheme's credential, `openid`'s included, and the client's middleware tell a route's schemes by their type;
  - a cookie scheme refuses a request from another origin, as Go's `CrossOriginProtection` does, the server's own origin alone trusted for now;
  - an alternative takes up to four schemes;
  - `client::redirects(n)` follows redirects one hop at a time through the middleware after it, on a reqwest client that follows none, and comes before every middleware that adds a credential; the helpers send a credential, and `on_request` runs, on the requests of a contract to the api's own origin only;
  - `bearer_from` takes a `client::TokenSource`, whose `token` it asks before each call and whose `refresh` once after a 401, the 401 answering when the token is the same or the body cannot be sent twice;
  - `user_agent` and `request_id` set their header when the request has none, one id across the attempts of a call;
  - `timeout` is a deadline per attempt and per hop, for the head of the answer alone on a stream, which `retry` tries again;
  - `Api::openapi()` returns a `quoll::openapi::Document` and is written whatever the features, so that every type of a contract implements `JsonSchema`, unless the api says `#[openapi(none)]`;
  - `Scheme::openapi` returns a `quoll::openapi::SecurityScheme` and has no default;
  - the document's `info` is the contract crate's name and version, a query struct is unfolded into its keys, `Bytes` are `application/octet-stream` as a body and `*/*` as a result, each route lists the errors quoll answers and a `default`, two types of one name take schemars' suffix, a type read and written otherwise has two schemas, operation ids are unique, two schemes of one `NAME` in an api do not compile, and the notes document is a snapshot of its tests;
  - the server's helpers return quoll's layer types, under `server::layer`, which the example adds from the innermost to the outermost;
  - `request_id()` keeps a caller's id of 1 to 128 bytes of printable ASCII with no space, or makes a UUID v4, which a handler reads with `RequestId::current()`, a task-local;
  - the span of `trace()` has the method, the path without the query, the operation and the request id, and each answer is logged once, at `ERROR` for a 5xx the crate has not logged with its cause;
  - `body_limit` replaces axum's default limit;
  - `cors(origins)?` refuses what is not an origin with an `InvalidOrigin`, takes `https://*.example.com` for the subdomains of a domain, allows the methods a contract serves and any header, exposes `Location`, `WWW-Authenticate` and `X-Request-Id`, and allows no credentials, the CSRF check of a cookie scheme still trusting the server's own origin alone.
- **2026-11-20**:
  - a client error's sources show its URL by origin and path, never its credentials nor its query;
  - the helpers move to the top of the crate, `quoll::client` and `quoll::server`, and the router of a test to `quoll::test`, with no re-export left in the module of the contract;
  - `client::builder()` takes quoll's helpers and any `reqwest_middleware::Middleware` with `with`; it puts quoll's own in the order they work in, `trace`, `user_agent`, `request_id`, `retry`, `timeout`, `redirects`, then the credentials and `on_request`, whatever the order they are given in, each other where it is given, and tells a helper by its type; it configures reqwest's client with `http(..)`, follows no redirect in reqwest's client when `redirects` is given, and adds `redirects(10)` when it is given a credential, `on_request` included, and no `redirects`; it builds a contract's client with `build::<Api>(url)`, through the trait `client::Contract` the macro implements on `Api`, or a `ClientWithMiddleware` with `build_http()`;
  - `server::builder()` takes quoll's layers and any tower layer with `with`, the first given the outermost; it puts quoll's own in the order `request_id`, `trace`, `cors`, `compression`, `timeout`, `body_limit`, each other where it is given; it serves a router with `serve(address, router)`, an address a `&str`, a `String` or a `SocketAddr`, or `serve_on(listener, router)` until Ctrl-C or `SIGTERM`, or the signal given to `shutdown(..)`, waits 5 s for the requests it serves, `grace(..)`, or until a second signal, and logs at `WARN` the connections it leaves open; it gives the router with its layers with `into_router(router)`;
  - `Api::client`, `Api::client_with` and `Api::router` stay;
  - `build::<T>` on a type that is not a contract's api does not compile;
  - a contract splits into `quoll::group!` blocks, one group per block, which an api lists by their paths, the usual form, `{ auth::Auth, notes::Notes }`, a group named alone needing its module imported by glob, `use notes::*;`, and rustc's error on the name otherwise;
  - the api reads them through a hidden descriptor, by type, and checks them against each other at compile time, inline groups going through the same generator;
  - schemes are declared in the api alone, a `group!` naming one by its path or an import, the rule that names a declared scheme alone holding in the api's block only;
  - a group may be listed by two apis, each serving it under its prefix;
  - `#[openapi(none)]` goes on a `group!` too;
  - two schemes of different types of one `NAME` from two blocks, which the macro cannot compare, make `Api::openapi()` panic with a message saying so, which the snapshot test of the document catches;
  - the example's store is in memory, without SQLite;
  - for the example of the Docker Engine API: the client reads a `JsonLines` sent as `application/json` too, which it asks for last, `application/json;q=0.5`, the server still sending `application/jsonl`;
  - for the same example, a result `quoll::ByteStream`, bytes of a content type sent as they come, one type on both sides, of chunks that are `Vec<u8>`, `bytes` being no dependency of the API, described as `Bytes` are in the document, `*/*`, a stream for every rule streams follow;
  - the TypeScript chain is driven by a Rust core, `cargo quoll gen`, `dev` and `build`, configured in the workspace's metadata, which runs the commands it names; no plugin for now; `subscribe` comes later.
- **2026-11-21**:
  - with `cargo quoll dev`, its `--json` events are `document`, `error`, `server` and `web`, as [The dev loop](#the-dev-loop) lists them;
  - a server of `cargo quoll dev` runs a copy of its executable, the binary `cargo run` would, and is ready when its url accepts a connection;
  - every child of `cargo quoll dev` runs in a process group or a job, stopped with what it started;
  - an `Events` answer opens with a comment, `: `, and ends cleanly when the server of `server::builder()` is told to stop;
  - what a `JsonLines` or a `ByteStream` says of a stop is open, [#70](https://github.com/4thlabs/quoll/issues/70);
  - each example is its own workspace, with the config of `cargo quoll` in its own `Cargo.toml`, the repository's root workspace holding the library's crates alone;
  - `quoll::Response<T>` is the answer of HTTP on both sides, its status, its version, its headers and its body, with nothing declared per route in the contract; the response headers are not in the OpenAPI document;
  - every handler returns `quoll::Result<Response<T>>`, as tonic's do, `Ok(Response::new(note))`, with its headers, `.header(ETAG, tag)`; `Created<T>` and `Accepted<T>` are only written in the contract, to say 201 or 202, a handler of either returning a `Response<T>`, and `Location` is a header as any other, `Created::at` gone;
  - the status of a response is the contract's unless the handler gives another, a success or a redirection, with `.with_status(Status::CREATED)`, `quoll::Status` holding a `2xx` or a `3xx` alone, so that an error's status is refused at compile time and goes through `Err(quoll::Error)`; the document describes the contract's status alone;
  - every route's method on the client returns a `quoll::Call<T>`, the call described and not sent yet, an `IntoFuture`: `.await` gives `quoll::Result<T>`, `.response()` the whole answer, `quoll::Result<Response<quoll::Result<T>>>`, its body the route's value on a success and the error of the answer otherwise, a 304 among them, with its status and its headers and no body; its `Err` is only no usable answer; `.timeout(duration)` gives the call a deadline of its own, in place of the client's `client::timeout`, with its meaning; any future of a `quoll::Result<T>` is a `Call<T>` too, whose `.timeout` does nothing and whose `.response()` gives a 200 with no headers, or the status of its error, so that a fake returns an `async move` block;
  - `client::retry(times)` keeps its rule, and `.when(|attempt: &Attempt| -> Retry)` is one decision for every other case, a `429` and its `Retry-After`, a `POST` with an `Idempotency-Key`, a `500`: `Retry::No`, `Retry::Backoff` or `Retry::After(duration)`; the `Attempt` gives the contract's `Route`, the request, the answer's status and headers or the error, and its number, `transient()` the rule of `retry(times)` alone and `retry_after()` the answer's `Retry-After`, in seconds or as an HTTP date, capped by `.max_wait(..)`; the middleware is quoll's own on backon's backoff, which no public signature shows, and reqwest-retry leaves the dependencies;
  - the shape of the errors another API answers is said once, `#[error(E)]` on the api, and the errors of its calls carry its type: they return `quoll::Result<T, E>`, an alias of `Result<T, quoll::Error<E>>`, `quoll::Error<Problem>` being `quoll::Error`, the default; `error.detail()` gives the `E`, `error.response()` the answer with it; a body that is not an `E` is an answer with no detail, which keeps its status and its raw body; a fake builds one with `quoll::Error::answered(status, e)`;
  - a literal query key may hold `[` and `]`, so that `"/customers/{id}?expand[]={expand}"` and `"/articles?filter[name]={name}&page[size]={size}"`, the keys of Stripe, JSON:API and Rails, are written in the route's string; nothing else changes, the server reading the query through serde; the nested form, `metadata[k]=v` from a map, is no syntax of the contract: its recipe comes with the guide of [#84](https://github.com/4thlabs/quoll/issues/84).
- **2026-11-22**:
  - the body of `.response()` is `quoll::Result<T, E>`: `Ok(T)` on a success, `Err(quoll::Error<E>)` on any other status, with `detail()` when its body is an `E`; a 304 is an `Err` with its status and no `detail()`, its headers those of the `.response()`;
  - `#[error(E)]` is inherited api → group → route, as `#[auth]` is, the nearest to the call winning;
  - `E: Display` gives the message: `another api answered 401: Bad credentials`; rejected, an attribute naming a field;
  - the fixed headers of an api are in its contract, `#[header("name" = value)]` on the api, a group or a route, inherited downward as `#[auth]` is, the nearest to the call winning: the caller's `header("X")` argument, the route, the group, the api, then quoll's own `Accept`; `#[header("X" = none)]` leaves one inherited header and `#[header(none)]` all of them, never what quoll writes for the route; a `none` on a header its parent does not fix does not compile; a `Content-Type` keeps the media type of the body, adding a parameter; the server does not check them, and the document describes each as a header parameter with `const`, not required; `on_request` stays for what belongs to a deployment;
  - taken with it as implementation, written in [Fixed headers](#fixed-headers): a group of another block takes its api's fixed headers, which are values read at run time, as the prefix is, the api checking at compile time what its groups leave and the `Content-Type` they take; a value is a string or the name of a `&str` constant, checked at compile time; a fixed `Content-Type` is left out of a request with no body, a route's own on one refused, refused on a `Bytes` body, which carries its own, and with a charset other than UTF-8, which quoll writes its bodies in; a fixed header is refused where an argument's would be, but `Content-Type`, and with it the credential of a scheme the route takes; `Accept`, `Content-Type` and `Authorization`, which OpenAPI describes otherwise, and a header an argument reads, are not described as fixed.
  - a list is written as the one value of a query key by `#[join(sep)]` on its argument, in the route's line, its type staying the natural one, `#[join(",")] labels: Vec<String>`: `#[join(",")]` is `labels=bug,docs`, `style: form, explode: false`, `#[join(" ")]` `labels=bug%20docs`, `spaceDelimited`, `#[join("|")]` `labels=bug|docs`, `pipeDelimited`, and the server reads the list back; another separator, or an argument that is not a list, does not compile, spanned on the attribute; rejected, `#[query(labels(join = ","))]` on the route, which repeats the argument's name, and a `quoll::Comma<T>` type;
  - a field of a query struct is written in plain serde, the norm: `#[serde(with = "quoll::join::Comma::<u32>")]`, or `quoll::join::Comma` alone; `quoll::join::Comma<T>`, `Space<T>` and `Pipe<T>` are public types, whose `serialize` and `deserialize` serde calls and whose schema schemars reads, carrying the mark the document turns into the parameter's style; their `T` defaults to `quoll::join::Any`, which serde infers from the field either way, and with which the schema of the items says nothing, schemars taking the type written in the string as it is; this replaces `#[quoll::query]`, decided earlier the same day and merged in #92, which is removed; a shorter form for a field comes later, once schemars or a macro of quoll's sees the field;
  - taken with them as implementation, written in [Parameters, by name](#parameters-by-name): the client writes an argument's values escaped, as a path parameter's are, with the separator between them as is, a space as `%20`, and a query struct's field as serde_html_form writes its text, the separator escaped, `labels=bug%2Cdocs`; the server decodes a value before it splits it, so that it reads both, and the `%2C` of a browser's `URLSearchParams`, through which orval's clients write it; so a value cannot hold the separator, which the client refuses, as it refuses a list of one empty value, which reads as an empty list; an empty list leaves the key out; the values are read from text, as a path parameter is; a joined field is its joined text, or `null` when empty, in JSON too, and its schema says so, a string or `null`, with a mark holding the list's own schema, which the document puts in the query parameter it unfolds and removes elsewhere;
  - after #91, the rule on a `none` of a group of another block relaxed: a `#[header("X" = none)]` in a `quoll::group!` leaves `X` where the api that lists the group fixes it and does nothing elsewhere, so that any api may list the group; in the api's own block, where the parent is known, a `none` on a header the parent does not fix stays a compile error, which catches a typo; the four defaults of #91 confirmed.
- **2026-11-23**:
  - a list is joined only on a route's argument, by `#[join(sep)]`, whose type the macro sees and of which nothing reaches the JSON of a body or a result; this replaces the joined field of a query struct decided on 2026-11-22: `#[quoll::query]`, merged in #92, and the serde form that took its place, `quoll::join::Comma<T>`, `Space<T>` and `Pipe<T>`, merged in #94, are both removed, with the mark their schema carried into the document; a `Vec` field of a query struct repeats its key, as before #92; a joined field of a query struct is reopened in #93;
  - taken with the brackets of a query key as implementation, written in [Methods and paths](#methods-and-paths): a key is a name of the characters of a literal segment, then brackets that hold the same or nothing, never `.` or `..`, `expand[]`, `filter[name]`, `a[b][c]`, and a bracket left open, a bracket first or text after one does not compile; the client escapes them, `expand%5B%5D=a`, as serde_html_form and a browser's `URLSearchParams` write a key, and the server reads them escaped or as they are, which curl sends; a query scheme's key keeps its rule, letters, digits and `-._~`.
  - a 204 is a success, never an error, and one rule says where: a 204 or a 205 is allowed or refused at compile time by the type of the handler's value alone, whatever the route's result wraps it in; allowed when the value may be empty, `()`, `Option<T>`, `Text`, `Bytes`, `Events<T>`, `JsonLines<T>` and `ByteStream`, and in a `Created<T>` or an `Accepted<T>`, whose `T` is a JSON value, `()` and `Option<T>`, so that an `Accepted<()>` and a `Created<Option<Note>>` may answer 204, a `Created<Text>`, `Bytes` or stream not compiling, its message on the type, which quoll's client reads as `()`, `None`, an empty text or bytes, a stream that ends at once; refused when it must carry a value, a `Note` of `-> Note`, `-> Created<Note>` or `-> Accepted<Note>`, its message naming the handler's `T`; the OpenAPI document lists a 204 by the same type, in a `Created` or an `Accepted` too, from one list of the types that may be empty; the notes page's mutator gives `null` on a 204 or a 205; the other successes stay allowed everywhere; an api that answers 204 on a route of a value gives the read error of today, the `.response()` keeping its status and its headers, its body that error. This takes the place of the rules decided earlier the same day, `()` and `Option<T>` alone, then a refusal of a `Created<T>` or an `Accepted<T>` of an empty `T`, which broke `Accepted<()>`.
  - taken with it as implementation: `Status::NO_CONTENT` and `Status::RESET_CONTENT` are a `quoll::NoContent`, which `NoContent::try_from(status)` gives from a 204 or a 205 another API answered, and which `Status::try_from` refuses; `with_status` takes a `quoll::IntoStatus`, a `Status` or a `NoContent`, whose body `quoll::Allows<T>` the response's value, the one list of the types that may be empty, which the document reads through a bound on it, so that another argument, an `http::StatusCode`, has a message of its own; a route with no result that answers 201 or 204 gives each in its branch; the value of a `Response` given a 204 is not sent, as a 304's; the client drops the body a 205 carries, its bytes of `application/octet-stream`, and reads a 204 as `null` for an `Option<T>` or `()` alone, told by its type.
  - the fixed fields of a body are in the contract, `#[body("name" = value)]` on a route, as `#[header]` is for headers, which replaces the decision of 2026-11-21 in [#83](https://github.com/4thlabs/quoll/issues/83), a second api `#[openapi(none)]` for the second answer of a method and a path: the client wraps the body in a `Serialize` adapter that adds the fields to the top-level struct or map of `T` as it serializes, the route's codec writing the whole, JSON, `Form<T>` and any serde format quoll may take later, with no intermediate value, a fixed field replacing a field of `T` of its name; the server reads the same bytes twice, into a struct of the fixed fields alone, which picks the route, then into the handler's `T`, which ignores them; two routes of one method and path are allowed when their `#[body]` tell them apart, by a field in common with different values, and do not compile otherwise; a value is a bool, a number or a string; a body serializes as a struct or a map, `Text` and `Bytes` not compiling and another `T` refused when it is sent; the format is self-describing, and a `T` with `#[serde(deny_unknown_fields)]` refuses the field when it is read, with a clear message; a single route's fixed field is a `const` property of its body schema, two routes of one method and path described later as one operation with a `oneOf` and a `discriminator`, compiling until then in an api `#[openapi(none)]` alone; the guide's Anthropic example is one api with `create` and `stream`.
  - taken with it as implementation, written in [Fixed fields of the body](#fixed-fields-of-the-body): two values tell routes apart when they are of one kind, numbers compared as numbers, as a form writes `true` and `"true"` alike; a field is fixed once by a route, a negative number written `-1`, and `#[body]` goes on a route with a body alone; the fields come first in the body, before those of `T`, the length the format is given exact, counted by a first pass over `T` that serializes none of its values, so that MessagePack and CBOR, which write it, read the body back, the `Serialize` of `T` giving the same at each pass, as a derived one does; a key of a map is compared to a field's name as its text, an integer, a bool and a finite float among them, as serde_json writes a key; a route alone on its method and path checks its fields too, after it authenticates, a body without them a 400 that names them, and the document lists them as required; two routes that share them read the body, within its limit, before either authenticates, as it picks the route, so that the 400 of a body that holds the fields of none names no route nor field, and is the same for a body that does not read as them; a content type none of them reads is a 415 that names the media types they read, and one they read with a parameter they refuse, a form's charset, is the first such route's to refuse; a body that does not read as its fields, a mistake of syntax or a field of another type, is a 400 of its own, with the format's message, on a route alone, once authenticated; a field a form gives twice is one the body does not hold, as in JSON; a `T` with `#[serde(deny_unknown_fields)]` gives the 400 of a body that does not read as `T`, serde's message naming the field.
  - the contract, until now the module `quoll::rest`, which the examples brought in with `use quoll::rest`, is at the crate's root, quoll being a REST contract and nothing else: `quoll::api!`, `quoll::group!`, `quoll::Response`, `quoll::Result`, `quoll::Error`, `quoll::Status` and every item the module held, its submodule `quoll::openapi` too; `quoll::client`, `quoll::server` and `quoll::test` stay modules of their own; the module `rest`, which repeated the crate's name, is gone, with no alias, there being no release yet.
  - the server serves the page that `cargo quoll build` bundles, `server::builder().page("web/dist")`, so that a release is the server and its page on one origin: no CORS, and a cookie scheme works as it is ([#102](https://github.com/4thlabs/quoll/issues/102)). The page is a directory read at run time. Nothing is recompiled when it changes, it is deployed on its own, and its size does not weigh on the binary. Embedding its files in the binary comes later, if a real need comes, as another source that `.page(..)` takes. The files are served by tower-http's `ServeDir`, as in axum's own example, with thin layers around it, and no file server of quoll's: a first one, written in this pull request, met the same family of bugs, in its cache, three reviews in a row. `ServeDir` decodes the path and refuses `..`, an absolute path and the reserved names of Windows; it sends a `.br`, `.gz` or `.zst` copy, the content type, `Last-Modified` and its 304, `Range` and `HEAD`, and a directory's `index.html`, with a 307 to the path with its final `/`. Around it: a file whose name has the shape of a hash, listed in Vite's manifest when there is one, by the rule of the digit otherwise, is `Cache-Control: public, max-age=31536000, immutable`, any other `no-cache`, `index.html` among them, checked again by its `Last-Modified`; a path that is no file answers `index.html`, with `Vary: Accept`, to a `GET` or a `HEAD` whose `Accept` holds `text/html`, never under `/.well-known/`, and a problem 404 to any other request; a filter before `ServeDir` refuses a hidden segment, but a first `.well-known`, and a link out of the directory by its real path; every answer of the page carries `X-Content-Type-Options: nosniff` and `Vary: Accept-Encoding`; there is no `ETag`. The notes example serves its page this way. A release is the server's binary and `web/dist`;
  - the router of an api answers a problem 404 for any path under its prefix that no route serves, with or without a page, so that such a path never reaches the page. A path a route serves keeps axum's 405. The 404 is the fallback of a router nested at the prefix, which sits apart from the routes: a wildcard among them would clash with a route's parameter at its place, `/api/{id}`. An api with no prefix has no such 404. Two apis of one prefix cannot be merged with `Router::merge`, which panics on their two 404s. A router nested with `Router::nest` loses the 404 of its prefix;
  - taken with them as implementation, written in [The server](#the-server): the filter finds the file `ServeDir` will open as `ServeDir` does, from the decoded segments, a directory's `index.html` when the path ends with a `/` and the file of the path whatever its final `/` otherwise, then reads the real path of that file and of each compressed copy that `ServeDir` may send, without opening any, a copy out of the directory refusing the request, as `ServeDir` would send it; a file the server cannot read is no file, as for `ServeDir`; `/.well-known/` is told by the decoded segments; `nosniff` and `Vary: Accept-Encoding` are on every answer of the page, its errors too, `Vary` naming each header once; a build that fixes the times of its files, `SOURCE_DATE_EPOCH`, gives `index.html` a new time, a restart of the server changing nothing of its `Last-Modified`; rejected after review, as promises that a filter copying `ServeDir`'s logic kept breaking at its edges: `index.html` always sent whole, its conditional headers not read, and a problem 500 for a file there that cannot be read; it refuses a hidden component of the real path too, a link to `.git` or a short name of Windows; it refuses an empty segment, but at the ends, as `ServeDir` would redirect `//evil.example`, a directory, to `//evil.example/`, another host; it refuses with a problem 500 a file whose time no HTTP date holds, before 1970 or from the year 10000, on which `ServeDir` panics; a path that is not UTF-8 once decoded is a problem 404 of its own; `*/*` alone does not accept `text/html`, nor a `text/html` of weight 0, and there is no rule of the dot, so `/users/jane.doe` is the page; a method other than `GET` and `HEAD` is a problem 405, with `Allow`, and an error `ServeDir` answers with no body, a 412 or a 500, a problem; the hash's shape is a `-`, eight characters of base64url and a `.`, and with no manifest the file is under `assets/` and the eight hold a digit, so that `assets/logo-Darkmode.svg` is not kept a year; the manifest names the `file`, `css` and `assets` of its chunks, a `.map` of a file it names counting too, and is read again when its length, its time, or on Unix its inode or the time its inode changed, change, a manifest that does not read logged at `WARN` with its error; the 404 of `/api/` is a route, as the nested fallback's wildcard needs a segment; the notes server serves its page when `NOTES_PAGE` names it, which `cargo quoll dev` does not set; `serve` and `serve_on` refuse to start when the directory has no `index.html`; `.page(..)` replaces the router's fallback.
- **2026-11-24**:
  - `serve`, `serve_on` and `quoll::test::spawn` set `TCP_NODELAY` on every TCP connection they accept, with no option, as Node does: the server sends each chunk a handler gives as soon as it is given, so its latency matters more than coalescing, and with the client's delayed ACK Nagle's algorithm held each small chunk, the echo of a terminal in a `ByteStream` or an event, for about 40 ms ([#114](https://github.com/4thlabs/quoll/issues/114)). `serve_on` keeps its signature, generic over axum's `Listener`: a connection is told to be TCP by its type, tokio's `TcpStream`, which a `UnixListener`'s is not, nor a stream that wraps one, as TLS does, whose listener sets the option itself; one where the option cannot be set is served all the same, logged at `DEBUG`.
  - a `ByteStream` may say its length, `with_length(n)` on the server, sent as `Content-Length` in place of chunked encoding, so that a download of a file whose size is known shows its size and its progress, and a client tells a cut answer from a whole one ([#115](https://github.com/4thlabs/quoll/issues/115)); `length()` gives the bytes still to come on both sides, on the client from the `Content-Length` of the answer when it has one; a stream that lies is never answered as if it were whole: one that gives more than `n` bytes, ends before, or gives an error is logged and cut before its last bytes, the chunk that brings it to `n` held until the stream ends, and the client reads an error; the rest is as for any `ByteStream`, and the OpenAPI document does not change.
  - a `&` on an argument's type makes the client borrow it, so that a call writes no `.into()` and a body or a list needs no `.clone()` to be sent again ([#119](https://github.com/4thlabs/quoll/issues/119)): the contract's author chooses, argument by argument, the body included; the server and the OpenAPI document receive the owned type, the macro rewriting each `&X` of an argument's type, `&str` to `String`, `&[T]` to `Vec<T>` and any other `&X` to `X`, nested ones included, as `Option<&str>` or `Vec<&str>`, a qualified path, `<&str as Trait>::Assoc`, left as it is written; it reads the `&` alone, and no name but `str`, whatever the path it is written with, `std::primitive::str` among them; an argument with no `&` is taken by value, as before, so that a contract written without one behaves as before, its client, its server and its document the same; a borrowed body is written from the borrow, its JSON or its form by serde, a `Text` or `Bytes` copied into the request, and the fixed fields of `#[body]` added as to an owned one; the client takes each argument as it is written, as before, so that a contract with a client alone compiles and documents as it did, whatever `&` it writes; the server's code refuses, with a message saying what to write, what it cannot receive owned, `&mut X`, `&&X`, `&dyn Trait` and `&impl Trait`, and checks that the `X` of each other `&X` has a size, spanned on the contract's type, rustc naming there a `&Path` or a `&OsStr`, among the errors of the server's code that names it too; a lifetime other than `'static` or `'_` is refused on both sides, as it never compiled; the types stay concrete, with no generic and no trait on an argument, so that inference is as before and a wrong argument is one E0308 on the argument; the returned call keeps the default capture of edition 2024 and may borrow its arguments until it is awaited, so that a fake takes the client's types and reads them in its `async move` with no copy and no `use<..>`, at the price that a call cannot outlive an argument, nor be returned from a function that owns one; the docs and the examples write `&str` for a `String` of the path, the query or a header, and `Option<&str>` for an `Option<String>`, with their calls without `.into()`, their bodies and lists by value as before, the contract guide showing the other forms; additive, in 0.9.2; rejected: `impl quoll::Arg<T>` on every argument, merged in #120 and reverted in #121, which lost the inference of `parse`, `collect` and `Default`, made fakes heavier and gave three errors on the method for a wrong argument, and a rule by type names, where `String` would become `&str` on the client.
  - every error has a kind, `error.kind()`, a `quoll::ErrorKind`, always given: one flat `#[non_exhaustive]` enum whose status is one of the kinds ([#126](https://github.com/4thlabs/quoll/issues/126)); `Status(StatusCode)` is an error of that status, what another API answered, its `detail()` beside when its body is the api's shape, or what a handler builds, 500 for `Error::internal`; `Connect`, no connection opened, nothing sent; `Timeout`, a deadline passed, quoll's bounding the head alone on a stream, where reqwest's passing while the body is read is a `Timeout` too; `Closed`, the request left and no usable head came back, a connection closed or reset, a request dropped by its connection, a peer that answers bytes that are not HTTP, which is retried as transport errors are; `Body`, a body that could not be read to its end, an item of a stream longer than 1 MiB among them; `Decode`, a whole answer of a success status that is not the route's result, or an item of a stream that does not read; `Middleware`, a middleware that failed the call itself, whatever its error holds, a `TokenSource` whose own call failed, a `quoll::Error` of the middleware's own call, an error of the application's that wraps the chain's, its cause among its sources, with no search down them: a reqwest error or an error of reqwest-middleware's that it passes on as it is keeps its kind, whichever client it came from, the rest of the call's chain or a client of the middleware's own, which the kind cannot tell apart, so that a middleware whose own failure must read `Middleware` wraps it in an error type of its own; quoll's deadline on the head of a stream is `Timeout`; `Invalid`, a call that could not be sent as it was written; a failure of reqwest is sorted by reqwest's own predicates alone, and by nothing of the crates under it, in this order: `is_builder` is `Invalid`, `is_connect` `Connect`, `is_timeout` `Timeout`, `is_decode`, `is_redirect`, `is_upgrade` and an error of a `status` `Middleware`, as each is a decision or a read by a middleware or by reqwest itself, a middleware's own read of a body or `json()` among them, which reqwest reports as `is_decode`, `is_body` kept beside it in case a version reports it so, never quoll's read of the call's answer, so that a body quoll reads that fails is `Body`, where quoll reads it, and a reqwest decode error a middleware passes on is `Middleware`, while `is_connect`, `is_timeout` and `is_builder`, checked first, make a middleware's own read that times out a `Timeout`, which `retry` tries again, and any other, `is_request` among them, `Closed`, a peer that answers bytes that are not HTTP included, which costs the attempts of `retry`, the maintainer accepting it; quoll reads the status of an answer itself, so that a reqwest error of a status, which a middleware made with `error_for_status`, is that middleware's decision, `Middleware` with no status, which `retry` does not try again, a middleware that turns answers into errors going before `retry` for `retry` to see their status; it is called `kind()` as `std::io::Error::kind()` is, not `cause()`, which would shadow `std::error::Error::cause`, and is flat rather than two levels, as ureq went from two branches in 2.x to a flat enum in 3.x; the kind holds the code alone, so that it is `Copy`, `Eq` and `Hash`, matched by a constant, `ErrorKind::Status(StatusCode::NOT_FOUND)`, or by a guard; `status()` stays as its shortcut, `Some(s)` exactly when the kind is `Status(s)`, so that code written before behaves the same; `as_str()` and `Display` give the code of a status, `404`, and the name of any other kind in lowercase, `timeout`, borrowed from the kind, as OpenTelemetry's `error.type` writes it, which `client::trace` records for a failure and for an answer of a 4xx or 5xx status; `answered()` says whether the other API answered, for `Status`, `Body` and `Decode`; a stream goes on after an error of `Decode` and ends after any other, an `event: problem` whose data is not a problem being `Decode`, so that the stream now goes on after it; `retry` tries again an idempotent request after `Connect`, `Timeout` and every `Closed`, so that its rule and the kind say the same, a broken pipe on a pooled connection among them, where it took a reset, an aborted or an incomplete connection and a cancelled request alone; a rule of `retry(..).when` reads `Attempt::kind()`, `None` for an answer of a success status, `Status(s)` for any other answer; a fake builds the failure of a call with `Error::failed(kind, message)`, of any shape, `Error::failed(ErrorKind::Status(s), ..)` being what another API answered with `s` and a body that is not its shape, with no detail, which `.response()` gives as an answer of `s`, as the real client does; a handler answers 502 for any error of its client but an `Invalid`, which is its own mistake and answers 500; rustc's messages name the type `quoll::Status` by its path, the name `Status` being a variant's too.
  - a contract says which side it does not have, whatever the features, with `#[server(none)]` or `#[client(none)]` on its api or on a `group!`, in the family of `#[openapi(none)]` ([#129](https://github.com/4thlabs/quoll/issues/129)): cargo builds `quoll` once per binary, with the union of the features its dependents ask for, so that Hangar, one binary that serves its page and calls the Docker Engine API, compiled the Docker contract with a server that nothing serves, whose types needed what only a server reads, and a longer build; `#[server(none)]` is for an API that is only called, `#[client(none)]` for one that is only served, a webhook receiver, and a contract with neither has both sides, as before; a side the contract does not have is not written whatever the features, no item under a name of its own, so that what compiles does not depend on the features again, and one it has is written when `quoll` has its feature, as before; an application that names the missing side, `impl NotesServer for App` on a contract with `#[server(none)]`, gets rustc's own error, that it cannot find the trait; `#[server(none)]` implies `#[openapi(none)]`, the document describing what is served, and `#[openapi(none)]` stays for a served api with no document; what only the missing side checks goes with it, the server's challenge of a scheme among them, and two paths of one shape with their parameters named otherwise, which only a router takes for one, so that the types need only what the other side reads and writes; an `#[error(E)]` in a contract with `#[client(none)]`, which only a client reads, does not compile; these do not compile, each with a message that says what to write: both on one contract, which would have no side, `#[server(..)]` or `#[client(..)]` with anything but `none` or twice, either on a scheme, a route or a group of the api's block, and an `#[openapi(..)]` beside `#[server(none)]`, refused even when it says `none`, so that a contract writes its sides one way; an api lists a `group!` only when the group has each side the api has, a group with more sides than its api being sound, as an api with no document lists a group with one: that api leaves the side out, and another api that lists the group may use it; the examples of the guides' other APIs and `examples/docker` say `#[server(none)]`.
  - taken with it as implementation: a group says its sides to the api that lists it by two marker traits of its descriptor, `Served` and `Called`, written whatever the features, which the api checks with a message on the group in its list, so that the mistake does not compile with neither feature either; the server side is checked in an api with a document too, and a group with no server side has an empty document on its descriptor, which no api that builds reads, so that the side's message, not the document's, is the one error; the api reaches the items of the groups it lists by their descriptors alone, never by the paths of their items, which a group with no such side does not write, and names those of the groups of its block, which have its sides; its docs name the items of a listed group, a link to `notes::NotesClient` on the method that gives it and to `notes::NotesServer` on the router: the router takes a type parameter per group it lists, the descriptor implementing `Serve<S>` for any service `S` of the group's trait, and the api's client gives the client of each group it lists by `<descriptor as Called>::Client`, under a bound on the method; the router's bound, generic, is no error of its own, and the client's is the check with the feature `client`, a bound of a function nothing calls standing for it without, so that the check's message is the one error whatever the features, where rustc stopped at the trait it could not find, `NotesServer` in the router's bound, before type checking; a descriptor's functions are named `serve_group` and `group_client`, so that a call of the application's, `Api::client`, does not offer them as candidates; a contract with no document names each type of its arguments and results, as it writes them, in a function that nothing calls, whatever the features, so that its crate built with neither feature, or with the feature of a side it does not have, leaves no import unused, the function the macro's and clippy's lints allowed on it, so that a lint of a signature, `ptr_arg` or `box_collection`, does not read the contract's types there.
  - a route `-> TcpTunnel` opens a raw tunnel on its connection, as the Docker Engine API does for `exec` and `attach` ([#124](https://github.com/4thlabs/quoll/issues/124)): the result names the protocol, not the mechanism, with no `#[upgrade(..)]` attribute; its request always sends `Connection: Upgrade` and `Upgrade: tcp`, as Docker and Podman expect, and once the other api answers `101 Switching Protocols` the connection carries its bytes both ways, raw, "Tcp" naming the token and the semantics, over TCP and over a Unix socket alike, another raw token being another type; tokio's `AsyncRead` and `AsyncWrite` enter the public API, on `TcpTunnel`, the coding rules listing them among the dependencies that are part of it; client only for now: `-> TcpTunnel` compiles only in a contract with `#[server(none)]`, with no 501 and no method of a server, the server side coming later as a handler returning `TcpTunnel::serve(|io| async move { .. })`, so that it may refuse, a 404 or a 409, before the 101; strict: a 101 whose `Upgrade` does not name `tcp` is an error; #124 comes before [#47](https://github.com/4thlabs/quoll/issues/47), whose `WebSocket<Sent, Received>` reuses its handshake.
  - taken with it as implementation: `quoll::TcpTunnel` exists whatever the features, so that a contract crate built with neither names it, its connection, `new`, `with_content_type` and tokio's two traits coming with the feature `client`, which brings tokio, so that a contract crate still has none; it is `Send`, `Sync` and `Unpin`, its fields private, `shutdown()` closes the half it writes and a drop the connection, and `content_type()` and `has_type(..)` read the content type of the 101, `application/octet-stream` without one; the client's middlewares run on the request as on any call, its `Accept` is `*/*`, and its two headers are written after the fixed headers, which cannot hold them, as HTTP's own; the route is a stream for every rule streams follow, so that `client::timeout` and a call's `.timeout` bound the wait for the 101 alone, the tunnel having no deadline; `Attempt::kind()` gives `None` for the 101 of a request that asked for an upgrade, its success, so that a rule of `retry(..).when` that tries any kind again does not drop the tunnel; the 101 is read as the route's result, checked strictly: its `Upgrade` names `tcp` alone, its case and the blanks around it ignored, a list, two fields or a version refused; an answer of an error status is read as on any route, a `Status` with its detail; a 2xx in place of the 101, and a 101 to another protocol or with no `Upgrade`, are `Decode`, the other api having answered with what is not the route's result, a 204 or a 205 keeping its status in the `.response()`, as for any route of a value; a 101 whose connection hyper does not give back, as when a middleware of the application's made a response of its own, is `Closed`; an answer in HTTP/2, which has no 101, as a client with reqwest's feature `http2` may negotiate over TLS, is `Invalid`, its message saying to build the client with `http1_only()`; `.response()` gives the whole 101, the tunnel as its body; a fake returns `TcpTunnel::new(io)`, a half of a `tokio::io::duplex`, whose `.response()` is a 200, as any fake's; after the 101, a failure is a `std::io::Error` of a read or a write; the refusal in a contract with a server side is read from the contract, whatever the features, spanned on the type, its message saying to write `#[server(none)]` on the api or the group; `TcpTunnel` as a body, as a parameter, or as the `T` of a `Created<T>` or an `Accepted<T>` does not compile, the body and the `T` with a message of their own; the Docker example has a group `Exec`, `create`, `start`, `inspect` and `resize`, and a command `docker-cli exec`, which exits with the command's code, as `docker exec` does, tested against its fake daemon and a real one.
- **2026-11-25**:
  - `serve`, `serve_on` and `quoll::test::spawn` cut a connection once 60 s have passed with no write of an answer that its socket takes, as nginx's `send_timeout`, whose name and meaning it takes ([#128](https://github.com/4thlabs/quoll/issues/128)): a client that stops reading, a stalled tab or proxy, held its connection, the handler's stream and its producer, and the ~6 MiB of answer the kernel buffers on loopback, for ever. The bound is on each write, on the io of every connection they accept: the clock runs only while the socket refuses bytes, and stops when it takes some again. The kernel says there is room in large steps, once a good part of its send queue has drained, not at each byte the client reads, so that a reader is kept when it frees a good part of the queue within the bound, the queue following the link's rate on a real link and growing to several MiB on loopback; a stalled reader is cut, and a quiet stream, with nothing to send, runs no clock. Past the bound the write fails, hyper closes the connection and drops the body: for the handler, a disconnection. Rejected: a layer on the body, as hyper waits on the socket and the connection stays held; `TCP_USER_TIMEOUT`, Linux alone, and nothing logged; tower-http's `ResponseBodyTimeoutLayer`, which measures the producer.
  - `.send_timeout(duration)` and `.without_send_timeout()` on the builder, beside `.grace(..)`, not a layer, which sees requests and answers, never the io; rejected, `.send_timeout(impl Into<Option<Duration>>)`, whose message for `.send_timeout(60)` names tracing's types where `Duration` says what to write. On by default, at 60 s, nginx's, far above a change of mobile network or a proxy that buffers.
  - the cut is a reset, `SO_LINGER` 0, when the io is tokio's `TcpStream`, so that the kernel frees its buffers at once, as nginx's `reset_timedout_connection`, and a close otherwise; each is logged once at `INFO`, with the client's address and the bound, on the connection's task, out of the request's span: the client is at fault, not the server, and axum logs the failed connection at `TRACE` alone.
  - `quoll::test::spawn` has the same bound, 60 s, so that it serves as `serve_on` does; a router the application serves itself, `into_router` then `axum::serve`, has none, which the rustdoc says.
  - every answer of an HTTP/1 connection is bounded, its head, a large body and a stream alike, and an upgraded connection, which is what quoll serves; a stream of HTTP/2, which an application gets by turning on axum's `http2`, waits on its window of flow control rather than on the socket, and is not bounded; there is no rule for the keep-alive comments of an `Events`: a quiet `Events` whose client is stalled stays open until a write waits, its comments too small to fill the buffers. What a stream says of a stop stays [#70](https://github.com/4thlabs/quoll/issues/70)'s.
  - taken with it as implementation: the wrapper takes no timer and no allocation until a write waits, the first allocating the deadline that later ones reset; the clock counts from the first refusal since the socket last took bytes, so that a write that waits and is dropped, as an upgraded io in a `select!`, leaves it running for the next; a flush and a shutdown, which a TLS stream writes through, are bounded as a write; once cut, every write fails at once, logged no more; a bound too large for the clock, `Duration::MAX`, is none; quoll's `tokio` is raised to 1.50, for `TcpStream::set_zero_linger`.
  - a stream route is followed by `client::follow(async move || api.feed().changes(&topic).await)`, a helper on an async closure that makes the call and awaits it, which `follow` calls at once, then again each time its stream ends or fails, after a wait ([#127](https://github.com/4thlabs/quoll/issues/127)); its bound is `F: AsyncFnMut() -> Result<S, quoll::Error<E>>`, `S: Stream<Item = quoll::Result<T>>`, so that it takes `Events<T>`, `JsonLines<T>`, `ByteStream` and a fake's stream alike, the closure owning the group's client and the arguments and lending them to each call; rejected, a method on the call, as a fake's future runs once and a call that borrows its client cannot give a `'static` stream, and a middleware, which sees the head of an answer and not the end of its body;
  - the names are `client::follow`, `client::Reconnect`, `client::Followed` and `client::Following`; the stream is a `Following`, `Unpin` and `Send` when the closure and its stream are, with one allocation of its own and one for the stream of each connection, and gives a `Followed<T, E>` of five states, with no `Result` around it and no `#[non_exhaustive]`: `Connected`, from the first connection on, `Item(T)`, `Skipped(Error)` for an item that does not read, `Reconnecting { error: Option<Error>, wait }` and `Stopped(Error)`, the last;
  - the waits: the first call at once, then a wait drawn between half a bound and the bound, which doubles from 1 s to 30 s; a connection that has stayed open 10 s has held, and the bound after it starts again from the first, measured on the connection alone, its stream polled before the deadline, an item alone not counting; `Reconnect::new()` sets `first`, `longest` and `steady`, `without_jitter()` makes each wait its bound, for tests, and `.follow(f)` follows with them; no `Retry-After`, no `.when(..)` and no case of its own for a 204 for now;
  - the errors are sorted by their `ErrorKind` alone: the call answered with a 4xx other than 408 and 429, or a 3xx, stops, and so does one the client cannot send, `Invalid`; any other failure of the call reconnects, an answer of another content type, a proxy's page, included; in the stream, an item that does not read, `Decode`, is skipped and the connection goes on, and any other error drops the connection and reconnects, an `event: problem` whatever its status;
  - taken with them as implementation: the stream gives `None` again once it has ended and is a `FusedStream`, so that a `select!` loop reads it; a wait is counted from when its `Reconnecting` is given, not from the next read; an item, or one skipped, read once `steady` has passed holds the connection, as a reader always behind finds the stream ready each time, while an end read late does not; a zero `first` calls again at once, then the bound doubles from 1 ms, a `longest` below 1 ms is raised to it, and a `steady` past what the clock counts, `Duration::MAX`, never holds a connection;
  - `Last-Event-ID` and `retry:` come later, in an issue of their own that starts with the server;
  - the tests of `follow` with a real server, under paused time, give the client no deadline and check the waits only where no connection is open, the rules of time being checked on a fake.
- **2026-11-26**:
  - a server of `cargo quoll dev` takes `env`, a table of variables set for it alone on top of the environment of `cargo quoll dev`, and `args`, the arguments it is started with, in its entry of `[[workspace.metadata.quoll.server]]` ([#138](https://github.com/4thlabs/quoll/issues/138)): a server that reads its address from its environment, `HOST` and `PORT` as an image sets them, got none from the config, which already named its `url`, and its docs had to write `HOST=127.0.0.1 PORT=3011 cargo quoll dev` each time; `web.dev`, whose words already hold its arguments, takes the `env` of the web side, set for `dev` alone, not for `build`; both are kept across a restart of the server after a rebuild;
  - taken with it as implementation: a value of `env` or `args` is a string, a port written as a number refused with a message saying to quote it; a variable with an empty name or a name holding `=`, and a value or an argument holding a NUL, which no OS can set, are refused when the config is read, each error naming its key; two names of one variable but for their case, `PATH` and `Path`, are refused on Windows, which reads them as one; a web side with an `env` and no `dev` is refused; the dynamic libraries of a server are found first where `cargo run` gives them, then where its `env` says, or `cargo quoll dev`'s own without it; a `PATH` in the `env` of `dev` is the one its program is searched on, as the OS would, its `PATHEXT` left to the child, the search taking the one of `cargo quoll`.
  - `.page(dir)` redirects only a directory that holds an `index.html`, a page of a multi-page build, `/docs` to `/docs/`, and opens it with its final `/`; any other directory, Vite's `assets/` or an `images/` of `public/`, is no file, with or without its final `/`: the page's `index.html` for a browser's request of a page, a problem 404 otherwise ([#137](https://github.com/4thlabs/quoll/issues/137)). `ServeDir` redirected every directory, to a path that has no file either, and an application's layer that removes a final `/` in front of the page, as Hangar's, looped between `/assets` and `/assets/`; such a layer now leaves alone only the directories that hold an `index.html`. Rejected, the issue's two other options: never redirecting, a directory's `index.html` served with or without its final `/`, and an option on the builder; the one kept keeps what a multi-page build needs and removes the redirect nobody wants.
  - taken with it as implementation, written in [The server](#the-server): a directory holds an `index.html` when the file or one of its compressed copies is a file, a link followed, as `ServeDir` opens a copy without its original; one that holds none is answered by the fallback without `ServeDir`; the real paths of the directory, of its `index.html` and of each copy are checked, with or without the final `/`, before either, so that a directory that leads out of the page, or whose `index.html` or a copy of it does, is refused rather than redirected or left to the fallback.
  - an error carries headers, which the server answers with its status and its problem ([#139](https://github.com/4thlabs/quoll/issues/139)): a 429 or a 503 with `Retry-After`, so that a client waits as long as the server says, a 401 with `WWW-Authenticate`, a 405 with `Allow`, where Hangar answered its 429 with the wait in the problem's detail alone; `error.with_header(name, value)` adds one after those of its name, as `Response::header` does, and `error.retry_after(duration)` sets `Retry-After` in place of any, in whole seconds, a part of one counted as a whole; `error.headers()` gives them back on every shape, kept through `into_shape()` and `?`, and on the client it gives the headers of any answer of an error status, whatever its body, which `response()` holds too when the body is the api's shape; the server sends them only with the error's own status: an internal error, an error its client received and a call that got no answer are answered 500 or 502 with their status alone, so that another API's headers are not passed on, as its status is not; a `WWW-Authenticate` on a 401 takes the place of the challenges of the route's schemes; the error of an item after a stream's 200, an `event: problem` or a body cut short, has no head to send them in, and the server logs their names at `WARN`; `server::cors` exposes `Retry-After` and `Allow` beside `Location`, `WWW-Authenticate` and `X-Request-Id`, so that a page of a listed origin reads them; a fake of another API, whose error a handler carries up with `?`, returns what the real client does, `Error::answered` or `Error::failed(ErrorKind::Status(..), ..)`, answered 502 without its headers, the docs of fakes saying so; the `.response()` of a fake's call that fails with a status is an answer of that status with the error's headers, as the real client's is.
  - refused: a name or a value that is not one, a hop-by-hop header, `Connection`, `Keep-Alive`, `Proxy-Connection`, `TE`, `Trailer`, `Transfer-Encoding` and `Upgrade`, and the headers of the body quoll writes, `Content-Type`, `Content-Length`, `Content-Encoding` and `Content-Range`; the refusal is neither a panic nor a `Result`, which would make every error that is built fallible: the header is kept out, the server answers the error as it is, its status and its other headers, so that a mistake in a header does not hide a 429 or a 404 from its caller, and logs the first refusal at `WARN`, the header's name and why, never its value, which the error's `Debug` shows too, with the names of its headers; `client::retry` reads the `Retry-After` of the answer, as before; the OpenAPI document does not change, the headers of an error answer staying out of it unless a route names them.
  - a handler gives its problem the RFC 9457 `type` and extension members of its own, `Error::new(status, detail).with_type(uri).with_member(name, value)`, so that a client tells two errors of one status apart without reading the `detail`, two 409 of one route ([#140](https://github.com/4thlabs/quoll/issues/140)); both are written into the problem the error answers and into the `event: problem` that ends an `Events` stream, after the RFC's own members, and kept by `into_shape()`; the client reads them as it does, `Problem::kind()` and `body_as`; kept to the RFC's own members, the title staying the phrase of the status;
  - a `type` is a URI reference of RFC 3986, absolute, `https://example.com/problems/app-running`, or relative, `/problems/app-running`, its authority, after `//`, a userinfo, a host and a port of digits, a `[` or a `]` in the IP literal of its host alone, and one `#` at most; quoll's client gives it as it is written, resolving a relative one against the URL called, as the RFC has it, being the caller's; an extension member is named as RFC 9457 §3.2 has it, a letter, then letters, digits or `_`, three characters at least, and none of the RFC's own, `type`, `title`, `status`, `detail` or `instance`; its value serializes as JSON; a second `type` or member of one name replaces the first;
  - as for a header of an error ([#139](https://github.com/4thlabs/quoll/issues/139)), `with_type` and `with_member` return the error, with no `Result`: a refused `type` or member is left out and logged once at `WARN`, when the error is built, with the reason and the member's name, never the value, and the error is answered as it is, its status and its other members kept, in an `event: problem` too; an error that sends its status alone, an internal one, one received from another API, or one of a status that is not an error's, `4xx` or `5xx`, which is answered 500, leaves both, and logs it at `DEBUG`;
  - a fake builds the error the client reads of a handler's error with `error.into_answered()`: the answer of the status quoll's server answers, its `detail()` the problem the server writes, its `body()` that problem's JSON, cut at the 64 KiB the client keeps, with no detail past them, its `response()` of the content type `application/problem+json`, and a `Display` of its detail, `another api answered 409: alpha is running`;
  - the OpenAPI document is unchanged, a route declaring none of its problems' types; a route's types in the contract and typed in the document, and a `type` for each of quoll's own errors, are left out, each an issue of its own once a case asks for it.
  - a scheme is split by side, so that an application never writes the side it does not use ([#151](https://github.com/4thlabs/quoll/issues/151)): `quoll::Scheme` holds the `NAME` alone, `quoll::ServerScheme` the `Credential`, `CHALLENGE`, `read` and `openapi`, and `quoll::ClientScheme` the `Secret` and `write`, which writes the credential on a `quoll::auth::Outgoing`. A scheme of the application's own had no client side: Jellyfin's `MediaBrowser Token="<key>"`, Gitea's `token <key>`, PocketBase's raw token or a signature each needed a middleware of the application's, written with `on_request`, which lost the guarantees of `key`, and looked like they needed a syntax of their own in the macro ([#147](https://github.com/4thlabs/quoll/issues/147)). `client::key::<S: ClientScheme>(secret)` is now the one way a credential is sent, for every scheme: only on the routes that take it, only to the api's origin, each header marked sensitive, a credential the server would not read failing the call before it is sent; `bearer` and `basic` stay, as `key::<Bearer>` and `key::<Basic>`. `#[auth(X)]` requires, in a constant spanned on the scheme and whatever the features, `ServerScheme + ClientScheme` in an api with both sides, `ClientScheme` alone with `#[server(none)]`, `ServerScheme` alone with `#[client(none)]`, and the sides of its group in a `quoll::group!`. `quoll::auth` is public, with the helpers of RFC 9110's grammar, so that no scheme re-implements it: `auth::authorization(&parts, scheme)`, a `Credentials` with `token68()`, `param(name)` and `as_bytes()`, `is_token` and `is_token68`; `Bearer` and `Basic` go through them. Rejected: one trait with both sides required, or with defaults for `read` and `write`, which would compile a server that refuses every caller or a client that sends nothing; and a `PLACE` in the public trait, which would only state again what `read` and `write` do, and which quoll could not check: the checks of a place stay on the schemes quoll writes itself, `Bearer`, `Basic` and the declared ones.
  - taken with it as implementation: `Outgoing` has a public constructor and gives back what was written, `added_headers()`, `added_cookies()` and `added_query()`, so that an application tests its `write` without a server; it reads the request's method, path, query and body, as a signature needs them; `authorization_params` writes each value as a quoted-string, `"` and `\` escaped, and refuses an empty value or one that is not visible ASCII or a space; an `Unsendable` holds a `&'static str`, so that it never shows the credential; a declared scheme's `write` refuses what it refused, with the same messages; `Credentials`'s `Debug` shows its auth-scheme alone, and `Outgoing`'s the method, the path and the names of what was written, never a value nor the body; a value refused names the part that cannot be sent, the auth-scheme, a param's name, the value, an empty list; the messages of a missing side name the trait to implement and the `#[server(none)]` or `#[client(none)]` to write.
- **2026-12-01**, values are kept on the server by one engine in a crate of its own, `quoll-cache`, with no dependency on `quoll`, which any async call of an app reads, a `Cache` field of its state ([#156](https://github.com/4thlabs/quoll/issues/156)); its spec is [Caching](cache.md), whose [model](cache.md#the-model) gives the state of a key, one table of what each call and each event does, and what always holds; each line below is a decision that the model writes down, with the options it rejected:
  - the feature `server` of `quoll` depends on it, `quoll::Error` is `Clone`, and `From<quoll_cache::Error> for quoll::Error` gives the `quoll::Error` the load gave, else a 502 of the server's own, logged with its sources, as the load gave them, for the app's writer to scrub, and answered with its status alone, as an internal error is, so that a handler writes `self.forecasts.get(city).await?`; a `quoll::Error<F>` is converted in the load with `.map_err(<quoll::Error>::from)` to keep its status, headers and text;
  - one table per shard of a cache, each under its own lock (sharded on 2026-12-03, below), and one worker per key while it has work (holds 1 and 5); the user's code runs only before or after a change of the table, never in the middle of one (holds 4): a key is hashed once per call, out of the lock, and stored once as an `Arc` with its hash, which its worker shares and finds its entry by, so that the worker, an eviction and a table that grows run no `Hash`, `Eq` or `Clone` of the user's; the one user code under the lock is a key's `Eq`, before the call changes anything; what a change removes is dropped out of the lock; a key's `Clone` runs for its load alone, and a panic in it is the load's; the map under the table is the crate's own, on `hashbrown::HashTable`, in safe code, at 32 bytes more per key; rejected: catching each site where a key's code ran in the middle of a change, which left the table of `lru` broken by a `Hash` that panicked as it grew;
  - a key's work runs on the Tokio runtime of the call that gives it, or on the one its worker already runs on (a call of the key, rows 4 to 7 and 20); the cache keeps no runtime of its own, and a thread with no runtime enters one with `handle.enter()`; a load on a `current_thread` runtime runs only while it is driven, which is documented, not detected; rejected: running on the last runtime the cache saw, which can stop or be left undriven unknown to the cache, and `CacheBuilder::runtime(&Handle)`, left for later;
  - a key has one load at a time across an invalidation too: the asked load is kept by the key's new entry and starts once the orphan ends, on the key's worker, which stays with the new entry, not evicted while the orphan runs (row 12);
  - the policy is `fresh`, `stale`, `warm()` and `retry(first)` (Age, Wait and Reload time): a warm value reloads at 9/10 of `fresh`, so that a reload that ends within the last tenth leaves no reader waiting; after a failure, a load with no reader waits `retry`, 2 s by default, doubled at each failure in a row up to `fresh`, or up to `retry` when that is longer; a read with no usable value, a `refresh` and the end of a `refresh_after` window load at once; a success, an invalidation or an eviction end the wait; rejected: a fixed wait of `fresh`, which sees a source back only `fresh` later, a cap of 60 s, which asks a rate-limited source more than when it answers, and log throttling alone, which leaves the loads;
  - the `WARN` of a failure no reader waits for gives `retry_in`, the time until the key is due, and leaves it out when only a read loads the value again (rows 16 and 17).
- **2026-12-01**, `#[cache(...)]` on a `GET` route keeps its answers on the server, on quoll-cache's engine ([#155](https://github.com/4thlabs/quoll/issues/155)), as [A route's answer](#a-routes-answer-cache) says: authenticated first, keyed by the credential as its scheme reads it and the arguments as the handler gets them, a `2xx` kept and any other answer given to its load's readers, an answer with a `Set-Cookie` to its own request alone, one run per key in a task of its own with the span, the `RequestId` and the deadline of the request that asks it, and the group's writes that succeed forgetting the group's cached answers; the macro, which knows the route's scheme, its arguments and the group's writes, makes it safe where the handler or a layer would have to remember to; rejected: the plan of 2026-11-30, `max_age`, `server(..)` and `client(..)`, `given`, `ETag` and 304, the handler reading a cache of its state, safe only if each route remembers to be, and a tower layer keyed by the request, which does not know the route, its scheme nor the group's writes; refused at compile time: `#[cache(...)]` on a write, a stream, a group or the api, a duration with no unit, and an argument or a credential with no `Hash` or `Eq`; decided with it on 2026-12-03: the run of the request that asks a load is the one that runs, through `get_with`, so that a stale reload runs with the request that found the answer stale.
- **2026-12-02**, quoll-cache never panics on what a caller does, each value a caller can give having a meaning, with no public signature changed ([#161](https://github.com/4thlabs/quoll/issues/161)), each one an odd input of the model: `max_capacity(0)` keeps nothing, each `build` of such a cache logging "max_capacity(0): this cache keeps nothing" at `WARN`; `warm()` on a `fresh` of zero is not warm, `Policy::fresh(ZERO).warm() == Policy::fresh(ZERO)`, from a `const`, from config or from an `Expiry`, with no `WARN`, as `build` cannot tell it from `Policy::fresh(ZERO)`; a `get` that must start a load where no Tokio runtime runs returns an `Error` that is not a panic, "a cached value must load within a Tokio runtime, and none runs here", with no predicate of its own, as `Handle::try_current` does beside `tokio::spawn`; a wait of 100 years or more never ends, a warm reload, a `refresh_after` window or a wait after a failure, as tokio's timer adds a millisecond to each deadline, which the end of its clock cannot hold; a warm reload never starts sooner than 100 ms after the load before it ends, after a success as after a failure, so that a tiny `fresh`, `fresh(1ns).warm()`, loads 10 times a second at most with no reader and does not starve a `current_thread` runtime, a `fresh` of 112 ms or more being not changed, with no `WARN`; rejected for it: the policy's `retry` as the floor, which slows a sane `fresh(1s).warm()` and leaves `retry(ZERO)` no floor at all, where the 100 ms floor bounds it too, as decided in [#167](https://github.com/4thlabs/quoll/issues/167), a floor of 1 s, Kubernetes' `minimumResyncPeriod`, which delays the reload of a `fresh` up to 1.11 s to its expiry, so that its readers wait for it, and a `fresh` under a threshold made not warm, a cliff that takes the reloads of a `fresh` read in the wrong unit away; documented and kept: a runtime without timers, which panics the worker of a warm key or of a window in tokio and which tokio gives no way to check, a key's `Eq` that calls its own cache, which takes the cache's lock again, on which std's `Mutex` may deadlock or panic, and an inner `Write` of `Scrubbed` that reports more bytes than it was given, which breaks `Write`'s contract and panics in std's `write_all`; internal invariants keep their `expect`; rejected: `max_capacity(NonZeroUsize)`, `warm() -> Option<Policy>` and `build() -> Result`, which add noise at every call site, move the panic into the caller's `unwrap`, and leave an `Expiry` uncovered.
- **2026-12-02**, a followed value is warm, and `Changes` tells the state first, then its failures ([#163](https://github.com/4thlabs/quoll/issues/163), rows 9 to 11 and rule F): while a `Changes` of a key lives, the key is reloaded as a warm value is, its followers sharing each load, and once the last one is dropped it goes back to its policy; `Changes::next()` gives `Option<Result<V, Error>>`: first the state as it is, the value kept or the error of the last load when it failed after it, then each value that differs, the first failure of a row and the first success after it, even with an equal value, `None` staying the end; the followers' state is the entry's, written by the table under its lock where the value kept or the failure changes, and each follower decides in its own task from what it gave last, with one `PartialEq` per follower and per change, so that the latest state is told and a failure that came and went unseen is not; a `next()` is a call of its key; a followed key is evicted as any other, its followers ending with `None`, and a value past `fresh + stale` is told first, then its reload; rejected for the followers' state: a copy told by hand on each path after the lock, whose user code between the change and the copy lost a recovery and a failure, one comparison per load in the worker, which needs a second write and an order between loads, and a hash of each value, 2.5 to 5 times a comparison and with no `Hash` for `f64`; rejected: a periodic reload per follower, kept by the app, which calls when nothing changed, an explicit `Policy::warm_while_followed()`, additive and possible later, the failure in each read's answer or in a header, which still needs the stream, and a table of failures kept by the app.
- **2026-12-02**, the secrets of the logs:
  - decided on 2026-12-02: secrets are kept out at their source and at the logger, not in the error types; `client::key` takes the query pairs it added out of the URL of the reqwest error and of the answer on the way up, its headers and cookies being marked sensitive, so that no middleware before it, the closure of `retry`, the reader nor any log sees them; the errors quoll and quoll-cache keep are the errors given, their `source()` and downcasts as the app wrote them, and `Error::internal` strips nothing; `quoll::log::Scrubbed`, quoll-redact's `io::Write` wrapper, scans each line the fmt layer writes, quoll's and the app's, in one write per event, with no dependency: its rules are those of the next line; the guides and the examples install it, and quoll has no `log::init()`; what is written outside it, other layers, `eprintln!`, panics with the default hook, the `Debug` of a `url::Url` field, is the app's, as in every framework, and quoll installs no panic hook; rejected: the text scan in the error types, whose types then depend on the text and which never sees the app's own logs, and a scrubber alone, which would leave quoll's own key to the app's setup.
  - decided on 2026-12-02, the scan of `Scrubbed`: it masks the bytes of each secret as `REDACTED` where they are, and never rewrites a line nor rebuilds a URL; no mask covers a quote, a backtick, a backslash or a control byte, ESC and the line's end included, and the replacement holds none, so that a JSON line still parses and an ANSI line keeps its codes, and a mask covers a space only in a JSON member's value; the userinfo of each `scheme://` URL is masked in place, `https://REDACTED:REDACTED@host`, its authority read as WHATWG and Go read it, up to its last `@`, and up to a later `@` before the query's first `=` when what is left is no valid host and port; the value of a sensitive name is masked in a query, a fragment, a hash route, logfmt, a JSON member and a `Debug` (`password: Some("…")`), but `key`, `auth` and `sig` in a query or a fragment only, and a JSON value that is no string is kept; the names are OpenTelemetry's `url.full` ones and the study's, compared in any case, and the app adds its own with `Scrubbed::with_keys`, by value; `Bearer` is read in any case and its token shows as `Bearer REDACTED`, a lowercase `bearer` being a token after an `authorization` name, or elsewhere when it holds a digit or a `b64token` sign or is 16 characters or more, and a `name=value` after it is no token (`realm="api"`); a value ends at a delimiter or one of `' & # ; , < > ) ] } |`, so that a secret holding one shows its tail outside a JSON member (`password=ab,cd` as `REDACTED,cd`), which is accepted and documented; bytes that are not UTF-8 pass through; about 0.3 µs more per event is accepted; tests: the family of 8 formats times each place of a secret, the clean corpus, and 200,000 random lines with a fixed seed whose delimiters, ANSI codes and four JSON shapes are checked.
- **2026-12-02**, an agent uses a quoll API through `quoll::tools`, a bridge read from `Api::openapi()` that calls the server's own router, with MCP served on that router behind the feature `mcp`, on rmcp ([#160](https://github.com/4thlabs/quoll/issues/160)), as [Tools for agents](#tools-for-agents) says: one mechanism for MCP and for the tools of an LLM API, which reads the document orval reads and calls the routes with their own authentication; nothing exposed by default; a stream read for a window that the model sets under a ceiling the app sets, as a tool call returns one result and MCP's progress notifications do not reach the model; the RFC 9728 metadata from the `openid` scheme; rejected: an rmcp server generated by the macro, which adds nothing the document does not give and acts for every user with one key, orval's MCP output, on stdio with no auth, UTCP, and A2A, which is not about tools; a CLI generated from the contract and code mode are left for later.
- **2026-12-03**, the spec of quoll-cache is its model ([#167](https://github.com/4thlabs/quoll/issues/167)): [Caching](cache.md#the-model) gives the five parts of a key's state, one table of what each call and each event does, and what always holds, and each odd input is a row of it; a model-based test, quoll-cache's `tests/model.rs`, checks the cache against a reference model after each step of random sequences on paused time, with proptest-state-machine, 2 000 cases of a fixed seed in CI and more on demand; each test of quoll-cache names the row or the holds it checks; loom does not apply, as it sees neither std's `Mutex` nor tokio's runtime, and a shuttle layer for the lock and the worker handoff is left for later. Decided with it, as changes of behaviour:
  - a warm value that failed reloads at the end of its wait, a wait of zero included, never sooner than the 100 ms of every warm reload: `retry(ZERO)` reloads 10 times a second at most against a source that fails, and no longer waits 9/10 of `fresh`;
  - a value usable for no time, `fresh` of zero and no `stale`, is kept as an expired value is: a read loads again, and it counts toward the capacity; it was kept only while its key was followed;
  - the capacity is enforced as each load ends: a cache past its bound evicts at once, but the keys whose load runs or is about to start and the key just made (holds 7), where it waited for the next new key; `max_capacity(0)` keeps nothing for reads and followers alike, no value being kept and each key evicted as its last load ends, its followers ending with `None`, and the policy of its values is no longer replaced by `fresh(ZERO)`;
  - the cache catches the user's code it calls, the load, the `Expiry`, a key's `Clone` for its load, a value's `PartialEq` and an error's `Display`, each at one place it chooses, and never a `Drop` (holds 4): of a value, a key, an error, the loader, the `Expiry`, the source, or a caught panic's payload, which is dropped the plain way; a `Drop` runs wherever the last handle of what it drops goes, and one that panics is the app's bug, as the API guidelines' C-DTOR-FAIL says, as std aborts on a panic during a panic, and as tokio and moka do; rejected: catching each place where a last handle goes, where the reviews of #163 kept finding one more.
- **2026-12-03**, quoll-cache's table is sharded, so that a hit under threads costs no more than moka's ([#165](https://github.com/4thlabs/quoll/issues/165)): a cache has `(capacity / 64).clamp(1, 16)` shards, each a table under its own lock with its part of the capacity, the parts differing by one key at most; bits 32 and up of the key's stored hash pick its shard, which the key never leaves, so holds 1 is untouched; the model gains the definition Shard and restates row 19, the oldest evictable key of that shard, and holds 7, a shard holds no more keys than its part, every other row, rule F and the other holds being kept word for word; a cache of 128 keys or more may evict while it holds fewer keys than its bound, 4.8 % fewer at 1 000 after reads of as many distinct keys and 1.6 % at 10 000, which [Capacity](cache.md#capacity) gives with the bound to set above a working set; `invalidate_all` and `invalidate_entries_if` go over the shards one after the other; the count is fixed, not taken from the host, so that the docs and the tests give the same results everywhere, and a cache under 128 keys keeps one shard; measured at 8 threads, a hit costs 550 ns against 3.59 µs with one lock and 1.18 µs for moka, and a miss read from tasks 1.67 M/s against 0.43 M/s; rejected: one table with read buffers, which gains no more on its own and slows the misses, as every write still takes its one lock, and shards with read buffers or a CLOCK bit, at most 0.36 µs less per hit for about 100 more lines and a second restatement of row 19, left for a frequency-aware eviction ([#175](https://github.com/4thlabs/quoll/issues/175)).
- **2026-12-03**, a read gives its own load, `get_with(key, load)` on `Cache<V, K>` and `get_with(load)` on `Cache<V>`, as moka's ([#155](https://github.com/4thlabs/quoll/issues/155)): the load that a read asks for, of a value stale (row 2) or with no usable value (row 4), runs that read's `load`, which holds what the key does not carry, such as the request that asks; a read that finds the value fresh, joins a load that runs or was asked before, or runs off a runtime (rows 1, 3 and 5) drops its `load` unpolled, out of the lock; the refreshes, the windows and the warm reloads run the builder's load with the stored key (row 14), and a refresh that joins a load a `get_with` asked gets that read's value; the model's Load part gains the asked load's own load, rows 2 to 5 and 14 a clause each, with no new row, rule F and the eight holds unchanged; rejected: the run of a route carried in its key, which the load gets as the entry stores it, so that every later load of the key ran with the first request's span, id and caller, and a load given the key of the read that asks it, a change of every load's input where `get_with` changes a read's alone.
- **2026-12-03**, a cached route's `4xx` is the resource's answer and a `5xx` a failure ([#155](https://github.com/4thlabs/quoll/issues/155)): a `4xx` is not kept, replaces a stale answer and logs nothing, a value with no lifetime set by the route cache's `Expiry`; a `5xx` leaves the stale answer served, as RFC 5861's `stale-if-error`; an answer with a `Set-Cookie` goes to its own request alone and is never kept.
- **2026-12-03**, a cached route's load is bounded by its own clock, and logs its own failure ([#155](https://github.com/4thlabs/quoll/issues/155)): the shortest `server::timeout` of the request's layers, a `Duration`, counted from the load's start, or 60 s with no `server::timeout`; each reader keeps its own timeout while it waits, and a reader that times out gets its 503 while the load goes on, its answer kept; the load logs its failure once, at `ERROR`, in its span, a 5xx not logged already, a load past its bound or a panic of the handler, and marks the answer logged; quoll-cache logs no `WARN` for a load that a `get_with` gave, and still logs its own loader's; supersedes "quoll-cache's `WARN` stays" of the decision above for the route cache; rejected: the deadline of the request that asks the load, an `Instant` that overflows on `timeout(Duration::MAX)` and cuts the joiners of a load that starts late, the earliest deadline of the live readers, which needs a set of deadlines per load, and no bound but the readers', which lets a hung handler hold its key.
- **2026-12-03**, a path parameter is read by name by quoll's text reader, as a header's value is ([#173](https://github.com/4thlabs/quoll/issues/173)), with the types it accepted: the route's own capture of its name, the last one, so that a router nested under a parameter of the same name does not shadow it; the 400 of a value not of its type is quoll's, ``the path parameter `id` is not valid: expected an integer``, and an integer out of its range names the range, `expected an integer from 0 to 255`, for a header too; a type not read from text, a struct or a variant that holds a value, is a 500, as with axum's `Path`; rejected: axum's `Path` of a struct the macro derived for each route, whose message was axum's.
- **2026-12-03**, the scan of `Scrubbed`, read on the strings of the line ([#162](https://github.com/4thlabs/quoll/issues/162), option A, then A2, then the maintainer's (a) of round 5, then one run reader, option A of round 6): the scan first builds the stack of open strings: a `"` after `r` backslashes has the level `r.trailing_ones()`, closes the open strings above its level and the one at its level, or opens one; the escapes of the level the scan is in are skipped, so `\npassword` is a name; it then reads the pairs on those strings: a name by the grammar `ident ( .ident | ::ident | [ident] | [digits] | [] )*`, `::` joining as `.` does, read with blanks before its `=` or `:`, and sensitive when it or its last part, the indices of an array aside, is listed, for the default names and the app's own, whose keys lose their trailing `[]` and `[digits]` too; a quote right after a sensitive name's separator closes the strings above its level, then opens the value when no string of its level is open, when the byte after it cannot follow a closing quote, or when the next quote of its level is followed by a byte that can, the lookahead skipping ANSI codes and stopping at a control byte or a quote of a lower level; in a JSON line, such a quote of level 0 always closes; any other quote keeps the glued check, a closing quote followed by a name's byte opening a string inside, as naive quoting writes one; rule 1 kept: a quoted value ends at its own closing quote and is masked whole, one value open at a time, a string inside it masked with it; a value in `'` or a backtick ends at its closing quote, the end of the string around it or a control byte; a quote after a letter, `b"pw"`, after a raw string's `r#`, `r#"pw"#`, or after a `&` opens the value as it would alone, and a value's own closing quote closes it, a name's byte after it or not, `"pw"x`; a value that opens a container, `[`, `{`, `(`, `<`, `Some(` or `Secret {`, is masked whole up to its balanced close, the brackets of its first's kind counted and those in its strings, in `"`, `'` or a backtick, skipped; no name is kept and no pair read inside a sensitive value; a container that never closes is masked to the end of its field, as a quote that never closes; a container that is a member of a JSON line shows as the string `"REDACTED"`, so that the line still parses; Debug's `None` stays, and `Some(None)` is masked whole; an app's key matches a name written as it is, its joiners included, or one that ends with it after a `.`, a `::` or a `[`; one run reader, `Scan::run`, reads each run of a value the same way for every grammar: a container masked whole, a quoted string opened as the value, a run in `'` or a backtick masked, else a plain run up to a delimiter or one of `' & # ; , < > ) ] } |`, past the ANSI codes in it and masked around them; the grammars only say where their runs begin and how far the mask goes: the plain grammar is one run, RFC 9110's credentials after `authorization` and `proxy-authorization` are a scheme then a run, or auth-params masked to the end of their field, RFC 6265's cookie-string after `cookie` and `set-cookie` is masked whole, its plain runs joined on `;` and blanks only, a `"` in it or a pair's value in `'` or a backtick masking the rest of its field; inside a value already masked, only the first run of a value is read; the scheme rule: a scheme of IANA's registry stays visible with its blanks, and an unknown one is masked with its credential, `authorization: REDACTED`; `authorization`, `proxy-authorization`, `cookie`, `set-cookie` and `x-api-key` are listed, the bearer detector no longer reads an `authorization` context, and `Bearer` keeps its reading; a member of a JSON line whose value is no string is kept; the invariant, restated: a mask covers a run with no byte of `is_quoting`, the content of one string from after its opening quote to the backslashes of its closing one, its escapes and nested strings included, a container up to its balanced close, or the rest of an unquoted field or of a container that never closes up to the end of the string it is in, and never an ANSI code, at which it ends and goes on after it; the four open points: a tracing target whose last part is listed masks the first word of its message, fail-closed (`oauth2::token: REDACTED the token`); a cookie that is not quoted is masked whole; an auth-param list that is not quoted is masked to the end of its field; the prefilter, which runs the scan only when an `=` or a `:` may follow a listed name, is kept, with its differential test against the full scan; the test oracle is the generator's: records in seven formats, nested up to three deep, and the line it expects; accepted: prose with a blank before its separator masked, `?filter[key]=` masked, a word in quotes before a `:` read as a name, `password: 'tomorrow…` masked to its end, the fields after an unquoted auth-param list, `Foo { a: "token: ", b: 1, c: " d" }` masking `, b: 1, c: `, a `set-cookie` masked whole with its attributes, a URL whose user is a sensitive name losing its host, the `Sensitive` of a `HeaderMap` masked outside a JSON line, an apostrophe in a container masking to the end of its field; still leaking, documented: `password=ab,cd`, a JSON member whose value is a number, the tail of a quoted value after a closing quote followed by a word, `password: "a"b c"`, the lines after the first of a value written over several lines, `{:#?}`, `key`, `auth` and `sig` after a `\u0026`, an app's key with other joiners than its own.
- **2026-12-03**, a followed key loads and stays whatever its state ([#180](https://github.com/4thlabs/quoll/issues/180)): a follower is a standing demand for its key's value, so that one rule covers a key never loaded, a first load that failed, an eviction and an invalidation; `changes()` on a key with no value asks for a load (row 9); a load that fails with no value makes the key failing, with its error and its wait, from the policy that `Expiry::policy(&self, key, value: Option<&V>)` gives for `None`, a `Policy` giving itself, and its followers are told the first failure of a row and the first success (row 17, rule F); a followed key with no value reloads at once when none of its loads has ended, else at the end of its wait, never under 100 ms (Warm, Reload time); a followed key is not evictable and stays past the bound (Evictable, holds 7, row 19), the bound counting the keys that nobody follows, a followed key held out of the order of eviction so that an eviction never walks it, and the last follower dropped puts the key back as the one read last and evicts past it, but not while its thread unwinds (row 11); `max_capacity(0)` keeps the values of the followed keys alone, and the last follower dropped takes its value; an invalidated followed key keeps its followers and reloads, so that `Changes::next()` gives `None` only once the cache is dropped (row 12); an empty value stays the app's answer when empty is the true answer, `Ok(empty)`, and a failure is never stored as an empty value; a key that nobody follows and has no value still retries nothing, as negative caching is another question; the wait itself is the decision of 2026-12-04; supersedes "a followed key is evicted as any other" of 2026-12-02 and "`max_capacity(0)` keeps nothing" of 2026-12-02 and 2026-12-03; rejected: a `Changes` that ends with a last notice on an eviction, which makes every app write a loop that follows again, as Kubernetes' watch and its 410 Gone need client-go's Reflector, where TanStack Query and SWR never drop a query that has observers, and the app retrying a key that failed, which needs a timer per key in every app.
- **2026-12-04**, the surface and the edges of `quoll::tools` ([#160](https://github.com/4thlabs/quoll/issues/160)): `call(name, arguments: impl Serialize, caller: &HeaderMap) -> Output`, a JSON string read as the object it holds, with no `Result`: a mistake of the model is an `Output` whose `status()` is `None`, an unexposed name answering as an unknown one, in `call()` and over MCP with `-32602`; `definitions(Format) -> Definitions`, `Format` `#[non_exhaustive]`, the OpenAI formats writing `"strict": false`; `.only` and `.without` return a `Result`, an `UnknownTool` naming each bad name with a suggestion, and `.mcp(path)` one too, for a path axum cannot serve and an exposed openid scheme with no issuer to derive, never a panic; the lazy 401 on a protected `tools/call` with no credential alone, so that `initialize`, `tools/list` and the public tools pass; rmcp stateless, in SSE, with its Host and Origin checks off; the inner call takes the extensions and the deadline of the MCP request; no Origin check by default, `allowed_origins` opting in with cors's parser and `InvalidOrigin`, checked by quoll before the 401; a taken name gets the suffix of its place rather than a route dropped; `tools` with `server`, `mcp` with rmcp's default features off, and a CI row of its own; rejected: a panic at start-up, axum's rule and not quoll's, a failure a caller can cause being a `Result`; a 401 on every message, which leaves the public routes unreachable over MCP without a credential; rmcp's own Origin list, whose 403 is plain text, comes after quoll's 401 and keeps a port rule it announces it will change; dropping a route whose names collide; and `X-Forwarded-*` for the metadata's URL, a `.public_url(..)` setting being a future possibility.
- **2026-12-04**, a key's retry wait is its own, one rule in every state, with a ceiling of 10 minutes ([#180](https://github.com/4thlabs/quoll/issues/180)): `retry`, doubled at each failure in a row, up to `fresh` or `LONGEST`, whichever is shorter, and never under `retry`, `LONGEST` being one library constant of 10 minutes beside the 100 ms floor and the century of Never, which caps the waits of failures alone and not a value's reloads; the policy is the value's when one is kept, else the one that `Expiry::policy(key, None)` gives, asked out of the lock after each failed load, so that no follower that comes during a load can fall between two policies; an `Expiry` that panics there is logged at `WARN`, the readers and the followers keep the load's own error, and the key waits as with no `expire_after`; the failure, the wait and when the last load ended belong to the key, not to its value: an invalidation keeps them, and the load it made an orphan still writes its end and its failure into them, a success of it ending the wait, so that a followed key invalidated over and over still loads 100 ms or more after its last load, and a failing one waits on, only a success ends the wait, and a key that goes absent forgets it; a followed value fresh for no time is never reloaded ahead, but is retried at the end of its wait while it is failing, as a follower is a standing demand for a value that loads; a source down for an hour is tried again within 10 minutes of its return, where a cache with no `expire_after` waited about 68 minutes more, and a followed card fresh for 30 minutes is retried every 10 minutes rather than 30; rejected: a fix at each site, a finite policy for no `expire_after`, a check of the follower again under the lock and the last load always carried, three special cases that leave a value fresh for ever with no ceiling; and `Policy::retry_max(d)`, a setting every user must learn, whose default needs the constant anyway, kept as a future possibility.
- **2026-12-04**, an origin list takes a subdomain pattern, `https://*.example.com`, in `server::cors`, and in `Tools::allowed_origins` when it comes ([#160](https://github.com/4thlabs/quoll/issues/160)), through the one parser ([#188](https://github.com/4thlabs/quoll/issues/188), option A): the `*` is the whole leftmost label of the host, once, and stands for one label or more, the apex not included, the scheme and the port, written or the default, kept; the domain after it is read as an origin, has two labels or more and is no IP address; a `*` anywhere else, a port `*`, `https://*` and a bare `*` are `InvalidOrigin`, and `https://*.com` and `http://*.localhost:5173` too, with a text of their own; the request's `Origin` is compared as the browser sends it, the labels before the domain lowercase letters, digits, `-` and `_`; `server::cors` matches by tower-http's `AllowOrigin::predicate`, which echoes the origin and keeps `Vary`; there is no Public Suffix List, the guide warning that `https://*.github.io` trusts every site there; rejected: one label only, as certificates, against every CORS library read; Spring's `*` anywhere and port lists, a `*` inside a label being unsafe on a shared host; refusing the pattern, which the maintainer declined; a bare `*`, which no case asks.
- **2026-12-04**, a warm policy is a standing demand, as a follower is: a `warm()` key with no value kept is tried again while it is failing ([#189](https://github.com/4thlabs/quoll/issues/189), option C, then its orphan case): with no value kept, the demand is the policy of no value of the entry's own last failed load, the one that `Expiry::policy(key, None)` gives, kept in the key's Value as a value's policy is, so that the key is loaded again at the end of each wait, never under 100 ms, while that policy is warm (Warm, Reload time); a success ends the demand, and an invalidation or an eviction drops it with the value, so that a key nobody follows is forgotten as before (rows 12 and 19); an orphan never writes it, as it writes the key's history alone: a warm value invalidated while a reload that fails runs loads no more, where a read or a refresh, asked before or after the invalidation, runs a load of the key's new entry, not an orphan, which is a demand again when it fails (row 18); a key never called loads nothing, and nothing loads at `build`, as before; `.warm()` stays "from its first load on"; a keyed cache that does not want an unknown key retried gives a policy that is not warm for `None`, and an `Expiry` that panics there falls back to the policy with no `expire_after`, which is not warm; a warm keyed cache retries a key that never loads until it is evicted, 64 loads an hour at a `fresh` of a minute; a change of behaviour, in 0.15.0; supersedes "a key that nobody follows and has no value still retries nothing" of 2026-12-03, for a warm key; rejected: a follower per value kept by the app for the server's life, which says `warm()` twice and which a new value forgets; a follower kept until the first value, which an invalidation loses; and the demand kept in the key's history beside its wait, which an invalidation keeps, so that an invalidation during a reload that fails forgot nothing.
- **2026-12-04**, amended on 2026-12-05, a follower is told what a read gets ([#196](https://github.com/4thlabs/quoll/issues/196), option A of its study, then option A of its rethink; rule F and rows 9, 10, 12, 21 and 22 of [Caching](cache.md#the-model)): `Changes::next()` keeps its signature and gives `Ok` with the value a read is served, the value kept unless it expired while the key fails, so that a failure while a value is served is no change for a follower and is logged at `WARN` as before, and `Err` only when a read would get the failure, the key failing with no value or with a value that expired; the expiry of a failing key's value is told at it by the key's worker: the state that the table tells its followers carries the value served when it is published, so that an expiry is a change like any other and a publish called again wakes no one, and the worker waits for one deadline, what is due or the expiry, asleep or during a load, which a follower that comes during a load re-arms; a key nobody follows sets no timer; an invalidation of a followed key whose loads fail tells its followers `Err` at once, as nothing is served any more, with no special case for an invalidation (decided on 2026-12-05); unchanged: an invalidation of a followed key with no failure tells its followers nothing until its next value (row 12), a `get` with nothing usable asks a load past the failure's wait (row 4), and a source down for 2 h tells a follower one `Err` at most; the limits: each `next()` reads what is served when it runs, and the wake of a follower that waits at the expiry waits for the key's worker as its loads do, so that with no worker it comes at the key's next call from a runtime and with a worker on a `current_thread` runtime that nothing drives once that runtime runs again or stops, a followed failing key whose `retry` is 100 years or more keeps its worker asleep until the expiry, and on a runtime without timers the worker that waits for the expiry panics, during a load too, whose readers get "dropped"; a change of behaviour, in 0.16.0; supersedes "the value kept or the error of the last load when it failed after it" and "the first failure of a row" of 2026-12-02, for a key that serves a value; rejected: the error hiding the value served, as Apollo's default errorPolicy does where Caffeine, Guava and HTTP's stale-if-error keep the value, the failure told beside the value in a `State<V>`, as whether a service is down is the app's service state, not the cache's, and a peek beside `next()`; for the expiry, rejected: a timer in each follower, which depends on the caller's runtime and panics on one without timers, a wake decided once at a load's start, which a follower made during the load missed, the expiry told by three paths deduplicated by a gate on the last load's time, which a load that ended at the expiry passed, and a tell of the expiry at each wake with no gate, which wakes every follower at each failed retry.
- **2026-12-04**, a tool call writes the route's request with the client's own writer ([#160](https://github.com/4thlabs/quoll/issues/160), option A of its rethink, and option 1 of [#192](https://github.com/4thlabs/quoll/issues/192)'s): the bridge drives `__private::write`, which the client drives too, from the JSON arguments through one adapter, a `null` or a missing argument a `None` and an integral float an integer, so that its request is the client's for the same values by construction, the client's refusals the model's mistakes; every item of a route comes from the `&'static Api` the document was built from, `RouteInfo.accept` included, which the client reads too, but the fields of a query struct, which the `Api` holds as one schema: their names, and whether the struct is sent whole, come from the document's parameters, written from that schema with serde's names, a struct that takes keys beside its fields, a flattened map, being one parameter sent whole; the document gives the descriptions and the schemas too; a body's fixed fields leave the tool's schema, as the writer writes them; one function, `passed`, gives a route the caller's credentials of its own schemes, each once, the whole `Cookie` as written, and the gate judges what it gives; a route's credentials are the caller's alone, by construction: once the writer has written the request from the arguments, every place a scheme of the route reads, its query key, its header, `Authorization` or `Cookie`, is emptied, then gets what `passed` gives, so that no argument, a struct written whole or its flattened map included, carries a credential (review round 5); on a route of a cookie scheme, `Origin` and `Sec-Fetch-Site` are such places too, as its origin check reads them: the caller's alone, never an argument's (the maintainer, 2026-12-05); `Host`, or the authority of an HTTP/2 request, is passed on; the gate reads a message with rmcp's own type, leaving rmcp its 406 and 415; a tool's name is written in `[A-Za-z0-9_-]{1,64}` by the function that writes the keys; rejected: the bridge's own writers, which three rounds of review found disagreeing with the client's, a reading of each route in the generated code, which the issue's first study rejected, and the route's own reading of JSON, which a path, a query and a header cannot have.
- **2026-12-05**, a stream tool's window bounds the whole call ([#160](https://github.com/4thlabs/quoll/issues/160), option A of its window study): the route's head, the body and each progress notification run under one `timeout_at(until, ..)`, over MCP and through `call()` alike, the items in a list outside it, so that the deadline keeps them; the chunks stop at `until`, as tokio's timeout polls its future before its clock; a head that has not come by the window's end gives an empty window; notifications stay awaited, a slow client reading fewer items; `max_items` keeps no ceiling; rejected: a bound per await, which four rounds of review found one more of each time, and a notification sent without waiting, which rmcp has no public way to do.
- **2026-12-05**, what `Tools::call` takes from its caller ([#160](https://github.com/4thlabs/quoll/issues/160), option A of its caller study): `call(name, arguments: impl Serialize, caller: &http::request::Parts) -> Output`, read by the rule of the MCP endpoint, one `Caller::of`: the headers, the URI's query, `Host` or else the URI's authority, as HTTP/2 sends it, and the extensions but the paths axum matched and the path the request is nested under, so that a call made in a handler gets its `RequestId` and ends at its deadline; a call outside a request passes `Request::new(()).into_parts()`; a contract's fixed header that a scheme of the route reads is dropped for the caller's, as the macro refuses it for the schemes it knows, and the macro still takes a fixed `Origin` or `Sec-Fetch-*` on a cookie route, which the bridge drops; rejected: `&HeaderMap`, whose HTTP/2 caller has no host and whose query key and extensions cannot be passed; filling `Host` from a setting, one host for every request; a `Caller` type from both, which keeps the hole; the fixed value as the caller's fallback, which breaks a cookie scheme's origin check header by header. Supersedes the `caller: &HeaderMap` of the 2026-12-04 entry.
- **2026-12-05**, a tool call's end and its output's shape are each computed once ([#160](https://github.com/4thlabs/quoll/issues/160), option A of its time study): the end before anything is sent, from the stream's window and, in a handler or for a tool that is no stream, the caller's deadline, the earlier winning, an end already past sending nothing and giving the end's own answer; the shape from the route's head alone, every 4xx and 5xx an error with its body read, a stream route's 2xx of a type the client does not read as its stream an error, its body unread; the cut filling the shape, a call with no head yet giving the end's own answer, the deadline's 503 for a stream tool in a handler too; the end polled before the call, as tower-http and reqwest poll their deadline, and one reader for every body; a call's arguments of `null` are `{}`, as an MCP call with no arguments; rejected: the per-path bound, whose copies four reviews in a row found disagreeing, and letting the route's own `server::timeout` cut it, gRPC's way, which bounds the head alone and polls the route past an end already passed; it supersedes the one `timeout_at` of the window's entry above, as tokio's timeout polls the call before its clock. The same day, each rule of the bridge is written once (`docs/CODING_RULES.md`): the window's arguments, the exposed tool by name, a caller's credentials, a scheme's places and reads, read-only, the challenge of a 401, the 413 of a body, the stream types the client reads and the status of a stream's problem each have one owner.
- **2026-12-10**, a tool call is given its `Caller`, in place of the head of a request ([#205](https://github.com/4thlabs/quoll/issues/205)): `Tools::call(name, arguments)` takes no caller, and two steps give one, each returning a copy of the tools, in either order. `with_caller::<A, S>(caller: A::Caller)` gives what the handlers of the service `A` receive for the scheme `S`, for the calls of the app's own code, which grants it nothing new, as that code could call the service's trait with any `Caller`. `for_request(&http::request::Parts)` gives the head of a request, which its routes authenticate, by the rule of 2026-12-05. A caller is given to one service and one scheme, and opens no route of another, even when the `Caller` of both has the same type; where one is given, no credential is read, `authenticate` and the origin check of a cookie do not run, the first scheme of `#[auth(A | B)]` given one wins, and the scopes are still checked. `with_caller` keeps the `RequestId` of the handler it is called in and no deadline, `for_request` both. A `#[cache]` route whose caller is given neither reads nor fills its cache, as its key is the credential, which a given caller has not, so that every user would share one key; any other call uses it, and a write forgets. `.mcp(path)` refuses tools given a caller by either step, `ErrorKind::HasCaller`. The caller travels in an extension whose type is private to quoll, so that neither the model's arguments nor the network give one. Rejected: skipping the cache as soon as any caller is given, wider than the rule, and each caller in an `Arc`, one more allocation for each authenticated HTTP request. Supersedes the `caller` of 2026-12-05.
- **2026-12-10**, the tools are served as MCP on stdin and stdout too, `Tools::stdio(self)`, under the feature `mcp` ([#203](https://github.com/4thlabs/quoll/issues/203)), as [Tools for agents](#tools-for-agents) says: an agent that starts the app's command line as a child process speaks MCP on its pipes, which it alone reaches, where a port on localhost is open to every process of the user, which can read a token too. Each call is made for the caller its tools were given, with no parameter of its own. One thread reads stdin and one writes stdout, each joined by a pipe in memory to rmcp's transport of a reader and a writer, `transport-async-rw`. Rejected: rmcp's `transport-io`, on tokio's stdin and stdout, which work on the runtime's blocking pool unless both are Linux FIFOs; the runtime's shutdown waits for that pool, so that an agent that stops reading keeps the process alive after the server's future is dropped.
- **2026-12-10**, amended the same day, a client gone ends `Tools::stdio` with `Ok(())`, whichever stream says so ([#210](https://github.com/4thlabs/quoll/issues/210)): a read of stdin that fails with `ConnectionReset` is the end of stdin, as when one Unix socket is both stdin and stdout and the client closes it with answers unread. Any other failed read of stdin stays an error. Supersedes the rule of [#203](https://github.com/4thlabs/quoll/issues/203) by which every failed read of stdin is one.
- **2026-12-10**, a route that panics answers a 500 ([#209](https://github.com/4thlabs/quoll/issues/209)), as [Errors](#errors) says: quoll catches the panic of the app's code in two places, `endpoint`, which every route goes through, and `sent`, which every stream goes through, so that HTTP, MCP and `Tools::call` get one answer, with nothing in the tools; before, an HTTP connection was closed with no answer, and an agent over MCP waited for ever, as rmcp runs each call in a task that the panic ended. The catch of a cached route's load stays, as that load runs in a task of its own. A panic in a layer that the app puts around quoll's router, or in a `Drop` of the app's, is left to the app. For the `Drop`, this is quoll-cache's rule. Rejected: a guard around the app's stream, which misses a handler dropped by a timeout, and which cannot stop a `Drop` that panics while another panic unwinds from ending the process.

## Stack and crates

- **tokio** for the runtime, **axum** (on hyper and tower) for the server, **reqwest** with **reqwest-middleware** for the client, which also runs in a browser, built for wasm32-unknown-unknown, for a page written in Rust. The nsh example's app is such a page, and a native app from the same source. A TypeScript page goes through the OpenAPI document.
- **serde** and **serde_json** for bodies, **serde_html_form** for forms and queries (it repeats a key for a `Vec`), **schemars** for the JSON Schema of each type, which OpenAPI 3.1 uses as is. Every type a contract names implements `JsonSchema`, whatever the features, as the document is written with neither.
- **syn** and **quote** in the macro.
- The server hands back an `axum::Router`, the client takes a `reqwest_middleware::ClientWithMiddleware`: tower layers and reqwest middleware stay the user's, with no wrapper in between. A `TcpTunnel` reads and writes with tokio's `AsyncRead` and `AsyncWrite`, which `tokio::io::split` and `copy` take. A server in process runs on tokio's runtime: `in_process_on` takes its `Handle`, and `InProcess::runtime` gives it. `client::builder()` and `server::builder()` build them, with quoll's helpers in the order they work in, and give them back: the router with its layers, the `ClientWithMiddleware`.

An application splits into crates by role:

```text
notes/
  api/      notes-api     the contract and its models: quoll, serde, schemars; no tokio, axum or reqwest
  server/   notes-server  notes-api with feature "server": tokio, axum
  cli/      notes-cli     notes-api with feature "client": tokio, reqwest
  web/      TypeScript    vite, and the generator the application chooses: orval and TanStack Query here
```

An app written in Rust is one more crate, which depends on the contract with the feature `client`. In the nsh example it is `app/`, `list-app`, beside `api/` and `server/`: nsh builds it native and for the web, and it calls the contract's own client, with no OpenAPI document and no TypeScript. The app and the server are libraries, and `list/`, `list`, is the example's one binary: `list serve` is the server alone, with no window, and `list window` the app's window, on a server in its process, whose tools it serves as MCP on 127.0.0.1, or on the server that `--server` names. The window is behind the feature `window`, which pulls nsh's platform crate, GTK 4 on Linux: without it, `list` builds and serves on a machine with no display. nsh's own tools make their runner of the app, and never run the binary.

The crate is `quoll`, used from git until it is published; the contract is at its root, `quoll::api!`, `quoll::Response`, `quoll::Error`, which the examples name by their path or import. It has four features. `server` and `client` bring the modules of each side: `quoll::client`, the builder of a client and its middleware, `quoll::server`, the builder of a server and its layers, `quoll::test`, a router served for a test, and `quoll::tools`, the routes as tools for an agent, as [Tools for agents](#tools-for-agents) says. `mcp` adds `server`, and serves the tools of `quoll::tools` as MCP, over HTTP or stdio, on rmcp. `in-process` adds `server` and `client`, and a server that the client of the same process calls with no port, `server::Builder::in_process`, as [The server](#the-server) says: it does not build for wasm32, where `server` does not. What the macro generates for each side compiles only with its feature: the command line never links axum, nor the server reqwest. A contract crate passes them on, `notes-api = { path = "../api", features = ["server"] }`.

Quoll's own crates are five. The dev loop is a crate of its own, outside `quoll`, which no application depends on: it is installed, with `cargo install --git https://github.com/4thlabs/quoll quoll-cli` until it is published.

| Crate | What it is |
|---|---|
| `quoll` | The contract, at its root, and the `server`, `client`, `test` and `tools` modules behind their features. |
| `quoll-macros` | The proc macro behind `quoll::api!` and `quoll::group!`, re-exported by `quoll`, never named. |
| `quoll-cache` | Values kept in memory, loaded once for every reader, fresh then stale, reloaded by time or by event: [Caching](cache.md). |
| `quoll-redact` | `Scrubbed`, the writer that scrubs the logs, which `quoll` re-exports as `quoll::log::Scrubbed`, never named. |
| `quoll-cli` | The binary `cargo-quoll`, a cargo subcommand: `cargo quoll gen`, `dev` and `build`, as [The dev loop](#the-dev-loop) says. |

## The contract

An api is a block read as a route table: the method, the path, then the Rust function it becomes.

```rust
quoll::api! {
    /// Notes, kept per user.
    pub api Api = "/api";

    pub group Auth {
        /// Trades a login for a token.
        POST "/token" => token(login: Form<Login>) -> TokenResponse;
    }

    /// The signed-in user's notes.
    #[auth(Bearer)]
    pub group Notes {
        GET    "/notes?contains={contains}&page={page}"
               => list(contains: Option<&str>, page: Option<u32>) -> Vec<Note>;
        GET    "/notes/{id}"        => get(id: i64) -> Note;
        POST   "/notes"             => create(note: NewNote) -> Created<Note>;
        DELETE "/notes/{id}"        => remove(id: i64);
    }
}
```

### Methods and paths

- `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`, `OPTIONS`.
- One string holds the path below the api's prefix and the query: `"/notes/{id}"`, `"/notes?contains={contains}&page={page}"`.
- A literal segment and a literal key of the query are ASCII letters, digits, `-`, `_`, `.` and `~`, and not `.` or `..`. A key may end in brackets that hold the same or nothing, as another API names its keys: `"/customers/{id}?expand[]={expand}"`, `"/articles?filter[name]={name}&page[size]={size}"`. The client escapes them, `expand%5B%5D=sources`, as a browser's form does, and the server reads them escaped or not.
- Only the api has a prefix, with no parameter. A parameter that routes share goes in each path: `"/repos/{owner}/{repo}/issues"`.
- The operation id is the group and the function, `notes_get`; the OpenAPI tag is the group.
- `///` comments become the OpenAPI summary and description, and the rustdoc of what is generated.
- A large api splits into `quoll::group! { pub group Notes { ... } }` blocks, one group per block and per module, and an api that lists them by their paths: `pub api Api = "/api" { auth::Auth, notes::Notes };` (see Groups across modules).

### Parameters, by name

An argument is matched to the string by its name, not its position. Each one is:

- **a path parameter**: its name is a `{name}` of the path, read by name from its text once percent-decoded, by quoll's text reader through serde, as a header's value is (integers, strings, UUIDs, unit enums);
- **a query parameter**: its name is a `key={name}` of the query; an `Option` may be missing, a `Vec` repeats the key, or is joined into its one value by `#[join(sep)]`;
- **a query struct**: `query filter: NoteFilter`, whose fields are the keys as serde names them; not with a query in the string; a `Vec` field repeats its key;
- **a header**: `header("Last-Event-ID") last: Option<String>`;
- **the body**: the one argument left, on `POST`, `PUT`, `PATCH` or `DELETE` only; JSON, or `Form<T>`, `Text`, `Bytes`. `Bytes` carries its content type, any media type but the three a browser sends to another site without a preflight (`application/x-www-form-urlencoded`, `multipart/form-data`, `text/plain`), which answer 415, as a missing one does.

Any of them may be borrowed by the client, with a `&` on its type: `owner: &str`, `state: Option<&str>`, `labels: &[&str]` or `&[String]`, `query filter: &NoteFilter`, `header("Last-Event-ID") last: Option<&str>`, `note: &NewNote`, `&Form<T>`, `&Text`, `&Bytes`. The server and the document receive the owned type, `String`, `Option<String>`, `Vec<String>`, `NoteFilter`, `NewNote`. An argument with no `&` is taken by value on both sides.

A list that another API reads as one value, `labels=bug,docs`, says so on its argument, with `#[join(sep)]`, its type staying a `Vec`:

```rust
pub group Issues {
    GET "/repos/{owner}/{repo}/issues?labels={labels}&state={state}"
        => list(owner: &str, repo: &str, #[join(",")] labels: Vec<String>, state: Option<State>) -> Vec<Issue>;
}
```

- `#[join(",")]` is `labels=bug,docs`, `style: form, explode: false` in OpenAPI; `#[join(" ")]` is `labels=bug%20docs`, `spaceDelimited`; `#[join("|")]` is `labels=bug|docs`, `pipeDelimited`. No other separator.
- The values are read from text, as a path parameter is. An empty list leaves the key out; a missing key is an empty list, and so is `labels=`.
- The client writes the values escaped, with the separator between them as is. The server decodes the value before it splits it, so that it reads both, and what a generated client writes through `URLSearchParams`. A value cannot hold the separator: the client refuses one, before sending, as it refuses a list of one empty value, which would read as an empty list.
- Only an argument is joined: a `Vec` field of a query struct repeats its key, and a joined field is an open question, #93.

### Fixed headers

An api that asks every request for headers of its own, a version, a media type, says them once, in the contract, which every client of it shares:

```rust
quoll::api! {
    #[server(none)]
    #[header("Accept" = "application/vnd.github+json")]
    #[header("X-GitHub-Api-Version" = "2022-11-28")]
    #[error(GitHubError)]
    pub api GitHub = "";

    pub group Repos {
        GET "/repos/{owner}/{repo}" => get(owner: &str, repo: &str) -> Repository;

        #[header("Accept" = "application/vnd.github.raw+json")]
        GET "/repos/{owner}/{repo}/readme" => readme(owner: &str, repo: &str) -> Bytes;
    }
}
```

- `#[header("name" = value)]` goes on the api, a group or a route, as many as it needs, one per header, and is inherited downward as `#[auth]` is. The value is a string or the name of a `&str` constant, `#[header("anthropic-version" = ANTHROPIC_VERSION)]`, checked at compile time to be a header's value: visible ASCII, with spaces and tabs inside it only. A value that changes at run time, Stripe Connect's `Stripe-Account`, is a route's argument, `header("Stripe-Account")`, or goes through `on_request`, which stays for what belongs to a deployment, a tenant; a signature is a scheme's `write`.
- The nearest to the call wins: the caller's `header("X")` argument, when it gives one, then the route, the group, the api, then quoll's own, the `Accept` of the route's result. Names are compared ignoring case.
- `#[header("X" = none)]` on a group or a route leaves one header it would take; `#[header(none)]` leaves them all, the headers it names beside it being its own, as `#[auth(none)]` then `#[auth(..)]`. A `none` never removes what quoll writes for the route: `#[header("Accept" = none)]` leaves the api's `Accept`, and the route asks for quoll's again. In the api's own block, where the parent is known, a `none` on a header its parent does not fix does not compile, its message on the name, so that a typo is not silent; neither does a `none` on the api, which has no parent. In a `quoll::group!`, a `none` leaves the header where the api that lists the group fixes it and does nothing elsewhere, so that any api may list the group; a route's `none` on a header its group already leaves does not compile there either.
- `Content-Type` is the body's, which a fixed one keeps, adding a parameter: Slack's `application/json; charset=utf-8` on a JSON body. Another media type does not compile, nor does a charset other than UTF-8, which quoll writes its bodies in. One the route takes of its group or its api is left out of a request with no body; a route's own on a route with none does not compile, nor does any on a `Bytes` body, which carries its content type.
- A fixed header is refused where an argument's would be, the headers quoll or HTTP writes, but `Content-Type`, and on a route that takes a scheme, the header that carries its credential, `Authorization`, a header scheme's, `Cookie` beside a cookie scheme: the client's middleware sends it.
- The values are read at run time, as the prefix is: a group of another block, a `quoll::group!`, takes the fixed headers of the api that lists it, which checks at compile time that the `Content-Type` they take keeps their bodies' media types, and that they carry no credential of their schemes, its message on the group in its list. What they leave is not checked: a `none` does nothing where the api does not fix the header.
- The server does not check them, on a contract of quoll's. The OpenAPI document describes each header a route sends as a header parameter with `const`, not required, so that a generated client does not ask its caller for it, but `Accept`, `Content-Type` and `Authorization`, which OpenAPI describes otherwise, and a header an argument of the route reads, which the argument describes.

### Fixed fields of the body

An api that tells two answers of one method and path apart by a field of the body, Anthropic's `"stream": true`, says it in the contract, on each route:

```rust
#[auth(ApiKey)]
pub group Messages {
    #[body("stream" = false)]
    POST "/messages" => create(request: MessageRequest) -> Message;

    #[body("stream" = true)]
    POST "/messages" => stream(request: MessageRequest) -> Events<StreamEvent>;
}
```

- `#[body("name" = value)]` goes on a route, one per field, each named once; the value is a bool, a number or a string, a negative number written `-1`. A route with no body, a `Text` or a `Bytes` body, does not compile: the fields go in a body that serializes as a struct or a map, its JSON or a `Form<T>`.
- The client writes the body through a `Serialize` adapter that adds the fields at the top of the struct or the map `T` serializes as, or that an `Option` or a newtype holds, before `T`'s own, and leaves out a field of `T` of the same name: the contract wins, as with `#[header]`. The route's codec writes the whole, with no intermediate value, so that any self-describing serde format takes them; the length the format is given is exact, counted by a first pass over `T` that serializes none of its values, as MessagePack and CBOR write it, so that the `Serialize` of `T` gives the same at each pass, as a derived one does. A `T` that serializes as anything else, a list, a number, an enum's variant under its name, is refused when it is sent, a misuse error, before the request.
- The server reads the same bytes twice: once for the fixed fields alone, which picks the route, then into the handler's `T`, which ignores them. A body holds a route's fields when each is there once, of its value; one that does not read as them, a mistake of syntax or a field of another type, answers 400 with the format's message, once the route has authenticated the request. A `T` with `#[serde(deny_unknown_fields)]` refuses them: the server answers the 400 of a body that does not read as `T`, whose message names the field.
- Two routes of one method and path are allowed when a field both fix has two values of one kind, numbers compared as numbers: `true` and `false`, `1` and `2`, but not `true` and `"true"`, which a form writes alike. Otherwise, or when one of them fixes none, they do not compile, whichever blocks their groups come from. Such routes read the body, within its limit, before either authenticates, as it picks the route: a body that holds the fields of none, or does not read as them, answers one 400, which names no route nor field, as the request is not authenticated yet. A content type none of them reads answers 415, naming the media types they read; one they read with a parameter they refuse, a form's charset other than UTF-8, is refused by the first route that reads it, with its message. A route alone on its method and path checks its fields after it authenticates, as it reads its body, a body without them a 400 that names them.
- The OpenAPI document describes a route's fields as `const` properties of its body, required: an `allOf` of the schema of `T` and of an object that holds them. Two routes of one method and path are described later, as one operation with a `oneOf` and a `discriminator`: until then, they compile only in an api with no document, `#[server(none)]` or `#[openapi(none)]`, or in a `quoll::group!` that says one of them.

### Results

| The route returns | Status | On the wire |
|---|---|---|
| nothing (no `->`) | 204 | no body |
| `T` | 200 | JSON |
| `Created<T>` | 201 | JSON |
| `Accepted<T>` | 202 | JSON |
| `Text` | 200 | `text/plain` |
| `Bytes` | 200 | its content type, `application/octet-stream` by default |
| `Events<T>` | 200 | server-sent events, one JSON value each |
| `JsonLines<T>` | 200 | one JSON value per line |
| `ByteStream` | 200 | bytes as they come, of its content type, `application/octet-stream` by default, with a `Content-Length` when it has a length |
| `TcpTunnel` | 101, the other api's | the connection switched to `tcp`: bytes both ways, raw; in a contract with `#[server(none)]` alone |

The status is the one of this table, unless the handler gives its `Response` another, a success or a redirection (see The server). On the client, a `Created<T>` or `Accepted<T>` route returns the `T`. A `Bytes` result is read whatever its content type, which it keeps; with none, it is `application/octet-stream`. A `Text` result is read from `text/plain` in UTF-8 only. A `JsonLines<T>` result is read from `application/jsonl`, `application/x-ndjson`, `application/x-jsonlines` and `application/json`, which some APIs send their lines as, the Docker Engine API among them, asked for last, `application/json;q=0.5`; the server sends `application/jsonl`.

`Events<T>` and `JsonLines<T>` are one type on both sides: the server builds one from a `Stream` of values, the client gets a `Stream` of `Result<T>`. A failure after the 200 ends an `Events` stream with an `event: problem`, whose data is the problem, which the client reads as that error; the client reads every event that has data, whatever its name. An `Events` answer opens with an empty comment, `: `, sent with its head before the handler's stream gives anything, so that a proxy that holds the head of an answer until its first bytes, as Vite's does, lets it through at once: the client sees the stream open before its first event, and skips the comment as it skips every comment. `JsonLines` and `ByteStream` have no comment to send: such a proxy holds their head until their first line or chunk. A server of `server::builder()` told to stop ends each `Events` stream in flight cleanly, after the event it is sending; a `JsonLines` or a `ByteStream` runs on until the grace has passed, then is cut, which the client reads as an error (see The server).

`ByteStream` is one type on both sides too, for bytes that are not JSON and come as they are made, a process's output or a live feed: the server builds one from a `Stream` of chunks, `Vec<u8>`, with `new` or `try_new`, of its content type, `with_content_type`, sent with `nosniff` as `Bytes` are; the client asks for `*/*`, reads an answer of any content type, which `content_type()` gives, and gets a `Stream` of `Result<Vec<u8>>`, the chunks as they come. A `ByteStream` given a length, `with_length(n)`, the size of a file, is sent with `Content-Length: n` rather than in chunked encoding, and the server holds the chunk that brings the bytes to `n` until the stream ends: one that gives more, ends before or fails is logged and cut before its last bytes, which the client reads as an error. A length of 0 sends an empty body, whatever the protocol, the stream dropped unread. `length()` gives the bytes still to come on both sides, the length less each chunk read, on the client from the answer's `Content-Length` as hyper frames the body, `None` without one or on an answer it decodes: a handler that returns a client's stream, partly read, sends the length of what is left, and one read past its length, which leaves it at 0, is answered with a 500, logged. A `HEAD` is axum's, as for any route, with the `Content-Length` and no body. It is a stream as the others are: `timeout` bounds its head alone, which `retry` tries again, `compression()` leaves it out, dropping the client's stream closes the connection, and a failure after the 200 cuts the body short, as JSON Lines have it.

`TcpTunnel` is the connection a `101 Switching Protocols` switches to `tcp`, as the Docker Engine API answers `exec` and `attach`: the client only, quoll's server opening no tunnel yet, so that the route compiles in a contract with `#[server(none)]` alone. Its request sends `Connection: Upgrade` and `Upgrade: tcp`, after the fixed headers, and `Accept: */*`, through every middleware of the client. The 101 is its result, checked strictly: its `Upgrade` names `tcp` alone, the case ignored. Then the tunnel reads with tokio's `AsyncRead` and writes with its `AsyncWrite`, over TCP or a Unix socket; `shutdown()` closes the half it writes, which the other end reads as the end of its input, and dropping it closes the connection. `content_type()` gives the content type of the 101, `application/octet-stream` without one, as for a `ByteStream`. It is a stream as the others are: `timeout` bounds the 101 alone, and the tunnel has no deadline. After the 101, a failure is a `std::io::Error` of a read or a write. A server of it comes later, as `TcpTunnel::serve(|io| async move { .. })`, a handler that may refuse before the 101.

### Groups across modules

```rust
// notes.rs
use quoll::Created;
use crate::{Key, NewNote, Note};

quoll::group! {
    /// The signed-in user's notes.
    #[auth(Bearer | Key)]
    pub group Notes {
        GET  "/notes/{id}" => get(id: i64) -> Note;
        POST "/notes"      => create(note: NewNote) -> Created<Note>;
    }
}

// lib.rs
mod auth;
mod notes;

quoll::api! {
    /// Notes, kept per user.
    pub api Api = "/api" { auth::Auth, notes::Notes };

    /// The key of an operator's scripts.
    pub scheme Key = header "X-Api-Key";

    #[auth(Key)]
    pub group Admin {
        GET "/admin/stats" => stats() -> Stats;
    }
}
```

- A `quoll::group!` holds one group, written as in an api, which becomes the same items in its module: `NotesServer`, `Notes` and `NotesClient`. It has no prefix, no api and no scheme of its own.
- The api lists its groups by their paths, after its prefix: their routes are under its prefix, their services fields of `ApiServices`, their clients methods of `ApiClient`, their routes in its document. Paths are the usual form. A group named alone, `{ Notes }`, is one in the api's module or block, or brought by a glob import, `use notes::*;`, which brings its items; otherwise rustc finds no descriptor of the group, `__QuollGroupNotes`, for the name, an error on it. The groups of the list come first, then the ones the api's block writes, which may sit beside them.
- A `quoll::group!` takes the fixed headers of the api that lists it, `#[header(...)]`, values read at run time; any api may list it, a `none` of the group's doing nothing where that api does not fix the header (see Fixed headers).
- Schemes are declared in the api alone. A `group!` names one by its path, `#[auth(crate::Key)]`, or by an import, as any type implementing `Scheme`: the rule that names a declared scheme alone holds in the api's block.
- The api reads the routes of a group through a hidden descriptor the group writes, `__QuollGroupNotes`, by type, and checks them at compile time against its own and those of its other groups: one method and path, one path with its parameters named otherwise in an api that serves, one operation id, a group less visible than its api, a declared scheme less visible than a group that takes it, two schemes of a route that read one place, an argument that reads the credential of a scheme its route takes. A scheme says by its type whether it is a declared one, with its place, its visibility and whether it checks the origin of a request: a scheme of the application's of a declared scheme's `NAME` is not taken for it. The error points at the group in the api's list. A group the api's block writes goes through the same generator, its mistakes still pointed at their tokens; one that takes a scheme of another block, which the macro knows by its type alone, has what its arguments and its fixed headers read checked so too, the error on its name.
- The api reaches the items of a group it lists through the group's descriptor, never by their paths: `ApiClient::notes` returns `<__QuollGroupNotes as Called>::Client` and `Api::router` takes a service that the descriptor serves, their docs naming `notes::NotesClient` and `notes::NotesServer`; a group of the api's block, which has the api's sides, is named as it is written.
- A group may be listed by two apis: each serves it, calls it and describes it under its own prefix.
- A `group!` has an OpenAPI document, for which its types implement `JsonSchema`, unless it says `#[openapi(none)]` or `#[server(none)]`; an api with a document lists only groups that have one.

### One side

A contract has a server side and a client side, each written when `quoll` has its feature. Cargo builds `quoll` once per binary, with the features of all its dependents, so that in an application that serves its own api and calls another, every contract would have both. The api says which side its contract does not have, whatever the features:

```rust
quoll::api! {
    /// The Docker Engine API, which the application only calls.
    #[server(none)]
    pub api Docker = "/v1.47";

    pub group Containers {
        GET "/containers/{id}/json" => inspect(id: &str) -> ContainerInspect;
    }
}
```

- `#[server(none)]`, for an API that is only called: no server trait, no `ApiServices`, no `Api::router`, and no OpenAPI document, which describes what is served. Implementing `NotesServer` or calling `Api::router` is rustc's own error, that it cannot find the item. Its types need what the client reads and writes alone: `Serialize` on what it sends, `Deserialize` on what it reads.
- `#[client(none)]`, for an API that is only served, a webhook receiver: no client trait, no client, no `Api::client`, and no `#[error(E)]`, which only a client reads. Its document stays, unless it also says `#[openapi(none)]`. A fake of `Notes` or a call of `Api::client` is rustc's own error, that it cannot find the item.
- Neither: both sides, each behind its feature.
- A `group!` says it on its group, the groups of an api's block having the api's sides. An api lists only groups that have each side it has; a group may have a side the api does not, which that api leaves out.
- A contract with no document names each type of its arguments and results whatever the features, so that its crate, built with neither, uses each import it names.
- Two schemes of different types and one `NAME` from two blocks, which the macro cannot compare, make `Api::openapi()` panic with a message that names them: the snapshot test of the document catches it.

## Authentication

The contract says which authentication a group or a route takes; the server says how a credential becomes a caller, and which type that caller is. The contract names no type of it: the caller lives on the server.

```rust
#[auth(Bearer)]
pub group Notes {
    GET "/notes/{id}" => get(id: i64) -> Note;
}
```

```rust
// server
impl Authenticate<Bearer> for App {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        self.sessions.user(&token).ok_or_else(|| Error::unauthorized("unknown or expired token"))
    }
}

impl NotesServer for App {
    async fn get(&self, user: &User, id: i64) -> Result<Response<Note>> { ... }
}
```

| On a group or a route | The handler receives | Without a valid credential |
|---|---|---|
| `#[auth(Bearer)]` | `&Caller` | 401 |
| `#[auth(Bearer \| Key)]` | `&Caller`, from whichever credential the request carries; both schemes give the same type | 401 |
| `#[auth(Bearer, optional)]` | `Option<&Caller>` | none without a credential, 401 with a wrong one |
| `#[auth(Bearer, scopes("repo"))]` | `&Caller` | 401, or 403 when the caller lacks a scope |
| `#[auth(none)]` on a route | nothing | the route leaves its group's authentication |

- The caller comes after `&self`, before the route's own arguments, in the server's trait only. A route's attribute replaces its group's.
- `#[auth(Bearer | Key)]` tries the schemes in the order written, up to four: the first whose credential the request carries decides, and a wrong one is refused with its error, the next not tried. A request may carry two credentials, a session cookie beside a token: neither is refused for the other. A 401 carries one `WWW-Authenticate` per scheme of the route, in that order.
- `optional` gives `None` for a request with no credential of any of its schemes; a credential that is malformed or that `authenticate` refuses is answered as on any route.
- A service whose group takes `Bearer` implements `Authenticate<Bearer>`: the server's trait requires it, so a service that cannot authenticate does not compile. Its `authenticate` runs before the handler, and its error answers its own status: 401 for an unknown or expired credential, 403 for a caller refused, 500 for a failure of the service, logged, so that a client does not drop a valid token when the store is down.
- With scopes, the caller implements `quoll::Scoped`, and the router answers 403 before the handler, after `authenticate` and before the path, the query and the body are read, when the caller lacks one of them: a route needs every scope it names, `scopes("repo", "admin")` both. `optional` with `scopes` does not compile: a request with no credential has no scope to check. OpenAPI lists each route's scopes.
- The client's trait has no caller: its middleware sends the credential.

An implementation writes `authenticate` as an `async fn`, as the server above does.

```rust
pub trait Authenticate<S: ServerScheme>: Send + Sync + 'static {
    type Caller: Send + Sync + 'static;

    fn authenticate(&self, credential: S::Credential) -> impl Future<Output = Result<Self::Caller>> + Send;
}

pub trait Scoped {
    fn has_scope(&self, scope: &str) -> bool;
}
```

### Schemes

A scheme is a type implementing `quoll::Scheme`, its name, and one side or both: `quoll::ServerScheme`, how a server reads its credential, answers without one and describes it, and `quoll::ClientScheme`, how a client writes it.

```rust
pub trait Scheme: 'static {
    const NAME: &'static str;
}

pub trait ServerScheme: Scheme {
    type Credential: Send + 'static;

    const CHALLENGE: HeaderValue = HeaderValue::from_static(Self::NAME);

    fn read(request: &http::request::Parts) -> Result<Option<Self::Credential>>;
    fn openapi() -> SecurityScheme;
}

pub trait ClientScheme: Scheme {
    type Secret: Send + Sync + 'static;

    fn write(secret: &Self::Secret, request: &mut quoll::auth::Outgoing<'_>) -> Result<(), quoll::auth::Unsendable>;
}
```

- `#[auth(X)]` asks of `X` the sides of its api: both by default, `ClientScheme` alone with `#[server(none)]`, `ServerScheme` alone with `#[client(none)]`, and in a `quoll::group!` the sides of the group, whatever api lists it. The api checks it in a constant spanned on the scheme, whatever the features, and the message names the trait to implement or the `#[client(none)]` or `#[server(none)]` to write. `Bearer` and `Basic` implement both, and a declared scheme the sides of its api.
- `NAME` is what `quoll::Route::schemes()` holds and what OpenAPI names the scheme; `CHALLENGE` is the `WWW-Authenticate` of a 401, a constant, which the macro evaluates for each scheme a route takes, so that one that is not a header's value does not compile. The credential is `Send`, as `authenticate` holds it across an `await`. `openapi` describes the scheme in the document, with no default: `SecurityScheme::bearer()`, `basic()`, `http(name)`, `header(name)`, `cookie(name)`, `query(name)` or `openid(url)`, `.with_description(text)`. The crate's schemes and the declared ones give theirs, a declared one with its `///` as the description. A scheme an api only calls has no `openapi`: `#[server(none)]` has no document.
- `Secret` is what `client::key::<S>(secret)` is given, and `write` puts it on each request whose route takes the scheme. The two types differ where a signature does: the server reads the signature, and the client is given the key it signs each request with. `Outgoing` reads the request's method, path, query and body, and writes with `header(name, value)`, `authorization_token68(scheme, token)`, `authorization_params(scheme, &[(name, value)])`, `cookie(name, value)` and `query_pair(key, value)`, each value checked as the server would read it, each header marked sensitive. `authorization_params` writes each value as a quoted-string, `"` and `\` escaped as RFC 9110 says. A value the server would not read is an `Unsendable`, which fails the call before it is sent, and holds a `&'static str`, so that it never shows the credential. `Outgoing::new(method, path, query, body)` makes one for a test, which reads what was written with `added_headers()`, `added_cookies()` and `added_query()`.
- `quoll::auth` holds the helpers of RFC 9110's grammar of `Authorization`, so that no scheme re-implements it. `auth::authorization(&parts, "MediaBrowser")` gives the `Credentials` of that auth-scheme, compared without case: `None` for a request with none of it, a 401 when another `Authorization` is beside it. `Credentials::token68()` gives the token68, and `param("Token")` the value of an `#auth-param`, its name compared without case, blanks allowed, a token or a quoted-string unescaped, the other params ignored, and a 401 when the list is malformed or the param is given twice; `as_bytes()` gives the rest, raw. `auth::is_token` and `auth::is_token68` check the RFC's two words. `Bearer` and `Basic` read through them.
- `read` gives `None` for a request with none of its credential, leaving to another scheme an `Authorization` header of another scheme, and a 401 for one of its own that is not well formed. Its detail never shows the credential.
- Given by the crate: `Bearer`, whose credential is the token, a `String`; and `Basic`, whose credential is a `quoll::BasicCredential { user, password }`, read from the base64 of `user:password` in UTF-8, and whose `Debug` hides the password. `Basic` challenges with `Basic realm="api", charset="UTF-8"`, which makes a browser open its own login window: a route the web page calls takes another scheme.
- Declared in the contract, with a name and a visibility: `pub scheme Key = header "X-Api-Key";`, `pub scheme Session = cookie "session";`, `pub scheme Token = query "token";`, `pub scheme Login = openid "https://accounts.example.com/.well-known/openid-configuration";` (a bearer token on the wire, described as OpenID Connect, whose challenge is `Bearer`; quoll checks no token, `authenticate` does). Each becomes a type of that name implementing `Scheme` and the sides of its api, whose credential and secret are a `String` and whose name is its own: the server implements `Authenticate<Key>`, and the client sends it with `client::key::<Key>(value)`. A header or a query key given twice is a 401, as is an empty one. A header scheme's credential is a header of its own, which reqwest, as curl and `fetch`, keeps on a redirect it follows to another host, where it strips only `Authorization`, `Cookie` and `Proxy-Authorization`: a client that sends one follows redirects with `client::redirects(n)`, which sends each hop through the middleware after it, on a reqwest client that follows none. Of a cookie given twice, as a browser holding it for two paths sends it, the first that is not empty is read, the one of the longest path (RFC 6265); an empty one is none, as a cookie cleared by the application. A route that takes a query scheme has no other value of its key: the macro refuses one in the route's string, and a query struct has no field of that name, which the macro cannot see.
- A cookie travels with a request that a page of another site has a browser send, with no preflight for a form or text. A request that carries the cookie of a cookie scheme, with a method other than `GET`, `HEAD` or `OPTIONS`, is answered 403 unless its `Sec-Fetch-Site` is `same-origin` or `none`, or, from a browser that sends none, its `Origin` is its `Host`, compared as origins: one host, and one port, the default of the origin's scheme where either leaves it out. A request with neither header comes from no browser and passes. Behind a reverse proxy, the proxy passes the browser's `Host`, `proxy_set_header Host $host` in nginx; `X-Forwarded-Host`, which anyone may send, is not read. Only the server's own origin is trusted for now: trusted origins come later. The application sets the cookie `SameSite=Lax` or `Strict`, `HttpOnly` and `Secure`, a second defense that does not cover a page of the same site, and names it with the prefix `__Host-`, which a subdomain cannot set.
- Any other is a type of the application implementing `Scheme` and the sides its api needs, as an HMAC signature or the format of another API's key, named in `#[auth(...)]` as the others are, by its path: `#[auth(crate::auth::Hmac)]`. quoll checks no place for it: two schemes of an alternative that read one header, or an argument that reads its credential, are the application's to avoid.

## What the macro generates

Nothing is written to disk: the macro runs as rustc compiles the contract, and its code is compiled in place. `cargo expand` or rust-analyzer's "Expand macro recursively" show it; `cargo doc` shows what is generated, with the contract's comments.

| Item | For | What it is |
|---|---|---|
| `trait NotesServer` | server | one method per route, with the caller its authentication gives, returning a `quoll::Response` |
| `struct __QuollGroupNotes` | both, and neither | hidden: the routes of the group, which the api that lists it reads |
| `trait Notes` | client | one method per route, returning a `quoll::Call`, implemented by the client and by fakes in tests |
| `struct ApiServices` | server | a field per group: its service |
| `Api::router` | server | an `axum::Router` from an `ApiServices` |
| `Api::client`, `Api::client_with` | client | `api.notes()` is a `NotesClient`, implementing `Notes`; `Api::client` takes an `impl client::Served`, a URL or a server in the process, and `client_with` a `&str` |
| `impl client::Contract for Api` | client | what `client::builder().build::<Api>(url)` builds the client with |
| `Api::openapi` | both, and neither | the OpenAPI 3.1 document; none with `#[openapi(none)]` or `#[server(none)]` |
| `struct Key`, ... | both | each scheme the contract declares, with `ServerScheme` when the api serves and `ClientScheme` when it calls |

A contract with `#[server(none)]` has none of the items for the server, whatever the features, and one with `#[client(none)]` none of the items for the client, nor any item under their names, which stay the application's (see One side).

The generated code stays thin and calls the crate, compiled once. A client method, for `GET "/notes/{id}" => get(id: i64) -> Note`:

```rust
impl Notes for NotesClient {
    fn get(&self, id: i64) -> impl quoll::Call<Note> {
        // The macro writes the call: the api's prefix and fixed headers, read at run time, as a group may be listed
        // by two apis, the path with its segment, then the call that sends the request and reads its JSON once
        // awaited, through `quoll::__private`.
    }
}
```

A server trait's method returns `impl Future<Output = quoll::Result<quoll::Response<Note>>> + Send`, which axum needs; an implementation writes `async fn`. A client trait's returns `impl quoll::Call<Note>`: a fake writes `fn get(&self, id: i64) -> impl quoll::Call<Note>` and an `async move` block, as an `async fn` there compiles but makes rustc warn `refining_impl_trait`, which `-D warnings` refuses. A client trait's method takes an argument the contract writes `&X` as it is written, and the server trait's takes its owned type: for `get(owner: &str)`, a fake writes `fn get(&self, owner: &str) -> impl quoll::Call<Repo>`, its `async move` reading `owner`, and a handler `async fn get(&self, caller: &User, owner: String)`.

## The server

- A service implements the server trait of its group; one type may implement several.
- Every handler returns `quoll::Result<Response<T>>`, `T` the route's value: `Note` for `-> Note`, `-> Created<Note>` and `-> Accepted<Note>`, `()` for a route with no result, the stream for a stream. `Ok(Response::new(note))` answers the contract's status, `.header(name, value)` adds a header, after those of its name, a `Location` as any other, and `.with_status(Status::..)` gives a success or a redirection in place of the contract's: a `PUT` that answers 201 when it creates and 200 when it replaces, a 304 Not Modified, a 206. `quoll::Status` holds a `2xx` or a `3xx` alone, `TryFrom<StatusCode>` refusing the others with an `InvalidStatus`: an error's status is an `Err(quoll::Error)`, which answers its problem. A 204 or a 205, `Status::NO_CONTENT` and `Status::RESET_CONTENT`, a `quoll::NoContent`, is given to a value that may be empty alone, `()`, an `Option<T>`, a `Text`, `Bytes` or a stream, whatever the result wraps it in, an `Accepted<()>` or a `Created<Option<Note>>` among them, and does not compile on a value that must be one, a `Note` of `-> Note`, `-> Created<Note>` or `-> Accepted<Note>`, its message saying to write an `Option`. A 204, a 205 or a 304 is answered without its body, which the `Response` still holds, and without the headers that describe one.
- A handler's header replaces one quoll puts of its name, a stream's `Cache-Control`; a name or a value that is not one, and a `Content-Type`, a `Content-Length` or a `Transfer-Encoding`, which quoll writes from the result, answer 500, logged without the value; a `ByteStream` gives its length with `with_length`.
- A service of a group with authentication also implements `Authenticate` for its schemes (see Authentication).
- `ApiServices` has one field per group: a missing one does not compile.
- A service is `Send + Sync + 'static`; the router holds it in an `Arc`. Its state is its own fields: there is no axum `State` to thread through.
- `server::builder()` serves the router: `.with(layer)` for quoll's layers and any tower layer (see Middleware), `.serve("0.0.0.0:8080", router)` binds an address, a `&str` or a `String` whose host is looked up without blocking, or a `SocketAddr`, and serves, `.serve_on(listener, router)` serves a listener bound already, a `TcpListener` on port 0 or a `UnixListener`. Each returns an `std::io::Result<()>`, an error when the address cannot be bound or the signals cannot be listened to. A connection whose stream is tokio's `TcpStream`, as a `TcpListener` accepts, gets `TCP_NODELAY`, with no option, and so does one of `quoll::test::spawn`: the server sends each chunk a handler gives as soon as it is given, so its latency matters more than coalescing, and with the client's delayed ACK Nagle's algorithm would hold each small chunk for about 40 ms. A connection where it cannot be set is served all the same, logged at `DEBUG`. A listener whose stream wraps a TCP stream, TLS or another wrapper, sets the option itself, and a router served otherwise, by `axum::serve`, does not get it.
- It serves until Ctrl-C, or `SIGTERM` on Unix, which `docker stop` and Kubernetes send, or the future given to `.shutdown(signal)`, `std::future::pending()` for never. Told to stop, it accepts no more connections and returns once the requests it serves have ended, or after its grace, 5 s, `.grace(duration)`, or at a second Ctrl-C or `SIGTERM`. Then it logs at `WARN` that connections were left open, and returns `Ok` all the same: they end with the runtime, as `main` returns, and their handlers may run until then. Ctrl-C and `SIGTERM` stay tokio's once it has returned, their default action not given back.
- Told to stop, it ends the `Events` streams in flight at once, before the grace runs: each ends after the event it is sending, as when the handler's stream ends, so that the client, and any proxy between, reads a clean end rather than a connection cut. It ends with nothing more, no `event: problem`: a stop is no failure, and the client reads it as it reads any end. `EventSource` follows it by connecting again, which brings the stream back only where the server, or a proxy before it, answers that request with a 200: one that answers a 5xx, as Vite's proxy does while the server restarts, closes the `EventSource` for good. A stream that ends at a stop cannot be told from a finite one that completes, a feed of progress: a mark of the end by a stop is the open question of [#70](https://github.com/4thlabs/quoll/issues/70). An `Events` stream whose handler returns once the server is told to stop, or that opens then, ends at once: a 200 with an empty body, read as a clean end. A router served otherwise, by `axum::serve` or `quoll::test::spawn`, leaves its `Events` to run until their connection closes.
- A `JsonLines` or a `ByteStream` in flight is not ended: a clean end would make a finite one with no length, an export or a file in chunked encoding, cut by the stop look complete, and a `ByteStream` with a length is read as cut either way. It runs on as any request the server serves, until the grace has passed, then is cut with its connection as the runtime ends, which the client reads as an error. What a `JsonLines` or a `ByteStream` should say of a stop, an error, a clean end or a choice per route, is open: [#70](https://github.com/4thlabs/quoll/issues/70).
- A connection is cut once 60 s have passed with no write of an answer that its socket takes, as nginx's `send_timeout`: `.send_timeout(duration)` sets the bound, `.without_send_timeout()` leaves such a connection open. The clock runs only while a write waits, from the moment the socket refuses bytes, the kernel's buffers full, until it takes some again. The kernel says there is room in large steps, once a good part of its send queue has drained, not at each byte the client reads: a reader is kept when it frees a good part of the queue within the bound. On a real link the queue follows the link's rate and stays small; on loopback it may grow to several MiB. A stream with nothing to send runs no clock, the keep-alive comments of an `Events` too small to fill the buffers. Every write of an HTTP/1 connection is bounded, the head, a large body and a stream alike, and of an upgraded one, which is what quoll serves; a stream of HTTP/2, which an application gets by turning on axum's `http2`, waits on its window of flow control rather than on the socket, and is not bounded. The cut fails the write: hyper closes the connection and drops the answer's body, and the handler's stream, as on a disconnection, which the handler cannot tell from it; the client reads an error, never a clean end. A connection whose stream is tokio's `TcpStream` is reset, `SO_LINGER` 0, so that the kernel drops at once what it holds for the client; any other is closed. Each cut is logged once at `INFO`, with the client's address and the bound, out of the request's span. `quoll::test::spawn` has the same bound; a router served otherwise, by `axum::serve`, has none. A stalled stream left to the runtime after the grace is cut by the bound later, if the runtime still runs.
- `.into_router(router)` gives the router with its layers, for an application that serves it itself, or `quoll::test::spawn`.
- `.in_process(router)` serves the router in the process, with the feature `in-process`. A desktop app or a command line that holds its server then needs neither a second binary nor a port: a port of localhost is open to every process of the user, and to the pages of a browser. It serves tests with no port too. It returns an `std::io::Result<server::InProcess>`, an error when its runtime cannot be made. The server takes the place of the address: the client takes `&server` in the place of its URL, `Api::client(&server)` or `client::builder().build::<Api>(&server)`, and there is no second builder of a client. The contract, the client and the router do not change, and the layers, the page, authentication, validation and streams work as over HTTP.
  - The server is the last middleware of the client's chain, by its place in the builder, whatever the order of `with`: every middleware of the client runs before it, and no request reaches the network. Its URL is `http://in-process.invalid`, never looked up. A request to another origin, as a redirect to another site, fails before the router sees it, as the server answers its own origin alone. A chain with no `redirects` gets `redirects(10)` at its place, so that the client follows redirects as reqwest does over the network. The middleware applies the request's deadline itself, to the head and to the body, as reqwest's `execute` does, which is never reached: `client::timeout` and `Call::timeout` fail a slow call with `Timeout`. What only a connection gives does not come: a route `-> TcpTunnel` fails with an error that says a tunnel needs a connection, and the settings of reqwest's own client, its proxy, its TLS and its redirect policy, do not apply.
  - It runs on a tokio runtime of its own, whose threads are named `quoll-in-process`, or on a runtime given, `.in_process_on(handle, router)`, which cannot fail, as `serve_on` stands beside `serve`. The handlers and the streams of their answers run there, never on the caller's threads, so that a handler never holds the thread of a UI or the runtime of a command line. The caller needs no tokio runtime: on a thread that has none, the waits of the client, its deadlines, `retry` and `follow`, are timed on a thread of quoll's own, `quoll-clock`, started by the first of them. Each call is a task of that runtime: a call given up stops its handler, and an answer dropped stops its stream, even a quiet one, as a closed connection does. The chunks of a body cross on a channel of 16. A handler or a stream that panics is an error of the call, never a clean end. `server.runtime()` gives the runtime, for a task of the app's beside the server, as the MCP endpoint of the same router. The router is a `Router`, with no closure: a background task is the app's, spawned once the server is made.
  - `server.stop().await` is a clean stop, with the builder's grace, 5 s unless `.grace(duration)` says otherwise. A call that begins after it fails with an error of the kind `Middleware`, which `retry` does not try again, whose source says that the server of this process is stopped. The `Events` in flight end, as at a shutdown. The other calls and streams are waited for up to the grace, then cut, which is logged at `WARN`. Its own runtime then ends without waiting, and a runtime given is left running, with every task of the app's. The grace is timed on the server's runtime, so that the stop is awaited on any executor, except on the server's own runtime, which ends with it and cuts the task that awaits the stop. A stop whose future is dropped once it has begun, by a timeout or a `select!`, still cuts at the end of the grace: the task that times the grace does the cut.
  - The server lives as long as its last holder: the server, a client of it or one of their clones, or the body of an answer, so that a stream outlives its client. Dropped with no stop, it cuts every call and every stream at once, with no grace, and ends its own runtime without waiting, so that a drop on a thread of a tokio runtime does not panic.
  - `.shutdown(signal)`, `.send_timeout(duration)`, Ctrl-C and `SIGTERM` do not apply: the app stops the server. The page's directory is not checked for an `index.html`, as `in_process_on` cannot fail and the check reads the disk.
- `.page(dir)` serves the page a bundler builds, `web/dist`, at every path the router does not serve. The page and the api share one origin. The directory is read at each request, relative to the directory the server runs in, so a new page needs no new build of the server. `serve` and `serve_on` refuse to start when it has no `index.html`. `.page(..)` replaces the router's fallback. The files are served by tower-http's `ServeDir`, with thin layers around it.
  - `ServeDir` sends the file of a path, with the content type of its extension, `Last-Modified` and its 304, `Range` and `HEAD`. `/` sends `index.html`, a directory that holds an `index.html` sends it, and such a directory asked without its final `/` is a 307 to the path with it, with its query. A directory that holds none is no file, with or without its final `/`. It refuses `..`, an absolute path and the reserved names of Windows.
  - A path that is no file answers `index.html`, `no-cache` and with `Vary: Accept`, to a `GET` or a `HEAD` whose `Accept` holds `text/html` of a weight above 0: a browser asks for a page so, and a script, a style, an image or a `fetch` does not, `*/*` alone not counting. `/users/jane.doe` reloaded is the page. Any other request is a problem 404 with `Vary: Accept`, as `index.html` would be read as a script or a style. Under `/.well-known/`, told by the decoded segments, `/%2Ewell-known/` among them, a missing file is always a problem 404. A method other than `GET` and `HEAD` is a problem 405, with `Allow: GET, HEAD`.
  - A filter runs before `ServeDir`. It finds the file `ServeDir` will open as `ServeDir` does, from the decoded segments: a directory's `index.html`, which `ServeDir` opens with the final `/` and redirects to without it, the file of the path whatever its final `/` otherwise. A directory that holds no `index.html` is answered as no file, without `ServeDir`, which would redirect it. It refuses with a problem 404 a hidden segment, whose name begins with a `.`, `/.env` or `/.git/config`, but a first `.well-known`; an empty segment, but at the ends, as `ServeDir` would redirect `//evil.example` to `//evil.example/`, another host; and a path that is not UTF-8 once decoded, with a detail of its own. It reads the real path of the file, or of the directory's `index.html`, and of each compressed copy `ServeDir` may send: one out of the directory, or with a hidden component below it, a link to `.git` or a short name of Windows, `GIT~1`, refuses the request. A link swapped in between the filter and `ServeDir`'s read is not seen, which only someone who can write in the directory can do. It opens none of them. A file whose time no HTTP date holds, before 1970 or from the year 10000, on which `ServeDir` panics, is a problem 500 that names it. A file the server cannot read, as one of the wrong permissions, is no file, as for `ServeDir`: it gets `index.html` or a problem 404.
  - A file Vite names by its hash is `Cache-Control: public, max-age=31536000, immutable`. Its name has the shape of a hash, a `-`, eight characters of base64url and a `.`, as `index-BXa3kD9f.js`. With `.vite/manifest.json` in the directory, which Vite writes with `build.manifest`, the manifest names it too, among the `file`, `css` and `assets` of its chunks, or names the file it is the `.map` of. The manifest is read again when its length, its time, or on Unix its inode or the time its inode changed, change, and one that does not read is logged at `WARN` with its error, the rule of no manifest then holding. With none, the file is under `assets/` and its eight characters hold a digit: a word holds none, so `assets/logo-Darkmode.svg` is not kept a year, but neither is a hash with no digit, about a quarter of Vite's. Every other file, `index.html` among them, is `no-cache`.
  - `index.html` is checked again by its `Last-Modified`, as every other file. A build that fixes the times of its files, `SOURCE_DATE_EPOCH`, gives `index.html` a new time: otherwise a browser keeps the `index.html` of the last deployment, as the server answers its `If-Modified-Since` with a 304, which a restart of the server does not change. There is no `ETag`.
  - A copy stored beside the file, `app.js.br`, `app.js.gz` or `app.js.zst`, is sent in its place, with its `Content-Encoding`, when the request accepts its coding. Every answer of the page, its errors too, carries `X-Content-Type-Options: nosniff` and `Vary: Accept-Encoding`, as any path may have copies: `Vary` names each header once.
  - An error `ServeDir` answers with no body, a 412 of `If-Unmodified-Since` or a 500 of a file that cannot be read, is a problem.
- The router of an api answers a problem 404 for any path under its prefix that no route serves, the prefix itself among them, with or without a page. A path a route serves keeps axum's 405 for another method. A path outside the prefix gets axum's 404, with no body, when there is no page.
  - The 404 is the fallback of a router nested at the prefix, which axum keeps apart from the routes, and `/api/`, a route. A wildcard among the routes would clash with a route's parameter at its place, `/api/{id}`.
  - An api with no prefix has no such 404: every path that is no route goes to the page.
  - Two apis of one prefix can no longer be merged with `Router::merge`, as they could before this 404: axum panics on their two fallbacks, which the generated router's rustdoc and the guide say. Apis of different prefixes merge, and so does a router with a fallback of its own.
  - A router nested with `Router::nest` loses the 404 of its prefix: its unknown paths get the outer router's fallback.

### A route's answer, `#[cache(...)]`

```rust
use quoll::{Bearer, Created};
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

    #[auth(Bearer)]
    pub group Notes {
        #[cache(fresh = 30s, stale = 5min)]
        GET "/notes/{id}" => get(id: i64) -> Note;

        #[cache(fresh = 10s, capacity = 1000)]
        GET "/notes?contains={contains}" => list(contains: Option<String>) -> Vec<Note>;

        POST "/notes" => create(note: NewNote) -> Created<Note>;
    }
}

fn main() {}
```

- `#[cache(fresh = 30s)]` on a `GET` route keeps its answers on the server, by the rules of quoll-cache's `Policy` ([Caching](cache.md)).
  - `stale` and `capacity` are optional. `capacity` bounds the route's keys, 10 000 by default.
  - A duration is an integer and its unit: `ms`, `s`, `min`, `h` or `d`.
  - The durations are the contract's: a deployment changes them with a new build.
- The handler, the client and the OpenAPI document do not change.
- The request is authenticated first, at each request, as on any route. A credential refused never reads the cache.
- The key is the request's credential, as its scheme reads it, and the route's arguments, as the handler gets them.
  - Two credentials never share an answer, even when they belong to one caller.
  - A route with no authentication shares its answers between all callers.
  - A tool call whose caller the app gives, with `Tools::with_caller`, has no credential: it neither reads nor fills the cache.
  - The key is a struct the macro derives `Clone`, `Eq` and `Hash` for, which quoll-cache holds across threads: each argument, as the server receives it, and the credential of each scheme of the route, implements them, and `Send` and `Sync`.
- A success, `2xx`, is kept, with its status, its headers and its body. Any other answer is not kept: the readers of that load get it.
  - A `5xx` is a failure of the load. A stale answer is still served, as RFC 5861's `stale-if-error`.
  - Any other answer, a `4xx`, is the resource's answer and no failure. The route cache's `Expiry` keeps it for no time, and nothing is logged. It replaces a stale answer: the next reader runs the handler again.
  - A value kept for no time still holds its key's slot of the route's `capacity` until it is evicted or replaced, as quoll-cache keeps the last value of each key.
- An answer with a `Set-Cookie`, whatever its status, a `5xx` included, is never kept, and goes to its own request alone. The other readers of that load each run their own handler. Like a `4xx`, it is kept for no time and replaces a stale answer: the next reader starts a load again.
- The readers of one key share one run of the handler. Each request gives the cache its own run, with its caller, its arguments, its span, its `RequestId` and its bound, through quoll-cache's `get_with`: the run of the request that asks the load is the one that runs.
  - A request that finds no answer asks a load, which its readers share. A request that finds the answer stale gets it at once, and its run reloads it in the background. A request that finds the answer fresh, or joins a load, drops its run unpolled.
  - A cookie set by the run of a stale reload has no reader, and is not kept.
- The run happens in a task of its own, the key's worker:
  - in the span of the request that asks it, and with its `RequestId`;
  - not cancelled when that request is;
  - bounded by its own clock, from its own start: the shortest `server::timeout` of the request's layers, which each layer leaves in the request's extensions as a `Duration`, or 60 s when no `server::timeout` of quoll's is set. Another timeout layer, such as tower-http's `TimeoutLayer`, leaves nothing and is not seen. Past its bound it answers 503. `timeout(Duration::MAX)` bounds nothing.
  - Each reader keeps its own timeout while it waits. A reader that times out gets its own 503, and the load goes on: its answer is kept, and a reader that joined it later gets it.
  - The load logs its failure once, at `ERROR`, in its span: a 5xx that `Error` did not log already, a load past its bound, or a panic of the handler, which the load catches and answers 500. It marks the answer logged, and each reader's `server::trace` logs its answer at `INFO`. quoll-cache logs nothing of a load that a `get_with` gave.
- A route of the group with another method than `GET`, `HEAD` and `OPTIONS` is a write. As it ends, every kept answer of the group's cached routes is forgotten, for every caller, unless the write was refused with a 4xx. There is no other way to forget a route's answers.
  - A write that fails with a 5xx, or is dropped before it ends, forgets them too: it may have made its change, as a write cut by `server::timeout` or by a client that hangs up. Forgetting too much only costs a reload.
  - A load running when a write forgets still answers its readers, and keeps nothing: a reader that comes after the write runs the handler again.
- A route's answers are never warm, nor loaded before a request, nor refreshed.
- A `HEAD` reads the answer of its `GET`.
- Each router has its own caches, which `Api::router` makes empty.
- The server's layers run before the cache. A request served from it is traced, has its id, its deadline and its limits. An answer a layer makes, a 413 or a 503, never reaches the cache.
- What the macro calls lives in `quoll::__private`: the route's cache, which assembles each request's run, `write`, which forgets the group's answers as a write ends, the credential read apart from its caller, and `Credentials`, which names the credential of a route's schemes without the service.

## The client

- `Api::client(url)` makes a client with no middleware; `Api::client_with(http, url)` takes a `ClientWithMiddleware` and a `&str`.
- `Api::client` and `client::Builder::build` take an `impl client::Served`: a reference to a URL, `"http://localhost:8080"` or `&url`, or `&server`, a server in the process (see The server). `Served` is sealed, with one impl for `&T` and `&mut T` where `T` is a `str`, a `String`, a `Cow<str>`, an `InProcess`, or one of std's pointers to one, `&`, `&mut`, `Box`, `Rc`, `Arc`, `cell::Ref` and `RefMut`, `MutexGuard`, the guards of an `RwLock`, and `LazyLock`, as overloads: a URL given as a `&str` before compiles as it did, deref coercions included, and the server takes the place of the address. A blanket impl on `Deref` would conflict with the one on `str`, and a marker parameter, `Served<M>`, would break each `build::<Api>(..)`. What still breaks: a type of one's own that derefs to `str`, and a generic `&U`, are given as `&*url`, which the error's note says; `Api::client` given where a `fn(&str)` is taken becomes a closure. `client_with` and `Contract` keep a `&str`: no middleware can be added to a `ClientWithMiddleware` built already, so a server could not go last.
- `client::builder()` builds one with middleware: `.with(middleware)` for quoll's helpers and any `reqwest_middleware::Middleware` (see Middleware), `.http(|http| http.proxy(proxy))` configures reqwest's `ClientBuilder`, and `.build::<Api>(url)` gives the `ApiClient`, through `client::Contract`, which the macro implements on `Api`: its `Client` and its `client_with`. `.build_http()` gives the `ClientWithMiddleware`, for the clients of several contracts. Both return a `quoll::Result`, an error when reqwest cannot build its client or the URL is not an api's.
- `api.notes().get(3)`: a method per route, arguments in the contract's order. Rust has no named arguments: a route with many optional filters takes a query struct with `Default`.
- An argument the contract writes with a `&` is borrowed: `owner: &str` takes `"rust-lang"` or `&owner`, `labels: &[&str]` takes `&["C-bug"]`, `labels: &[String]` takes `&names`, `note: &NewNote` takes `&note`, which stays the caller's, with no `Clone`. The call may borrow its arguments until it is awaited. An argument with no `&` is taken by value.
- Each method returns a `quoll::Call<T>`, the call described and not sent yet, which `.await` sends: it gives `quoll::Result<T>`, the value, or an error that goes up, an answer with an error status among them. Its methods give the call changed: `.timeout(duration)`, a deadline for this call alone, in place of the client's `client::timeout`, with its meaning, a deadline per attempt and per hop, for the head of the answer alone on a stream, which `retry` tries again; a client of `client::builder()` or of `Api::client` keeps it per attempt whatever its helpers, a chain built otherwise without `client::timeout` for the whole call on a stream.
- `.response()` sends it and gives the whole answer, `quoll::Result<Response<quoll::Result<T, E>>, E>`, as reqwest's `send()` gives an `Ok` whatever the status: its status, its version, its headers, a rate limit's or a `Retry-After`, and its body, `Ok(T)` on a success and `Err(quoll::Error<E>)` on any other status, which holds its status, its detail when the body is an `E`, and its body. A 304 is such an `Err`, with no detail: it comes only to a caller that sent `If-None-Match`, whose answer's headers are those of the `.response()`. `response.into_value()` gives the value, or that error, to go up with `?`. A 204 or a 205 is a success, read as `()`, `None`, an empty text or bytes, or a stream that ends at once: on a route `-> T`, as another API may answer it, the body of the `.response()` is the read error, which keeps its status and its headers. The `Err` of `.response()` is only no usable answer: a connection, a timeout, an answer with a success status but a 204 or a 205 that is not the route's result.

```rust
let response = api.notes().get(3).timeout(Duration::from_secs(5)).response().await?;
let remaining = response.headers().get("x-ratelimit-remaining").cloned();

if response.status() == StatusCode::NOT_FOUND {
    return Ok(None);
}

Ok(Some(response.into_value()?))
```

- A route `-> TcpTunnel` gives the connection its 101 switched to `tcp`, and `.response()` the whole 101 with the tunnel as its body. An answer of an error status is its error, as on any route. A 2xx in place of the 101, or a 101 to another protocol or with no `Upgrade`, is no tunnel, an error of the kind `Decode`; a 101 whose connection cannot be taken, as when a middleware of the application's made a response of its own, `Closed`; an answer in HTTP/2, which has no 101, `Invalid`, its message saying to build the client with `http1_only()`. A fake returns `TcpTunnel::new(io)`, a half of a `tokio::io::duplex`, `with_content_type(..)` when it matters. A browser gives no connection to switch: built for it with `client`, a contract fails to compile on each route `-> TcpTunnel`, with the error ``a route `-> TcpTunnel` has no client in a browser``; built without `client`, it compiles.
- Any future of a `quoll::Result<T, E>` is a `Call<T, E>` too: a fake returns an `async move` block, whose `.timeout` does nothing and whose `.response()` gives a 200 with no headers, or an answer of its error's status with its error's headers, an error with none, which got no answer, as it is. A fake of an api with `#[error(E)]` builds the error of an answer with `quoll::Error::answered(StatusCode::NOT_FOUND, e)`, and one of a status alone, with no detail, with `quoll::Error::not_found(..).into_shape()`, which turns a `quoll::Error` into one of another shape, leaving its problem. A fake of an api of problems returns the error the client reads of a handler's with `error.into_answered()`, its problem's `type` and members among it. A fake of any api builds a failure of the real client with `quoll::Error::failed(kind, message)`, of the call's shape: `ErrorKind::Connect`, `Timeout`, `Decode`..., an error with no answer, or `ErrorKind::Status(s)`, an answer of `s` whose body is not the api's shape, with no detail, which its `.response()` gives as an answer of `s`. Code generic over `impl Notes` calls either.
- `client::follow(async move || api.feed().changes(&topic).await)` follows a stream route: it calls it again each time its stream ends or fails, after a wait that doubles from 1 s to 30 s, drawn between half its bound and its bound, and that starts again from 1 s once a connection has stayed open 10 s; `client::Reconnect` sets `first`, `longest` and `steady`. Its stream gives `client::Followed` states, `Connected`, `Item(T)`, `Skipped(error)`, `Reconnecting { error, wait }` and `Stopped(error)`, sorted by the error's kind: a 4xx other than 408 and 429, a 3xx and `Invalid` stop, any other failure of the call reconnects, an item that does not read is skipped, and any other error of the stream drops the connection and reconnects. A fake is followed as the client is, called again at each connection.
- Each request carries a `quoll::Route` in its extensions: the operation id, the group, the method, the path as written and the schemes it accepts. Middleware reads it.
- In a browser, built for wasm32-unknown-unknown with `client`, the client is the same, its futures `Send`, and calls through the browser's `fetch`. A page makes its client with `Api::client(origin)`, its own origin, `location.origin`; a server of another origin lets it call with `server::cors`. The calls run on the page's one thread: a page with wasm threads is not supported. What a browser does otherwise:
  - an answer's `version()` is HTTP/1.1, which the browser does not say;
  - a call that got no answer is `Closed`: a server that cannot be reached, a refusal by CORS and a request blocked as mixed content, which the browser does not tell apart, never `Connect`;
  - a deadline is capped at `i32::MAX` milliseconds, about 24.8 days, and the browser aborts the fetch and its body when it passes;
  - dropping a call aborts its fetch;
  - a `ByteStream` has a `length()` only for an answer of the page's own origin, that no redirect led to, with no `Content-Encoding`;
  - a call to another origin carries no cookie, fetch's default credentials being `same-origin`;
  - a `TokenSource` that calls quoll's client builds, and one that calls reqwest directly does not, reqwest's futures not being `Send` there;
  - over HTTP/1.1 the browser opens six connections per origin, and each open stream holds one.

  The nsh example's app takes the client that `list window` launches it with, of its server in process or of another. Else it makes its client with the address it was built with, `LIST_URL`, which `cargo quoll dev` sets. Without it, the app calls its page's origin, which is the server's in a release. It holds two streams at most: the list's, which it follows, and the summary's, which it reads once.

  The middleware that differ are said in [Client](#client-quollclient).

## Middleware

One mechanism a side: reqwest-middleware on the client, tower layers on the server. The crate gives the usual ones, built on the existing crates where there is one.

The builders put quoll's own in the order they work in, whatever the order they are given in: they are sorted into the places they were given at, and any other middleware or layer keeps its place. They tell a helper by its type: one wrapped in a middleware of the application's is the application's. Given to `reqwest_middleware::ClientBuilder` or `Router::layer` directly, each helper works as well, in the order it is added.

### Client, `quoll::client::`

| Helper | What it does |
|---|---|
| `on_request(f)` | a closure that changes each request of a contract to its api's own origin before it leaves, given its `quoll::Route`: what an interceptor does elsewhere |
| `bearer(token)` | `Authorization: Bearer`, on the routes whose schemes hold `Bearer` only: `key::<Bearer>(token)` |
| `bearer_from(source)` | asks a `client::TokenSource` for a token before each call, and once more after a 401, for tokens that expire |
| `basic(user, password)` | `Authorization: Basic`, on the routes whose schemes hold `Basic` only: `key::<Basic>(BasicCredential { user, password })` |
| `key::<S>(secret)` | the credential of any scheme `S` implementing `ClientScheme`, as its `write` says, on the routes that take it only; a declared scheme's in its header, its cookie after the request's others in one `Cookie` header (a jar's are not added there), its query key, or `Authorization: Bearer` for `openid`; in a browser, a cookie fails the call before it is sent |
| `user_agent(name)` | `User-Agent`, on a request that has none; in a browser, none: the browser sends its own |
| `request_id()` | a new `X-Request-Id` per call, on a request that has none: added before `retry`, the attempts of a call share it |
| `retry(times)` | backoff on a failure with no response, 502, 503 or 504; `GET`, `HEAD`, `PUT` and `DELETE` only; `.when(\|attempt\| ..)` decides otherwise, `Retry::No`, `Backoff` or `After(duration)`, from the `client::Attempt`: its `Route`, its request, the answer's status and headers or the error, its number, today's rule as `transient()` and the answer's `Retry-After` as `retry_after()`, a date measured from the answer's `Date`, capped by `.max_wait(..)` (backon's backoff) |
| `timeout(duration)` | a deadline per attempt and per hop, to the end of the body; on a route whose result is a stream, for the head of its answer alone, which `retry` tries again; a call's own `.timeout` replaces it; in a browser, capped at `i32::MAX` milliseconds |
| `trace()` | a tracing span per call, named by the operation id (reqwest-tracing) |
| `redirects(n)` | follows up to `n` redirects, one hop at a time through the middleware after it, on a reqwest client built with `redirect(Policy::none())`; in a browser, it sees none, as the browser follows them |

`client::follow` is no middleware: a middleware's answer comes back once its head has, and the body is read after it, out of the chain, so that the end of a stream never reaches it.

The helpers tell a route's schemes by their type, `quoll::Route::takes::<Key>()`, so that two contracts declaring a `Key` each get their own through one `ClientWithMiddleware`, and send nothing on a request with no `quoll::Route`, nor to another origin than the api's: the client puts the api's origin in each request's extensions beside its `Route`, and `on_request` runs on the same requests. A credential the server would not read, a token that is not a `b64token`, a user with a `:`, a key with a line break, fails each call that would send it with an error that does not show it.

A credential computed from the request, a signature, is a scheme's `write`, which `key` calls on each request that takes it:

```rust
impl ClientScheme for Hmac {
    type Secret = SigningKey;

    fn write(key: &SigningKey, request: &mut Outgoing<'_>) -> Result<(), Unsendable> {
        let signature = key.sign(request.method(), request.path(), request.body().unwrap_or_default());

        request.header(HeaderName::from_static("x-signature"), &signature)
    }
}
```

`on_request` stays for what is not a credential and belongs to a deployment, a tenant, given the request and its `quoll::Route`.

A full `Middleware`, which wraps the call with `next.run(request)`, is for what also sees the response: a retry, a token refreshed after a 401, a span around the call.

The token source of `bearer_from` is a trait with two `async fn`:

```rust
pub trait TokenSource: Send + Sync + 'static {
    fn token(&self) -> impl Future<Output = Result<String>> + Send;
    fn refresh(&self, refused: &str) -> impl Future<Output = Result<String>> + Send;
}
```

A call answered 401 is sent once more with the token `refresh` gives, and that second answer is the call's; it is not sent again when `refresh` gives back the token refused, or when its body cannot be sent twice. Two calls refused at once each call `refresh` with the token they sent: a source that keeps one token renews it once, under a lock, and gives the other call the new one. An error of the source fails the call.

`redirects(n)` follows 301, 302 and 303 with a `GET` without the body, a `HEAD` staying one, and 307 and 308 with the method and the body, which a route's can always send twice; past `n` hops, or back to a request already sent, the call fails. It comes before every middleware that adds a credential, `on_request` included, so that they run on each hop and send nothing to another origin. A hop to another origin loses `Authorization`, `Cookie`, `Proxy-Authorization` and every header marked sensitive that a middleware before it added, and keeps any other: a credential's header added before it is marked sensitive. Any other answer, or a redirect it does not follow, is the call's answer. Given `redirects`, `client::builder()` builds reqwest's client with `redirect(Policy::none())`, whatever `http(..)` sets. Given a credential, `bearer`, `bearer_from`, `basic`, `key` or `on_request`, and no `redirects`, it adds `redirects(10)` itself, reqwest's own limit, so that redirects are still followed but no hop to another origin carries the key of a header scheme, or what `on_request` adds, as reqwest's own policy would; a `redirects(n)` given stays as it is. Without either, reqwest follows redirects as it does by default. `Api::client` and `Api::client_with` keep reqwest's client as it is.

In a browser, the browser follows every redirect itself, below every middleware, so that `redirects`, given or added, sees no 3xx, and the answer's URL is the last hop's. On a hop to another origin a current browser drops `Authorization` only, which fetch has said since 2023, and an older one may not drop it; the key of a header scheme reaches that origin when it allows the header by CORS; on the same origin both stay. So any credential goes only to an api whose redirects stay on its own origin. The key of a query scheme reaches the server and stays in the answer's URL, which cannot be built again in a browser: a middleware of the application's before `key` sees it in `response.url()`, as the browser lists the URLs of any page, and the error of a failed call never shows it. The browser sends the cookies the server set and drops a `Cookie` header that a page writes, so that `key` of a cookie scheme fails the call before it is sent, an error of the kind `Middleware` that says so: after a login whose `Set-Cookie` the browser keeps, a call of the same origin with no `key` carries the cookie.

The order `client::builder()` puts the helpers in, from the first, which sees the request first: `trace`, one span around the whole call; `user_agent`; `request_id`, before `retry`, so that the attempts of a call share one id; `retry`; `timeout`; `redirects`, before every credential; then the credentials and `on_request`, in the order given. It is the order to add them in to a `reqwest_middleware::ClientBuilder`. A middleware of the application's that adds a credential is given after `redirects`.

### Server, `quoll::server::`

| Helper | What it does |
|---|---|
| `request_id()` | keeps the caller's `X-Request-Id` or makes one, a UUID v4, and sends it back; a handler reads it with `server::RequestId::current()` |
| `trace()` | a tracing span per request, with the operation id and the request id, and a line per answer (tower-http) |
| `timeout(duration)` | a handler that takes longer answers 503 |
| `body_limit(bytes)` | a larger body answers 413 |
| `cors(origins)?` | CORS for the given origins (tower-http) |
| `compression()` | gzip, brotli and zstd responses, streams aside (tower-http) |

They answer RFC 9457 problems, as handlers do, where tower-http's answer plain text. Any other tower layer applies as is, as a rate limit from tower_governor. Each helper returns a layer type of quoll's, under `server::layer`, which no application names, and no tower-http type: the builder tells them by it.

- **The order.** `server::builder()` runs the first layer given first, the outermost, and puts quoll's in this order, from the outermost: `request_id`, `trace`, `cors`, `compression`, `timeout`, `body_limit`. So a request gets its id, then its span, and a 503 of the deadline and a 413 of the limit are traced, carry the id and the headers of CORS, which a page needs to read them. `Router::layer` runs the last layer added first: there, the layers are added in the reverse order. In another order each layer still works, but an answer of a layer outside `request_id` carries no id, one of a layer outside `trace` is not traced, past its deadline a request whose `timeout` is outside `trace` has its span dropped with the route's future, and an answer of a layer outside `cors` carries no header of CORS.
- **The route.** The router puts the `quoll::Route` of a request in the extensions of its answer, where a layer reads it, and names its operation in the span of `trace`. An answer no route made carries none: the 404 of a path that is no route, the 405 of a route's path with another method, a file of the page, a 503 of `timeout`, an early 413 of `body_limit`.
- **`request_id()`**: the caller's id is kept when it is 1 to 128 bytes of printable ASCII with no space, and replaced otherwise, or when given twice; the request is served. The id is set on the request and its answer, and given to the span. `RequestId::current()` gives it while the handler's future runs, a task-local: not in a task it spawns, nor in the stream it returns.
- **`trace()`**: the span `request` has the `method`, the `path` without the query, which may hold a credential, the `operation` and the `request_id`. Each answer is logged once, `answered` with its status and latency: at `INFO`, and at `ERROR` for a 5xx the crate has not logged with its cause already, as it logs an `Error::internal`, an error of another API and a deadline.
- **`timeout(duration)`**: it bounds the route's future, which reads the body and ends with the head of the answer, and not the body: an `Events`, a `JsonLines` or a `ByteStream` goes on past it. The 503 says the deadline, and is logged once.
- **`body_limit(bytes)`**: a `Content-Length` past it is answered at once; a chunked body is read up to it. It sets axum's own limit, through which JSON, `Form`, `Text` and `Bytes` are read, and replaces its default of 2 MiB.
- **`cors(origins)`** takes origins as text, `https://app.example.com`, and returns an error, `server::InvalidOrigin`, for one that is not an origin: `*`, `null`, a path, a `*` inside a label. `https://*.example.com` stands for the subdomains of `example.com`, at any depth, with its scheme and its port, and not `example.com` itself; the domain after `*.` has two labels or more, and `https://*.com` is refused as too wide. A request's `Origin` is compared as a browser sends it, and the layer answers with that origin, never `*`. It allows `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE` and `OPTIONS`, the methods a contract can serve, any header a page asks for, and exposes `Location`, `WWW-Authenticate`, `Retry-After`, `Allow` and `X-Request-Id`. It allows no credentials: a page of another origin sends a token or a key in a header. A cookie scheme's CSRF check still trusts the server's own origin alone, so that a listed origin's call with the cookie, on a method other than `GET`, `HEAD` and `OPTIONS`, is answered 403. A preflight is an `OPTIONS` request with an `Origin` and an `Access-Control-Request-Method`: any other `OPTIONS` request reaches its route.
- **`compression()`** leaves out what tower-http's default does, small answers, images and server-sent events, and JSON Lines too, whose lines would wait in the encoder, and the answer of every route whose result is a stream, a `ByteStream` of any content type among them.

## Errors

- `quoll::Result<T>` is `Result<T, quoll::Error>`, one error for the server and the client: its `kind()`, its `status()`, its `detail()`, the RFC 9457 problem when the body of an answer is one, `response()`, that answer with its headers, the raw `body()`, and `body_as::<T>()` for the extension members of a problem.
- The server answers a handler's error with its status and a problem in JSON: `Error::not_found(detail)`, `Error::bad_request(detail)`, `Error::unauthorized(detail)`, `Error::new(status, detail)`, and `Error::internal(err)` for a 500 that logs `err` without sending it.
- A panic of the app's code is a failure of the server's own, and the server goes on. In a handler or in `authenticate`, it is an `Error::internal`, a 500, logged at `ERROR` as any other. In a stream whose 200 is sent, it is an item that fails: an `event: problem` ends an `Events` stream, and a `JsonLines` or a `ByteStream` is cut short. The panic's message is never in the answer nor in quoll's log: the app's panic hook has it. A panic in a layer that the app puts around quoll's router is not caught, nor one in a `Drop` that runs as quoll drops a stream or a handler of the app's: as in quoll-cache, a `Drop` that panics is the app's bug.
- A handler gives the problem its `type` and extension members, `.with_type(uri)` and `.with_member(name, value)`, which the problem and the `event: problem` of an `Events` stream write after the RFC's own members, and the client reads with `Problem::kind()`, as it is written, and `body_as`. A `type` is a URI reference, absolute or relative; a member is named as RFC 9457 §3.2 has it, a letter, then letters, digits or `_`, three characters at least, and none of `type`, `title`, `status`, `detail` and `instance`, and its value is JSON. A refused one is left out and logged at `WARN`, its name and never its value, and the error is answered as it is. An internal error, one of another API, and one of a status that is no `4xx` or `5xx` send their status alone, which is logged at `DEBUG`. A fake returns `error.into_answered()`, the error the client reads of it. The OpenAPI document says nothing of either.
- An error a client received from another API answers 502 when a handler returns it, so that the other API's status is not passed on as ours.
- An error carries headers, `error.with_header(name, value)` and `error.retry_after(duration)` for a `Retry-After` in seconds, which the server sends with the error's own status and its problem, a 500 or a 502 of its own going without them. `error.headers()` gives them back, and on the client the headers of the answer, whatever its body. A hop-by-hop header and the headers of the body quoll writes, `Content-Type`, `Content-Length`, `Content-Encoding` and `Content-Range`, are refused: the error is answered without them, which logs why at `WARN`.
- Every error has a kind, `error.kind()`, a `#[non_exhaustive]` `quoll::ErrorKind`: `Status(s)` for an error of the status `s`, a handler's or another API's answer, which `status()` gives as `Some(s)`; and for a call of the client that got no answer to read, which has no status, what went wrong: `Connect`, no connection, nothing sent, which a browser does not tell apart from `Closed`; `Timeout`, a deadline passed; `Closed`, the request sent and no usable answer back, closed, reset or not HTTP, or a 101 whose connection cannot be taken; `Body`, a body cut before its end; `Decode`, an answer of a success status that is not the route's result, or what a route `-> TcpTunnel` gets in place of its 101 to `tcp`; `Middleware`, a middleware that failed the call; `Invalid`, a call that could not be sent as written, or a tunnel asked of an answer in HTTP/2. One `match` reads them all, a status by its constant, `ErrorKind::Status(StatusCode::NOT_FOUND)`, or by a guard. `kind.as_str()`, and its `Display`, give the code of a status, `404`, or the kind's name, `timeout`, as `client::trace` records it in `error.type`.
- After an error, a stream of the client goes on when its kind is `Decode`, an item that does not read, and ends after any other kind, the next item being `None`.
- On the client, a failure with no answer to read has no status. Its sources are the errors of the call as they came, which a caller downcasts, without the key of a query scheme, which `client::key` takes back out. `Error::internal` keeps its cause as it was given, and the server logs it with its sources: `quoll::log::Scrubbed`, the writer of the app's subscriber, keeps the credentials, sensitive query values and tokens out of the log.
- Every route of quoll's server has this one error, and its TypeScript the problem shape. Typed errors per route, `Result<Note, NotFound>` with `#[derive(quoll::Problem)] #[problem(status = 404)]`, come later: adding them breaks no contract.

### Another API's errors

Another API answers its errors in a shape of its own. The contract says it once, `#[error(E)]` on the api, and the errors of its calls carry its type:

```rust
/// What GitHub answers on an error.
#[derive(Debug, Deserialize)]
pub struct GitHubError {
    pub message: String,
    pub documentation_url: Option<String>,
}

impl fmt::Display for GitHubError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

quoll::api! {
    #[openapi(none)]
    #[error(GitHubError)]
    pub api GitHub = "";

    pub group Repos {
        GET "/repos/{owner}/{repo}" => get(owner: &str, repo: &str) -> Repository;

        #[error(OAuthError)]
        POST "/login/oauth/access_token" => token(code: String) -> Token;
    }
}
```

- `quoll::Error<E>` is the error of a call whose route has the shape `E`, and `quoll::Result<T, E>` an alias of `Result<T, quoll::Error<E>>`; `quoll::Error` is `quoll::Error<Problem>`. Each method of the group's trait returns `impl quoll::Call<T, E>`.
- `#[error(E)]` goes on the api, a group or a route, and is inherited downward as `#[auth]` is, the nearest to the call winning: a route answering another shape, an OAuth endpoint, says its own; `#[error(quoll::Problem)]` gives a group or a route problems again.
- A `quoll::group!` writes its client's trait before an api lists it, and cannot take the api's: a group of another block says its own `#[error(E)]`, on the group or on each of its routes, and an api with an `#[error(...)]` that lists a group with a route that has none does not compile, its message naming the attribute to write; an api whose `#[error(...)]` is `quoll::Problem`, the default, lists any group.
- `E` implements `Deserialize`, `Display` and `Debug`, and is `Send`, `Sync` and `'static`: the client reads the body of an answer with an error status as the JSON of `E`, whatever its content type, and `E`'s `Display` gives the message, `another api answered 401: Bad credentials`. The author of `E` says where its message is, GitHub's `message`, Stripe's `error.message`, in an `impl Display` or a `#[error("{message}")]` of thiserror. A `Problem` is read from `application/problem+json` alone, and says its `detail`.
- `error.detail()` gives `Option<&E>`, `error.response()` the answer, `Option<&Response<E>>`, its status, its headers and its detail. A body that is not an `E`, an HTML page from a proxy, an empty one, or a 304, gives no detail and no `response()`, and keeps its status and its raw `body()`: `another api answered 502`.
- `?` carries a `quoll::Error<E>` up into a `quoll::Error`, a handler's, through `From`: it keeps its status, its message and its body, and leaves its detail; the handler answers 502, as for any other API's answer.
- A fake builds the error of an answer with `quoll::Error::answered(StatusCode::NOT_FOUND, error)`: its status, its detail, a `response()` with no headers until it is given some with `with_header`, and no body. It builds an answer with no detail, or a failure with no answer, with `quoll::Error::failed(kind, message)`, as the Client section says.
- `#[error(E)]` shapes what the client reads, and nothing else: quoll's server answers problems whatever the contract says, and the OpenAPI document describes them. The items of a stream, `Events` and `JsonLines`, keep `quoll::Error`: a failure after the 200 is quoll's own `event: problem`. The client's constructors, `Api::client` and `client::builder()`, return a `quoll::Result`.

## OpenAPI and TypeScript

- `Api::openapi()` returns the OpenAPI 3.1 document: paths, parameters, bodies, results, schemas from schemars, security schemes, the problem shape of errors. A binary of the contract crate prints it: the schemas are known only once the types are compiled, which a macro does not see.
- It is a `quoll::openapi::Document`: `to_json_pretty()`, `to_json()`, `Serialize`, and `with_title(..)` and `with_version(..)` over its `info`, which is the contract crate's `CARGO_PKG_NAME` and `CARGO_PKG_VERSION`, or the api's name and `0.0.0` for a crate built without Cargo, with the api's `///` as its description.
- An operation is `group_function`, tagged by its group, whose `///` describes the tag. The first paragraph of a route's `///` is its summary, the rest its description.
- Path parameters, query keys and headers are parameters, required unless an `Option` or a `Vec`, never `null`. A fixed header a route sends is a header parameter, not required, whose schema is a string of its value, `const`: not `Accept`, `Content-Type` nor `Authorization`, which OpenAPI describes otherwise, nor a header an argument reads, which the argument describes. A query struct is unfolded into one query parameter per field of its schema, or is one parameter `style: form, explode: true`, not required, when its schema is not a plain object or takes keys beside its fields, as a `#[serde(flatten)]` map, which a parameter per field would lose. A joined argument is a parameter `explode: false` of the style of its separator, `form`, `spaceDelimited` or `pipeDelimited`, not required, whose schema is the list's. The key of a query scheme is no parameter: the security describes it.
- Bodies: `application/json`, `application/x-www-form-urlencoded` for `Form<T>`, `text/plain` for `Text`, `application/octet-stream` for `Bytes`; the fixed fields of a body are `const` properties of its schema, required, an `allOf` of the schema of its type and of an object that holds them. Results: 200, 201 with an optional `Location`, 202, 204, and a 204 beside the status of a result whose value may be empty, an `Option<T>`, `()`, `Text`, `Bytes` or a stream, in a `Created` or an `Accepted` too; `text/plain` for `Text`, `*/*` for `Bytes` and for `ByteStream`, whose description says it streams.
- Every error is the `Problem` schema, `application/problem+json`. A route lists what quoll answers itself: 400 when it reads an argument, 401 when it takes a credential, 403 when it needs scopes or takes a cookie scheme the contract declares on a method other than `GET`, `HEAD` and `OPTIONS`, 415 when it reads a body, and `default` for any other.
- Schemes sit under `securitySchemes` by their `NAME`. A route's requirement lists its schemes, any of which serves, each with its scopes, and `{}` when its credential is optional.
- Schemas sit under `components/schemas`, as schemars names them: a second type named `Note` in another module is `Note2`, in the order the contract names them, which `#[schemars(rename = "...")]` changes; a character a component's name does not take, a space, a `<`, is a `_`. A parameter or a body is described as serde reads it, a result or a stream's item as serde writes it; a type whose two schemas differ, as with a `#[serde(default)]` field, has both, `NoteInput` and `NoteOutput`, and so has a type that holds one of them. The two sides are paired by schemars' names: two types of one name, one of them used on one side only, may get misleading `Input` and `Output` names, every `$ref` still pointing at the right schema, which `#[schemars(rename = "...")]` avoids.
- A schema that holds a `$ref` beside other keywords, as schemars writes a newtype variant of an internally tagged enum beside its tag, is an `allOf` of the reference and of the keywords that constrain, with its `description`, `default` and other annotations beside the `allOf`: orval and the generators that follow OpenAPI 3.0 read a `$ref` alone and drop what is beside it.
- A contract of a third-party API that is only called says `#[server(none)]` on its api: no server side and no `Api::openapi`, and its types, which may come from crates that do not implement `JsonSchema`, need serde alone. A served api with no document says `#[openapi(none)]`. A `quoll::group!` says either on its group.
- Any generator of OpenAPI writes the TypeScript from it, the one the application names: orval, openapi-typescript, hey-api, Kiota... The notes example's is orval, which writes TanStack Query hooks; `vue-query`, `svelte-query`, `swr`, `zod` or a plain `fetch` client come from the same document.
- The credential goes through one function of the application that the generated client calls, orval's mutator in the example; the browser sends cookies itself.
- A stream's items are typed through an extension, as OpenAPI 3.1 cannot type them: the response's media type (`text/event-stream`, `application/jsonl`) carries `x-item`, a `$ref` to the item's schema, which a generator writes as a type like any other. The extension goes once the generators read OpenAPI 3.2's item schemas.
- No helper of quoll reads a stream on the web side for now; the browser's own APIs do:
  - **`EventSource`** reads an `Events` route of a same-origin app whose scheme is a cookie, which the browser sends itself. `onmessage` sees unnamed events only: `source.addEventListener("problem", ...)` sees the `event: problem` that ends a stream which failed after the 200, its `data` the problem. After a clean end of the stream, `EventSource` connects again on its own, unless it is closed, and goes on only when that request is answered with a 200: an error, a 5xx of a proxy while the server restarts among them, closes it for good.
  - **`fetch`** and `response.body.getReader()` read a `ByteStream` and a `JsonLines`, and an `Events` route that takes a header credential, which `EventSource` cannot send, with a few lines that split the events. A failure of a `JsonLines` stream aborts its body, an error of the reader, not a clean end.
  - A helper, `subscribe`, comes later, as [Later](#later) says.
- An `i64` is a `number`, exact up to 2^53: ids and counts stay below it. A value that may go beyond it is declared as a `String` in its Rust type.
- Neither the document nor the TypeScript is committed in the example: `cargo quoll gen` writes them, in development and in a build. They are the one generated code on disk, as `tsc` and the editor need files. A project that wants a CI of its JavaScript alone, with no cargo, commits the document and runs `cargo quoll gen --check` in its Rust CI. A test of the example keeps a snapshot of its document, which is no input of the build.

### The dev loop

`cargo quoll`, from the crate `quoll-cli`, writes the documents, runs the commands that follow them, and rebuilds and restarts the servers. It knows no bundler and no generator: the project's own commands, named in the workspace's `Cargo.toml`, do the JavaScript side. It does not link the contract crate: it runs the contract's binary and reads the document from its output, so that its version need not be the contract's version of `quoll`.

```toml
[[workspace.metadata.quoll.api]]
package = "notes-api"
bin = "openapi"                       # the contract's binary, which prints the document
output = "web/openapi.json"
after = [["npx", "--no", "orval"]]    # commands run, in order, after the document

[[workspace.metadata.quoll.server]]
package = "notes-server"
url = "http://127.0.0.1:8080"

[workspace.metadata.quoll.web]
dir = "web"
dev = ["npm", "run", "dev"]           # run by `cargo quoll dev`, beside the server
build = ["npm", "run", "build"]       # run by `cargo quoll build`, after `gen`
```

- **The config**: one `api` per contract, with the package, its binary, the file it writes and its `after`, a list of commands; one `server` per server, with the package, the url it answers on, and optionally its `env`, a table of variables set for it alone on top of the environment of `cargo quoll dev`, and its `args`, a list of strings it is started with, both kept when it restarts; one `web`, with its directory, its two commands, and optionally an `env` set for `dev` alone. Paths are relative to the workspace's root. A config that cannot be read is an error that names the key at fault. A workspace may have no `api`: `gen` then writes nothing, `dev` runs its servers and `web.dev`, and `build` runs `web.build`. The nsh example has none, as its app calls the contract's own client, and its server is `list serve`, its binary started with `args`.
- **A command** is a list of words, run with no shell, its program found on the `PATH` as the OS does: `npm` is `npm.cmd` on Windows, resolved, not written per OS. `after` runs in the directory of `output`, `dev` and `build` in `web.dir`. Any program serves: the nsh example's `web` runs `nsh`.
- **`cargo quoll gen`** builds and runs each api's binary, writes its `output` when its content changed, a file that did not change being left as it is, then runs its `after` commands in order, whether the document changed or not, so that a checkout whose document is committed gets its TypeScript too. It fails when cargo or a command fails, with its output.
- **`cargo quoll gen --check`** writes nothing, and fails when a document on disk is not the one the contract prints: the check of a project that commits its document.
- **`cargo quoll build`** runs `gen`, then `web.build`, and fails when either fails. A release is the server's binary and the page `web.build` bundles, `web/dist` in the notes example, which the server serves with `.page(..)`.
- **`cargo quoll dev`** runs `gen`, builds and starts the servers, then watches, each with its tree, the directories of the packages its apis and servers are built from and of their path dependencies outside the workspace, and of theirs, which count as the package of the workspace that depends on them, and the workspace's `Cargo.toml` and `Cargo.lock`, which count as every package. Left out are a package's own `target/`, hidden files and directories and `node_modules` at any depth, the target directory, the documents, and `web.dir`, but the packages inside it, as a Tauri app's `src-tauri`. A watcher that missed events, and asks for a rescan, counts as a change of every package. inotify watches each directory of a tree, `node_modules` and the target directory included, up to `fs.inotify.max_user_watches`: a package at the workspace's root that holds the web side may reach it, which a warning names; the limit is raised, or the web side kept out of that package. The packages, their dependencies and the config are read at the start: a change to them, a package or a path dependency added, is read by the next `cargo quoll dev`, though a change to a manifest makes everything again:
  - **A change to a contract crate**, or to a crate it depends on: its document, then its `after` if the document changed, or if it has not succeeded since the start, then the servers that depend on it. The contract crate holds no axum, so its binary builds in seconds. A document whose content did not change is not rewritten, so that the web side reloads nothing.
  - **A change to a server crate**: that server alone.
  - **A server** runs the binary `cargo run` would: the package's only one, or its `default-run`. It is built with `--message-format=json`, its diagnostics rendered with ANSI colours when stderr is a terminal, and the one running stops only once the new one has compiled. A cargo error is printed with its message, and the last server that compiled keeps running. A build whose executable is the one that runs leaves it running. Its executable is copied under the target directory's `quoll-dev/`, out of cargo's own, before it runs, so that cargo builds the next one meanwhile, which Windows would refuse on an executable that runs, and it finds its dynamic libraries where `cargo run` gives them. A server is ready when its `url`'s host and port accept a connection. One that does not within a minute is stopped and fails, reported as `failed` with the exit `code` of that stop when it has one; one that exits before it answers, or whose port another process holds, fails too, reported as `failed` with its exit `code` when it has one. One that exits on its own is started again by the next change that touches it.
  - **`web.dev`** starts once, after the first round, each server ready or failed, its output passed through, and is not restarted: its bundler watches its own files. In the nsh example it is `nsh run --target web --auto-reload`, which rebuilds the app and reloads its page when the app's sources change.
  - **The children**, cargo's builds, the commands, the servers and `web.dev`, each run in a process group of their own on Unix and a job object on Windows, with their stdin closed, so that stopping one stops what it started, the bundler under `npm run dev`. On Unix a child's group is sent `SIGTERM`, then killed once its last process is gone or after 5 s; on Windows its job is terminated. The children of a round a signal cuts short are stopped the same way. Ctrl-C, `SIGTERM` or `SIGHUP` on Unix, Ctrl-C, Ctrl-Break or the console closing on Windows stop every child, `web.dev` first, and a second one kills them at once. A `cargo quoll dev` that is killed takes its children with it on Windows, through their jobs, not on Unix.
  - **`--json`** prints one JSON line per event on stdout, for a tool that reads them, the output for a person going to stderr with the children's:
    - `{"event": "document", "package": "notes-api", "path": "web/openapi.json", "changed": true}`: a document made, written when `changed`, its `path` as `output` writes it.
    - `{"event": "error", "source": "cargo", "package": "notes-server", "message": "mismatched types", "file": "server/src/main.rs", "line": 12, "column": 5}`: an error of the compiler, where it points from the workspace's root, `file`, `line` and `column` null when it points nowhere. `source` is `quoll` for any other failure, a build, a binary or a command that fails, a server that exits before it answers, its `file`, `line` and `column` null, and its `package` null when there is none. Every field of an `error` event is written, null when it has no value; the `code` of a `server` or a `web` event is left out when it has none.
    - `{"event": "server", "state": "ready", "package": "notes-server", "url": "http://127.0.0.1:8080"}`: `state` is `building`, then `ready`, or `failed` when it does not compile or cannot start, the last one that compiled keeping on, with its exit `code` when it exited; `stopped` for a newer build, at the end or on its own, with its exit `code` when it has one.
    - `{"event": "web", "state": "started"}`, then `stopped`, with its exit `code` when it has one.

The JavaScript side follows conventions, with no plugin of quoll for now:

- **The proxy** is the bundler's own, to the server's `url`: Vite's `server.proxy`, Next.js's `rewrites`, with no other configuration. The page calls the api on its own origin, `/api/...`. Vite's proxy holds the head of an answer until its first bytes, which the comment that opens an `Events` answer lets through at once; a `JsonLines` or a `ByteStream` is seen to open with its first line or chunk. A server that `cargo quoll dev` restarts ends its `Events` cleanly where it is sent `SIGTERM` and exits within its grace, on Linux and macOS, which the proxy passes on: the page sees its stream end, and may follow it again once the new server answers. A stream the server cuts rather than ends is not passed on: Vite's proxy keeps the page's side open when the server drops the connection, and the page does not see it end. That is a `JsonLines` or a `ByteStream` at a restart, any stream on Windows, where `cargo quoll dev` terminates the server's job at once, and any stream of a server killed after the 5 s the CLI gives it, or that crashes: a limit of the dev loop with the plain proxy alone, [#70](https://github.com/4thlabs/quoll/issues/70).
- **The generator** keeps its own config, which reads the `output` the api writes, `input: "./openapi.json"` for orval, and `after` runs it. Any generator works, the one the project's command names.
- **A reload** is the bundler's own: its watcher sees the TypeScript the generator rewrites. A cargo error shows in the terminal of `cargo quoll dev`, not in the bundler's overlay.

## Tools for agents

`quoll::tools` gives the routes of a contract to an LLM agent, as tools. It reads them from `Api::openapi()`, the document orval reads, and calls them on the server's own router, in process: a tool cannot drift from its route, and the route's own authentication, scopes, validation and errors apply, the 500 of a route that panics among them, so that a call of a route that panics is answered. It is written with the feature `server`; MCP, over HTTP or over stdio, needs `mcp`.

```rust,ignore
let api = notes_server::router(app);
let tools = Tools::new(Api::openapi(), api.clone())
    .all()
    .without(["auth_token"])?;

server.serve("0.0.0.0:8080", api.merge(tools.mcp("/mcp")?)).await?;
```

- **What is exposed.** Nothing by default. `.all()`, `.only(names)` and `.without(names)` name operations, `notes_get`, or groups, the tag `Notes`; `.read_only()` keeps `GET` and `HEAD`. A name that matches nothing is an `UnknownTool` error, which names each bad name with the closest one. A route that takes or returns bytes is never a tool, and `.only` naming one is the same error, with the reason.
- **A tool.** Its name is the operation's id, written in `[A-Za-z0-9_-]`, 64 at most, as OpenAI's Chat Completions takes a name, a name taken twice getting `_2`; its description the route's `///` doc, or `METHOD /path` without one. Its arguments are one JSON object: the path, query and header parameters by their names, the body as `body`, without the body's fixed fields, which the call writes, a query struct's fields each on its own, and without a header that a scheme of the route reads, as an app's own scheme's header or a cookie route's `Origin` and `Sec-Fetch-Site`, which the call always takes from the caller, nor a header that `.from_request` names. A name is written in the grammar of a tool's schema, as the Messages API takes a key, each character outside `[A-Za-z0-9_.-]` written `_`, 64 at most: `filter[name]` is `filter_name_`, and the request still sends `filter[name]`. A name taken by another argument gets the suffix of its place, `id__query` beside the path's `id`; `body` and the stream window keep theirs, and no route is dropped. The `$defs` the schema refers to come with it.
- **A stream** is read for a window: `max_items` and `max_seconds`, which the model sets under a ceiling the app sets with `.stream_limits(max_items, max_wait)`, 100 items and 30 s by default, a wait cut to 59 s. The answer is `{ "items": [...], "ended": bool }`, with the `problem` that ended it, `ended` being whether the call saw the end. The window is the call's end, as the next point says: a client over HTTP that reads its notifications slowly gets fewer items; `max_items` has no ceiling of its own, and the result, written after the window, grows with it.
- **The time bound of a call** is two decisions, each made once. **The end**, computed before anything is sent: a stream tool's window, and the deadline of the request that `for_request` gives too, the earlier wins; a tool that is no stream, that deadline, over HTTP counted from the MCP request's start; for no request, a tool that is no stream has none. An end already past sends nothing, and the call gives the end's own answer: the deadline's 503, unlogged, or for `max_seconds: 0` the empty window. **The shape**, from the route's head alone: a 204 or a 205 is done, a stream tool's `{ "items": [], "ended": true }`; a 4xx or a 5xx is an error, its body read; a stream tool's 2xx of a type the client reads its stream as is a window; a stream tool's other answer is an error that says it is not its stream, its body unread, as the client drops it; a tool that is no stream gives its answer. **The cut** only fills the shape: a window gives its items with `ended: false`, an error its status and the body read, and a call with no head yet the end's own answer, the window's empty window or the deadline's 503. The end is polled before the call, as tower-http's timeout and reqwest's total timeout do, so that a call whose end has passed is not polled again; one reader reads every body, through a source that stops at the end, so that a body always ready cannot hold the call; what was read is kept outside the bounded call, so that the cut keeps it.
- **The request** of a call is the one the contract's client sends for the same values: the client's own writer, `__private::write`, writes it from the arguments, read through one adapter, as serde sees the typed value the client would hold. A `null` or a missing argument is a `None`, left out of a query and a header and `null` as a JSON body, which the route answers for; an integral number, `3.0`, is the integer `3`. What the client refuses to write is the model's mistake, with the client's reason: a path segment missing, empty, `.` or `..`, a header with a line break or a blank at either end, a query value that nests an object, a joined value that holds its separator. Each item of the route comes from the `&'static Api` the document was built from: its method, its path and parameters, its body's kind and fixed fields, its fixed headers and the `Accept` of its result. A query struct is the one exception, as the `Api` holds it as one schema: the document's parameters, written from that schema, give its fields' names, and an object that takes keys beside its fields, a flattened map, is one argument written whole. A number or a boolean given for a text body is its text, as in a path or a header.
- **Direct use.** `.definitions(Format)` writes the tool list of the Messages API, `Anthropic`, of OpenAI's Responses API, `OpenAi`, or of its Chat Completions, `OpenAiChat`. `.call(name, arguments)` sends the call to the router and gives an `Output`: its text, whether it is an error, and the route's status, `None` when the model erred and no route was called, as an unknown tool, arguments that are not an object, or a value the client refuses to write. An unexposed tool answers word for word as an unknown one.
- **Whom a call is made for.** Given no one, a call has no credential: a public route answers, and a protected one answers its 401. Each step that gives a caller returns a copy, and the tools it is called on do not change, so that a server makes one per request: tools given a caller as a server starts make every user of that server that caller. The one exception is `.stdio()`, whose process serves one user.
  - `.with_caller::<A, S>(caller)` gives what the handlers of the service `A` receive for the scheme `S`, its `<A as Authenticate<S>>::Caller`, which need not be `Clone`. It needs no request and no credential: the app's own code makes the call, as in a job, a test or a handler of the contract. It opens the routes of that service and that scheme alone, a service being known by its type: two values of one type are one service. On those, no credential is read, and neither `authenticate` nor a cookie's origin check runs; on `#[auth(A | B)]` the first scheme given a caller wins; the scopes are checked, with their 403; a `#[cache]` route neither reads nor fills its cache. The call keeps the `RequestId` of the handler that gives the caller, in a task too, and no deadline.
  - `.for_request(&parts)` gives the head of a request, which the routes authenticate as the next point says, with its `RequestId` and its deadline.
  - Both hold together, in either order: a route whose caller is given takes it, and any other reads the request. The `RequestId` is the request's own, or the one `with_caller` keeps when the request has none. A request that a tool call made, as a layer of the api's router sees it, keeps the caller given to that call; one given to the tools themselves wins over it.
  - A caller given travels in the extensions of the route's request, in a type private to quoll, one for each service and each scheme. The model's arguments and the network give none. A request of the network allocates nothing more: its caller is its own, and only a given one is shared.
- **What is passed on** to the route: the caller's credentials of the route's own schemes, each once, by one function, `Credentials::of`, which the MCP gate reads too: `Authorization`, a header scheme's header, the whole `Cookie` as written, and the pairs of a query scheme; then `Host`, or the authority of the URI of an HTTP/2 request, `Origin` and `Sec-Fetch-Site`, so that a cookie route's origin check holds; a header argument wins over the caller's header of its name, except on a route of a cookie scheme, where `Origin` and `Sec-Fetch-Site` are places its scheme reads. The places the route's schemes read hold the caller's credentials alone: the bridge empties them in the request the arguments wrote, then adds what `Credentials::of` gives, so that a key the model writes there, as a query struct written whole can, never reaches the scheme. `for_request` and the MCP endpoint read a request by one rule, `Caller::of`, from its head: the route gets the pairs of the caller's URL whose key is one of its query schemes', as they are written, so that its scheme reads and refuses them, and a clone of every extension of the caller's request, its `RequestId` included, but the paths axum matched for it, its path parameters and the path it is nested under, so that the route reads its own parameters alone. A header a scheme of the route reads is never fixed: the macro refuses it for quoll's and the contract's schemes, and for an app's own scheme the bridge drops the contract's value and passes the caller's, never falling back on it. A call is bounded as the time bound of a call says; a server error the route answers is logged at `ERROR`, as `server::trace` logs it over HTTP.
- **Headers from the request.** `.from_request(names)?` names header parameters whose value is the caller's, never the model's: a value of the caller's context that the model must not choose, as the run an agent works for, which its MCP config writes in each request. A header parameter is otherwise an argument, as it is of the client's method: a value chosen per call, as the `If-Match` of a note the model has read, which only the model can give; the contract does not tell the two apart, so the app that exposes the tools does. Such a header is no argument of any tool, and a call gives the route the values of it of the request it is made for, the MCP request or the head that `for_request` gives, each one, as it gives a credential: what the arguments or the contract's fixed headers write there is taken out first, and a request that has none, or no request, as over stdio or with `with_caller` alone, gives the route a request without it, which the route answers, a required one with its 400. The route, its server, its client and the document are unchanged. A name that is no header parameter of a route of the document, or that a scheme of a route reads, is an `InvalidHeader` error, which names each bad name, an unknown one with the closest; a name is read without case, as HTTP reads it, and the steps may come in any order.
- **The MCP endpoint**, `.mcp(path)`, is a router to merge at the root: stateless, its answers in server-sent events, one progress notification per item of a stream, and the document's `info.description` as the `instructions` of `initialize`. Its hints come from the method: `GET` and `HEAD` read only, `DELETE` destructive, `GET`, `HEAD`, `PUT` and `DELETE` idempotent, and no `destructiveHint` for a `POST`, a `PUT` or a `PATCH`, which MCP reads as destructive. It checks no `Host`, as a public server is called by its own name, and no `Origin` by default, against the MUST of MCP's transport: Claude's testing page warns that a strict check refuses Anthropic's requests, the origins of Claude.ai and ChatGPT are not known, and after a DNS rebinding the attacker's page holds no token and gets no cookie of the victim's, so it reaches only the routes that need no credential, as it does on the API itself. `.allowed_origins(origins)` lists the pages that may call it, as `server::cors` parses them, `https://*.example.com` included: any other `Origin` gets a 403 problem, before anything else, and an empty list refuses every browser.
- **MCP over stdio**, `.stdio()`, serves the exposed tools on stdin and stdout, until stdin closes, for an agent that runs the app's command line as a child process. Each call is made for the caller its tools were given, as `.call` makes it, for the life of the process: `with_caller` runs no `authenticate`, so that a revoked token does not stop a running process. One process serves one user. A 401 or a 403 is a result that is an error, with no challenge in `_meta`, and the server goes on. The instructions, the tool list and its hints, the progress and the window of a stream, cancellation, and `-32602` for an unknown tool are those of `.mcp(path)`. What only HTTP has does not apply: `allowed_origins`, the gate's 401, the metadata of RFC 9728, the `NoIssuer` check, the endpoint's 4 MiB limit and the layers of the server, so that a call has no deadline but the one `for_request` gives; rmcp's own limit is 16 MiB a line. **The end**: stdin closed, before `initialize` or after it, ends the future with `Ok(())`; a call still running gets rmcp's 5 s first, and every answer is written before the future ends: one that stdout has not taken yet waits in memory, with no bound, so that the 5 s bound the calls alone. **The errors**, as `io::Error`: a thread that does not start, a session rmcp refuses, the server's task that fails, a read of stdin or a write of stdout that fails. A client gone is no error, whichever stream says so: a reset of stdin, as a Unix socket gives, is the end of stdin, and a broken pipe on stdout, or a reset when it is a Unix socket, ends the future with `Ok(())`. **The exit**: once the future has ended or is dropped, as in a `select!` with Ctrl-C, the process can exit at once, even with stdin open or stdout full. **The streams** are the server's: nothing else writes to stdout while it serves, and stdin stays its own until the process ends, as its thread may still take one read.
- **OAuth.** When an exposed route takes an `openid` scheme, the endpoint serves RFC 9728's metadata at `/.well-known/oauth-protected-resource<path>`, built from the resource as section 3.1 says, a path's final slash kept and the path `/` adding nothing, its issuer the discovery URL less `/.well-known/openid-configuration` and its scopes those of the exposed routes. A `tools/call` request of such a route, read as rmcp reads a message, that is not public and carries no credential of its schemes, what `Credentials::of` gives the route read as each scheme reads it, an openid one a `Bearer` alone, is answered 401, unless rmcp refuses its head with its 406 or its 415, which come first, with `WWW-Authenticate: Bearer resource_metadata="…", scope="…"`, so that a client signs its user in; every other message passes. The URL is `https://` and the `Host`, `http://` for a loopback host. Each tool carries its `securitySchemes` in `_meta`, and a 401 of an openid route the challenge in `_meta["mcp/www_authenticate"]`, which ChatGPT reads. `.mcp` refuses a path axum cannot serve, with a parameter or with a character a request does not name as it is, tools given a caller, as it serves many, each with their own credential, and an openid scheme whose URL is not a discovery URL. The Origin check does not apply to the metadata, which a page reads only when `server::cors` lists it.

## A complete example

Notes kept per user: a token for a login, notes to list, read, write and watch, and statistics for operators holding a key. The web page and the command line use bearer tokens, the operators' scripts a key. The contract is one `quoll::api!`, its models a file per domain, as is the server. The sessions and the store, both in memory, are in the repository, `examples/notes/server/src/sessions.rs` and `store.rs`, beside the helpers they share, `utils.rs`, the hashing of passwords included, and are not shown here.

`api/Cargo.toml`

```toml
[package]
name = "notes-api"
edition = "2024"

[features]
server = ["quoll/server"]
client = ["quoll/client"]

[dependencies]
quoll = { git = "https://github.com/4thlabs/quoll" }
schemars = "1"
serde = { version = "1", features = ["derive"] }
```

`api/src/lib.rs`

```rust
//! The contract of the notes example, which the server implements and its clients call.

mod admin;
mod api;
mod auth;
mod notes;

pub use admin::*;
pub use api::*;
pub use auth::*;
pub use notes::*;
```

`api/src/api.rs`

```rust
use quoll::{Created, Events, Form};

use crate::{Login, NewNote, Note, NoteEvent, NoteFilter, Stats, TokenResponse};

quoll::api! {
    /// Notes, kept per user.
    pub api Api = "/api";

    pub scheme Key = header "X-Api-Key";

    pub group Auth {
        /// Trades a login for a token.
        POST "/token" => token(login: Form<Login>) -> TokenResponse;
    }

    #[auth(Bearer)]
    pub group Notes {
        /// The notes of the caller, 20 a page, narrowed by a text or a tag.
        GET    "/notes"             => search(query filter: NoteFilter) -> Vec<Note>;
        /// A note of the caller, by its id.
        GET    "/notes/{id}"        => get(id: i64) -> Note;
        /// Writes a new note, and gives it with its id.
        POST   "/notes"             => create(note: NewNote) -> Created<Note>;
        /// Replaces the title and the body of a note.
        PUT    "/notes/{id}"        => update(id: i64, note: NewNote) -> Note;
        /// Removes a note.
        DELETE "/notes/{id}"        => remove(id: i64);
        /// The changes of a note as they happen, until it is removed.
        GET    "/notes/{id}/events" => events(id: i64) -> Events<NoteEvent>;
    }

    #[auth(Key)]
    pub group Admin {
        /// The counts of users and notes, for an operator.
        GET "/admin/stats" => stats() -> Stats;
    }
}
```

`api/src/auth.rs`

```rust
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Login {
    pub user: String,
    pub password: String,
}

/// Never shows the password.
impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TokenResponse {
    /// Sent as `Authorization: Bearer <token>` to the routes of the notes.
    pub access_token: String,
}

/// Never shows the token.
impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse").finish_non_exhaustive()
    }
}
```

`api/src/notes.rs`

```rust
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub id: i64,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewNote {
    pub title: String,
    pub body: String,
}

pub const CONTAINS_LIMIT: usize = 1000;

/// Each key given, and not empty, narrows the search.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteFilter {
    /// Notes whose title or text holds this, whatever the case of its ASCII letters: 1000 characters at most.
    #[schemars(length(max = CONTAINS_LIMIT))]
    pub contains: Option<String>,
    /// Notes tagged so, by a `#word` of their title or their text: `#milk` or `milk,` is `milk`.
    pub tag: Option<String>,
    /// The page, of 20 notes in the order they were written, from 1, the first when it is missing.
    pub page: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoteEvent {
    Edited(Note),
    /// The last event of the note's stream.
    Removed {
        id: i64,
    },
}
```

`api/src/admin.rs`

```rust
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Stats {
    pub users: u64,
    pub notes: u64,
}
```

`api/src/bin/openapi.rs`

```rust
fn main() {
    println!("{}", notes_api::Api::openapi().to_json_pretty());
}
```

`server/src/lib.rs`

```rust
//! The server of the notes example, its store in memory.

mod admin;
mod app;
mod auth;
mod notes;
mod sessions;
mod store;
mod utils;

pub use app::{App, router, server, tools};
pub use auth::{Operator, User};
pub use sessions::{SESSION_LIFETIME, Sessions};
pub use store::{PAGE_SIZE, Store, StoreError};
pub use utils::random_hex;
```

`server/src/app.rs`

```rust
use std::time::Duration;

use notes_api::{Api, ApiServices};
use quoll::server;
use quoll::tools::{self, Tools};

use crate::{Sessions, Store};

#[derive(Debug, Clone)]
pub struct App {
    pub store: Store,
    pub sessions: Sessions,
}

impl App {
    pub fn in_memory() -> Self {
        Self {
            store: Store::in_memory(),
            sessions: Sessions::default(),
        }
    }
}

pub fn router(app: App) -> axum::Router {
    Api::router(ApiServices {
        auth: app.clone(),
        notes: app.clone(),
        admin: app,
    })
}

/// The routes of the api as tools for an agent, but the login: a password never goes through a model.
pub fn tools(api: &axum::Router) -> Result<Tools, tools::Error> {
    Tools::new(Api::openapi(), api.clone())
        .all()
        .without(["auth_token"])
}

/// The layers go in any order: a request gets its id, then its span, then its deadline and its body's limit.
pub fn server() -> server::Builder {
    server::builder()
        .with(server::request_id())
        .with(server::trace())
        .with(server::timeout(Duration::from_secs(10)))
        .with(server::body_limit(1 << 20))
}
```

`server/src/auth.rs`

```rust
use notes_api::{AuthServer, Key, Login, TokenResponse};
use quoll::{Authenticate, Bearer, Error, Form, Response, Result};

use crate::App;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operator {
    pub name: String,
}

impl AuthServer for App {
    async fn token(&self, login: Form<Login>) -> Result<Response<TokenResponse>> {
        let user = self
            .store
            .check_password(&login.user, &login.password)
            .await
            .map_err(Error::internal)?
            .ok_or_else(|| Error::unauthorized("wrong user or password"))?;

        Ok(Response::new(TokenResponse {
            access_token: self.sessions.open(user),
        }))
    }
}

impl Authenticate<Bearer> for App {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        self.sessions
            .user(&token)
            .ok_or_else(|| Error::unauthorized("unknown or expired token"))
    }
}

impl Authenticate<Key> for App {
    type Caller = Operator;

    async fn authenticate(&self, key: String) -> Result<Operator> {
        self.store
            .operator(&key)
            .ok_or_else(|| Error::unauthorized("unknown key"))
    }
}
```

`server/src/notes.rs`

```rust
use axum::http::header::LOCATION;
use notes_api::{CONTAINS_LIMIT, NewNote, Note, NoteEvent, NoteFilter, NotesServer};
use quoll::{Error, Events, Response, Result};

use crate::{App, User};

impl NotesServer for App {
    async fn search(&self, user: &User, filter: NoteFilter) -> Result<Response<Vec<Note>>> {
        // The document says 1000 at most: a caller who skips its check meets the same rule, and a search under the
        // store's lock stays short.
        if filter
            .contains
            .as_ref()
            .is_some_and(|text| text.chars().count() > CONTAINS_LIMIT)
        {
            return Err(Error::bad_request(format!(
                "`contains` holds more than {CONTAINS_LIMIT} characters"
            )));
        }

        Ok(Response::new(self.store.notes(user.id, &filter)))
    }

    async fn get(&self, user: &User, id: i64) -> Result<Response<Note>> {
        self.store
            .note(user.id, id)
            .map(Response::new)
            .ok_or_else(|| Error::not_found("no such note"))
    }

    async fn create(&self, user: &User, note: NewNote) -> Result<Response<Note>> {
        let note = self.store.add(user.id, note);
        let location = format!("/api/notes/{}", note.id);

        Ok(Response::new(note).header(LOCATION, location))
    }

    async fn update(&self, user: &User, id: i64, note: NewNote) -> Result<Response<Note>> {
        self.store
            .replace(user.id, id, note)
            .map(Response::new)
            .ok_or_else(|| Error::not_found("no such note"))
    }

    async fn remove(&self, user: &User, id: i64) -> Result<Response<()>> {
        self.store.remove(user.id, id);
        Ok(Response::new(()))
    }

    async fn events(&self, user: &User, id: i64) -> Result<Response<Events<NoteEvent>>> {
        let changes = self
            .store
            .watch(user.id, id)
            .ok_or_else(|| Error::not_found("no such note"))?;

        Ok(Response::new(Events::new(changes)))
    }
}
```

`server/src/admin.rs`

```rust
use notes_api::{AdminServer, Stats};
use quoll::{Response, Result};

use crate::{App, Operator};

impl AdminServer for App {
    async fn stats(&self, _operator: &Operator) -> Result<Response<Stats>> {
        Ok(Response::new(self.store.stats()))
    }
}
```

`server/src/main.rs`

```rust
use notes_server::App;
use quoll::Bearer;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let app = App::in_memory();
    let password = notes_server::random_hex();
    let demo = app.store.add_user("demo", &password).await?;

    // An agent that runs `notes-server --stdio` gets the tools on its pipes alone, as the demo user.
    if std::env::args().nth(1).as_deref() == Some("--stdio") {
        // stdout carries MCP alone: the logs go to stderr.
        tracing_subscriber::fmt()
            .with_writer(|| quoll::log::Scrubbed::new(std::io::stderr()))
            .init();

        let tools = notes_server::tools(&notes_server::router(app))?;

        tools.with_caller::<App, Bearer>(demo).stdio().await?;
        return Ok(());
    }

    // Every line the subscriber writes goes through `Scrubbed`, which takes the secrets out of it.
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
        .init();

    let key = app.store.add_operator("ops")?;

    println!("throwaway credentials of a demo, made anew at each start:");
    println!("sign in as demo, password {password}, at POST /api/token");
    println!("an operator's X-Api-Key: {key}");

    // A release sets NOTES_PAGE=web/dist, the page `cargo quoll build` bundles, to serve it beside the api on one
    // origin. `cargo quoll dev` does not set it: Vite serves the page there, and proxies `/api` here.
    let mut server = notes_server::server();

    if let Some(page) = std::env::var_os("NOTES_PAGE") {
        println!("the page of {} at http://localhost:8080/", page.display());
        server = server.page(page);
    }

    // An agent calls the same routes at `/mcp`, with the token of a user.
    let api = notes_server::router(app);
    let mcp = notes_server::tools(&api)?.mcp("/mcp")?;

    println!("the MCP endpoint of its tools at http://localhost:8080/mcp");

    // Until Ctrl-C or SIGTERM, then up to 5 s for the requests it serves.
    server.serve("0.0.0.0:8080", api.merge(mcp)).await?;
    Ok(())
}
```

`server/tests/notes.rs`

```rust
use notes_api::{Api, NewNote, Notes};
use notes_server::User;
use quoll::client;

fn served(app: notes_server::App) -> axum::Router {
    notes_server::server().into_router(notes_server::router(app))
}

#[tokio::test]
async fn a_created_note_reads_back() -> anyhow::Result<()> {
    let app = notes_server::App::in_memory();
    let token = app.sessions.open(User {
        id: 1,
        name: "ana".into(),
    });
    let url = quoll::test::spawn(served(app)).await;
    let api = client::builder()
        .with(client::bearer(token))
        .build::<Api>(&url)?;

    let created = api
        .notes()
        .create(NewNote {
            title: "Milk".into(),
            body: String::new(),
        })
        .await?;
    let read = api.notes().get(created.id).await?;

    assert_eq!(read.title, "Milk");
    Ok(())
}

#[tokio::test]
async fn a_call_without_token_is_refused() -> anyhow::Result<()> {
    let url = quoll::test::spawn(served(notes_server::App::in_memory())).await;
    let api = Api::client(&url)?;

    let error = api.notes().get(1).await.unwrap_err();

    assert_eq!(error.status(), Some(reqwest::StatusCode::UNAUTHORIZED));
    Ok(())
}
```

`cli/src/main.rs`

```rust
use futures::StreamExt;
use notes_api::{Api, Auth, Login, NewNote, NoteFilter, Notes};
use quoll::{Form, client};
use reqwest::StatusCode;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let url = std::env::var("NOTES_URL")?;
    let login = Login {
        user: std::env::var("NOTES_USER")?,
        password: std::env::var("NOTES_PASSWORD")?,
    };
    let token = Api::client(&url)?.auth().token(Form(login)).await?;

    let api = client::builder()
        .with(client::user_agent("notes-cli/0.1"))
        .with(client::request_id())
        .with(client::retry(3))
        .with(client::bearer(token.access_token))
        .build::<Api>(&url)?;

    let created = api
        .notes()
        .create(NewNote {
            title: "Milk".into(),
            body: String::new(),
        })
        .await?;
    let filter = NoteFilter {
        contains: Some("milk".into()),
        ..Default::default()
    };

    for note in api.notes().search(filter).await? {
        println!("{} {}", note.id, note.title);
    }

    match api.notes().get(999).await {
        Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => println!("no note 999"),
        found => println!("{:?}", found?),
    }

    let mut events = api.notes().events(created.id).await?;

    while let Some(event) = events.next().await {
        println!("{:?}", event?);
    }

    Ok(())
}
```

`Cargo.toml`, the one of its own workspace, in the repository's `examples/notes/`: `cargo quoll dev` in its directory runs the server and Vite, `cargo quoll build` writes the TypeScript then bundles the page, in CI too, so that a change of the contract that breaks the page breaks the pull request.

```toml
[workspace]
members = ["api", "server", "cli"]
resolver = "3"

[[workspace.metadata.quoll.api]]
package = "notes-api"
bin = "openapi"
output = "web/openapi.json"
after = [["npx", "--no", "orval"]]

[[workspace.metadata.quoll.server]]
package = "notes-server"
url = "http://127.0.0.1:8080"

[workspace.metadata.quoll.web]
dir = "web"
dev = ["npm", "run", "dev"]
build = ["npm", "run", "build"]
```

`web/vite.config.ts`

```typescript
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      // The server's `url` in the workspace's Cargo.toml, `[[workspace.metadata.quoll.server]]`: the two change together.
      "/api": "http://127.0.0.1:8080",
    },
  },
});
```

`web/orval.config.ts`: one file, whose hooks' data is the body the mutator returns.

```typescript
import { defineConfig } from "orval";

export default defineConfig({
  notes: {
    input: "./openapi.json",
    output: {
      target: "./src/api/generated.ts",
      client: "react-query",
      httpClient: "fetch",
      override: {
        mutator: { path: "./src/api/fetch.ts", name: "apiFetch" },
        // The hooks' data is the body, which the mutator returns, not orval's `{ data, status, headers }`.
        fetch: { includeHttpResponseReturnType: false },
      },
    },
  },
});
```

The page takes a bearer token, which `EventSource` cannot send: `apiEvents` reads the events with `fetch`, and splits them itself, as quoll's server writes them, each line ending in `\n`. Every event that has data is an item, whatever its name, an event with no data and a comment are skipped, and an `event: problem` ends the stream with an error; `onOpen` hears of its opening, after which the page reads the note again, and `onEnd` of an end the page did not ask for, a failure or a clean end. An error the server answers is an `ApiError`, whose message is the problem's detail, which the page shows; a refusal of the token the page holds signs it out.

`web/src/api/fetch.ts`

```typescript
import type { Problem } from "./generated";

let token: string | undefined;

export function signIn(accessToken: string) {
  token = accessToken;
}

export function signOut() {
  token = undefined;
}

// An error the server answered, its message the problem's detail: what the page shows. `expired` when the server
// refused the token that the page still holds: it expired, or the server that gave it restarted.
export class ApiError extends Error {
  readonly status: number;
  readonly problem: Problem | undefined;
  readonly expired: boolean;

  constructor(status: number, problem?: Problem, expired = false) {
    super(problem?.detail ?? problem?.title ?? `the server answered ${status}`);
    this.name = "ApiError";
    this.status = status;
    this.problem = problem;
    this.expired = expired;
  }
}

// The error type of orval's hooks, whatever the problem a route declares: every one is a `Problem`.
export type ErrorType<_Body> = ApiError;

function authorization(init?: HeadersInit): Headers {
  const headers = new Headers(init);

  if (token) {
    headers.set("Authorization", `Bearer ${token}`);
  }

  return headers;
}

export function isExpired(error: unknown): boolean {
  return error instanceof ApiError && error.expired;
}

// The error of a request sent with the token `sent`. A refusal of a token signed out since, answered late, is no news
// of the session the page holds now.
async function apiError(response: Response, sent: string | undefined): Promise<ApiError> {
  const expired = response.status === 401 && sent !== undefined && sent === token;

  return new ApiError(response.status, await problemOf(response), expired);
}

// A proxy that cannot reach the server answers with no problem, and a body may be cut: the status alone is the error.
async function problemOf(response: Response): Promise<Problem | undefined> {
  if (!response.headers.get("Content-Type")?.startsWith("application/problem+json")) {
    return undefined;
  }

  try {
    return await response.json();
  } catch {
    return undefined;
  }
}

export async function apiFetch<T>(url: string, init: RequestInit): Promise<T> {
  const sent = token;
  const response = await fetch(url, { ...init, headers: authorization(init.headers) });

  if (!response.ok) {
    throw await apiError(response, sent);
  }

  // A 204 or a 205 has no body: `null`, the JSON of an `Option` that is `None`.
  const empty = response.status === 204 || response.status === 205;

  return (empty ? null : await response.json()) as T;
}

export type EventHandlers<T> = {
  // Each event's data, parsed.
  onItem: (item: T) => void;
  // The stream is open: what changed before it is not in it.
  onOpen?: () => void;
  // An end that was not asked for: the error of a failure, before the stream or within it, or nothing when the
  // server ended the stream.
  onEnd?: (error?: unknown) => void;
};

// Reads a stream of server-sent events until the function it returns is called.
export function apiEvents<T>(
  url: string,
  { onItem, onOpen = () => {}, onEnd = logFailure }: EventHandlers<T>,
): () => void {
  const controller = new AbortController();

  function ended(error?: unknown) {
    if (!controller.signal.aborted) {
      onEnd(error);
    }
  }

  readEvents(url, onItem, onOpen, controller.signal).then(() => ended(), ended);

  return () => controller.abort();
}

function logFailure(error?: unknown) {
  if (error !== undefined) {
    console.error(error);
  }
}

async function readEvents<T>(url: string, onItem: (item: T) => void, onOpen: () => void, signal: AbortSignal) {
  const sent = token;
  const response = await fetch(url, { headers: authorization(), signal });

  if (!response.ok) {
    throw await apiError(response, sent);
  }

  // A 204 or a 205 has no body: a stream that ends at once.
  if (response.body === null) {
    return;
  }

  onOpen();

  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = "";

  for (;;) {
    const { done, value } = await reader.read();

    if (done) {
      return;
    }

    // A chunk may end within an event: its start waits in `buffer` for the next one.
    const blocks = (buffer + value).split("\n\n");
    buffer = blocks.pop() ?? "";

    for (const block of blocks) {
      const { event, data } = parseEvent(block);

      if (data === undefined) {
        continue;
      }

      // The stream failed after its 200: the problem says the status it would have answered.
      if (event === "problem") {
        const problem: Problem = JSON.parse(data);

        throw new ApiError(problem.status ?? 500, problem);
      }

      onItem(JSON.parse(data) as T);
    }
  }
}

// One event, its lines `field: value`; a line that starts with `:` is a comment.
function parseEvent(block: string): { event?: string; data?: string } {
  let event: string | undefined;
  let data: string | undefined;

  for (const line of block.split("\n")) {
    const colon = line.indexOf(":");
    const field = colon < 0 ? line : line.slice(0, colon);
    const value = colon < 0 ? "" : line.slice(colon + 1).replace(/^ /, "");

    if (field === "event") {
      event = value;
    } else if (field === "data") {
      data = data === undefined ? value : `${data}\n${value}`;
    }
  }

  return { event, data };
}
```

`web/src/notes/NoteView.tsx`, a note, edited in a `NoteEditor` beside it, read again when it changes elsewhere, and saying when its changes no longer arrive.

```typescript
import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useEffectEvent, useState } from "react";

import { apiEvents, isExpired } from "../api/fetch";
import {
  getNotesEventsUrl,
  getNotesGetQueryKey,
  getNotesSearchQueryKey,
  type NewNote,
  type Note,
  type NoteEvent,
  useNotesGet,
  useNotesRemove,
  useNotesUpdate,
} from "../api/generated";
import { ErrorMessage } from "../ErrorMessage";
import { NoteEditor } from "./NoteEditor";

type Props = {
  id: number;
  onClosed: () => void;
  onExpired: () => void;
};

export function NoteView({ id, onClosed, onExpired }: Props) {
  const queryClient = useQueryClient();

  function listChanged() {
    queryClient.invalidateQueries({ queryKey: getNotesSearchQueryKey() });
  }

  const { data: note, error, refetch } = useNotesGet(id);
  // The cache follows a change here, as `mutate`'s own callbacks do not once the view is gone. The note is read
  // again rather than set to the answer, which a change elsewhere, read meanwhile, may be newer than.
  const update = useNotesUpdate({
    mutation: {
      onSuccess: () => {
        queryClient.invalidateQueries({ queryKey: getNotesGetQueryKey(id) });
        listChanged();
      },
    },
  });
  const remove = useNotesRemove({ mutation: { onSuccess: listChanged } });
  const [editing, setEditing] = useState(false);
  // Whether the note's events still arrive; following them again starts a new stream.
  const [live, setLive] = useState(true);
  const [follows, setFollows] = useState(0);

  // Another tab or the command line changed the note: read it again, or close it once it is removed.
  const changed = useEffectEvent((event: NoteEvent) => {
    listChanged();

    switch (event.kind) {
      case "edited":
        refetch();
        break;
      case "removed":
        onClosed();
        break;
    }
  });

  // A change made before the stream opened is not in it: the note is read again once it is open.
  const opened = useEffectEvent(() => refetch());

  // The stream ended before the note was removed: the server stopped, or the network failed.
  const ended = useEffectEvent((error?: unknown) => {
    if (isExpired(error)) {
      onExpired();
    } else {
      setLive(false);
    }
  });

  useEffect(() => {
    return apiEvents<NoteEvent>(getNotesEventsUrl(id), { onItem: changed, onOpen: opened, onEnd: ended });
  }, [id, follows]);

  if (!note) {
    return error ? <ErrorMessage error={error} /> : <p>Loading</p>;
  }

  function follow() {
    setLive(true);
    setFollows(follows + 1);
  }

  function save(changes: NewNote) {
    update.mutate({ id, data: changes }, { onSuccess: () => setEditing(false) });
  }

  function removeNote() {
    remove.mutate({ id }, { onSuccess: onClosed });
  }

  return (
    <>
      <ErrorMessage error={error} />
      {!live && (
        <p role="status">
          Changes made elsewhere no longer show. <button onClick={follow}>Follow them again</button>
        </p>
      )}
      {editing ? (
        <NoteEditor
          note={note}
          saving={update.isPending}
          error={update.error}
          onSave={save}
          onCancel={() => setEditing(false)}
        />
      ) : (
        <NoteText note={note} error={remove.error} onEdit={() => setEditing(true)} onRemove={removeNote} />
      )}
    </>
  );
}

type NoteTextProps = {
  note: Note;
  error: Error | null;
  onEdit: () => void;
  onRemove: () => void;
};

function NoteText({ note, error, onEdit, onRemove }: NoteTextProps) {
  return (
    <article className="note">
      <h2>{note.title}</h2>
      <p className="body">{note.body}</p>
      <div className="actions">
        <button onClick={onEdit}>Edit</button>
        <button onClick={onRemove}>Remove</button>
      </div>
      <ErrorMessage error={error} />
    </article>
  );
}
```

## What does not compile

- A `{name}` with no argument of that name; an argument that is neither in the string, a header, the query struct nor the one body.
- Two bodies; a body on `GET`, `HEAD` or `OPTIONS`; a stream, `Events`, `JsonLines` or `ByteStream`, or a `TcpTunnel`, as a body; a result on `HEAD`, whose answer has no body.
- A path parameter of a type the macro sees is not read from text: a `Vec` or another collection, a map, an `Option`, a reference, a tuple, or `Form`, `Text`, `Bytes`, `Created` or a stream; a header of such a type, but an `Option` of a type read from text. A struct of the application cannot be told from an enum of unit variants, and is refused when it is called: the server answers 500, logged, and the client a misuse error, before sending.
- A literal segment or a literal key of the query of other characters than ASCII letters, digits and `-._~`, or `.` or `..`; a key whose brackets are not closed, `filter[name`, come first, `[name]`, are followed by text, `a[b]c`, or hold a bracket, `.` or `..`.
- A query struct and a query in the string together; two query structs; a query struct whose type is not a struct: a scalar, a `String`, an `Option`, a `Vec`...
- `#[join(...)]` with a separator other than `","`, `" "` and `"|"`, twice, on an argument that is not a `key={name}` of the query, or on an argument that is not a `Vec` of a type read from text; another attribute on an argument.
- A header read by two arguments; an argument that is a header or the query struct and a `{name}` of the string too.
- A header that quoll or HTTP writes itself, `Content-Type`, `Content-Length`, `Host`, `Transfer-Encoding` and the hop-by-hop ones, and `Authorization` on a route that takes a scheme.
- A `Created<T>` or an `Accepted<T>` of a type of quoll's, `Created<Text>`, `Bytes`, a stream, a `TcpTunnel` or a `Form`: its `T` is the JSON it answers.
- A route `-> TcpTunnel` in a contract with a server side, an api or a `quoll::group!` without `#[server(none)]`, whatever the features: quoll's server does not open a tunnel yet, and the message says to write `#[server(none)]`.
- A route `-> TcpTunnel` in a contract built for a browser, wasm32-unknown-unknown, with the feature `client`: a browser gives no connection to switch, and the message, ``a route `-> TcpTunnel` has no client in a browser``, says to build the client for a native target or to move the route into a contract the page does not use.
- In `#[header(...)]`: anything but `"name" = value`, `"name" = none` or `none`; a name that is not a token, or a header that quoll or HTTP writes but `Content-Type`; a value that is not visible ASCII with blanks inside it only, a string or a `&str` constant's; a header named twice by one item, `none` twice, or a header left beside `#[header(none)]`; a `none` on the api, in the api's own block on a header the parent does not fix, or, in any block, a route's on a header its group already leaves; a `Content-Type` of another media type than the body's or of another charset than UTF-8, a route's own on a route with no body, or any on a `Bytes` body; a header that carries the credential of a scheme the route takes; `#[header(...)]` on a scheme. What a group of another block takes of its api's is checked by the api, its message on the group in the list; what it leaves is not.
- One method and path twice in an api, whichever blocks its groups come from, unless a field both routes fix in their `#[body(...)]` has two values of one kind; two such routes in an api with a document, or in a `quoll::group!` with one.
- In `#[body(...)]`: anything but `"name" = value`, a value that is not a bool, a number of an `i64` or a `u64` or a finite float, or a string; a field named twice by one route; `#[body(...)]` on the api, a group or a scheme, on a route with no body, or with a `Text` or a `Bytes` body.
- A group less visible than its api, whose router and client name the group's items.
- A group listed twice, or of the name of another group of the api; an empty list; a path of the list that is not a group, or a group named alone that is not in scope; a group of the list with `#[openapi(none)]` or `#[server(none)]` in an api with a document, with `#[server(none)]` in an api that serves, or with `#[client(none)]` in an api that calls. A `quoll::group!` with no group, two groups, an api or a scheme.
- Two items the macro writes with one name: a group named as its api, or as the `NotesServer`, `NotesClient`, `ApiServices` or `ApiClient` the contract writes for another; two routes of one operation id, as `tags_list` in a group `Note` and `list` in a group `NoteTags`, both `note_tags_list`.
- A route left out of a service or a fake, a handler or a fake's method of the wrong signature: Rust's own errors on the trait.
- With the server, an argument it could not receive owned: `&mut X`, `&&X`, `&dyn Trait`, `&impl Trait`, the message saying what to write; and a `&X` whose `X` has no size, `&Path` or `&OsStr`, rustc's error on the contract's type then. On both sides, a `&'a X` with a lifetime other than `'static` or `'_`.
- `client::builder().build::<T>(url)` for a type that is not the api of a contract: the message says what an api is.
- A group without a service; a service of a group with authentication that does not implement `Authenticate` for its schemes; two schemes of one `#[auth(A | B)]` giving callers of two types; scopes on a caller that does not implement `Scoped`.
- A scheme in `#[auth(...)]` that is neither given by the crate, declared in the contract nor a type implementing `Scheme`; one without a side its api or its group has, `ServerScheme` for one that serves, `ClientScheme` for one that calls; a scheme's credential that is not `Send`; `key::<S>` for a scheme that does not implement `ClientScheme`; an `impl Scheme` with a `read` or a `Credential`, which belong to `ServerScheme`; two schemes of one `NAME` in an api's block, which names a scheme in the OpenAPI document (from two blocks, `Api::openapi()` panics), or a `NAME` of other characters than ASCII letters, digits, `.`, `-` and `_`.
- A type of a contract that does not implement `JsonSchema`, unless the api or the `quoll::group!` says `#[openapi(none)]` or `#[server(none)]`; `#[openapi(...)]` with anything but `none`, or on a scheme, a route or a group of the api's block.
- `#[server(none)]` with `#[client(none)]`, a contract with no side; `#[server(...)]` or `#[client(...)]` with anything but `none`, twice, or on a scheme, a route or a group of the api's block; an `#[openapi(...)]` beside `#[server(none)]`, which leaves out the document already. An `#[error(...)]` in a contract with `#[client(none)]`. An item of the side a contract does not have, named by the application: rustc's own error.
- In `#[auth(...)]`: `none` beside a scheme or an option; a scheme twice in an alternative, or more than four; in the api's block, a path to a declared scheme, `self::Key`, and anywhere, a path through `quoll` to the crate's, `quoll::Bearer`, which are named alone; two schemes of an alternative of one `NAME`, as `Key | crate::Key` in a `quoll::group!`; two schemes of an alternative that read one place, `Bearer | Login` for an `openid` scheme or two header schemes of one header; `optional` or `scopes` twice, or an option it does not take; `scopes()` empty, a scope written twice or that is not an OAuth `scope-token`; `optional` with `scopes`.
- A declared scheme of a kind other than `header`, `cookie`, `query` and `openid`; named `Bearer`, `Basic` or `none`, with a name that is not ASCII, or with the name of another scheme or of an item the macro writes; a header that quoll or HTTP writes, `Authorization` or `Cookie`; a header or a cookie whose name is not a token, a query key other than letters, digits and `-._~`; an `openid` URL that is not `http(s)://`; a scheme less visible than a group that takes it; `#[auth(...)]` on a scheme.
- An argument that reads the credential of a scheme its route takes: the header of a header scheme, `Cookie` beside a cookie scheme, the query key of a query scheme.
- `#[cache(...)]` on a write: "only a `GET` route is cached: a write of the group forgets the group's cached answers"; on a `HEAD`: "`#[cache(...)]` goes on a `GET` route: a `HEAD` reads the answer its `GET` keeps"; on an `OPTIONS`: "`#[cache(...)]` goes on a `GET` route"; on a stream or a `TcpTunnel`: "a stream is not cached: `#[cache(...)]` goes on a route whose result is a value, a `Text` or `Bytes`"; on a group or on the api: "`#[cache(...)]` goes on a `GET` route"; twice on a route.
- In `#[cache(...)]`: a duration with no unit, `fresh = 30`: "a duration is an integer and its unit: `500ms`, `30s`, `5min`, `1h` or `1d`"; no `fresh`; a setting other than `fresh`, `stale` and `capacity`, or one twice; a `capacity` with a unit, or of 0, which keeps no answer; a `fresh` of zero with no `stale`, which keeps no answer either.
- With the server, a route argument of a cached route, or the credential of one of its schemes, with no `Hash`, `Eq` or `Clone`: rustc's error on the argument's type or on the scheme, one per missing trait.

Each message the macro writes points at the token at fault and says what it expected, and has a test (trybuild).

## Version A, the other spelling

Attributes on a trait. Not chosen, but kept possible: both spellings are read into one model of the api, from which one generator writes the code, so A can be added later, or groups of both sit in one api, as an api lists its groups through their descriptors. Neither spelling says anything the other cannot.

```rust
#[quoll::group(auth = Bearer)]
pub trait Notes {
    #[get("/notes/{id}")]
    async fn get(&self, id: i64) -> Result<Note>;

    #[post("/notes")]
    async fn create(&self, note: NewNote) -> Result<Created<Note>>;
}

#[quoll::api(prefix = "/api", groups(Notes))]
pub struct Api;
```

rustfmt formats it and rust-analyzer reads it as any Rust; it repeats `&self`, `async` and `Result` on every route. B reads as a table of routes, and the compiler checks both the same way.

## Later

Decided, not in the first version. The first two change no contract already written.

1. **Typed errors per route** of quoll's server, as the Errors section says.
2. **Pagination by header.** GitHub pages with a `Link` header (`rel="next"`, `rel="last"`), which a result cannot say yet: a result `Paged<T>` carrying it, and on the client `.pages()`, a stream that follows the links.
3. **A `quoll::PathValue` derive** on unit enums and newtypes, so that a path parameter not read from text is refused at compile time: a struct of the application in a path no longer compiles.
4. **A `subscribe` helper** for the web side, in an npm package of its own: `subscribe<T>(url, onItem, init)` reads a stream with `fetch`, so that it sends a header credential, calls `onItem` with each item parsed and returns the function that stops it. It reads `Events`, every event that has data an item whatever its name and `event: problem` an error, and `JsonLines`, an aborted body an error, not a clean end, and does not connect again after a clean end; `ByteStream` too, with `onChunk`.
5. **Two routes of one method and path in the OpenAPI document**, told apart by their `#[body(...)]`: one operation whose body is a `oneOf` of their bodies with a `discriminator` on the field that tells them apart, so that an api with a document takes them.
6. **A page embedded in the binary**, another source that `.page(..)` takes, if a real need comes: the page stays a directory read at run time until then.
7. **Resuming a followed stream**: an `id:` per event on the server, `Last-Event-ID` read by the handler, the last `id` and the `retry:` kept by the client, and given to `client::follow`, starting with the server.
