//! A tool call in a handler behind `server::timeout`, whose route answers with a body always ready: the call ends at
//! the deadline and gives the handler its output, before the layer drops the handler for the same deadline.

#![cfg(feature = "server")]

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::Path;
use axum::response::Response;
use futures_util::StreamExt;
use http::StatusCode;
use http::request::Parts;
use quoll::server;
use quoll::tools::Tools;
use serde_json::{Value, json};

quoll::api! {
    pub api Lab = "/lab";

    pub group Saves {
        POST "/save/{status}" => save(status: u16) -> u32;
    }
}

/// The deadline of the handler, in ms: long enough for a loaded machine to send the call before it.
const DEADLINE: u64 = 500;

/// How long the second chunk of a body holds its thread, in ms: past the deadline.
const HELD: u64 = DEADLINE + 200;

/// How long a body is always ready, in ms, before it ends.
const READY_FOR: u64 = 2000;

/// A body that gives `first`, then a chunk that holds its thread past the deadline, then chunks always ready.
///
/// The held chunk is the scenario: a slow machine, whose other worker runs the timers while the reader runs, the
/// layer's deadline among them. The reader then stops at the deadline, and its poll ends there, the layer's deadline
/// past for the time driver already.
fn held(first: &'static [u8]) -> Body {
    let start = Instant::now();
    let mut chunks = 0;
    let rest = futures_util::stream::iter(std::iter::from_fn(move || {
        chunks += 1;

        if chunks == 1 {
            std::thread::sleep(Duration::from_millis(HELD));
        }

        (start.elapsed() < Duration::from_millis(READY_FOR)).then(|| Bytes::from_static(b" "))
    }));
    let all = futures_util::stream::once(async move { Bytes::from_static(first) })
        .chain(rest)
        .map(Ok::<_, std::convert::Infallible>);

    Body::from_stream(all)
}

/// The route: an answer of `status`, its body held, then always ready.
async fn save(Path(status): Path<u16>) -> Response {
    let body = match status {
        200 => held(b"7"),
        _ => held(br#"{"status":500"#),
    };
    let content_type = match status {
        200 => "application/json",
        _ => "application/problem+json",
    };
    let mut response = Response::new(body);

    *response.status_mut() = StatusCode::from_u16(status).unwrap();
    response
        .headers_mut()
        .insert(http::header::CONTENT_TYPE, content_type.parse().unwrap());

    response
}

fn tools() -> &'static Tools {
    static TOOLS: OnceLock<Tools> = OnceLock::new();

    TOOLS.get_or_init(|| {
        let router = axum::Router::new().route("/lab/save/{status}", axum::routing::post(save));

        Tools::new(Lab::openapi(), router).all()
    })
}

/// A server whose handler, behind the deadline, calls the tool for `status` and answers its output.
async fn chat_server() -> String {
    let chat = axum::Router::new().route(
        "/chat/{status}",
        axum::routing::post(|Path(status): Path<u16>, parts: Parts| async move {
            // The layer looks at its deadline once before the call, as after any other await of a handler: the time
            // driver fires it at its instant, while the body holds the reader's thread.
            tokio::task::yield_now().await;

            let output = tools()
                .for_request(&parts)
                .call("saves_save", json!({ "status": status }))
                .await;

            axum::Json(json!({
                "is_error": output.is_error(),
                "status": output.status().map(|status| status.as_u16()),
            }))
        }),
    );
    let served = server::builder()
        .with(server::timeout(Duration::from_millis(DEADLINE)))
        .into_router(chat);

    quoll::test::spawn(served).await
}

/// What the handler answered for a route of `status`; a 503 when the layer dropped it.
async fn handler_output(address: &str, status: u16) -> (StatusCode, String) {
    let answer = reqwest::Client::new()
        .post(format!("{address}/chat/{status}"))
        .send()
        .await
        .unwrap();
    let status = answer.status();

    (status, answer.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_whose_body_is_always_ready_ends_before_the_layer_drops_its_handler() {
    let address = chat_server().await;

    // A 2xx gives the deadline's 503; a 5xx its error, with what was read.
    let mut failed = Vec::new();

    for (route, given) in [(200, 503), (500, 500)] {
        let (status, body) = handler_output(&address, route).await;

        if status != StatusCode::OK {
            failed.push(format!(
                "the handler of a {route} was dropped at its deadline before the call ended: {status} {body}"
            ));
            continue;
        }

        let output: Value = serde_json::from_str(&body).unwrap();

        if output != json!({ "is_error": true, "status": given }) {
            failed.push(format!("the handler of a {route} got {output}"));
        }
    }

    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
