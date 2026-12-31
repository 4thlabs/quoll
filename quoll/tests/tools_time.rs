//! The time bound of a tool call, as a table: every entry, tool, deadline, head, status, content type and body, with
//! the output the rule gives, whether the route is sent, and when the call ends.
//!
//! The rule, as `quoll::tools` states it:
//!
//! 1. **The end**, computed once before anything is sent: a stream tool's window, and in a handler its caller's
//!    deadline too, the earlier wins; a tool that is no stream, its caller's deadline, over HTTP counted from the MCP
//!    request's start; out of a request, none. An end already past sends nothing and gives the end's own answer.
//! 2. **The shape**, from the route's head alone: 204 done; 4xx and 5xx an error, its body read; a stream's 2xx of its
//!    type a window; a stream route's other answer an error, its body unread; a tool that is no stream its answer.
//! 3. **The cut** fills the shape: a window its items, an error its body read, no head yet the end's own answer, the
//!    window's empty window or the deadline's 503.
//!
//! Each row measures from an instant taken before its call or its request is sent, so that no end comes earlier: a
//! call ends no sooner than its end, exactly, as a timer never fires early and the call reads the clock against its
//! end. The time has no upper bound but the waits that tell a call that never ends, 4.5 s and more: what the rule
//! decides before the end, and that the end is not late, the route's witnesses show instead. They record whether the
//! route gave its head, and whether its body was polled and ended. A row with an end gives its late head, and ends its
//! body always ready, `MARGIN` after its end, counted from the route's own start: a late head the end cuts is never
//! given, and a body always ready that it cuts never ends, so that an end later than the margin shows, and so does a
//! reader that never yields. An output decided at the head never polls its body. An MCP server records when each
//! request reaches its router, no earlier than its deadline's start: a server that starts its deadline late shows.
//!
//! On a slow machine the end may come before the call reaches what the rule decides first. The end's own outcome is
//! then allowed only with the facts that prove it: nothing sent, at its end or later; in a handler, the layer's 503 to
//! a handler whose call had not started, or whose route was still pending; the cut of a body that had not ended, at
//! its end or later; over MCP, what a deadline started late gives.
//!
//! So no check depends on the speed of the machine, but for two assumptions on preemption. A thread is not preempted
//! for longer than `MARGIN` between quoll's read of the clock against the end and its poll of the route just after
//! it, or the late head or the body's end would come first. And none is preempted across a handler's deadline
//! between the handler's read of the clock, as its call starts, and quoll's own: a call not sent fails its row then,
//! which takes a handler that starts its call within that gap of its deadline.
//!
//! Each row runs on a thread and a runtime of its own, so that a row that never yields holds only itself; the rows of
//! an entry run one after the other, the entries side by side. A call that has no end and never ends is not waited
//! for: its rows are left out.

#![cfg(feature = "mcp")]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::Path;
use axum::response::Response;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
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

/// When a late head comes, in ms, for a call with no end and for a slow upload's call that is no stream.
const LATE: u64 = 1500;

/// How long a body always ready is ready, in ms, before it ends, for a call with no end and for the stuck client's
/// items.
const READY_FOR: u64 = 2000;

/// How long after a row's end its late head comes and its body always ready ends, in ms, counted from the route's own
/// start. The route starts after its end's start, and quoll reads the clock before each poll of it: on a correct quoll
/// neither comes before the end, on any machine, and an end later than the margin lets them through. They come first
/// only on a thread preempted for longer than the margin between quoll's read of the clock and its poll of the route.
const MARGIN: u64 = 100;

/// The deadline of the MCP server that answers before the body of a request, in ms.
const PAST_DEADLINE: u64 = 200;

/// When the body of `McpPast` comes after its head, in ms: past its deadline. A server that starts its deadline
/// later than the body shows when the request reaches its router, and the row then lets its route run: the margin
/// takes no bound on the server's speed.
const PAST_BODY: u64 = 400;

/// The deadline of the MCP server of a slow upload, in ms.
const SLOW_DEADLINE: u64 = 2000;

/// When the body of a slow upload comes after its head, in ms. Below `LATE` by 500 ms, so that the deadline, counted
/// from the head, ends before the late head, and the late head comes before a deadline counted from the call: with
/// `SLOW_DEADLINE - SLOW_BODY < LATE < SLOW_DEADLINE`, the late head tells the two counts apart. A server that starts
/// its deadline later than `SLOW_BODY + LATE - SLOW_DEADLINE` after the head shows when the request reaches its
/// router, and the row then lets the late head through.
const SLOW_BODY: u64 = 1000;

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
    /// MCP behind a deadline of `PAST_DEADLINE`, the body sent `PAST_BODY` after the head: the layer answers its 503
    /// first.
    McpPast,
    /// MCP behind a deadline of `SLOW_DEADLINE`, the body sent `SLOW_BODY` after the head: 1 s is left at the call.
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
    /// Empty chunks always ready, for `READY_FOR`.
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

/// What a case's route did, as it did it: the witnesses of its row, which no machine's speed changes.
#[derive(Debug, Default)]
struct Witness {
    /// The route returned its head.
    head: AtomicBool,
    /// Its body was polled.
    polled: AtomicBool,
    /// Its body gave its end, its `None`.
    ended: AtomicBool,
}

impl Witness {
    fn seen(&self) -> Seen {
        Seen {
            head: self.head.load(Ordering::SeqCst),
            polled: self.polled.load(Ordering::SeqCst),
            ended: self.ended.load(Ordering::SeqCst),
        }
    }
}

/// What a row's witness held once its call had ended.
#[derive(Debug, Clone, Copy)]
struct Seen {
    head: bool,
    polled: bool,
    ended: bool,
}

/// A handler's call: when it started, then what it gave and when it returned.
struct Call {
    started: Instant,
    given: Option<(quoll::tools::Output, Instant)>,
}

/// What a case's route does: its scenario, and in ms from its start, when its late head comes and when its body
/// always ready ends.
#[derive(Debug, Clone, Copy)]
struct Case {
    scenario: Scenario,
    late: u64,
    ready_for: u64,
}

/// Each case, by its name, which the route reads from its path.
static CASES: OnceLock<Mutex<HashMap<String, Case>>> = OnceLock::new();

/// When each MCP request reached its server's router, by the case its head names.
static REACHED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

/// When each case's route ran, for those that ran.
static SENT: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();

/// The witness of each case's route.
static WITNESSES: OnceLock<Mutex<HashMap<String, Arc<Witness>>>> = OnceLock::new();

/// Each handler's call, by case.
static CALLS: OnceLock<Mutex<HashMap<String, Call>>> = OnceLock::new();

/// Who waits for the drop of a case's items, by case.
static DROPPED: OnceLock<Mutex<HashMap<String, oneshot::Sender<Instant>>>> = OnceLock::new();

/// The head the keeper's handler kept.
static KEPT: OnceLock<Mutex<Option<Parts>>> = OnceLock::new();

static TOOLS: OnceLock<Tools> = OnceLock::new();

fn cases() -> &'static Mutex<HashMap<String, Case>> {
    CASES.get_or_init(Default::default)
}

fn reached() -> &'static Mutex<HashMap<String, Instant>> {
    REACHED.get_or_init(Default::default)
}

fn sent() -> &'static Mutex<HashMap<String, Instant>> {
    SENT.get_or_init(Default::default)
}

fn witness(case: &str) -> Arc<Witness> {
    let mut witnesses = WITNESSES.get_or_init(Default::default).lock().unwrap();

    Arc::clone(witnesses.entry(case.to_owned()).or_default())
}

fn calls() -> &'static Mutex<HashMap<String, Call>> {
    CALLS.get_or_init(Default::default)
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

/// `chunks` as a body whose polls and end `witness` records.
fn witnessed(witness: Arc<Witness>, mut chunks: BoxStream<'static, Bytes>) -> Body {
    let all = futures_util::stream::poll_fn(move |cx| {
        witness.polled.store(true, Ordering::SeqCst);

        let chunk = chunks.poll_next_unpin(cx);

        if let Poll::Ready(None) = chunk {
            witness.ended.store(true, Ordering::SeqCst);
        }

        chunk.map(|chunk| chunk.map(Ok::<_, std::convert::Infallible>))
    });

    Body::from_stream(all)
}

/// The chunks of a body whole at once: `whole`.
fn whole(whole: &'static [u8]) -> BoxStream<'static, Bytes> {
    futures_util::stream::iter([Bytes::from_static(whole)]).boxed()
}

/// The chunks of a body that gives `first`, then empty chunks always ready for `ms`, then `last`. Empty, so that
/// what a reader keeps stays small, however fast the machine spins.
fn ready(first: &'static [u8], last: &'static [u8], ms: u64) -> BoxStream<'static, Bytes> {
    let start = Instant::now();
    let empties =
        std::iter::from_fn(move || (start.elapsed() < Duration::from_millis(ms)).then(Bytes::new));
    let all = std::iter::once(Bytes::from_static(first))
        .chain(empties)
        .chain(std::iter::once(Bytes::from_static(last)));

    futures_util::stream::iter(all).boxed()
}

/// The chunks of a body that gives `first`, then nothing more, ever.
fn coming(first: &'static [u8]) -> BoxStream<'static, Bytes> {
    futures_util::stream::iter([Bytes::from_static(first)])
        .chain(futures_util::stream::pending())
        .boxed()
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
    sent().lock().unwrap().insert(case.clone(), Instant::now());

    let this = cases().lock().unwrap()[&case];
    let witness = witness(&case);

    match this.scenario.head {
        Head::Now => {}
        Head::Late => tokio::time::sleep(Duration::from_millis(this.late)).await,
        Head::Never => std::future::pending::<()>().await,
    }

    let response = respond(&case, this, Arc::clone(&witness));

    witness.head.store(true, Ordering::SeqCst);
    response
}

/// The answer of `this`, the case `case`, its body witnessed by `witness`.
fn respond(case: &str, this: Case, witness: Arc<Witness>) -> Response {
    let scenario = this.scenario;
    let events = Some("text/event-stream");

    if scenario.flow == Flow::Items {
        let guard = Guard(case.to_owned());
        let start = Instant::now();
        let items = futures_util::stream::iter(std::iter::from_fn(move || {
            (start.elapsed() < Duration::from_millis(READY_FOR))
                .then(|| Bytes::from_static(b"data: 1\n\n"))
        }))
        .map(move |chunk| {
            let _ = &guard;
            chunk
        });

        return answer(200, events, witnessed(witness, items.boxed()));
    }

    let problem = Some("application/problem+json");
    let json = Some("application/json");
    let (status, content_type, chunks) = match (scenario.status, scenario.tool, scenario.kind) {
        (Status::NoContent, ..) => (204, None, futures_util::stream::empty().boxed()),
        (Status::Error, ..) => match scenario.flow {
            Flow::Ends => (500, problem, whole(br#"{"status":500}"#)),
            Flow::Coming => (500, problem, coming(br#"{"status":500"#)),
            _ => (
                500,
                problem,
                ready(br#"{"status":500"#, b"}", this.ready_for),
            ),
        },
        (Status::Ok, Tool::Stream, Type::Its) => match scenario.flow {
            Flow::Ends => (200, events, whole(b"data: 1\n\ndata: 2\n\n")),
            Flow::Coming => (200, events, coming(b"data: 1\n\n")),
            _ => (200, events, ready(b":\n\n", b"", this.ready_for)),
        },
        (Status::Ok, ..) => match scenario.flow {
            Flow::Ends => (200, json, whole(b"7")),
            Flow::Coming => (200, json, coming(b"7")),
            _ => (200, json, ready(b"7", b"", this.ready_for)),
        },
    };

    answer(status, content_type, witnessed(witness, chunks))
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

/// What a row observed.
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
    /// The layer's 503 to a handler, which gave back no output.
    Layer503,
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

/// What a row observed, its times from the start of its measures.
#[derive(Debug, Clone)]
struct Observed {
    kind: Kind,
    /// When the call ended, unless it did not in time.
    elapsed: Option<Duration>,
    /// When the route ran, if it ran.
    sent: Option<Duration>,
    /// When a handler's call started, if it did.
    call_started: Option<Duration>,
    /// When an MCP request reached its server's router, no earlier than its deadline's start.
    reached: Option<Duration>,
    seen: Seen,
    text: String,
}

/// What ends a call.
#[derive(Debug, Clone, Copy, PartialEq)]
enum By {
    Window,
    Deadline,
}

/// The call's end, rule 1, in ms from the start of the row's measures: `None` for no end, `Some(None)` for an end
/// already past, else when and by what.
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
        // Counted from the head, which the measures start before.
        (Entry::SlowUpload, Tool::Answer) => Some(Some((SLOW_DEADLINE, By::Deadline))),
        // The window starts with the call, once the body has come.
        (Entry::SlowUpload, Tool::Stream) => Some(Some((SLOW_BODY + WINDOW, By::Window))),
        (Entry::StuckClient, Tool::Stream) => Some(Some((WINDOW, By::Window))),
        (Entry::StuckClient, Tool::Answer) => unreachable!("a stuck client calls a stream"),
    }
}

/// How long the call's end is after its own start, in ms: its end from the start of the measures, but for the window
/// of a slow upload, which starts with the call once the body has come.
fn span(entry: Entry, tool: Tool) -> Option<u64> {
    let (ms, _) = end(entry, tool).flatten()?;

    match (entry, tool) {
        (Entry::SlowUpload, Tool::Stream) => Some(ms - SLOW_BODY),
        _ => Some(ms),
    }
}

/// The case of `scenario` called from `entry`: its late head and the end of its body always ready come `MARGIN`
/// after the call's end, or at `LATE` and `READY_FOR` for a call with no end. A slow upload's late head keeps `LATE`,
/// which tells a deadline counted from the head from one counted from the call.
fn case_of(entry: Entry, scenario: Scenario) -> Case {
    let witness_at = span(entry, scenario.tool).map(|span| span + MARGIN);

    Case {
        scenario,
        late: match (entry, scenario.tool) {
            (Entry::SlowUpload, Tool::Answer) => LATE,
            _ => witness_at.unwrap_or(LATE),
        },
        ready_for: witness_at.unwrap_or(READY_FOR),
    }
}

/// Whether the call of `scenario` from `entry` has no end and never ends: its row is left out.
fn never_ends(entry: Entry, scenario: Scenario) -> bool {
    end(entry, scenario.tool).is_none()
        && (scenario.head == Head::Never || scenario.flow == Flow::Coming)
}

/// Whether `observed` is what the rule gives the call of `scenario` from `entry`: `Err` says what breaks it.
fn check(entry: Entry, scenario: Scenario, observed: &Observed) -> Result<(), String> {
    if observed.elapsed.is_none() {
        return Err("no output in time".to_owned());
    }

    let at_least = |ms| at_least(observed, ms);

    if entry == Entry::StuckClient {
        is(observed, &Kind::Dropped)?;

        if observed.sent.is_none() || observed.seen.ended {
            return Err("its items were not sent, or they ended".to_owned());
        }

        return at_least(WINDOW);
    }

    let end = match end(entry, scenario.tool) {
        Some(None) => {
            // A server that started its deadline later than the body's coming lets the route run: then the row tells
            // only that nothing ends before the deadline.
            let late_start = entry == Entry::McpPast
                && observed.reached.is_some_and(|reached| {
                    reached > Duration::from_millis(PAST_BODY - PAST_DEADLINE)
                });

            if !late_start {
                if observed.sent.is_some() {
                    return Err("its route ran, though its end had passed".to_owned());
                }

                is(observed, &Kind::Late503)?;
            }

            return match entry {
                Entry::McpPast => at_least(PAST_DEADLINE),
                _ => Ok(()),
            };
        }
        end => end.flatten(),
    };

    let Entry::Handler(deadline) = entry else {
        return check_end(entry, scenario, observed, end);
    };
    // A handler's deadline wins its window when the call starts less than a window before it: on a slow machine only,
    // and only if the route ran that late, or not at all.
    let late = observed
        .sent
        .is_none_or(|sent| sent + Duration::from_millis(WINDOW) > Duration::from_millis(deadline));

    if observed.kind == Kind::Layer503 {
        // tokio's timeout polls the handler before its own deadline: a call that has started gives its output first,
        // but for a route still pending as the clock passes the deadline, in the few microseconds after quoll reads
        // it, as `first` says.
        let pending = scenario.head != Head::Now || scenario.flow == Flow::Coming;
        let by_deadline = matches!(end, Some((_, By::Deadline))) || late;

        if observed.call_started.is_some() && !(pending && by_deadline) {
            return Err(
                "the handler was dropped at its deadline after its call started".to_owned(),
            );
        }

        return at_least(deadline);
    }

    let checked = check_end(entry, scenario, observed, end);

    match (checked, end) {
        (Err(error), Some((_, By::Window))) if late => {
            check_end(entry, scenario, observed, Some((deadline, By::Deadline))).map_err(|_| error)
        }
        (checked, _) => checked,
    }
}

/// `check` of a call whose end is `end`.
fn check_end(
    entry: Entry,
    scenario: Scenario,
    observed: &Observed,
    end: Option<(u64, By)>,
) -> Result<(), String> {
    let at_least = |ms| at_least(observed, ms);
    // Over MCP, the status is not in the result.
    let status = |code| match entry {
        Entry::Mcp(_) | Entry::McpPast | Entry::SlowUpload => None,
        _ => Some(code),
    };
    // The end's own answer, before any head: the window's empty window, or the deadline's 503.
    let unanswered = |by| match by {
        By::Window => Kind::Window(0, false),
        By::Deadline => Kind::Late503,
    };
    let seen = observed.seen;

    if observed.sent.is_none() {
        // The end came before the call: nothing is sent, and the end's own answer comes.
        let Some((ms, by)) = end else {
            return Err("its route did not run, and its call has no end".to_owned());
        };

        if observed
            .call_started
            .is_some_and(|started| started < Duration::from_millis(ms))
        {
            return Err("its route did not run, though its call started before its end".to_owned());
        }

        is(observed, &unanswered(by))?;

        return at_least(ms);
    }

    // A slow upload's server that started its deadline late lets the late head of its call that is no stream through.
    let head_may_come = (entry, scenario.tool) == (Entry::SlowUpload, Tool::Answer)
        && observed.reached.is_some_and(|reached| {
            reached > Duration::from_millis(SLOW_BODY + LATE - SLOW_DEADLINE)
        });

    match (scenario.head, end) {
        (Head::Never | Head::Late, Some((ms, by))) if !seen.head => {
            is(observed, &unanswered(by))?;

            return at_least(ms);
        }
        (Head::Late, Some(_)) if head_may_come => at_least(SLOW_BODY + LATE)?,
        (Head::Never | Head::Late, Some(_)) => {
            return Err("its late head was given: the call ran past its end".to_owned());
        }
        (Head::Late, None) => at_least(LATE)?,
        (Head::Now | Head::Never, _) => {}
    }

    if !seen.head {
        return Err("its route ran, and gave no head".to_owned());
    }

    let done = match (scenario.status, scenario.tool, scenario.kind) {
        (Status::NoContent, Tool::Stream, _) => Some(Kind::Window(0, true)),
        (Status::NoContent, Tool::Answer, _) => Some(Kind::Answer(status(204))),
        (Status::Ok, Tool::Stream, Type::Other) => Some(Kind::Error(status(200))),
        _ => None,
    };

    if let Some(done) = done {
        if seen.polled {
            return Err("its body was read, though its head decided the output".to_owned());
        }

        return is(observed, &done);
    }

    // A stream's items in the body, of its type.
    let items = match scenario.flow {
        Flow::Ends => 2,
        Flow::Coming => 1,
        Flow::Ready | Flow::Items => 0,
    };

    if seen.ended {
        if scenario.flow == Flow::Ready && end.is_some() {
            return Err("its body always ready was read to its end, past the call's: a reader that never yields".to_owned());
        }

        let whole = match (scenario.status, scenario.tool) {
            (Status::Error, _) => Kind::Error(status(500)),
            (_, Tool::Stream) => Kind::Window(items, true),
            (_, Tool::Answer) => Kind::Answer(status(200)),
        };

        is(observed, &whole)?;

        return match (scenario.flow, end) {
            (Flow::Ready, None) => at_least(READY_FOR),
            _ => Ok(()),
        };
    }

    // The end cut the body, and fills the shape.
    let Some((ms, by)) = end else {
        return Err("its body did not end, and its call has no end".to_owned());
    };

    if scenario.flow == Flow::Ready && observed.text.contains("500}") {
        return Err("its text holds the end of a body that did not end".to_owned());
    }

    match (&observed.kind, scenario.status, scenario.tool) {
        (_, Status::Error, _) => is(observed, &Kind::Error(status(500)))?,
        (Kind::Window(count, false), _, Tool::Stream) if *count <= items => {}
        (kind, _, Tool::Stream) => {
            return Err(format!(
                "gave {kind:?}, not a window cut with {items} items at most"
            ));
        }
        (_, _, Tool::Answer) => is(observed, &unanswered(by))?,
    }

    at_least(ms)
}

/// Whether `observed` ended no sooner than `ms` after the start of its measures.
fn at_least(observed: &Observed, ms: u64) -> Result<(), String> {
    match observed.elapsed >= Some(Duration::from_millis(ms)) {
        true => Ok(()),
        false => Err(format!("ended before its end at {ms} ms")),
    }
}

/// Whether `observed` is of `kind`.
fn is(observed: &Observed, kind: &Kind) -> Result<(), String> {
    match observed.kind == *kind {
        true => Ok(()),
        false => Err(format!("gave {:?}, not {kind:?}", observed.kind)),
    }
}

/// A server of `/chat`, behind a `server::timeout` of `ms`, whose handler calls the tool with its own head.
async fn chat_server(ms: u64) -> String {
    let chat = axum::Router::new().route(
        "/chat",
        axum::routing::post(|parts: Parts, body: Bytes| async move {
            let call: Value = serde_json::from_slice(&body).unwrap();
            let case = call["case"].as_str().unwrap().to_owned();
            let started = Instant::now();

            calls().lock().unwrap().insert(
                case.clone(),
                Call {
                    started,
                    given: None,
                },
            );

            let output = tools()
                .for_request(&parts)
                .call(call["name"].as_str().unwrap(), call["arguments"].clone())
                .await;
            let returned = Instant::now();

            if let Some(call) = calls().lock().unwrap().get_mut(&case) {
                call.given = Some((output, returned));
            }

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
    let api = lab_router()
        .merge(tools().clone().mcp("/mcp").expect("served"))
        .layer(axum::middleware::from_fn(reach));
    let served = server::builder()
        .with(server::timeout(Duration::from_millis(ms)))
        .into_router(api);

    quoll::test::spawn(served).await
}

/// Records when a request that names its case reaches the router: inside `server::timeout`, so no earlier than the
/// start of its deadline.
async fn reach(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if let Some(case) = request
        .headers()
        .get("x-case")
        .and_then(|case| case.to_str().ok())
    {
        reached()
            .lock()
            .unwrap()
            .insert(case.to_owned(), Instant::now());
    }

    next.run(request).await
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

/// The head of a `tools/call` of `length` bytes to `address`, for `case`.
fn mcp_head(address: &str, length: usize, close: bool, case: &str) -> String {
    let close = if close { "Connection: close\r\n" } else { "" };

    format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAccept: application/json, text/event-stream\r\n\
         Content-Type: application/json\r\nContent-Length: {length}\r\nX-Case: {case}\r\n{close}\r\n"
    )
}

/// Posts `body` for `case` over raw TCP, its body `delay` after its head, as a slow upload: its result.
async fn raw_post(url: &str, body: &Value, delay: Duration, case: &str) -> Option<(bool, String)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let address = url.trim_start_matches("http://");
    let body = body.to_string();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();

    stream
        .write_all(mcp_head(address, body.len(), true, case).as_bytes())
        .await
        .unwrap();
    // The scenario: a client whose body comes late.
    tokio::time::sleep(delay).await;
    stream.write_all(body.as_bytes()).await.unwrap();

    let mut answer = Vec::new();
    let mut buffer = [0; 4096];

    loop {
        let read = match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => read,
        };

        answer.extend_from_slice(&buffer[..read]);

        if answer.starts_with(b"HTTP/1.1 503") {
            return Some((true, "{\"status\":503}".to_owned()));
        }

        // An event ends with a blank line: parse only then, as an answer may be large.
        if String::from_utf8_lossy(&buffer[..read]).contains("\n\n")
            && let Some(result) = result_of(&String::from_utf8_lossy(&answer))
        {
            return Some(result);
        }
    }
}

/// The servers every row calls.
struct Servers {
    chat: HashMap<u64, String>,
    mcp: HashMap<u64, String>,
    keeper: String,
}

/// What a call gave: its kind, its text, and when it ended.
struct Given {
    kind: Kind,
    text: String,
    at: Instant,
}

impl Given {
    fn of(is_error: bool, status: Option<u16>, text: String, at: Instant) -> Self {
        Self {
            kind: kind_of(is_error, status, &text),
            text,
            at,
        }
    }

    fn output(output: quoll::tools::Output, at: Instant) -> Self {
        let status = output.status().map(|status| status.as_u16());

        Self::of(output.is_error(), status, output.into_text(), at)
    }
}

/// `call`, the output of `Tools::call`, unless it takes longer than 4.5 s.
async fn timed(call: impl Future<Output = quoll::tools::Output>) -> Option<Given> {
    let output = tokio::time::timeout(Duration::from_millis(4500), call)
        .await
        .ok()?;

    Some(Given::output(output, Instant::now()))
}

/// What an MCP row gave: its result, which carries no status.
fn mcp_given(answer: Option<Option<(bool, String)>>) -> Option<Given> {
    let (is_error, text) = answer.flatten()?;

    Some(Given::of(is_error, None, text, Instant::now()))
}

/// Runs the row of `case`, `tool` called from `entry`: what it gave, and what its route did.
async fn observe(entry: Entry, tool: Tool, case: String, servers: &Servers) -> Observed {
    let name = tool_name(tool);
    let arguments = arguments(tool, &case);
    let message = tools_call(name, arguments.clone());
    let within = |extra: u64, call| tokio::time::timeout(Duration::from_millis(4500 + extra), call);

    match entry {
        Entry::StuckClient => return stuck_client(name, arguments, case, servers).await,
        Entry::Past => {
            reqwest::get(format!("{}/keep", servers.keeper))
                .await
                .unwrap();
        }
        _ => {}
    }

    // The start of the row's measures, before its call or its request is sent: no end of the call comes earlier.
    let start = Instant::now();
    let mut call_started = None;
    let given = match entry {
        Entry::Free => timed(tools().call(name, arguments)).await,
        Entry::Past => {
            let parts = KEPT.get().unwrap().lock().unwrap().clone().expect("kept");

            timed(tools().for_request(&parts).call(name, arguments)).await
        }
        Entry::Handler(ms) => {
            let url = format!("{}/chat", servers.chat[&ms]);
            let call = json!({ "name": name, "arguments": arguments, "case": case });
            let post = reqwest::Client::new()
                .post(url)
                .body(call.to_string())
                .send();
            let status = tokio::time::timeout(Duration::from_millis(4500), post)
                .await
                .ok()
                .and_then(Result::ok)
                .map(|answer| answer.status());
            let answered = Instant::now();
            let call = calls().lock().unwrap().remove(&case);

            call_started = call.as_ref().map(|call| call.started.duration_since(start));

            match (call.and_then(|call| call.given), status) {
                (Some((output, at)), _) => Some(Given::output(output, at)),
                (None, Some(http::StatusCode::SERVICE_UNAVAILABLE)) => Some(Given {
                    kind: Kind::Layer503,
                    text: String::new(),
                    at: answered,
                }),
                (None, _) => None,
            }
        }
        Entry::Mcp(ms) => {
            let call = raw_post(&servers.mcp[&ms], &message, Duration::ZERO, &case);

            mcp_given(within(0, call).await.ok())
        }
        Entry::McpPast => {
            let late = Duration::from_millis(PAST_BODY);
            let call = raw_post(&servers.mcp[&PAST_DEADLINE], &message, late, &case);

            mcp_given(within(PAST_BODY, call).await.ok())
        }
        Entry::SlowUpload => {
            let late = Duration::from_millis(SLOW_BODY);
            let call = raw_post(&servers.mcp[&SLOW_DEADLINE], &message, late, &case);

            mcp_given(within(SLOW_BODY, call).await.ok())
        }
        Entry::StuckClient => unreachable!("observed above"),
    };
    let sent = sent()
        .lock()
        .unwrap()
        .get(&case)
        .map(|sent| sent.duration_since(start));
    let reached = reached()
        .lock()
        .unwrap()
        .get(&case)
        .map(|reached| reached.duration_since(start));
    let seen = witness(&case).seen();

    match given {
        Some(given) => Observed {
            kind: given.kind,
            elapsed: Some(given.at.duration_since(start)),
            sent,
            call_started,
            reached,
            seen,
            text: given.text,
        },
        None => Observed {
            kind: Kind::Hang,
            elapsed: None,
            sent,
            call_started,
            reached,
            seen,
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

    let start = Instant::now();

    stream
        .write_all(mcp_head(&address.to_string(), body.len(), false, &case).as_bytes())
        .await
        .unwrap();
    stream.write_all(body.as_bytes()).await.unwrap();

    // Never read: wait for the route's body to be dropped.
    let at = tokio::time::timeout(Duration::from_millis(4500), drop_seen).await;
    let elapsed = at
        .ok()
        .and_then(Result::ok)
        .map(|at| at.duration_since(start));
    let sent = sent()
        .lock()
        .unwrap()
        .get(&case)
        .map(|sent| sent.duration_since(start));

    drop(stream);

    Observed {
        kind: if elapsed.is_some() {
            Kind::Dropped
        } else {
            Kind::Hang
        },
        elapsed,
        sent,
        call_started: None,
        reached: None,
        seen: witness(&case).seen(),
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
                let scenarios = match entry {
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

                for scenario in scenarios {
                    if never_ends(entry, scenario) {
                        continue;
                    }

                    index += 1;

                    let case = format!("c{index}");
                    let label = format!(
                        "{entry:?} {tool:?} head={:?} status={:?} type={:?} body={:?}",
                        scenario.head, scenario.status, scenario.kind, scenario.flow
                    );

                    cases()
                        .lock()
                        .unwrap()
                        .insert(case.clone(), case_of(entry, scenario));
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

/// What a row observed, with what it needs to be checked.
struct Done {
    label: String,
    entry: Entry,
    scenario: Scenario,
    observed: Observed,
}

/// Runs `row` on a thread and a runtime of its own: what it observed, or why it did not end.
fn run(row: Row, servers: Arc<Servers>) -> Result<Done, String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let label = row.label.clone();

    std::thread::spawn(move || {
        let local = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let observed = local.block_on(observe(row.entry, row.tool, row.case, &servers));

        let _ = sender.send(Done {
            label: row.label,
            entry: row.entry,
            scenario: row.scenario,
            observed,
        });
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

        for ms in [150, PAST_DEADLINE, 1000, SLOW_DEADLINE] {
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

            let done = match result {
                Ok(done) => done,
                Err(error) => {
                    failed.push(error);
                    continue;
                }
            };
            let observed = &done.observed;

            if let Err(error) = check(done.entry, done.scenario, observed) {
                let text: String = observed.text.chars().take(80).collect();
                let ms = |duration: Option<Duration>| duration.map(|duration| duration.as_millis());

                failed.push(format!(
                    "{}\n  {error}\n  observed {:?} at {:?} ms, sent at {:?} ms, call at {:?} ms, {:?} {text:?}",
                    done.label,
                    observed.kind,
                    ms(observed.elapsed),
                    ms(observed.sent),
                    ms(observed.call_started),
                    observed.seen,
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
