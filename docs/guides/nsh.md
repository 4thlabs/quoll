# An app in nsh

[nsh](https://github.com/longbridge/nsh) writes an app in Rust that runs natively and in a browser from one source.
The app calls its server through the contract's own client, which builds for the browser too. The example
[`examples/nsh`](../../examples/nsh) is such an app: a shared list that every page sees change live, and a summary of
it that the server streams in Markdown.

This guide shows how the example is put together. [In a browser](client.md#in-a-browser) says what the client does
in a browser, and nsh's own docs say how to write its views.

## The three crates

The example is a workspace of its own, as an application is:

```text
examples/nsh/
  api/      list-api      the contract and its types
  server/   list-server   list-api with the feature "server": the list, its changes and the summary
  app/      list-app      list-api with the feature "client": the app, native and web, with its nsh.json
```

The app depends on the contract with `client`, and on quoll with `client` too, for `client::follow`. It never links
axum. The server never links nsh.

## The server's address

The app makes its client once, as it starts. The address comes from one function:

[`examples/nsh/app/src/address.rs`](../../examples/nsh/app/src/address.rs)

```rust,ignore
/// The client of the server: the one the app was launched with, else at the address it was built with, else at the
/// origin of its page.
pub(crate) async fn connect() -> Result<ApiClient, String> {
    if let Some(api) = LAUNCHED.get() {
        return Ok(api.clone());
    }

    let page = app_url().await;
    let address = address(option_env!("LIST_URL"), page.as_deref())?;

    Api::client(&address).map_err(|error| error.to_string())
}
```

`LIST_URL` is read when the app is built. `cargo quoll dev` sets it, as nsh's dev server serves the page on a port of
its own. Without it, the app calls the origin of its page, which is the server's in a release. A native app built
without `LIST_URL` has no page, and shows the error that names it.

The root component holds the client in a `resource`, and hands it to the screen once it is made. Nothing keeps it in
a static.

## The contract's client, not `fetch`

nsh gives its own `fetch`, but it gives an answer's body all at once. The list's changes and the summary are streams,
which would then arrive only when they end. The contract's client reads them as they come, on every platform, and
types each call.

The cost is that nsh does not see these calls. The `capabilities.network` of `nsh.json` does not list them, and nsh's
stubbed network of its tests does not answer them: a test serves the real server, as [Tests](#tests) shows.

## The live list

The screen follows the list's changes with `client::follow`, which calls the stream again each time it ends or fails:

[`examples/nsh/app/src/screen.rs`](../../examples/nsh/app/src/screen.rs)

```rust,ignore
/// Follows the changes of the list into `items`, on one stream, which the screen holds as long as it shows.
fn follow(api: ApiClient, items: Signal<Option<Vec<Item>>>, feed: Signal<Feed>) {
    spawn(async move {
        let events = api.clone();
        let mut changes = pin!(client::follow(async move || events.items().events().await));

        while let Some(followed) = changes.next().await {
            match followed {
                // The server watches the list for this stream once its call has answered: the list read after it
                // misses no change. So does a reader who fell behind, whose stream the server ended, as it comes
                // back.
                Followed::Connected => read_list(&api, items, feed).await,
                Followed::Item(change) => items.update(|items| {
                    if let Some(items) = items {
                        apply(items, change);
                    }
                }),
                // A change that does not read, from a newer server: the list says what it did.
                Followed::Skipped(_) => read_list(&api, items, feed).await,
                Followed::Reconnecting { error, .. } => feed.set(match error {
                    Some(error) => Feed::Lost(said(&error)),
                    None => Feed::Connecting,
                }),
                // The last state: `follow` ends after it, and calls the stream no more.
                Followed::Stopped(error) => feed.set(Feed::Stopped(said(&error))),
            }
        }
    });
}
```

The task is the screen's. It ends when the screen goes, and the stream with it.

Each time the stream connects, the list is read again. A change made while the stream was down is then on the page.
A failure that calling again would not change, as a 404, stops `follow`: the header then says that the list is no
longer live, and that a reload follows it again.
A change that comes both in the list and in the stream is applied once. The header says "live" only once the list is
read:

[`examples/nsh/app/src/screen.rs`](../../examples/nsh/app/src/screen.rs)

```rust,ignore
/// Reads the list until it is read: the page is live only then. The stream waits meanwhile, and keeps its changes.
async fn read_list(api: &ApiClient, items: Signal<Option<Vec<Item>>>, feed: Signal<Feed>) {
    loop {
        match api.items().list().await {
            Ok(list) => {
                items.set(Some(list));
                feed.set(Feed::Live);
                return;
            }
            Err(error) => {
                feed.set(Feed::Lost(said(&error)));
                timer(READ_AGAIN).await;
            }
        }
    }
}
```

A press of a row sends `toggle(id)`, not the value that the row shows. The server turns the item under its lock, so
two quick presses are two turns, in its order, and the row is back as it was.

The rows are what the stream and the list read at each connection say, and nothing else. The answer of an add or a
toggle only clears the draft, or clears or shows the error of the last action: an added item shows when the stream
brings it, as a turn does. With one source, no answer that comes out of order can leave a row wrong, nor the items in
another order than on the other pages. While the stream is not live, a press could not show what it did: the rows and
Add take no press, Enter adds nothing, the draft stays, and a screen reader says they are disabled:

[`examples/nsh/app/src/screen.rs`](../../examples/nsh/app/src/screen.rs)

```rust,ignore
/// Whether the page takes no change to the list: until the stream is live, as the rows are what the stream and the list
/// read at each connection say, and nothing else.
fn closed(feed: Signal<Feed>) -> impl Fn() -> bool + Copy {
    move || feed.with(|feed| *feed != Feed::Live)
}
```

## The answer, read once

"Sum up" asks for the summary, which the server writes a few words at a time. The app reads it once and never follows
it, as a call again would start it again:

[`examples/nsh/app/src/screen.rs`](../../examples/nsh/app/src/screen.rs)

```rust,ignore
    // One answer at a time, the last asked for: over HTTP/1.1, a browser opens six connections to an origin, and each
    // stream holds one. The page holds two at most, the list's and this one.
    let asking = stored(None::<Spawned<()>>);
```

Each piece goes into a signal, which a Markdown view shows as it grows. A new ask cancels the one before it, so the
page never holds more than two streams: the list's and the summary's.

## The config of `cargo quoll`

The config is in the workspace's `Cargo.toml`. It has no `api`: the app calls the contract's own client, and nothing
reads the OpenAPI document. `web.dev` and `web.build` are nsh's commands.

[`examples/nsh/Cargo.toml`](../../examples/nsh/Cargo.toml)

```toml
# Run by `cargo quoll dev`, ready once its url accepts a connection: `list serve`, the server alone, built without the
# feature `window`. The page of nsh's dev server is of another origin, which `--cors` lets call the api.
[[workspace.metadata.quoll.server]]
package = "list"
url = "http://127.0.0.1:8080"
args = ["serve", "--cors", "http://127.0.0.1:8790,http://localhost:8790"]

# The app: `dev` runs beside the server in `cargo quoll dev`, its page at http://127.0.0.1:8790/, and `build` in
# `cargo quoll build`, which writes the page to `app/dist/List`, both in `dir`. `env` is set for `dev` alone: the app
# built with LIST_URL calls the server there, and one built without it calls its page's origin, which
# `list serve --page app/dist/List` serves in a release.
[workspace.metadata.quoll.web]
dir = "app"
dev = ["nsh", "run", "--target", "web", "--port", "8790", "--auto-reload"]
build = ["nsh", "package", "--target", "web", "--out", "dist"]
env = { LIST_URL = "http://127.0.0.1:8080" }
```

In development, `cargo quoll dev` runs the server and `nsh run`. A change to the server or the contract rebuilds and
restarts the server. nsh rebuilds the app and reloads the page when its sources change. The page is at
`http://127.0.0.1:8790/`:

```bash
cd examples/nsh
cargo quoll dev
```

## A release on one origin

`cargo quoll build` runs `nsh package`, which writes the page to `app/dist/List`, a folder named after the app in
`nsh.json`. The server serves it beside the api, so the page calls its own origin with no CORS:

[`examples/nsh/list/src/serve.rs`](../../examples/nsh/list/src/serve.rs)

```rust,ignore
        if let Some(page) = args.page {
            println!("the page of {} at http://{}/", page.display(), args.address);
            server = server.page(page);
        }
```

```bash
cd examples/nsh
cargo quoll build
LIST_PAGE=app/dist/List cargo run -p list-server
```

## Tests

The app's tests run it on nsh's headless engine. Each test serves the server on port 0 and opens the app as a page
of that origin, as in a release:

[`examples/nsh/app/tests/app.rs`](../../examples/nsh/app/tests/app.rs)

```rust,ignore
    /// The app as a page of the server, before it has read anything.
    fn open_page(&self) -> Headless {
        let config = EngineConfig::new(Root::of::<list_app::App>());

        Headless::start_at_page(config, &format!("{}/", self.url)).expect("the app starts")
    }
```

They are built without `LIST_URL`, and `cargo test` in `examples/nsh` runs them. They need no browser and no web
tools.

The page that `cargo quoll build` makes has a test of its own in a real browser, `server/tests/browser.rs`. It serves
the page and the api on port 0, opens the page in a headless Chrome and drives it through Chrome's DevTools protocol.
It is ignored by default:

```bash
cd examples/nsh
cargo quoll build
CHROME=google-chrome cargo test -p list-server --test browser -- --ignored
```

## The web tools

Building the page needs, beside nsh's CLI:

- the target `wasm32-unknown-unknown`, from `rustup target add wasm32-unknown-unknown`;
- a clang with its `llvm-ar`, as a dependency of nsh compiles C for wasm32. When they are not on the `PATH` under
  these names, `CC_wasm32_unknown_unknown` and `AR_wasm32_unknown_unknown` name them;
- the `wasm-bindgen` CLI of the version that `app/Cargo.toml` pins with `=`, 0.2.130, which nsh runs on the app.

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
```
