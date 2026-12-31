//! `server::Builder::in_process`: a server that the contract's client calls in the process, with no port. Its calls
//! run on the server's threads, its streams stop with their answers, its stop waits for them up to the grace, the
//! layers and the page of the builder apply, a deadline of the client bounds a call, and the drop of its last holder
//! never panics.

#![cfg(feature = "in-process")]

use std::error::Error as _;
use std::io;
use std::pin::pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use futures_util::{StreamExt, stream};
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, HOST, LOCATION};
use http::{Extensions, HeaderMap, HeaderName, StatusCode};
use quoll::client::Followed;
use quoll::server::{InProcess, RequestId};
use quoll::{
    ByteStream, Call, Error, ErrorKind, Events, JsonLines, Response, Result, TcpTunnel, Text,
    client, server,
};
use reqwest_middleware::Middleware;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, mpsc};

/// The name of the threads of a server's own runtime.
const THREADS: &str = "quoll-in-process";

/// A deadline that a call never meets.
const SHORT: Duration = Duration::from_millis(100);

/// A grace that a test never waits out.
const LONG: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
struct NewNote {
    text: String,
}

quoll::api! {
    api Api = "/api";

    group Notes {
        GET  "/notes"      => list() -> Vec<String>;
        POST "/notes"      => add(note: NewNote) -> Vec<String>;
        GET  "/thread"     => thread() -> String;
        GET  "/threads"    => threads() -> JsonLines<String>;
        GET  "/quiet"      => quiet() -> JsonLines<String>;
        GET  "/held"       => held() -> Events<String>;
        GET  "/slow"       => slow() -> String;
        GET  "/flaky"      => flaky() -> String;
        GET  "/request-id" => request_id() -> String;
        GET  "/guarded"    => guarded() -> String;
        GET  "/sized"      => sized() -> ByteStream;
        GET  "/short"      => short() -> ByteStream;
    }
}

quoll::api! {
    /// The files of the page and the routes of axum's own beside the api, which the server does not write.
    #[server(none)]
    api Site = "";

    group Files {
        GET "/hello.txt" => hello() -> Text;
        GET "/panicking" => panicking() -> Text;
        GET "/broken"    => broken() -> Text;
        GET "/overstated" => overstated() -> Text;
        GET "/understated" => understated() -> Text;
        GET "/buffered"  => buffered() -> Text;
        GET "/late"      => late() -> Text;
        GET "/late-no-content" => late_no_content();
        POST "/unread"   => unread(note: NewNote) -> Text;
        GET "/host"      => host() -> Text;
        GET "/no-content" => no_content() -> ByteStream;
        GET "/not-modified-held" => not_modified_held() -> ByteStream;
        HEAD "/held-text" => held_text();
        GET "/trickle"   => trickle() -> Text;
        GET "/silent"    => silent() -> ByteStream;
        GET "/away"      => away() -> Text;
        GET "/moved"     => moved() -> Text;
        POST "/tunnel"   => tunnel() -> TcpTunnel;
    }
}

/// The service: the notes it holds, and what it says of its routes on `said`.
#[derive(Clone)]
struct App {
    notes: Arc<Mutex<Vec<String>>>,
    said: mpsc::UnboundedSender<&'static str>,
    /// What lets `slow` answer.
    release: Arc<Notify>,
    /// The calls of `flaky`, whose first is a 503.
    attempts: Arc<AtomicU32>,
}

/// Says on `said` that what holds it was dropped.
struct Dropped(mpsc::UnboundedSender<&'static str>);

impl Drop for Dropped {
    fn drop(&mut self) {
        // The test may be gone already: nothing is left to tell then.
        let _ = self.0.send("dropped");
    }
}

fn thread_name() -> String {
    thread::current().name().unwrap_or_default().to_owned()
}

impl NotesServer for App {
    async fn list(&self) -> Result<Response<Vec<String>>> {
        Ok(Response::new(self.notes.lock().unwrap().clone()))
    }

    async fn add(&self, note: NewNote) -> Result<Response<Vec<String>>> {
        let mut notes = self.notes.lock().unwrap();

        notes.push(note.text);

        Ok(Response::new(notes.clone()))
    }

    async fn thread(&self) -> Result<Response<String>> {
        Ok(Response::new(thread_name()))
    }

    async fn threads(&self) -> Result<Response<JsonLines<String>>> {
        let names = stream::iter(0..2).map(|_| thread_name());

        Ok(Response::new(JsonLines::new(names)))
    }

    async fn quiet(&self) -> Result<Response<JsonLines<String>>> {
        let dropped = Dropped(self.said.clone());
        let quiet = stream::pending().map(move |line: String| {
            let _ = &dropped;
            line
        });

        Ok(Response::new(JsonLines::new(quiet)))
    }

    async fn held(&self) -> Result<Response<Events<String>>> {
        let held = stream::once(async { "first".to_owned() }).chain(stream::pending());

        Ok(Response::new(Events::new(held)))
    }

    async fn slow(&self) -> Result<Response<String>> {
        // Says `dropped` when the handler ends, or is cut.
        let _ended = Dropped(self.said.clone());

        let _ = self.said.send("slow");

        self.release.notified().await;

        Ok(Response::new("released".to_owned()))
    }

    async fn flaky(&self) -> Result<Response<String>> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(Error::new(StatusCode::SERVICE_UNAVAILABLE, "busy"));
        }

        Ok(Response::new("up".to_owned()))
    }

    async fn request_id(&self) -> Result<Response<String>> {
        let id = RequestId::current().map(|id| id.as_str().to_owned());

        Ok(Response::new(id.unwrap_or_default()))
    }

    async fn guarded(&self) -> Result<Response<String>> {
        Ok(Response::new("reached".to_owned()))
    }

    async fn sized(&self) -> Result<Response<ByteStream>> {
        let chunks = stream::iter([b"milk ".to_vec(), b"eggs".to_vec()]);

        Ok(Response::new(ByteStream::new(chunks).with_length(9)))
    }

    async fn short(&self) -> Result<Response<ByteStream>> {
        let chunks = stream::iter([b"milk ".to_vec(), b"eggs".to_vec()]);

        Ok(Response::new(ByteStream::new(chunks).with_length(12)))
    }
}

/// The api's router, with the routes of axum's own beside it, and its service, whose sayings come on the receiver.
fn router() -> (Router, App, mpsc::UnboundedReceiver<&'static str>) {
    let (said, sayings) = mpsc::unbounded_channel();
    let app = App {
        notes: Arc::default(),
        said,
        release: Arc::default(),
        attempts: Arc::default(),
    };
    let router = Api::router(ApiServices { notes: app.clone() })
        .route("/panicking", get(panicking))
        .route("/broken", get(broken))
        .route("/overstated", get(overstated))
        .route("/understated", get(understated))
        .route("/trickle", get(trickle))
        .route("/silent", get(silent))
        .route("/away", get(away))
        .route("/moved", get(moved))
        .route("/landing", get(landing));

    (router, app, sayings)
}

/// The content type of a `Text`.
const TEXT: [(HeaderName, &str); 1] = [(CONTENT_TYPE, "text/plain; charset=utf-8")];

/// A text whose stream panics.
async fn panicking() -> impl IntoResponse {
    let body = Body::from_stream(stream::poll_fn(|_| -> Poll<Option<io::Result<String>>> {
        panic!("a bug of the stream")
    }));

    (TEXT, body)
}

/// A handler that panics before its head.
async fn broken() -> axum::response::Response {
    panic!("a bug of the handler")
}

/// A text whose header says more bytes than its stream gives.
async fn overstated() -> impl IntoResponse {
    let chunks = stream::iter([Ok::<_, io::Error>("short")]);

    (
        [(CONTENT_TYPE, TEXT[0].1), (CONTENT_LENGTH, "10")],
        Body::from_stream(chunks),
    )
}

/// A text whose stream gives more bytes than its header says.
async fn understated() -> impl IntoResponse {
    let chunks = stream::iter([Ok::<_, io::Error>("longer")]);

    (
        [(CONTENT_TYPE, TEXT[0].1), (CONTENT_LENGTH, "3")],
        Body::from_stream(chunks),
    )
}

/// A text of three chunks, which says `buffered` on `buffered` once the server has taken the last of them.
fn buffered_text(buffered: mpsc::UnboundedSender<&'static str>) -> axum::response::Response {
    let chunks = stream::iter(["a", "b", "c"].map(|chunk| Ok::<_, io::Error>(chunk.to_owned())));
    let mut buffered = Some(buffered);
    let told = stream::poll_fn(move |_| -> Poll<Option<io::Result<String>>> {
        if let Some(buffered) = buffered.take() {
            let _ = buffered.send("buffered");
        }

        Poll::Ready(None)
    });

    (TEXT, Body::from_stream(chunks.chain(told))).into_response()
}

/// A body that never ends, and says `dropped` on `said` once it is dropped.
fn held_body(said: mpsc::UnboundedSender<&'static str>) -> Body {
    let held = stream::unfold(Dropped(said), |guard| async move {
        std::future::pending::<()>().await;

        Some((Ok::<_, io::Error>(String::new()), guard))
    });

    Body::from_stream(held)
}

/// A text of one chunk, then nothing, for ever.
async fn trickle() -> impl IntoResponse {
    let first = stream::once(async { Ok::<_, io::Error>("a".to_owned()) });

    (TEXT, Body::from_stream(first.chain(stream::pending())))
}

/// A stream whose head never comes.
async fn silent() -> StatusCode {
    std::future::pending().await
}

/// A redirect to another site.
async fn away() -> impl IntoResponse {
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(LOCATION, "https://example.com/away")],
    )
}

/// A redirect to another route of the server.
async fn moved() -> impl IntoResponse {
    (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, "/landing")])
}

/// Where `moved` leads.
async fn landing() -> impl IntoResponse {
    (TEXT, "landed")
}

/// The api served in the process by `builder`.
fn served(builder: server::Builder) -> (InProcess, App, mpsc::UnboundedReceiver<&'static str>) {
    let (router, app, sayings) = router();
    let server = builder.in_process(router).expect("the runtime starts");

    (server, app, sayings)
}

/// The messages of `error` and of each of its sources.
fn chain(error: &Error) -> Vec<String> {
    let mut messages = vec![error.to_string()];
    let mut source = error.source();

    while let Some(cause) = source {
        messages.push(cause.to_string());
        source = cause.source();
    }

    messages
}

/// Wakes the thread that waits in [`with_no_runtime`].
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// The output of `future`, awaited on this thread with no tokio runtime, as on the executor of a desktop app.
fn with_no_runtime<F: Future>(future: F) -> F::Output {
    assert!(tokio::runtime::Handle::try_current().is_err());

    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);

    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }

        thread::park();
    }
}

/// Counts the requests that reach it, as a middleware of the application's.
struct Counting(Arc<AtomicU32>);

/// A middleware that returns the answer once the server has buffered its whole body, `late` after it came.
struct Late {
    buffered: tokio::sync::Mutex<mpsc::UnboundedReceiver<&'static str>>,
    late: Duration,
}

impl Late {
    fn new(buffered: mpsc::UnboundedReceiver<&'static str>, late: Duration) -> Self {
        Self {
            buffered: tokio::sync::Mutex::new(buffered),
            late,
        }
    }
}

impl Middleware for Late {
    fn handle<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        request: reqwest::Request,
        extensions: &'life1 mut Extensions,
        next: reqwest_middleware::Next<'life2>,
    ) -> std::pin::Pin<
        Box<
            dyn Future<Output = reqwest_middleware::Result<reqwest::Response>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let answer = next.run(request, extensions).await?;

            assert_eq!(self.buffered.lock().await.recv().await, Some("buffered"));

            tokio::time::advance(self.late).await;

            Ok(answer)
        })
    }
}

/// The signature reqwest-middleware's `Middleware` has, as the `async-trait` it is written with spells it out.
impl Middleware for Counting {
    fn handle<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        request: reqwest::Request,
        extensions: &'life1 mut Extensions,
        next: reqwest_middleware::Next<'life2>,
    ) -> std::pin::Pin<
        Box<
            dyn Future<Output = reqwest_middleware::Result<reqwest::Response>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        self.0.fetch_add(1, Ordering::SeqCst);

        next.run(request, extensions)
    }
}

#[tokio::test]
async fn handlers_and_streams_run_on_the_servers_threads() {
    let (server, _, _) = served(server::builder());
    let api = Api::client(&server).unwrap();

    let handler = api.notes().thread().await.unwrap();
    let lines = api.notes().threads().await.unwrap();
    let streamed: Vec<String> = lines.map(|line| line.unwrap()).collect().await;

    assert_eq!(handler, THREADS);
    assert_eq!(streamed, [THREADS, THREADS]);
    assert_ne!(thread_name(), THREADS);
}

#[tokio::test]
async fn an_answer_dropped_stops_its_stream_even_a_quiet_one() {
    let (server, _, mut sayings) = served(server::builder());
    let api = Api::client(&server).unwrap();

    let lines = api.notes().quiet().await.unwrap();

    drop(lines);

    assert_eq!(sayings.recv().await, Some("dropped"));
}

#[tokio::test]
async fn a_stream_that_panics_is_an_error_not_a_clean_end() {
    let (server, _, _) = served(server::builder());
    let site = Site::client(&server).unwrap();

    let error = site.files().panicking().await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Body);
    assert!(
        chain(&error)
            .iter()
            .any(|message| message == "a handler of the server of this process panicked"),
        "{:?}",
        chain(&error)
    );
}

#[tokio::test]
async fn a_handler_that_panics_before_its_head_is_an_error() {
    let (server, _, _) = served(server::builder());
    let site = Site::client(&server).unwrap();

    let error = site.files().broken().await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Middleware);
    assert!(
        chain(&error)
            .iter()
            .any(|message| message == "a handler of the server of this process panicked"),
        "{:?}",
        chain(&error)
    );
}

#[tokio::test]
async fn the_middleware_given_still_run_and_retry_keeps_its_place() {
    let (server, app, _) = served(server::builder());
    let outside = Arc::new(AtomicU32::new(0));
    let inside = Arc::new(AtomicU32::new(0));
    let api = client::builder()
        .with(Counting(Arc::clone(&outside)))
        .with(client::retry(2))
        .with(client::timeout(LONG))
        .with(Counting(Arc::clone(&inside)))
        .build::<Api>(&server)
        .unwrap();

    let answer = api.notes().flaky().await.unwrap();

    assert_eq!(answer, "up");
    assert_eq!(app.attempts.load(Ordering::SeqCst), 2);
    assert_eq!(outside.load(Ordering::SeqCst), 1);
    assert_eq!(inside.load(Ordering::SeqCst), 2);
}

/// On the test's own runtime, of one thread: once the stop has begun, each task it wakes runs before the test goes on.
#[tokio::test]
async fn the_stop_waits_for_a_running_handler_within_the_grace() {
    let (router, app, mut sayings) = router();
    let server = server::builder()
        .grace(LONG)
        .in_process_on(tokio::runtime::Handle::current(), router);
    let api = Api::client(&server).unwrap();
    let probe = Api::client(&server).unwrap();

    let call = tokio::spawn(async move { api.notes().slow().await });

    assert_eq!(sayings.recv().await, Some("slow"));

    let stop = tokio::spawn(server.stop());

    // The stop has begun once a new call fails.
    while probe.notes().thread().await.is_ok() {
        tokio::task::yield_now().await;
    }

    // A stop that did not wait would cut the handler within these turns of the runtime.
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }

    assert!(sayings.try_recv().is_err(), "the handler was cut");
    assert!(!stop.is_finished());

    app.release.notify_one();

    assert_eq!(call.await.unwrap().unwrap(), "released");
    assert_eq!(sayings.recv().await, Some("dropped"));
    stop.await.unwrap();
}

#[tokio::test]
async fn the_stop_cuts_a_handler_past_the_grace() {
    let (server, _, mut sayings) = served(server::builder().grace(SHORT));
    let api = Api::client(&server).unwrap();

    let call = tokio::spawn(async move { api.notes().slow().await });

    assert_eq!(sayings.recv().await, Some("slow"));

    server.stop().await;

    let error = call.await.unwrap().unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Middleware);
    assert_eq!(
        error.source().unwrap().to_string(),
        "the server of this process is stopped"
    );
}

#[tokio::test]
async fn a_stop_given_up_still_cuts_at_the_end_of_the_grace() {
    let (server, _, mut sayings) = served(server::builder().grace(SHORT));
    let api = Api::client(&server).unwrap();
    let probe = Api::client(&server).unwrap();

    let call = tokio::spawn(async move { api.notes().slow().await });

    assert_eq!(sayings.recv().await, Some("slow"));

    // Polled once, the stop begins, then is dropped.
    let given_up = tokio::time::timeout(Duration::ZERO, server.stop()).await;

    assert!(given_up.is_err());
    assert!(probe.notes().thread().await.is_err());

    let cut = tokio::time::timeout(LONG, sayings.recv()).await;

    assert_eq!(cut, Ok(Some("dropped")), "the handler was never cut");
    assert_eq!(
        call.await.unwrap().unwrap_err().kind(),
        ErrorKind::Middleware
    );
}

#[tokio::test]
async fn an_events_in_flight_ends_cleanly_on_stop() {
    let (server, _, _) = served(server::builder().grace(LONG));
    let api = Api::client(&server).unwrap();

    let mut events = api.notes().held().await.unwrap();

    assert_eq!(events.next().await.unwrap().unwrap(), "first");

    let stop = tokio::spawn(server.stop());

    assert!(events.next().await.is_none());
    stop.await.unwrap();
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn an_agent_over_mcp_and_the_app_share_the_same_state() {
    use quoll::tools::Tools;
    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;
    use rmcp::transport::StreamableHttpClientTransport;

    let (router, _, _) = router();
    let server = server::builder().in_process(router.clone()).unwrap();
    let tools = Tools::new(Api::openapi(), router)
        .only(["notes_add"])
        .unwrap()
        .mcp("/mcp")
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();

    listener.set_nonblocking(true).unwrap();

    // The tools on the server's runtime, as an app serves them beside it.
    let listener = {
        let _inside = server.runtime().enter();

        tokio::net::TcpListener::from_std(listener).unwrap()
    };

    server.runtime().spawn(
        server::builder()
            .shutdown(std::future::pending())
            .serve_on(listener, tools),
    );

    let agent = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "http://{address}/mcp"
        )))
        .await
        .unwrap();
    let arguments = serde_json::json!({ "body": { "text": "milk" } });
    let added = agent
        .call_tool(
            CallToolRequestParams::new("notes_add")
                .with_arguments(arguments.as_object().cloned().unwrap()),
        )
        .await
        .unwrap();

    assert_ne!(added.is_error, Some(true), "{added:?}");

    let api = Api::client(&server).unwrap();

    assert_eq!(api.notes().list().await.unwrap(), ["milk"]);

    agent.cancel().await.unwrap();
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_dropped_on_a_thread_of_a_runtime_does_not_panic() {
    let (server, _, _) = served(server::builder());
    let api = Api::client(&server).unwrap();

    api.notes().thread().await.unwrap();
    drop(server);

    // The last holder, dropped on a thread of the test's runtime: the server's own runtime ends without waiting.
    tokio::spawn(async move { drop(api) }).await.unwrap();

    let (server, _, _) = served(server::builder());
    let api = Api::client(&server).unwrap();
    let runtime = server.runtime().clone();

    api.notes().thread().await.unwrap();
    drop(server);

    // The last holder, dropped on a thread of the server's own runtime, which it ends.
    let dropped = runtime.spawn(async move { drop(api) }).await;

    assert!(!dropped.is_err_and(|error| error.is_panic()));
}

#[tokio::test]
async fn the_layers_and_the_page_of_the_builder_apply_in_process() {
    let page = tempfile::tempdir().unwrap();

    std::fs::write(page.path().join("hello.txt"), "hello").unwrap();

    let builder = server::builder()
        .with(server::request_id())
        .with(middleware::from_fn(guard))
        .page(page.path());
    let (server, _, _) = served(builder);
    let api = Api::client(&server).unwrap();
    let site = Site::client(&server).unwrap();

    let id = api.notes().request_id().await.unwrap();
    let refused = api.notes().guarded().await.unwrap_err();
    let hello = site.files().hello().await.unwrap();

    assert!(!id.is_empty());
    assert_eq!(refused.status(), Some(StatusCode::FORBIDDEN));
    assert_eq!(hello.0, "hello");
}

/// A layer of the application's, which refuses `/api/guarded`.
async fn guard(request: Request, next: Next) -> axum::response::Response {
    if request.uri().path() == "/api/guarded" {
        return StatusCode::FORBIDDEN.into_response();
    }

    next.run(request).await
}

#[tokio::test]
async fn a_deadline_of_the_client_fails_a_slow_call_as_a_timeout() {
    let (server, _, _) = served(server::builder());
    let bounded = client::builder()
        .with(client::timeout(SHORT))
        .build::<Api>(&server)
        .unwrap();
    let api = Api::client(&server).unwrap();
    let site = Site::client(&server).unwrap();

    let of_the_builder = bounded.notes().slow().await.unwrap_err();
    let of_the_call = api.notes().slow().timeout(SHORT).await.unwrap_err();
    let of_the_body = site.files().trickle().timeout(SHORT).await.unwrap_err();

    assert_eq!(
        of_the_builder.kind(),
        ErrorKind::Timeout,
        "{of_the_builder:?}"
    );
    assert_eq!(of_the_call.kind(), ErrorKind::Timeout, "{of_the_call:?}");
    assert_eq!(of_the_body.kind(), ErrorKind::Timeout, "{of_the_body:?}");
}

#[tokio::test]
async fn a_call_after_the_stop_fails_and_is_not_tried_again() {
    let (server, _, _) = served(server::builder());
    let api = client::builder()
        .with(client::retry(3))
        .build::<Api>(&server)
        .unwrap();

    server.stop().await;

    let error = api.notes().thread().await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Middleware);
    assert_eq!(error.to_string(), "the call `notes_thread` got no response");
    assert_eq!(
        error.source().unwrap().to_string(),
        "the server of this process is stopped"
    );
}

#[tokio::test]
async fn a_request_to_another_origin_is_refused() {
    let (server, _, _) = served(server::builder());
    let site = client::builder()
        .with(client::redirects(3))
        .build::<Site>(&server)
        .unwrap();

    let error = site.files().away().await.unwrap_err();

    assert!(
        chain(&error).iter().any(|message| message
            == "the server of this process answers `http://in-process.invalid` alone, not `https://example.com`"),
        "{:?}",
        chain(&error)
    );
}

#[test]
fn a_server_on_a_runtime_given_runs_there_and_its_stop_leaves_it_running() {
    let given = tokio::runtime::Builder::new_multi_thread()
        .thread_name("the-apps")
        .enable_all()
        .build()
        .unwrap();
    let caller = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (router, _, _) = router();
    let server = server::builder().in_process_on(given.handle().clone(), router);
    let api = Api::client(&server).unwrap();

    caller.block_on(async {
        assert_eq!(api.notes().thread().await.unwrap(), "the-apps");

        server.stop().await;

        assert_eq!(given.spawn(async { 7 }).await.unwrap(), 7);
    });
}

#[test]
fn a_server_is_send_and_sync() {
    fn is_send_and_sync<T: Send + Sync>() {}

    is_send_and_sync::<InProcess>();
}

#[tokio::test]
async fn a_client_follows_redirects_as_over_the_network() {
    let (server, _, _) = served(server::builder());
    let site = Site::client(&server).unwrap();
    let held = client::builder()
        .with(client::redirects(0))
        .build::<Site>(&server)
        .unwrap();

    let followed = site.files().moved().await.unwrap();
    let refused = held.files().moved().await.unwrap_err();

    assert_eq!(followed.0, "landed");
    assert!(
        chain(&refused)
            .iter()
            .any(|message| message == "the call was redirected more than 0 times"),
        "{:?}",
        chain(&refused)
    );
}

#[tokio::test]
async fn a_tunnel_says_it_needs_a_connection() {
    let (server, _, _) = served(server::builder());
    let site = Site::client(&server).unwrap();

    let error = site.files().tunnel().await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Middleware);
    assert_eq!(
        error.source().unwrap().to_string(),
        "a tunnel needs a connection, which the server of this process does not have"
    );
}

#[tokio::test]
async fn a_byte_stream_keeps_the_length_the_server_sends() {
    let (server, _, _) = served(server::builder());
    let api = Api::client(&server).unwrap();

    let bytes = api.notes().sized().await.unwrap();

    assert_eq!(bytes.length(), Some(9));

    let read: Vec<u8> = bytes.map(|chunk| chunk.unwrap()).concat().await;

    assert_eq!(read, b"milk eggs");
}

#[tokio::test]
async fn a_byte_stream_short_of_its_length_is_an_error() {
    let (server, _, _) = served(server::builder());
    let api = Api::client(&server).unwrap();

    let bytes = api.notes().short().await.unwrap();
    let chunks: Vec<Result<Vec<u8>>> = bytes.collect().await;
    let error = chunks.last().unwrap().as_ref().unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Body, "{error}");
}

#[tokio::test]
async fn a_body_short_of_its_content_length_is_an_error() {
    let (server, _, _) = served(server::builder());
    let site = Site::client(&server).unwrap();

    let error = site.files().overstated().await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Body, "{error}");
    assert!(
        chain(&error)
            .iter()
            .any(|message| message
                == "the answer ended after 5 of the 10 bytes of its `Content-Length`"),
        "{:?}",
        chain(&error)
    );
}

#[tokio::test]
async fn a_body_past_its_content_length_is_an_error() {
    let (server, _, _) = served(server::builder());
    let site = Site::client(&server).unwrap();

    let error = site.files().understated().await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Body, "{error}");
    assert!(
        chain(&error)
            .iter()
            .any(|message| message
                == "the answer gave more than the 3 bytes of its `Content-Length`"),
        "{:?}",
        chain(&error)
    );
}

#[tokio::test]
async fn a_server_behind_a_pointer_is_where_its_api_is_served() {
    let (server, _, _) = served(server::builder());
    let server = Arc::new(server);

    let api = Api::client(&server).unwrap();
    let traced = client::builder()
        .with(client::trace())
        .build::<Api>(&server)
        .unwrap();

    assert_eq!(api.notes().thread().await.unwrap(), THREADS);
    assert_eq!(traced.notes().thread().await.unwrap(), THREADS);

    let server = Arc::into_inner(server).expect("the clients hold the server, not its `Arc`");

    server.stop().await;
}

/// On a runtime of one thread whose time is paused, as the server's: time passes only as the test says.
#[tokio::test(start_paused = true)]
async fn a_body_read_past_the_deadline_is_a_timeout_though_its_chunks_are_ready() {
    let (buffered, told) = mpsc::unbounded_channel();
    let (router, _, _) = router();
    let router = router.route(
        "/buffered",
        get(move || {
            let buffered = buffered.clone();

            async move { buffered_text(buffered) }
        }),
    );
    let server = server::builder().in_process_on(tokio::runtime::Handle::current(), router);
    let site = client::builder()
        .with(Late::new(told, LONG))
        .with(client::timeout(SHORT))
        .build::<Site>(&server)
        .unwrap();

    let error = site.files().buffered().await.unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Timeout, "{error:?}");
}

/// On a runtime of one thread whose time is paused, as the server's: time passes only as the test says.
#[tokio::test(start_paused = true)]
async fn an_answer_whose_head_comes_past_the_deadline_is_a_timeout_though_its_body_is_ready() {
    let (buffered, told) = mpsc::unbounded_channel();
    let (router, app, mut sayings) = router();
    let (release, said) = (Arc::clone(&app.release), app.said.clone());
    let router = router.route(
        "/late",
        get(move || {
            let (buffered, release, said) = (buffered.clone(), Arc::clone(&release), said.clone());

            async move {
                let _ = said.send("late");

                release.notified().await;

                buffered_text(buffered)
            }
        }),
    );
    let server = server::builder().in_process_on(tokio::runtime::Handle::current(), router);
    let site = client::builder()
        .with(Late::new(told, Duration::ZERO))
        .with(client::timeout(SHORT))
        .build::<Site>(&server)
        .unwrap();

    let call = tokio::spawn(async move { site.files().late().await });

    assert_eq!(sayings.recv().await, Some("late"));

    // The handler answers once the deadline has passed, before the call sees it.
    app.release.notify_one();
    tokio::time::advance(LONG).await;

    let error = call.await.unwrap().unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Timeout, "{error:?}");
}

#[tokio::test]
async fn a_body_past_the_limit_is_refused_by_its_content_length_before_it_is_read() {
    let (router, _, _) = router();
    // The route never reads the body, which only a refusal by its `Content-Length` stops.
    let router = router.route("/unread", post(|| async { (TEXT, "unread") }));
    let server = server::builder()
        .with(server::body_limit(8))
        .in_process(router)
        .unwrap();
    let site = Site::client(&server).unwrap();
    let note = NewNote {
        text: "longer than the limit".to_owned(),
    };

    let error = site.files().unread(note).await.unwrap_err();

    assert_eq!(
        error.status(),
        Some(StatusCode::PAYLOAD_TOO_LARGE),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_handler_sees_the_host_of_the_server() {
    let (router, _, _) = router();
    let router = router.route(
        "/host",
        get(|headers: HeaderMap| async move {
            let host = headers
                .get(HOST)
                .map(|host| host.to_str().unwrap().to_owned());

            (TEXT, host.unwrap_or_default())
        }),
    );
    let server = server::builder().in_process(router).unwrap();
    let site = Site::client(&server).unwrap();

    let host = site.files().host().await.unwrap();

    assert_eq!(*host, *"in-process.invalid");
}

#[tokio::test]
async fn an_answer_with_no_content_has_no_body_whatever_its_route_gives() {
    let (router, app, mut sayings) = router();
    let said = app.said.clone();
    let router = router
        .route(
            "/no-content",
            get(|| async { (StatusCode::NO_CONTENT, "forbidden") }),
        )
        .route(
            "/not-modified-held",
            get(move || {
                let said = said.clone();

                async move { (StatusCode::NOT_MODIFIED, held_body(said)) }
            }),
        );
    let server = server::builder().in_process(router).unwrap();
    let site = Site::client(&server).unwrap();

    let said = site.files().no_content().await.unwrap();
    let said: Vec<u8> = said.map(|chunk| chunk.unwrap()).concat().await;
    // A 304 is an error of the call, whose body, read for its problem, would never end.
    let held = tokio::time::timeout(LONG, site.files().not_modified_held())
        .await
        .expect("the answer ends")
        .unwrap_err();

    assert!(said.is_empty(), "{said:?}");
    assert_eq!(held.status(), Some(StatusCode::NOT_MODIFIED), "{held:?}");
    assert_eq!(
        tokio::time::timeout(LONG, sayings.recv()).await,
        Ok(Some("dropped"))
    );
}

#[tokio::test]
async fn an_answer_to_a_head_has_no_body_whatever_its_route_gives() {
    let (router, app, mut sayings) = router();
    let said = app.said.clone();
    let router = router.route(
        "/held-text",
        get(move || {
            let said = said.clone();

            async move { (TEXT, held_body(said)) }
        }),
    );
    let server = server::builder().in_process(router).unwrap();
    let site = Site::client(&server).unwrap();

    tokio::time::timeout(LONG, site.files().held_text())
        .await
        .expect("the answer ends")
        .unwrap();

    assert_eq!(
        tokio::time::timeout(LONG, sayings.recv()).await,
        Ok(Some("dropped"))
    );
}

/// On a runtime of one thread whose time is paused, as the server's: time passes only as the test says.
#[tokio::test(start_paused = true)]
async fn an_answer_with_no_body_whose_head_comes_past_the_deadline_is_a_timeout() {
    let (router, app, mut sayings) = router();
    let (release, said) = (Arc::clone(&app.release), app.said.clone());
    let router = router.route(
        "/late-no-content",
        get(move || {
            let (release, said) = (Arc::clone(&release), said.clone());

            async move {
                let _ = said.send("late");

                release.notified().await;

                StatusCode::NO_CONTENT
            }
        }),
    );
    let server = server::builder().in_process_on(tokio::runtime::Handle::current(), router);
    let site = client::builder()
        .with(client::timeout(SHORT))
        .build::<Site>(&server)
        .unwrap();

    let call = tokio::spawn(async move { site.files().late_no_content().await });

    assert_eq!(sayings.recv().await, Some("late"));

    // The handler answers once the deadline has passed, before the call sees it.
    app.release.notify_one();
    tokio::time::advance(LONG).await;

    let error = call.await.unwrap().unwrap_err();

    assert_eq!(error.kind(), ErrorKind::Timeout, "{error:?}");
}

#[test]
fn a_deadline_bounds_a_call_awaited_with_no_runtime() {
    let (server, _, _) = served(server::builder());
    let relaxed = client::builder()
        .with(client::timeout(LONG))
        .build::<Api>(&server)
        .unwrap();
    let api = Api::client(&server).unwrap();
    let site = client::builder()
        .with(client::timeout(SHORT))
        .build::<Site>(&server)
        .unwrap();

    with_no_runtime(async {
        assert!(relaxed.notes().list().await.unwrap().is_empty());

        let of_the_head = api.notes().slow().timeout(SHORT).await.unwrap_err();
        let of_the_body = site.files().trickle().await.unwrap_err();
        let of_a_stream = site.files().silent().await.unwrap_err();

        assert_eq!(of_the_head.kind(), ErrorKind::Timeout, "{of_the_head:?}");
        assert_eq!(of_the_body.kind(), ErrorKind::Timeout, "{of_the_body:?}");
        assert_eq!(of_a_stream.kind(), ErrorKind::Timeout, "{of_a_stream:?}");
    });
}

#[test]
fn a_call_is_tried_again_with_no_runtime() {
    let (server, app, _) = served(server::builder());
    let api = client::builder()
        .with(client::retry(1))
        .build::<Api>(&server)
        .unwrap();

    assert_eq!(
        with_no_runtime(api.notes().flaky().into_future()).unwrap(),
        "up"
    );
    assert_eq!(app.attempts.load(Ordering::SeqCst), 2);
}

#[test]
fn a_stream_is_followed_with_no_runtime() {
    let (server, _, _) = served(server::builder());
    let api = Api::client(&server).unwrap();

    with_no_runtime(async {
        let mut held = client::follow(async || api.notes().held().await);

        assert!(matches!(held.next().await, Some(Followed::Connected)));
        assert!(matches!(held.next().await, Some(Followed::Item(item)) if item == "first"));
    });
}

/// The server's own runtime ends with the stop, and the waits of a client that has no runtime do not end with it.
#[test]
fn a_client_with_no_runtime_waits_past_the_stop() {
    let (server, _, _) = served(server::builder().grace(Duration::ZERO));
    let api = Api::client(&server).unwrap();

    with_no_runtime(async {
        let mut held = client::Reconnect::new()
            .first(SHORT)
            .follow(async || api.notes().held().await);

        assert!(matches!(held.next().await, Some(Followed::Connected)));
        assert!(matches!(held.next().await, Some(Followed::Item(_))));

        server.stop().await;

        assert!(matches!(
            held.next().await,
            Some(Followed::Reconnecting { .. })
        ));

        // This one waits before it calls the server again.
        let Some(Followed::Reconnecting { error, .. }) = held.next().await else {
            panic!("the server is stopped, and the stream is still followed");
        };

        assert_eq!(error.expect("the call fails").kind(), ErrorKind::Middleware);
    });
}
