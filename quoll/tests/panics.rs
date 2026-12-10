//! A route whose code panics: its answer is a 500, or the end of its stream as for an item that fails, over HTTP, as a
//! tool and over MCP, and the panic's message is in none of them. MCP over stdio is tested beside its code.

#![cfg(all(feature = "server", feature = "client"))]

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{Stream, StreamExt, stream};
use quoll::tools::{Output, Tools};
use quoll::{
    Authenticate, Bearer, ByteStream, Error, ErrorKind, Events, JsonLines, Response, Result,
};
use reqwest::StatusCode;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};
use tokio::sync::Notify;

mod support {
    pub(crate) mod log;
}

/// What each panic says, which no client reads.
const SECRET: &str = "the secret of the app";

/// The most a test waits for an answer.
const PATIENCE: Duration = Duration::from_secs(10);

/// A number, whose 2 panics as it is written.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
struct Number(u32);

impl Serialize for Number {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        assert!(self.0 != 2, "{SECRET}");
        serializer.serialize_u32(self.0)
    }
}

/// A failure of the app's, which panics as it is logged.
#[derive(Debug)]
struct Unloggable;

impl fmt::Display for Unloggable {
    fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("{SECRET}")
    }
}

impl std::error::Error for Unloggable {}

quoll::api! {
    api Api = "/api";

    group Faults {
        GET "/handler"   => handler() -> String;
        #[auth(Bearer)]
        GET "/caller"    => caller() -> String;
        GET "/events"    => events() -> Events<Number>;
        GET "/lines"     => lines() -> JsonLines<Number>;
        GET "/bytes"     => bytes() -> ByteStream;
        GET "/unwritten" => unwritten() -> Events<Number>;
        GET "/unloggable" => unloggable() -> String;
        GET "/unloggable/events" => unloggable_events() -> Events<Number>;
        GET "/unloggable/lines"  => unloggable_lines() -> JsonLines<Number>;
        GET "/fine"      => fine() -> String;
    }
}

/// The service: each stream panics after its first item once `read` says that it was read.
#[derive(Clone)]
struct App {
    read: Arc<Notify>,
}

impl App {
    /// `first`, then a panic once it was read: what came before an error may never reach the client otherwise.
    fn then_panics<T: Send + 'static>(&self, first: T) -> impl Stream<Item = T> + Send + 'static {
        let read = Arc::clone(&self.read);

        stream::once(async { first }).chain(stream::once(async move {
            read.notified().await;
            panic!("{SECRET}")
        }))
    }
}

impl Authenticate<Bearer> for App {
    type Caller = ();

    async fn authenticate(&self, _token: String) -> Result<()> {
        panic!("{SECRET}")
    }
}

impl FaultsServer for App {
    async fn handler(&self) -> Result<Response<String>> {
        panic!("{SECRET}")
    }

    async fn caller(&self, _caller: &()) -> Result<Response<String>> {
        Ok(Response::new("never reached".into()))
    }

    async fn events(&self) -> Result<Response<Events<Number>>> {
        Ok(Response::new(Events::new(self.then_panics(Number(1)))))
    }

    async fn lines(&self) -> Result<Response<JsonLines<Number>>> {
        Ok(Response::new(JsonLines::new(self.then_panics(Number(1)))))
    }

    async fn bytes(&self) -> Result<Response<ByteStream>> {
        Ok(Response::new(ByteStream::new(self.then_panics(vec![1]))))
    }

    async fn unwritten(&self) -> Result<Response<Events<Number>>> {
        let numbers = stream::iter([Number(1), Number(2), Number(3)]);

        Ok(Response::new(Events::new(numbers)))
    }

    async fn unloggable(&self) -> Result<Response<String>> {
        Err(Error::internal(Unloggable))
    }

    async fn unloggable_events(&self) -> Result<Response<Events<Number>>> {
        let numbers = [Ok(Number(1)), Err(Error::internal(Unloggable))];

        Ok(Response::new(Events::try_new(stream::iter(numbers))))
    }

    async fn unloggable_lines(&self) -> Result<Response<JsonLines<Number>>> {
        let numbers = [Ok(Number(1)), Err(Error::internal(Unloggable))];

        Ok(Response::new(JsonLines::try_new(stream::iter(numbers))))
    }

    async fn fine(&self) -> Result<Response<String>> {
        Ok(Response::new("fine".into()))
    }
}

/// The router of the api, and what says that the first item of a stream was read.
fn router() -> (axum::Router, Arc<Notify>) {
    let read = Arc::new(Notify::new());
    let app = App {
        read: Arc::clone(&read),
    };

    (Api::router(ApiServices { faults: app }), read)
}

/// The api served on a port: its URL, its client, and what says that the first item of a stream was read.
async fn served() -> (String, ApiClient, Arc<Notify>) {
    let (router, read) = router();
    let url = quoll::test::spawn(router).await;
    let api = Api::client(&url).expect("the url is the api's");

    (url, api, read)
}

/// The tools of the api, whose streams do not wait for their first item to be read.
fn tools() -> Tools {
    let (router, read) = router();

    read.notify_one();
    Tools::new(Api::openapi(), router).all()
}

/// What `future` gives, within [`PATIENCE`].
async fn soon<T>(future: impl IntoFuture<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .expect("it happens at once")
}

/// Asserts that `response` is a problem 500, with no detail.
async fn bare_500(response: reqwest::Response) {
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        response.headers()["content-type"],
        "application/problem+json"
    );
    assert_eq!(
        soon(response.json::<Value>()).await.expect("a problem"),
        json!({ "type": "about:blank", "title": "Internal Server Error", "status": 500 })
    );
}

/// The next item of `stream`, which is not its end.
async fn next<T>(stream: &mut (impl Stream<Item = Result<T>> + Unpin)) -> Result<T> {
    soon(stream.next()).await.expect("an item")
}

#[tokio::test]
async fn a_handler_that_panics_answers_a_500_and_the_server_goes_on() {
    let (url, api, _) = served().await;
    let (log, _capture) = support::log::capture(false);

    bare_500(
        soon(reqwest::get(format!("{url}/api/handler")))
            .await
            .expect("the server answers"),
    )
    .await;

    // Logged once, as an error of the server's own. The panic's message is the hook's to write.
    let log = log.text();

    assert_eq!(log.matches("ERROR").count(), 1, "{log}");
    assert!(log.contains("the code of the route panicked"), "{log}");
    assert!(!log.contains(SECRET), "{log}");

    assert_eq!(soon(api.faults().fine()).await.expect("a text"), "fine");
}

#[tokio::test]
async fn an_authenticate_that_panics_answers_a_500() {
    let (url, _, _) = served().await;
    let request = reqwest::Client::new()
        .get(format!("{url}/api/caller"))
        .bearer_auth("ana");

    bare_500(soon(request.send()).await.expect("the server answers")).await;
}

#[tokio::test]
async fn events_that_panic_end_with_a_problem_after_every_value() {
    let (_, api, read) = served().await;
    let mut events = soon(api.faults().events()).await.expect("events");

    assert_eq!(next(&mut events).await.expect("a value"), Number(1));
    read.notify_one();

    let error = next(&mut events).await.expect_err("the problem");

    assert_eq!(error.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
    assert_eq!(error.detail().and_then(quoll::Problem::detail), None);
    assert!(soon(events.next()).await.is_none());
}

#[tokio::test]
async fn an_event_whose_json_panics_ends_the_events_with_a_problem() {
    let (url, _, _) = served().await;
    let response = soon(reqwest::get(format!("{url}/api/unwritten")))
        .await
        .expect("the server answers");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        soon(response.text()).await.expect("the body ends"),
        ": \n\ndata: 1\n\nevent: problem\ndata: {\"type\":\"about:blank\",\"title\":\"Internal Server Error\",\"status\":500}\n\n"
    );
}

#[tokio::test]
async fn an_error_that_panics_as_it_is_logged_is_answered_as_a_panic() {
    let (url, _, _) = served().await;
    // An error is written only when a subscriber logs it.
    let (_, _capture) = support::log::capture(false);

    bare_500(
        soon(reqwest::get(format!("{url}/api/unloggable")))
            .await
            .expect("the server answers"),
    )
    .await;

    let response = soon(reqwest::get(format!("{url}/api/unloggable/events")))
        .await
        .expect("the server answers");

    assert_eq!(
        soon(response.text()).await.expect("the body ends"),
        ": \n\ndata: 1\n\nevent: problem\ndata: {\"type\":\"about:blank\",\"title\":\"Internal Server Error\",\"status\":500}\n\n"
    );

    for name in ["faults_unloggable", "faults_unloggable_events"] {
        let output = soon(tools().call(name, json!({}))).await;

        assert_eq!(
            output.status(),
            Some(StatusCode::INTERNAL_SERVER_ERROR),
            "{name}"
        );
        failed(&output);
    }

    let output = soon(tools().call("faults_unloggable_lines", json!({}))).await;
    let window = failed(&output);

    assert_eq!(window["items"], json!([1]));
    assert_eq!(window["error"], "the stream was cut");
}

/// Asserts that `error` is that of a body cut before its end, which a connection closed is too.
fn cut(error: &Error) {
    assert!(
        matches!(error.kind(), ErrorKind::Body | ErrorKind::Closed),
        "{error:?}"
    );
}

#[tokio::test]
async fn json_lines_and_bytes_that_panic_are_cut_short_and_logged() {
    let (_, api, read) = served().await;
    let (log, _capture) = support::log::capture(false);
    let mut lines = soon(api.faults().lines()).await.expect("lines");

    assert_eq!(next(&mut lines).await.expect("a value"), Number(1));
    read.notify_one();
    cut(&next(&mut lines).await.expect_err("an answer cut short"));

    let mut bytes = soon(api.faults().bytes()).await.expect("bytes");

    assert_eq!(next(&mut bytes).await.expect("a chunk"), [1]);
    read.notify_one();
    cut(&next(&mut bytes).await.expect_err("an answer cut short"));

    // Without the catch, the connection is closed with nothing logged.
    let log = log.text();

    assert_eq!(log.matches("cut short after its 200").count(), 2, "{log}");
    assert!(!log.contains(SECRET), "{log}");
}

/// The JSON of `output`, an error which holds no message of a panic.
fn failed(output: &Output) -> Value {
    assert!(output.is_error());
    assert!(!output.text().contains(SECRET), "{}", output.text());

    serde_json::from_str(output.text()).expect("a JSON text")
}

#[tokio::test]
async fn a_tool_whose_route_panics_is_an_error() {
    let output = soon(tools().call("faults_handler", json!({}))).await;

    assert_eq!(output.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
    assert_eq!(failed(&output)["status"], 500);

    let output = soon(tools().call("faults_events", json!({}))).await;
    let window = failed(&output);

    assert_eq!(window["items"], json!([1]));
    assert_eq!(window["problem"]["status"], 500);

    let output = soon(tools().call("faults_lines", json!({}))).await;
    let window = failed(&output);

    assert_eq!(window["items"], json!([1]));
    assert_eq!(window["error"], "the stream was cut");
}

/// The tools called over MCP, by rmcp's own client.
#[cfg(feature = "mcp")]
mod mcp {
    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;
    use rmcp::transport::StreamableHttpClientTransport;

    use super::*;

    /// The JSON of the error that the tool `name` gives.
    async fn called(name: &'static str) -> Value {
        let url = quoll::test::spawn(tools().mcp("/mcp").expect("the endpoint is served")).await;
        let transport = StreamableHttpClientTransport::from_uri(format!("{url}/mcp"));
        let client = soon(().serve(transport))
            .await
            .expect("the client connects");
        let result = soon(client.call_tool(CallToolRequestParams::new(name)))
            .await
            .expect("a result");
        let content = serde_json::to_value(&result.content).expect("JSON");
        let text = content[0]["text"].as_str().expect("a text");

        assert_eq!(result.is_error, Some(true));
        assert!(!text.contains(SECRET), "{text}");

        serde_json::from_str(text).expect("a JSON text")
    }

    #[tokio::test]
    async fn a_route_that_panics_is_an_error_result() {
        assert_eq!(called("faults_handler").await["status"], 500);
    }

    #[tokio::test]
    async fn a_stream_that_panics_gives_its_items_and_its_end() {
        let window = called("faults_events").await;

        assert_eq!(window["items"], json!([1]));
        assert_eq!(window["problem"]["status"], 500);

        let window = called("faults_lines").await;

        assert_eq!(window["items"], json!([1]));
        assert_eq!(window["error"], "the stream was cut");
    }
}
