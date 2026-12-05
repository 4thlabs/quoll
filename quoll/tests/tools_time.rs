//! The time bound of a tool call, as a table: every entry, tool, deadline, head, status, content type and body, with
//! the output the rule gives, whether the route is sent, and when the call ends.
//!
//! The rule, as `quoll::tools` states it:
//!
//! 1. **The end**, computed once before anything is sent: a stream tool's window, and in a handler its caller's
//!    deadline too, the earlier wins; a tool that is no stream, its caller's deadline, over MCP counted from the MCP
//!    request's start; out of a request, none. An end already past sends nothing and gives the end's own answer.
//! 2. **The shape**, from the route's head alone: 204 done; 4xx and 5xx an error, its body read; a stream's 2xx of its
//!    type a window; a stream route's other answer an error, its body unread; a tool that is no stream its answer.
//! 3. **The cut** fills the shape: a window its items, an error its body read, no head yet the end's own answer, the
//!    window's empty window or the deadline's 503.
//!
//! Each row runs on a thread and a runtime of its own, so that a row that never yields holds only itself; the rows of
//! an entry run one after the other, the entries side by side. A call that has no end and never ends is not waited
//! for: its rows are left out.

#![cfg(feature = "mcp")]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::Path;
use axum::response::Response;
use futures_util::StreamExt;
use http::request::Parts;
use quoll::tools::Tools;
use quoll::{Events, server};
use serde_json::{Value, json};
use tokio::sync::oneshot;

quoll::api! {
    pub api Lab = "/lab";

    pub group Ticks {
        GET  "/feed/{case}" => feed(case: String) -> Events<u32>;
        POST "/save/{case}" => save(case: String) -> u32;
    }
}

/// The window of a stream tool, in ms.
const WINDOW: u64 = 300;

/// When a late head comes, in ms: after every end.
const LATE: u64 = 1500;

/// How long a body always ready is ready, in ms, before it ends: past every end, so that a reader that never yields
/// shows.
const READY_FOR: u64 = 2000;

/// How a row's call is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// `Tools::call` with an empty head: no deadline.
    Free,
    /// `Tools::call` in an axum handler behind a `server::timeout` of this many ms, with the handler's own head.
    Handler(u64),
    /// `Tools::call` with a head kept from a handler whose deadline has passed.
    Past,
    /// A raw `tools/call` behind a `server::timeout` of this many ms.
    Mcp(u64),
    /// MCP behind a deadline of 200 ms, the body sent 400 ms after the head: the layer answers its 503 first.
    McpPast,
    /// MCP behind a deadline of 1 s, the body sent 600 ms after the head: 400 ms are left at the call.
    SlowUpload,
    /// MCP, a stream tool with progress asked by a client that never reads.
    StuckClient,
}

/// The tool a row calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    /// A write, `POST /lab/save/{case}`, a tool that is no stream.
    Answer,
    /// `GET /lab/feed/{case}`, a stream tool.
    Stream,
}

/// When the route's head comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Head {
    Now,
    Late,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    NoContent,
    Error,
}

/// The content type of a success: the tool's own, or another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Type {
    Its,
    Other,
}

/// How the route's body comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// Whole, at once.
    Ends,
    /// A first chunk, then nothing more, ever.
    Coming,
    /// Chunks always ready, for `READY_FOR`.
    Ready,
    /// Items always ready, whose drop is recorded.
    Items,
}

/// What a row's route does.
#[derive(Debug, Clone, Copy)]
struct Scenario {
    tool: Tool,
    head: Head,
    status: Status,
    kind: Type,
    flow: Flow,
}

/// The scenario of each case, by its name, which the route reads from its path.
static SCENARIOS: OnceLock<Mutex<HashMap<String, Scenario>>> = OnceLock::new();

/// The cases whose route ran.
static SENT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// What each handler's call gave, and how long it took, by case.
static SLOTS: OnceLock<Mutex<HashMap<String, (quoll::tools::Output, Duration)>>> = OnceLock::new();

/// Who waits for the drop of a case's items, by case.
static DROPPED: OnceLock<Mutex<HashMap<String, oneshot::Sender<Instant>>>> = OnceLock::new();

/// The head the keeper's handler kept.
static KEPT: OnceLock<Mutex<Option<Parts>>> = OnceLock::new();

static TOOLS: OnceLock<Tools> = OnceLock::new();

fn scenarios() -> &'static Mutex<HashMap<String, Scenario>> {
    SCENARIOS.get_or_init(Default::default)
}

fn sent() -> &'static Mutex<HashSet<String>> {
    SENT.get_or_init(Default::default)
}

fn slots() -> &'static Mutex<HashMap<String, (quoll::tools::Output, Duration)>> {
    SLOTS.get_or_init(Default::default)
}

fn dropped() -> &'static Mutex<HashMap<String, oneshot::Sender<Instant>>> {
    DROPPED.get_or_init(Default::default)
}

fn tools() -> &'static Tools {
    TOOLS.get_or_init(|| {
        Tools::new(Lab::openapi(), lab_router())
            .all()
            .stream_limits(1_000_000, Duration::from_secs(59))
    })
}

/// A body that gives `first`, then `chunk` always ready for `READY_FOR`, then `last`.
fn ready(first: &'static [u8], chunk: &'static [u8], last: &'static [u8]) -> Body {
    let start = Instant::now();
    let ready = futures_util::stream::iter(std::iter::from_fn(move || {
        (start.elapsed() < Duration::from_millis(READY_FOR)).then(|| Bytes::from_static(chunk))
    }));
    let all = futures_util::stream::once(async move { Bytes::from_static(first) })
        .chain(ready)
        .chain(futures_util::stream::once(async move {
            Bytes::from_static(last)
        }))
        .map(Ok::<_, std::convert::Infallible>);

    Body::from_stream(all)
}

/// A body that gives `first`, then nothing more, ever.
fn coming(first: &'static [u8]) -> Body {
    let all = futures_util::stream::once(async move {
        Ok::<_, std::convert::Infallible>(Bytes::from_static(first))
    })
    .chain(futures_util::stream::pending());

    Body::from_stream(all)
}

/// Says when it is dropped, to whoever waits for the drop of its case.
struct Guard(String);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(waiting) = dropped().lock().unwrap().remove(&self.0) {
            let _ = waiting.send(Instant::now());
        }
    }
}

/// The route of every case: what its scenario says, once its head is due.
async fn lab(Path(case): Path<String>) -> Response {
    sent().lock().unwrap().insert(case.clone());
    let scenario = scenarios().lock().unwrap()[&case];

    match scenario.head {
        Head::Now => {}
        Head::Late => tokio::time::sleep(Duration::from_millis(LATE)).await,
        Head::Never => std::future::pending::<()>().await,
    }

    if scenario.flow == Flow::Items {
        let guard = Guard(case.clone());
        let start = Instant::now();
        let items = futures_util::stream::iter(std::iter::from_fn(move || {
            (start.elapsed() < Duration::from_millis(READY_FOR))
                .then(|| Bytes::from_static(b"data: 1\n\n"))
        }))
        .map(move |chunk| {
            let _ = &guard;
            Ok::<_, std::convert::Infallible>(chunk)
        });

        return answer(200, Some("text/event-stream"), Body::from_stream(items));
    }

    let problem = Some("application/problem+json");
    let (status, content_type, body) = match (scenario.status, scenario.tool, scenario.kind) {
        (Status::NoContent, ..) => (204, None, Body::empty()),
        (Status::Error, ..) => match scenario.flow {
            Flow::Ends => (500, problem, Body::from(r#"{"status":500}"#)),
            Flow::Coming => (500, problem, coming(br#"{"status":500"#)),
            _ => (500, problem, ready(br#"{"status":500"#, b" ", b"}")),
        },
        (Status::Ok, Tool::Stream, Type::Its) => match scenario.flow {
            Flow::Ends => (
                200,
                Some("text/event-stream"),
                Body::from("data: 1\n\ndata: 2\n\n"),
            ),
            Flow::Coming => (200, Some("text/event-stream"), coming(b"data: 1\n\n")),
            _ => (
                200,
                Some("text/event-stream"),
                ready(b":\n\n", b":\n\n", b""),
            ),
        },
        (Status::Ok, ..) => match scenario.flow {
            Flow::Ends => (200, Some("application/json"), Body::from("7")),
            Flow::Coming => (200, Some("application/json"), coming(b"7")),
            _ => (200, Some("application/json"), ready(b"7", b" ", b"")),
        },
    };

    answer(status, content_type, body)
}

/// An answer of `status`, of `content_type` when it has one.
fn answer(status: u16, content_type: Option<&str>, body: Body) -> Response {
    let mut response = Response::new(body);

    *response.status_mut() = http::StatusCode::from_u16(status).unwrap();

    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(http::header::CONTENT_TYPE, content_type.parse().unwrap());
    }

    response
}

/// The router of the lab's routes, written by hand: each does what its case says.
fn lab_router() -> axum::Router {
    axum::Router::new()
        .route("/lab/feed/{case}", axum::routing::get(lab))
        .route("/lab/save/{case}", axum::routing::post(lab))
}

fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Answer => "ticks_save",
        Tool::Stream => "ticks_feed",
    }
}

#[expect(clippy::cast_precision_loss, reason = "a window of a few hundred ms")]
fn arguments(tool: Tool, case: &str) -> Value {
    match tool {
        Tool::Answer => json!({ "case": case }),
        Tool::Stream => json!({
            "case": case,
            "max_seconds": WINDOW as f64 / 1000.0,
            "max_items": 1_000_000,
        }),
    }
}

/// What a row observed, or expects.
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// `{"items", "ended"}`, not an error: its count of items, and whether it ended.
    Window(usize, bool),
    /// The deadline's 503, an error.
    Late503,
    /// An error of the route's, its status, none over MCP.
    Error(Option<u16>),
    /// An answer of the route's, not an error, its status, none over MCP.
    Answer(Option<u16>),
    /// No output in time.
    Hang,
    /// The route's body was dropped: the call ended.
    Dropped,
}

fn kind_of(is_error: bool, status: Option<u16>, text: &str) -> Kind {
    if let Ok(value) = serde_json::from_str::<Value>(text)
        && let (Some(items), Some(ended)) = (value.get("items"), value.get("ended"))
        && !is_error
    {
        let count = items.as_array().map_or(0, Vec::len);

        return Kind::Window(count, ended.as_bool().unwrap_or(false));
    }

    if is_error && (status == Some(503) || text.contains("\"status\":503")) {
        return Kind::Late503;
    }

    match is_error {
        true => Kind::Error(status),
        false => Kind::Answer(status),
    }
}

#[derive(Debug, Clone)]
struct Observed {
    kind: Kind,
    elapsed: Option<Duration>,
    sent: bool,
    text: String,
}

/// When the row's call should end: at once, at this many ms, or never.
#[derive(Debug, Clone, Copy, PartialEq)]
enum When {
    Fast,
    At(u64),
    Never,
}

#[derive(Debug, Clone)]
struct Expected {
    kind: Kind,
    when: When,
    sent: bool,
}

/// What ends a call.
#[derive(Debug, Clone, Copy, PartialEq)]
enum By {
    Window,
    Deadline,
}

/// The call's end, rule 1: `None` for no end, `Some(None)` for an end already past, else when and by what.
fn end(entry: Entry, tool: Tool) -> Option<Option<(u64, By)>> {
    match (entry, tool) {
        (Entry::Free, Tool::Answer) => None,
        (Entry::Free, Tool::Stream) => Some(Some((WINDOW, By::Window))),
        (Entry::Handler(deadline), Tool::Answer) => Some(Some((deadline, By::Deadline))),
        (Entry::Handler(deadline), Tool::Stream) if deadline < WINDOW => {
            Some(Some((deadline, By::Deadline)))
        }
        (Entry::Handler(_), Tool::Stream) => Some(Some((WINDOW, By::Window))),
        (Entry::Past, _) => Some(None),
        (Entry::Mcp(deadline), Tool::Answer) => Some(Some((deadline, By::Deadline))),
        (Entry::Mcp(_), Tool::Stream) => Some(Some((WINDOW, By::Window))),
        // The layer answers its 503 before rmcp reads the request: no tool call starts.
        (Entry::McpPast, _) => Some(None),
        (Entry::SlowUpload, Tool::Answer) => Some(Some((400, By::Deadline))),
        (Entry::SlowUpload | Entry::StuckClient, Tool::Stream) => Some(Some((WINDOW, By::Window))),
        (Entry::StuckClient, Tool::Answer) => unreachable!("a stuck client calls a stream"),
    }
}

/// What the row gives, by rules 2 and 3.
fn expected(entry: Entry, scenario: Scenario) -> Expected {
    if entry == Entry::StuckClient {
        return Expected {
            kind: Kind::Dropped,
            when: When::At(WINDOW),
            sent: true,
        };
    }

    // Over MCP, the status is not in the result.
    let status = |code| match entry {
        Entry::Mcp(_) | Entry::McpPast | Entry::SlowUpload => None,
        _ => Some(code),
    };
    let end = match end(entry, scenario.tool) {
        Some(None) => {
            return Expected {
                kind: Kind::Late503,
                when: When::Fast,
                sent: false,
            };
        }
        Some(Some(end)) => Some(end),
        None => None,
    };
    let at_end = |kind: Kind| match end {
        None => Expected {
            kind: Kind::Hang,
            when: When::Never,
            sent: true,
        },
        Some((ms, _)) => Expected {
            kind,
            when: When::At(ms),
            sent: true,
        },
    };
    // The end's own answer, before any head: the window's empty window, or the deadline's 503.
    let unanswered = match end {
        Some((_, By::Window)) => Kind::Window(0, false),
        _ => Kind::Late503,
    };

    match scenario.head {
        Head::Never => return at_end(unanswered),
        Head::Late if end.is_some() => return at_end(unanswered),
        Head::Late | Head::Now => {}
    }

    let at_head = |kind: Kind| Expected {
        kind,
        when: match scenario.head {
            Head::Late => When::At(LATE),
            _ => When::Fast,
        },
        sent: true,
    };
    let whole = |kind: Kind| match end {
        None => Expected {
            kind,
            when: When::At(READY_FOR),
            sent: true,
        },
        Some(_) => at_end(kind),
    };

    match (scenario.status, scenario.tool, scenario.kind, scenario.flow) {
        (_, _, _, Flow::Items) => unreachable!("a stuck client's row"),
        (Status::NoContent, Tool::Stream, ..) => at_head(Kind::Window(0, true)),
        (Status::NoContent, Tool::Answer, ..) => at_head(Kind::Answer(status(204))),
        (Status::Error, _, _, Flow::Ends) => at_head(Kind::Error(status(500))),
        (Status::Error, _, _, Flow::Coming) => at_end(Kind::Error(status(500))),
        (Status::Error, _, _, Flow::Ready) => whole(Kind::Error(status(500))),
        (Status::Ok, Tool::Stream, Type::Other, _) => at_head(Kind::Error(status(200))),
        (Status::Ok, Tool::Stream, Type::Its, Flow::Ends) => at_head(Kind::Window(2, true)),
        (Status::Ok, Tool::Stream, Type::Its, Flow::Coming) => at_end(Kind::Window(1, false)),
        (Status::Ok, Tool::Stream, Type::Its, Flow::Ready) => at_end(Kind::Window(0, false)),
        (Status::Ok, Tool::Answer, _, Flow::Ends) => at_head(Kind::Answer(status(200))),
        (Status::Ok, Tool::Answer, _, Flow::Coming) => at_end(Kind::Late503),
        (Status::Ok, Tool::Answer, _, Flow::Ready) => match end {
            None => whole(Kind::Answer(status(200))),
            Some(_) => at_end(Kind::Late503),
        },
    }
}

/// Whether `observed` is what `expected` says: its kind, whether its route ran, and when it ended, within 30 ms
/// before and 250 ms after.
fn matches(expected: &Expected, observed: &Observed) -> bool {
    let when = match (expected.when, observed.elapsed) {
        (When::Never, None) => true,
        (When::Fast, Some(elapsed)) => elapsed < Duration::from_millis(120),
        (When::At(ms), Some(elapsed)) => {
            elapsed + Duration::from_millis(30) >= Duration::from_millis(ms)
                && elapsed <= Duration::from_millis(ms + 250)
        }
        _ => false,
    };

    expected.kind == observed.kind && when && expected.sent == observed.sent
}

/// A server of `/chat`, behind a `server::timeout` of `ms`, whose handler calls the tool with its own head.
async fn chat_server(ms: u64) -> String {
    let chat = axum::Router::new().route(
        "/chat",
        axum::routing::post(|parts: Parts, body: Bytes| async move {
            let call: Value = serde_json::from_slice(&body).unwrap();
            let case = call["case"].as_str().unwrap().to_owned();
            let started = Instant::now();
            let output = tools()
                .call(
                    call["name"].as_str().unwrap(),
                    call["arguments"].clone(),
                    &parts,
                )
                .await;

            slots()
                .lock()
                .unwrap()
                .insert(case, (output, started.elapsed()));
            "done"
        }),
    );
    let served = server::builder()
        .with(server::timeout(Duration::from_millis(ms)))
        .into_router(chat);

    quoll::test::spawn(served).await
}

/// A server whose handler keeps its head, under a deadline of none: it has passed once the handler returns.
async fn keeper_server() -> String {
    let keeper = axum::Router::new().route(
        "/keep",
        axum::routing::get(|parts: Parts| async move {
            *KEPT.get_or_init(Default::default).lock().unwrap() = Some(parts);
        }),
    );
    let served = server::builder()
        .with(server::timeout(Duration::ZERO))
        .into_router(keeper);

    quoll::test::spawn(served).await
}

/// A server of the lab's routes and the MCP endpoint of their tools, behind a `server::timeout` of `ms`.
async fn mcp_server(ms: u64) -> String {
    let api = lab_router().merge(tools().clone().mcp("/mcp").expect("served"));
    let served = server::builder()
        .with(server::timeout(Duration::from_millis(ms)))
        .into_router(api);

    quoll::test::spawn(served).await
}

fn tools_call(name: &str, arguments: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    })
}

/// Whether the result of an SSE answer is an error, and its text.
fn result_of(body: &str) -> Option<(bool, String)> {
    let message = body
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|message| message.get("id").is_some())?;
    let result = &message["result"];

    Some((
        result["isError"].as_bool().unwrap_or(false),
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
    ))
}

/// The head of a `tools/call` of `length` bytes to `address`.
fn mcp_head(address: &str, length: usize, close: bool) -> String {
    let close = if close { "Connection: close\r\n" } else { "" };

    format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAccept: application/json, text/event-stream\r\n\
         Content-Type: application/json\r\nContent-Length: {length}\r\n{close}\r\n"
    )
}

/// Posts `body` over raw TCP, its body `delay` after its head, as a slow upload: its result, and the time from the
/// body's send to the answer.
async fn raw_post(url: &str, body: &Value, delay: Duration) -> (Option<(bool, String)>, Duration) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let address = url.trim_start_matches("http://");
    let body = body.to_string();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();

    stream
        .write_all(mcp_head(address, body.len(), true).as_bytes())
        .await
        .unwrap();
    // The scenario: a client whose body comes late.
    tokio::time::sleep(delay).await;

    let started = Instant::now();

    stream.write_all(body.as_bytes()).await.unwrap();

    let mut answer = Vec::new();
    let mut buffer = [0; 4096];

    loop {
        let read = match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return (None, started.elapsed()),
            Ok(read) => read,
        };

        answer.extend_from_slice(&buffer[..read]);

        if answer.starts_with(b"HTTP/1.1 503") {
            return (
                Some((true, "{\"status\":503}".to_owned())),
                started.elapsed(),
            );
        }

        // An event ends with a blank line: parse only then, as an answer may be large.
        if String::from_utf8_lossy(&buffer[..read]).contains("\n\n")
            && let Some(result) = result_of(&String::from_utf8_lossy(&answer))
        {
            return (Some(result), started.elapsed());
        }
    }
}

/// The servers every row calls.
struct Servers {
    chat: HashMap<u64, String>,
    mcp: HashMap<u64, String>,
    keeper: String,
}

/// What a call gave: whether it is an error, its status and its text.
type Given = (bool, Option<u16>, String);

/// `call`, the output of `Tools::call`, and how long it took, unless it takes longer than 4.5 s.
async fn timed(
    call: impl Future<Output = quoll::tools::Output>,
) -> (Option<Given>, Option<Duration>) {
    let started = Instant::now();

    match tokio::time::timeout(Duration::from_millis(4500), call).await {
        Ok(output) => {
            let status = output.status().map(|status| status.as_u16());

            (
                Some((output.is_error(), status, output.into_text())),
                Some(started.elapsed()),
            )
        }
        Err(_) => (None, None),
    }
}

/// What an MCP row gave: its result, which carries no status.
fn mcp_given(
    answer: Option<(Option<(bool, String)>, Duration)>,
) -> (Option<Given>, Option<Duration>) {
    match answer {
        Some((Some((is_error, text)), elapsed)) => (Some((is_error, None, text)), Some(elapsed)),
        _ => (None, None),
    }
}

/// Runs the row of `case`, `tool` called from `entry`: what it gave, and whether its route ran.
async fn observe(entry: Entry, tool: Tool, case: String, servers: &Servers) -> Observed {
    let name = tool_name(tool);
    let arguments = arguments(tool, &case);
    let message = tools_call(name, arguments.clone());
    let within = |extra: u64, call| tokio::time::timeout(Duration::from_millis(4500 + extra), call);
    let (given, elapsed) = match entry {
        Entry::Free => {
            let (parts, ()) = http::Request::new(()).into_parts();

            timed(tools().call(name, arguments, &parts)).await
        }
        Entry::Past => {
            reqwest::get(format!("{}/keep", servers.keeper))
                .await
                .unwrap();
            let parts = KEPT.get().unwrap().lock().unwrap().clone().expect("kept");

            timed(tools().call(name, arguments, &parts)).await
        }
        Entry::Handler(ms) => {
            let url = format!("{}/chat", servers.chat[&ms]);
            let call = json!({ "name": name, "arguments": arguments, "case": case });
            let post = reqwest::Client::new()
                .post(url)
                .body(call.to_string())
                .send();
            let _ = tokio::time::timeout(Duration::from_millis(4500), post).await;

            // The handler's answer is the layer's 503 when the call outlived its deadline: then the slot is empty.
            match slots().lock().unwrap().remove(&case) {
                Some((output, elapsed)) => {
                    let status = output.status().map(|status| status.as_u16());

                    (
                        Some((output.is_error(), status, output.into_text())),
                        Some(elapsed),
                    )
                }
                None => (
                    Some((
                        true,
                        None,
                        "the handler was dropped at its deadline before the call ended".to_owned(),
                    )),
                    None,
                ),
            }
        }
        Entry::Mcp(ms) => {
            let call = raw_post(&servers.mcp[&ms], &message, Duration::ZERO);

            mcp_given(within(0, call).await.ok())
        }
        Entry::McpPast => {
            let late = Duration::from_millis(400);
            let call = raw_post(&servers.mcp[&200], &message, late);

            mcp_given(within(400, call).await.ok())
        }
        Entry::SlowUpload => {
            let late = Duration::from_millis(600);
            let call = raw_post(&servers.mcp[&1000], &message, late);

            mcp_given(within(600, call).await.ok())
        }
        Entry::StuckClient => return stuck_client(name, arguments, case, servers).await,
    };
    let sent = sent().lock().unwrap().contains(&case);

    match given {
        Some((is_error, status, text)) => Observed {
            kind: kind_of(is_error, status, &text),
            elapsed,
            sent,
            text,
        },
        None => Observed {
            kind: Kind::Hang,
            elapsed: None,
            sent,
            text: String::new(),
        },
    }
}

/// The row of a client that asks for progress and never reads: when the route's body is dropped.
async fn stuck_client(name: &str, arguments: Value, case: String, servers: &Servers) -> Observed {
    use tokio::io::AsyncWriteExt;

    let address: std::net::SocketAddr = servers.mcp[&1000]
        .trim_start_matches("http://")
        .parse()
        .unwrap();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();

    socket.set_recv_buffer_size(4096).unwrap();

    let mut stream = socket.connect(address).await.unwrap();
    let mut body = tools_call(name, arguments);

    body["params"]["_meta"] = json!({ "progressToken": 1 });

    let body = body.to_string();
    let (waiting, drop_seen) = oneshot::channel();

    dropped().lock().unwrap().insert(case.clone(), waiting);

    let started = Instant::now();

    stream
        .write_all(mcp_head(&address.to_string(), body.len(), false).as_bytes())
        .await
        .unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();

    // Never read: wait for the route's body to be dropped.
    let at = tokio::time::timeout(Duration::from_millis(4500), drop_seen).await;
    let elapsed = at
        .ok()
        .and_then(Result::ok)
        .map(|at| at.duration_since(started));
    let sent = sent().lock().unwrap().contains(&case);

    drop(stream);

    Observed {
        kind: if elapsed.is_some() {
            Kind::Dropped
        } else {
            Kind::Hang
        },
        elapsed,
        sent,
        text: String::new(),
    }
}

/// The scenarios of a tool: each flow of a success and of an error, a stream's of another type, a 204, and a head
/// that comes late or never.
fn scenarios_of(tool: Tool) -> Vec<Scenario> {
    let mut all = Vec::new();
    let scenario = |head, status, kind, flow| Scenario {
        tool,
        head,
        status,
        kind,
        flow,
    };

    for flow in [Flow::Ends, Flow::Coming, Flow::Ready] {
        all.push(scenario(Head::Now, Status::Ok, Type::Its, flow));
        all.push(scenario(Head::Now, Status::Error, Type::Its, flow));

        if tool == Tool::Stream {
            all.push(scenario(Head::Now, Status::Ok, Type::Other, flow));
        }
    }

    all.push(scenario(
        Head::Now,
        Status::NoContent,
        Type::Its,
        Flow::Ends,
    ));
    all.push(scenario(Head::Late, Status::Ok, Type::Its, Flow::Ends));
    all.push(scenario(Head::Never, Status::Ok, Type::Its, Flow::Ends));
    all
}

/// A row of the table.
struct Row {
    entry: Entry,
    tool: Tool,
    scenario: Scenario,
    case: String,
    label: String,
}

/// The rows of every entry, by entry: each a case of its own. A row whose call has no end and never ends is left
/// out: it would be waited for in vain.
fn rows() -> Vec<Vec<Row>> {
    let entries = [
        Entry::Free,
        Entry::Handler(150),
        Entry::Handler(1000),
        Entry::Past,
        Entry::Mcp(150),
        Entry::Mcp(1000),
        Entry::McpPast,
        Entry::SlowUpload,
        Entry::StuckClient,
    ];
    let mut index = 0;

    entries
        .into_iter()
        .map(|entry| {
            let mut rows = Vec::new();

            for tool in [Tool::Answer, Tool::Stream] {
                let cases = match entry {
                    Entry::StuckClient if tool == Tool::Answer => Vec::new(),
                    Entry::StuckClient => vec![Scenario {
                        tool,
                        head: Head::Now,
                        status: Status::Ok,
                        kind: Type::Its,
                        flow: Flow::Items,
                    }],
                    _ => scenarios_of(tool),
                };

                for scenario in cases {
                    if expected(entry, scenario).when == When::Never {
                        continue;
                    }

                    index += 1;

                    let case = format!("c{index}");
                    let label = format!(
                        "{entry:?} {tool:?} head={:?} status={:?} type={:?} body={:?}",
                        scenario.head, scenario.status, scenario.kind, scenario.flow
                    );

                    scenarios().lock().unwrap().insert(case.clone(), scenario);
                    rows.push(Row {
                        entry,
                        tool,
                        scenario,
                        case,
                        label,
                    });
                }
            }

            rows
        })
        .collect()
}

/// Runs `row` on a thread and a runtime of its own: what it observed, against what it expects, or why it did not
/// end.
fn run(row: Row, servers: Arc<Servers>) -> Result<(String, Expected, Observed), String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let label = row.label.clone();

    std::thread::spawn(move || {
        let local = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let observed = local.block_on(observe(row.entry, row.tool, row.case, &servers));

        let _ = sender.send((row.label, expected(row.entry, row.scenario), observed));
    });

    receiver
        .recv_timeout(Duration::from_secs(8))
        .map_err(|_| format!("{label}: held its thread past 8 s, a loop that never yields"))
}

/// The servers of a lane, on a runtime of their own, which the lane keeps: a body always ready that one lane's route
/// reads holds a worker of its own runtime only, and delays no timer of another lane.
fn lane_servers() -> (tokio::runtime::Runtime, Arc<Servers>) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let servers = runtime.block_on(async {
        let mut chat = HashMap::new();
        let mut mcp = HashMap::new();

        for ms in [150, 1000] {
            chat.insert(ms, chat_server(ms).await);
        }

        for ms in [150, 200, 1000] {
            mcp.insert(ms, mcp_server(ms).await);
        }

        Servers {
            chat,
            mcp,
            keeper: keeper_server().await,
        }
    });

    (runtime, Arc::new(servers))
}

#[test]
fn a_calls_end_and_shape_are_each_decided_once() {
    // The entries side by side, the rows of each one after the other.
    let lanes: Vec<_> = rows()
        .into_iter()
        .map(|rows| {
            std::thread::spawn(move || {
                let (_runtime, servers) = lane_servers();

                rows.into_iter()
                    .map(|row| run(row, Arc::clone(&servers)))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut failed = Vec::new();
    let mut total = 0;

    for lane in lanes {
        for result in lane.join().expect("a lane") {
            total += 1;

            let (label, expected, observed) = match result {
                Ok(row) => row,
                Err(error) => {
                    failed.push(error);
                    continue;
                }
            };

            if !matches(&expected, &observed) {
                let text: String = observed.text.chars().take(80).collect();

                failed.push(format!(
                    "{label}\n  expected {:?} {:?} sent={}\n  observed {:?} {:?} sent={} {text:?}",
                    expected.kind,
                    expected.when,
                    expected.sent,
                    observed.kind,
                    observed.elapsed.map(|elapsed| elapsed.as_millis()),
                    observed.sent,
                ));
            }
        }
    }

    assert!(
        failed.is_empty(),
        "{} of {total} rows fail:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
