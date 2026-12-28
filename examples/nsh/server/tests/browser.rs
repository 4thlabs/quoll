//! The page that `cargo quoll build` makes, in a real browser: the server serves it beside the api on one origin, as
//! in a release, and the test drives a headless Chrome through its DevTools protocol.
//!
//! It is ignored by default, as it needs the page and a browser. CI's job `nsh` runs it, after `cargo quoll build`:
//! `CHROME=google-chrome cargo test -p list-server --test browser -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use list_api::{Api, ApiClient, Items, NewItem};
use quoll::server;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStderr, Command};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// How long the browser has for each step: the page loads its runtime first.
const DEADLINE: Duration = Duration::from_secs(60);

/// How long a call of the DevTools has for its answer: a wait of the page's, bounded by [`DEADLINE`], and a margin.
const ANSWER_DEADLINE: Duration = Duration::from_secs(70);

/// What the answer about Milk and Bread, neither done, shows: its Markdown's texts end to end.
const ANSWER: &str = "The list•Milk, to do•Bread, to do0 of 2 done.";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the page of `cargo quoll build` in app/dist/List, and a browser in CHROME"]
async fn the_page_runs_in_a_browser() {
    let chrome = std::env::var("CHROME")
        .expect("`CHROME` names a browser: google-chrome, or the path of chrome-headless-shell");
    let page = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../app/dist/List");

    assert!(
        page.join("index.html").is_file(),
        "no page in {}: run `cargo quoll build` in examples/nsh first",
        page.display()
    );

    // Pieces a little apart, so that the answer comes as a stream.
    let router = server::builder()
        .page(&page)
        .into_router(list_server::router(Duration::from_millis(20)));
    let url = quoll::test::spawn(router).await;
    let api = Api::client(&url).expect("the server's URL is one");

    add(&api, "Milk").await;

    let profile = tempfile::tempdir().expect("a directory for the browser's profile");
    let mut browser = Browser::start(&chrome, profile.path()).await;
    let mut tab = browser.open(&format!("{url}/")).await;

    // An item added before the page opened, then one added while it shows.
    tab.wait_for_text("Milk").await;
    add(&api, "Bread").await;
    tab.wait_for_text("Bread").await;

    tab.press("Sum up").await;
    tab.wait_until(
        "the whole answer, its stream ended",
        &format!(
            "(document.querySelector('[data-testid=\"answer\"]')?.textContent ?? '') === {} \
             && !document.body.innerText.includes('Writing…')",
            json!(ANSWER)
        ),
    )
    .await;

    browser.close().await;
}

async fn add(api: &ApiClient, text: &str) {
    let item = NewItem { text: text.into() };

    api.items()
        .add(item)
        .await
        .expect("the server adds an item");
}

/// A headless Chrome, and its DevTools, on a free port.
struct Browser {
    /// Killed when the test fails before [`Browser::close`].
    process: Child,
    devtools: DevTools,
    /// Where its DevTools listen: `ws://127.0.0.1:PORT`.
    address: String,
}

impl Browser {
    /// Starts `chrome` with its profile in `profile`, and connects to its DevTools once it says where they listen.
    async fn start(chrome: &str, profile: &Path) -> Self {
        let mut process = Command::new(chrome)
            .args([
                "--headless",
                "--no-sandbox",
                "--disable-gpu",
                "--remote-debugging-port=0",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap_or_else(|error| panic!("CHROME={chrome} does not start: {error}"));
        let stderr = process
            .stderr
            .take()
            .expect("the browser's stderr is piped");
        let browser = timeout(DEADLINE, listening(stderr))
            .await
            .unwrap_or_else(|_| {
                panic!("the browser did not say where its DevTools listen in {DEADLINE:?}")
            });
        let (address, _) = browser.split_once("/devtools/browser/").unwrap_or_else(|| {
            panic!("the browser's DevTools are at an address of no browser: {browser}")
        });
        let address = address.to_owned();
        let devtools = DevTools::connect(&browser).await;

        Self {
            process,
            devtools,
            address,
        }
    }

    /// Opens a tab on `url`: the page's document is there once it returns.
    async fn open(&mut self, url: &str) -> Tab {
        let target = self
            .devtools
            .call("Target.createTarget", json!({ "url": "about:blank" }))
            .await;
        let id = target["targetId"].as_str().expect("a new target has an id");
        let mut tab = Tab {
            devtools: DevTools::connect(&format!("{}/devtools/page/{id}", self.address)).await,
        };

        tab.devtools
            .call("Page.navigate", json!({ "url": url }))
            .await;
        tab
    }

    /// Closes the browser, and waits until its process has exited.
    async fn close(mut self) {
        // Its answer may not come before the socket closes: the process's exit is what counts.
        self.devtools.send("Browser.close", json!({})).await;

        let status = timeout(DEADLINE, self.process.wait())
            .await
            .unwrap_or_else(|_| panic!("the browser did not exit in {DEADLINE:?} once closed"))
            .expect("the browser's process is waited for");

        assert!(status.success(), "the browser exited with {status}");
    }
}

/// The address of the browser's DevTools, from the line where it says it: `DevTools listening on ws://...`. The rest
/// of its stderr is read and dropped, so that the browser never blocks on a full pipe.
async fn listening(stderr: ChildStderr) -> String {
    let mut lines = BufReader::new(stderr).lines();

    while let Some(line) = lines.next_line().await.expect("the browser's stderr reads") {
        let Some(address) = line.strip_prefix("DevTools listening on ") else {
            continue;
        };

        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        return address.trim().to_owned();
    }

    panic!("the browser exited before it said where its DevTools listen");
}

/// A connection to the DevTools of the browser or of one of its tabs.
struct DevTools {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    last_id: u64,
}

impl DevTools {
    async fn connect(address: &str) -> Self {
        let (socket, _) = tokio_tungstenite::connect_async(address)
            .await
            .unwrap_or_else(|error| {
                panic!("the DevTools at {address} refuse a connection: {error}")
            });

        Self { socket, last_id: 0 }
    }

    /// Sends `method`, and gives the id of its call.
    async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.last_id += 1;

        let call = json!({ "id": self.last_id, "method": method, "params": params });

        self.socket
            .send(Message::text(call.to_string()))
            .await
            .unwrap_or_else(|error| panic!("the DevTools take no call of {method}: {error}"));
        self.last_id
    }

    /// Calls `method`, and gives its result within [`ANSWER_DEADLINE`]: the events that come meanwhile are dropped.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;

        timeout(ANSWER_DEADLINE, self.answer(method, id))
            .await
            .unwrap_or_else(|_| {
                panic!("the DevTools did not answer {method} in {ANSWER_DEADLINE:?}")
            })
    }

    async fn answer(&mut self, method: &str, id: u64) -> Value {
        while let Some(message) = self.socket.next().await {
            let message = message.unwrap_or_else(|error| {
                panic!("the DevTools failed before they answered {method}: {error}")
            });
            let Message::Text(text) = message else {
                continue;
            };
            let answer: Value = serde_json::from_str(&text).expect("the DevTools answer JSON");

            if answer["id"] == json!(id) {
                assert!(
                    answer["error"].is_null(),
                    "{method} failed: {}",
                    answer["error"]
                );
                return answer["result"].clone();
            }
        }

        panic!("the DevTools closed before they answered {method}");
    }
}

/// A tab of the browser, with the page in it.
struct Tab {
    devtools: DevTools,
}

impl Tab {
    /// Waits until `text` shows in the page.
    async fn wait_for_text(&mut self, text: &str) {
        let condition = format!("document.body.innerText.includes({})", json!(text));

        self.wait_until(&format!("`{text}` showing"), &condition)
            .await;
    }

    /// Waits until the JavaScript `condition` holds, read again on each change of the page, for [`DEADLINE`] at most.
    async fn wait_until(&mut self, what: &str, condition: &str) {
        let waited = format!(
            "new Promise((resolve) => {{
                const done = () => {{
                    if (!document.body || !({condition})) return;
                    observer.disconnect();
                    clearTimeout(timer);
                    resolve(true);
                }};
                const observer = new MutationObserver(done);
                const timer = setTimeout(() => {{ observer.disconnect(); resolve(false); }}, {});
                observer.observe(document, {{ subtree: true, childList: true, characterData: true, attributes: true }});
                done();
            }})",
            DEADLINE.as_millis()
        );

        if self.evaluate(&waited).await != json!(true) {
            let shown = self.evaluate("document.body?.innerText ?? ''").await;

            panic!(
                "{what} never happened in {DEADLINE:?}; the page shows:\n{}",
                shown.as_str().unwrap_or_default()
            );
        }
    }

    /// Presses the view whose label or text is `label`, with the mouse, as a user does.
    async fn press(&mut self, label: &str) {
        let condition = format!("document.querySelector('[aria-label={}]')", json!(label));

        self.wait_until(&format!("`{label}` showing"), &condition)
            .await;

        let center = self
            .evaluate(&format!(
                "(() => {{ const box = {condition}.getBoundingClientRect(); \
                 return [box.x + box.width / 2, box.y + box.height / 2]; }})()"
            ))
            .await;

        for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
            self.devtools
                .call(
                    "Input.dispatchMouseEvent",
                    json!({ "type": kind, "x": center[0], "y": center[1], "button": "left", "clickCount": 1 }),
                )
                .await;
        }
    }

    /// The value of the JavaScript `expression`, a promise's once it settles.
    async fn evaluate(&mut self, expression: &str) -> Value {
        let answer = self
            .devtools
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await;

        answer["result"]["value"].clone()
    }
}
