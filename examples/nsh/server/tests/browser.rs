//! The page that `cargo quoll build` makes, in a real browser: the server serves it beside the api on one origin, as
//! in a release, and the test drives a headless Chrome through its DevTools protocol.
//!
//! It is ignored by default, as it needs the page and a browser. CI's job `nsh` runs it, after `cargo quoll build`:
//! `CHROME=google-chrome cargo test -p list-server --test browser -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use list_api::{Api, ApiClient, Items, NewItem};
use quoll::server;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// How long the browser has for each step: the page loads its runtime first.
const DEADLINE: Duration = Duration::from_secs(60);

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
    let _browser = open(&chrome, profile.path());
    let mut browser = Browser::connect(profile.path()).await;

    browser.navigate(&format!("{url}/")).await;

    // An item added before the page opened, then one added while it shows.
    browser.wait_for_text("Milk").await;
    add(&api, "Bread").await;
    browser.wait_for_text("Bread").await;

    browser.press("Sum up").await;
    browser
        .wait_until(
            "the whole answer, its stream ended",
            &format!(
                "(document.querySelector('[data-testid=\"answer\"]')?.textContent ?? '') === {} \
                 && !document.body.innerText.includes('Writing…')",
                json!(ANSWER)
            ),
        )
        .await;
}

async fn add(api: &ApiClient, text: &str) {
    let item = NewItem { text: text.into() };

    api.items()
        .add(item)
        .await
        .expect("the server adds an item");
}

/// A headless Chrome on a blank tab, with its DevTools on a free port, which it writes in its profile.
fn open(chrome: &str, profile: &Path) -> Child {
    Command::new(chrome)
        .args([
            "--headless",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg("about:blank")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("the browser starts")
}

/// The page's tab, through Chrome's DevTools protocol.
struct Browser {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    last_id: u64,
}

impl Browser {
    /// Connects to the tab of the page once the browser has written its port and opened the tab.
    async fn connect(profile: &Path) -> Self {
        let started = Instant::now();
        let port_file = profile.join("DevToolsActivePort");

        loop {
            assert!(
                started.elapsed() < DEADLINE,
                "the browser wrote no DevToolsActivePort in {DEADLINE:?}"
            );

            if let Some(tab) = tab(&port_file).await {
                let (socket, _) = tokio_tungstenite::connect_async(tab)
                    .await
                    .expect("the tab's DevTools accept a connection");

                return Self { socket, last_id: 0 };
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Opens `url` in the tab: the page's document is there once the call returns.
    async fn navigate(&mut self, url: &str) {
        self.call("Page.navigate", json!({ "url": url })).await;
    }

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
            self.call(
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": center[0], "y": center[1], "button": "left", "clickCount": 1 }),
            )
            .await;
        }
    }

    /// The value of the JavaScript `expression`, a promise's once it settles.
    async fn evaluate(&mut self, expression: &str) -> Value {
        let answer = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await;

        answer["result"]["value"].clone()
    }

    /// Calls `method`, and gives its result: the events that come meanwhile are dropped.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.last_id += 1;

        let id = self.last_id;
        let call = json!({ "id": id, "method": method, "params": params });

        self.socket
            .send(Message::text(call.to_string()))
            .await
            .expect("the DevTools take a call");

        while let Some(message) = self.socket.next().await {
            let Ok(Message::Text(text)) = message else {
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

/// The DevTools address of the browser's tab, once the browser wrote its port in `port_file` and opened the tab.
async fn tab(port_file: &Path) -> Option<String> {
    let written = tokio::fs::read_to_string(port_file).await.ok()?;
    let port = written.lines().next()?.trim();
    let tabs = reqwest::get(format!("http://127.0.0.1:{port}/json/list"))
        .await
        .ok()?
        .text()
        .await
        .ok()?;
    let tabs: Value = serde_json::from_str(&tabs).ok()?;

    tabs.as_array()?.iter().find(|tab| tab["type"] == "page")?["webSocketDebuggerUrl"]
        .as_str()
        .map(str::to_owned)
}
