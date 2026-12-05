//! A tool call: the route's HTTP request, made from the call's arguments and the caller's credentials, sent to the
//! router in the same process, and its answer read, whole or for the window of a stream.

use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::task::Poll;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{MatchedPath, NestedPath, OriginalUri};
use axum::response::Response;
use futures_util::StreamExt;
use http::header::{CONTENT_TYPE, HOST};
use http::{Extensions, HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tower_service::Service;

use super::Limits;
use super::catalog::{Body as BodyKind, ORIGIN_HEADERS, Place, Places, Stream, Tool};
use super::json::{Fields, Json};
use super::output::Output;
use crate::__private::auth::{self, query_pairs};
use crate::__private::framing::{EventStream, Framing, JsonLineStream, Piece, TooLong};
use crate::__private::server::Logged;
use crate::__private::text::write::to_text;
use crate::__private::write::{Parts, Writer};
use crate::server::timeout::{Deadline, Timeout, deadline_answer, past_deadline};
use crate::server::{RequestId, trace};

/// The caller of a tool: what its request holds, of which a call passes on what the route reads.
#[derive(Debug)]
pub(super) struct Caller {
    /// The headers of the caller's request.
    headers: HeaderMap,
    /// The query of the caller's request, as it is written: an MCP request's.
    query: String,
    /// The extensions of the caller's request, its `RequestId` and its `Timeout` among them.
    extensions: Extensions,
    /// The host the caller's request is sent to: its `Host`, or the authority of its URI, as HTTP/2 sends it.
    host: Option<HeaderValue>,
}

impl Caller {
    /// The caller whose request's head is `request`: its headers, its query, its host, the authority of its URI when
    /// it has no `Host`, as over HTTP/2, and its extensions, but the paths axum matched for it and the path it is
    /// nested under, which would be joined to the route's, and the span of `server::trace`, in which its own route
    /// names its operation. The one rule of [`Tools::call`](super::Tools::call), of the MCP endpoint and of its gate.
    pub(super) fn of(request: &http::request::Parts) -> Self {
        let mut extensions = request.extensions.clone();
        let host =
            auth::authority(request).and_then(|host| HeaderValue::from_str(host.as_str()).ok());

        // What axum wrote of the request's own path: the route's request has its own, and is not nested. The nest's
        // path parameters stay, as axum does not name their type, but a route reads its own by name.
        extensions.remove::<MatchedPath>();
        extensions.remove::<OriginalUri>();
        extensions.remove::<NestedPath>();
        // The caller's span, where its route names its operation: the tool's route is its own operation.
        trace::remove_span(&mut extensions);

        Self {
            headers: request.headers.clone(),
            query: request.uri.query().unwrap_or_default().to_owned(),
            extensions,
            host,
        }
    }
}

/// The credentials of a caller that a route takes.
#[derive(Debug, Default)]
pub(super) struct Passed {
    /// The headers of the route's schemes, as the caller sent them.
    pub(super) headers: HeaderMap,
    /// The pairs of the caller's query that the route's query schemes read, as they are written.
    pub(super) query: Vec<String>,
}

/// The credentials of `caller` that `tool`'s route takes, for each of its schemes, each once: `Authorization`, a
/// header scheme's header, the whole `Cookie` as written with its `Origin` and `Sec-Fetch-Site`, and every pair of the
/// query whose key a query scheme reads, as written. A route gets no credential of a scheme it does not take.
pub(super) fn passed(tool: &Tool, caller: &Caller) -> Passed {
    let places = Places::of(tool);
    let mut passed = Passed::default();

    // Each key once, but each of its pairs: a key given twice, even with one value, is the scheme's to refuse, as it
    // refuses it over HTTP.
    for key in places.keys {
        passed
            .query
            .extend(query_pairs(&caller.query, key).map(str::to_owned));
    }

    for name in places.headers {
        for value in caller.headers.get_all(&name) {
            passed.headers.append(name.clone(), value.clone());
        }
    }

    passed
}

/// The object `arguments` holds: itself, or the object its JSON text holds, as OpenAI writes a call's arguments.
pub(super) fn object(arguments: Value) -> Option<Map<String, Value>> {
    match arguments {
        Value::Object(object) => Some(object),
        Value::String(text) => match serde_json::from_str(&text) {
            Ok(Value::Object(object)) => Some(object),
            _ => None,
        },
        _ => None,
    }
}

/// What a stream tool reports of the items it reads, as MCP's progress notifications do.
pub(super) trait Progress: Send {
    /// Says `read` items are read, of `most` at most.
    fn item(&mut self, read: usize, most: usize) -> impl Future<Output = ()> + Send;
}

/// No report: a call of [`Tools::call`](super::Tools::call).
pub(super) struct NoProgress;

impl Progress for NoProgress {
    async fn item(&mut self, _read: usize, _most: usize) {}
}

/// Where a call's result goes, which says whether the deadline of the caller's request ends a stream's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    /// In the answer of the caller's request, which its `server::timeout` bounds, as a handler's that calls
    /// [`Tools::call`](super::Tools::call): a window ends by the deadline, with the items read by then.
    Answer,
    /// In a stream that the deadline does not bound, as the MCP endpoint's events: the window alone bounds it, as
    /// `server::timeout` bounds no stream's body.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(dead_code, reason = "only the MCP endpoint sends a result in a stream")
    )]
    Stream,
}

/// Calls `tool` on `router` with `arguments`, for `caller`, its result going where `delivery` says.
pub(super) async fn run(
    router: Router,
    tool: &Tool,
    arguments: Map<String, Value>,
    caller: Caller,
    limits: Limits,
    delivery: Delivery,
    progress: &mut impl Progress,
) -> Output {
    let window = match tool.stream {
        Some(_) => match window(&arguments, limits) {
            Ok(window) => Some(window),
            Err(mistake) => return Output::mistake(mistake),
        },
        None => None,
    };
    let request = match request(tool, &arguments, caller) {
        Ok(request) => request,
        Err(mistake) => return Output::mistake(mistake),
    };
    // The deadline of the caller's request bounds a route that does not stream as `server::timeout` bounds it over
    // HTTP, from the request's start: an MCP call answers its head at once, so that the layer never bounds what the
    // route does. A stream's window bounds its whole call instead.
    let deadline = request.extensions().get::<Timeout>().copied();
    // A stream's window over MCP is bounded by itself alone; every other call by the caller's deadline too.
    let bounding = deadline
        .and_then(|timeout| timeout.deadline)
        .filter(|_| tool.stream.is_none() || delivery == Delivery::Answer);
    let now = Instant::now();

    // A deadline already past is its 503 at once, and the request is not sent: a write would be saved, then answered
    // as failed, and the model's retry would write it twice.
    if let Some(deadline) = bounding
        && deadline.until <= now
    {
        tracing::debug!(
            duration = ?deadline.duration,
            "the deadline of the caller's request has passed: the tool call is not sent"
        );

        return read(deadline_answer(deadline.duration), None).await;
    }

    let (Some(stream), Some((most, wait))) = (tool.stream, window) else {
        return read_answer(send(router, request), deadline).await;
    };

    // The window starts with the call. A call made in a handler ends by its deadline too, with what it read by then,
    // as a window does: the handler's answer would be the deadline's 503.
    let until = now + wait;
    let until = match bounding {
        Some(deadline) => until.min(deadline.until),
        None => until,
    };

    read_window(send(router, request), stream, most, until, progress).await
}

/// The window of a stream tool, which ends at `until`: what `head`, the route's answer, then its body give, `most`
/// items at most, with a progress notification for each.
///
/// The window bounds the whole call: the head, the body and each notification are one future under one deadline,
/// and the items it reads go into a `Vec` outside it, so that the deadline keeps every item read. A head that has not
/// come by `until` gives an empty window, as a window where nothing came, with no status: no route answered. A head
/// of an error status is an error whatever the window does: cut, it gives its status and the body read by then.
async fn read_window(
    head: impl Future<Output = Response>,
    stream: Stream,
    most: usize,
    until: Instant,
    progress: &mut impl Progress,
) -> Output {
    let mut items: Vec<Value> = Vec::new();
    let mut answered = None;
    // The body of an answer that is no stream, kept as the items are: an error's is its text at the window's end.
    let mut body = Vec::new();
    let call = async {
        let response = head.await;
        let status = response.status();

        answered = Some(status);
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let streams = match stream {
            Stream::Events => content_type.starts_with("text/event-stream"),
            Stream::JsonLines => content_type.starts_with("application/jsonl"),
        };

        if crate::no_content(status) {
            return window_text(&[], true, Some(status));
        }

        if !status.is_success() || !streams {
            return read_into(response, Some(until), &mut body).await;
        }

        let chunks = chunks_until(response.into_body(), Some(until));

        match stream {
            Stream::Events => {
                let framing = EventStream::default();

                read_items(chunks, framing, status, most, &mut items, progress).await
            }
            Stream::JsonLines => {
                let framing = JsonLineStream::default();

                read_items(chunks, framing, status, most, &mut items, progress).await
            }
        }
    };

    match tokio::time::timeout_at(until, call).await {
        Ok(output) => output,
        // An error is an error whatever the window does: its status, with the body read by then.
        Err(_) => match answered {
            Some(status) if status.is_client_error() || status.is_server_error() => {
                Output::failed_after(status, cut_text(status, &body))
            }
            _ => window_text(&items, false, answered),
        },
    }
}

/// The chunks of `body` that come before `until`, when it is given; after it, none, and the stream stays pending, so
/// that the deadline around the read ends the call. tokio's `Timeout` polls its future before its clock: a source that
/// is always ready would hold the call past its deadline.
fn chunks_until(
    body: Body,
    until: Option<Instant>,
) -> impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin {
    let mut chunks = body.into_data_stream();

    futures_util::stream::poll_fn(move |cx| {
        match until.is_some_and(|until| Instant::now() >= until) {
            true => Poll::Pending,
            false => chunks.poll_next_unpin(cx),
        }
    })
}

/// The window a stream tool's `arguments` ask for, under `limits`: the most items it reads, and how long it waits.
fn window(arguments: &Map<String, Value>, limits: Limits) -> Result<(usize, Duration), String> {
    let (items, seconds) = limits.defaults();
    let number = |key: &str| match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .filter(|number| *number >= 0.0)
            .map(Some)
            .ok_or_else(|| format!("`{key}` is not a number from 0")),
    };

    // A count past what `usize` holds is cut to the ceiling as any other.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a number from 0, cut to the ceiling"
    )]
    let most = number("max_items")?
        .map_or(items, |count| count as usize)
        .clamp(1, limits.max_items);
    let wait = number("max_seconds")?.map_or(seconds, |seconds| {
        seconds.min(limits.max_wait.as_secs_f64())
    });

    Ok((most, Duration::from_secs_f64(wait)))
}

/// The request of `tool` that `arguments` make, with `caller`'s credentials for the route, its host and its
/// extensions; a mistake of the model's as an error, which says what to write instead.
fn request(
    tool: &Tool,
    arguments: &Map<String, Value>,
    caller: Caller,
) -> Result<Request<Body>, String> {
    let Parts {
        method,
        path,
        query,
        mut headers,
        body,
    } = written(tool, arguments).map_err(|error| mistake(&error))?;
    let Passed {
        headers: credentials,
        query: keys,
    } = passed(tool, &caller);
    let Caller {
        headers: outer,
        extensions,
        host,
        ..
    } = caller;

    // The route's credentials are the caller's alone, whatever the arguments wrote: a struct written whole, a
    // flattened map or a header argument cannot carry one. So every place a scheme reads is emptied first.
    let places = Places::of(tool);

    for name in &places.headers {
        headers.remove(name);
    }

    headers.extend(credentials);

    let query = query
        .iter()
        .flat_map(|query| query.split('&'))
        .filter(|pair| !pair.is_empty() && !places.read(pair))
        .map(str::to_owned);

    // On a route of no cookie scheme, a header argument of their name wins over the caller's.
    for name in ORIGIN_HEADERS {
        if let Some(value) = outer.get(&name)
            && !headers.contains_key(&name)
        {
            headers.insert(name, value.clone());
        }
    }

    if let Some(host) = host {
        headers.insert(HOST, host);
    }

    let pairs: Vec<String> = query.chain(keys).collect();
    let uri = match pairs.is_empty() {
        true => path,
        false => format!("{path}?{}", pairs.join("&")),
    };
    let body = match body {
        Some(body) => {
            headers.insert(CONTENT_TYPE, body.content_type);
            Body::from(body.bytes)
        }
        None => Body::empty(),
    };
    let mut request = Request::new(body);

    *request.method_mut() = method;
    *request.uri_mut() = uri
        .parse()
        .map_err(|_| "the arguments do not make a URL of the route".to_owned())?;
    *request.headers_mut() = headers;
    *request.extensions_mut() = extensions;

    Ok(request)
}

/// The request of `tool`'s route that `arguments` make, written by the client's own writer, in the order the client
/// writes it: the path, the query, the headers, the body, the fixed headers and `Accept`.
///
/// # Errors
///
/// What the client refuses to write, as a segment of a path that is `..` or a header with a line break.
fn written(tool: &Tool, arguments: &Map<String, Value>) -> crate::Result<Parts> {
    let info = tool.route.info;
    let argument = |place: Place, wire: &str| {
        tool.arguments
            .iter()
            .find(|argument| argument.place == place && argument.wire == wire)
    };
    let all = |matches: fn(Place) -> bool| {
        tool.arguments
            .iter()
            .filter(move |argument| matches(argument.place))
            .map(|argument| (argument.wire.as_str(), Json(arguments.get(&argument.key))))
            .collect::<Vec<_>>()
    };
    let mut writer = Writer::new(info.id, tool.method.clone());

    writer.path(tool.api.prefix);

    // `/notes/{id}/tags` is the text `/notes`, the segment `id`, then the text `/tags`.
    let mut rest = info.path;

    while let Some(open) = rest.find("/{") {
        let Some(close) = rest[open..].find('}').map(|close| open + close) else {
            break;
        };
        let name = &rest[open + 2..close];

        writer.path(&rest[..open]);

        match argument(Place::Path, name) {
            Some(argument) => writer
                .segment(name, &Json(arguments.get(&argument.key)))
                .map_err(|error| of_argument(&argument.key, &error))?,
            None => writer.segment(name, &Json(None))?,
        }

        rest = &rest[close + 1..];
    }

    writer.path(rest);

    let query = all(|place| place == Place::Query);

    if !query.is_empty() {
        writer.query(&Fields(query))?;
    }

    for joined in &tool.arguments {
        let Place::Joined(join) = joined.place else {
            continue;
        };
        let values: Vec<Json<'_>> = match arguments.get(&joined.key) {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items.iter().map(|item| Json(Some(item))).collect(),
            Some(one) => vec![Json(Some(one))],
        };

        writer
            .join(&joined.wire, join, &values)
            .map_err(|error| of_argument(&joined.key, &error))?;
    }

    let fields = all(|place| place == Place::Field);

    if !fields.is_empty() {
        writer.query(&Fields(fields))?;
    }

    if let Some(whole) = tool
        .arguments
        .iter()
        .find(|argument| argument.place == Place::Struct)
    {
        writer.query(&Json(arguments.get(&whole.key)))?;
    }

    for header in tool
        .arguments
        .iter()
        .filter(|argument| argument.place == Place::Header)
    {
        let wire = &header.wire;
        let name = HeaderName::from_bytes(wire.as_bytes()).map_err(|_| {
            crate::Error::misuse(format!("the header `{wire}` has no name HTTP takes"), None)
        })?;

        writer
            .header(name, &Json(arguments.get(&header.key)))
            .map_err(|error| of_argument(&header.key, &error))?;
    }

    match (tool.body, arguments.get("body")) {
        (Some(BodyKind::Json), body) => writer.json(&Json(body), info.fields)?,
        (Some(BodyKind::Form), body) => writer.form(&Json(body), info.fields)?,
        // A number or a boolean is the text it is written as, as in a path or a header: the route takes it.
        (Some(BodyKind::Text), body) => match to_text(&Json(body)) {
            Some(Some(text)) => writer.text(text),
            Some(None) | None => {
                return Err(crate::Error::misuse(
                    "the argument `body` is the route's text: write it as a string",
                    None,
                ));
            }
        },
        (None, _) => {}
    }

    writer.fixed(tool.api.headers, &info.fixed);

    if let Some(media_type) = info.accept {
        writer.accept(media_type);
    }

    Ok(writer.into_parts())
}

/// The error of a value of the argument `key` that the writer refuses, `error`: it names the argument the model wrote,
/// whose key is not always the parameter's name, as `filter_name_` is `filter[name]`'s.
fn of_argument(key: &str, error: &crate::Error) -> crate::Error {
    crate::Error::misuse(format!("the argument `{key}`: {}", mistake(error)), None)
}

/// The text of `error`, what the writer refused, which tells the model what to write instead.
fn mistake(error: &crate::Error) -> String {
    match std::error::Error::source(error) {
        Some(source) => format!("{error}: {source}"),
        None => error.to_string(),
    }
}

/// Sends `request` to `router`, which always answers.
async fn send(mut router: Router, request: Request<Body>) -> Response {
    let ready: Result<(), Infallible> =
        poll_fn(|cx| Service::<Request<Body>>::poll_ready(&mut router, cx)).await;
    let Ok(()) = ready;
    // The handler reads the id of the caller's request, which it would read outside the MCP endpoint's task.
    let id = request.extensions().get::<RequestId>().cloned();
    let Ok(response) = RequestId::scope(id, router.call(request)).await;

    response
}

/// The output of a call that is no stream: `head`, the route's answer, and its body, by the `deadline` of the caller's
/// request when it has one, past which the call answers the deadline's 503. The body is read through a source that
/// stops at the deadline, so that a body always ready cannot hold the call.
async fn read_answer(head: impl Future<Output = Response>, deadline: Option<Timeout>) -> Output {
    let Some(Deadline { until, duration }) = deadline.and_then(|timeout| timeout.deadline) else {
        return read(head.await, None).await;
    };

    match tokio::time::timeout_at(until, async { read(head.await, Some(until)).await }).await {
        Ok(output) => output,
        Err(_) => read(past_deadline(duration), None).await,
    }
}

/// The output of `response`, its body read whole, the chunks that come before `until` when it is given: the deadline
/// around the read ends it after. A server error the crate has not logged is logged here, as `server::trace` would
/// log it over HTTP: the MCP request it comes in answers 200.
async fn read(response: Response, until: Option<Instant>) -> Output {
    read_into(response, until, &mut Vec::new()).await
}

/// The output of `response` as [`read`] gives it, its body read into `bytes`, which keeps what was read when a deadline
/// ends the read.
async fn read_into(response: Response, until: Option<Instant>, bytes: &mut Vec<u8>) -> Output {
    let status = response.status();

    if status.is_server_error() && response.extensions().get::<Logged>().is_none() {
        tracing::error!(
            status = status.as_u16(),
            "a tool's route answered a server error"
        );
    }

    let mut chunks = chunks_until(response.into_body(), until);

    while let Some(chunk) = chunks.next().await {
        match chunk {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(error) => {
                return Output::failed_after(status, format!("the answer was cut: {error}"));
            }
        }
    }

    match bytes.is_empty() {
        true => Output::answered(status, status_text(status)),
        false => Output::answered(status, String::from_utf8_lossy(bytes).into_owned()),
    }
}

/// The text of an answer of `status` whose body a window cut: the `bytes` read, or its status and why when none came.
fn cut_text(status: StatusCode, bytes: &[u8]) -> String {
    match bytes.is_empty() {
        true => format!(
            "{}: the answer's body did not end within the window",
            status_text(status)
        ),
        false => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The text of an answer with no body: its status, `204 No Content`.
fn status_text(status: StatusCode) -> String {
    format!(
        "{} {}",
        status.as_str(),
        status.canonical_reason().unwrap_or_default()
    )
    .trim_end()
    .to_owned()
}

/// The items of `chunks`, split by `framing`, `most` at most, into `items`, with a progress notification for each. It
/// knows no clock: [`read_window`] bounds it.
async fn read_items(
    mut chunks: impl futures_util::Stream<Item = Result<Bytes, axum::Error>> + Unpin,
    mut framing: impl Framing,
    status: StatusCode,
    most: usize,
    items: &mut Vec<Value>,
    progress: &mut impl Progress,
) -> Output {
    let mut ended = false;

    loop {
        while let Some(piece) = framing.next_item(|piece, json| (piece, item(json))) {
            match piece {
                Ok((Piece::Problem, problem)) if problem.is_object() => {
                    let status = problem["status"]
                        .as_u64()
                        .and_then(|status| u16::try_from(status).ok())
                        .and_then(|status| StatusCode::from_u16(status).ok())
                        .filter(|status| status.is_client_error() || status.is_server_error())
                        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                    let text = json!({ "items": items, "ended": true, "problem": problem });

                    return Output::failed_after(status, text.to_string());
                }
                // An `event: problem` whose data is no JSON object is an item that does not read, as the client
                // reads it, after which the stream goes on.
                Ok((Piece::Item | Piece::Problem, item)) => {
                    items.push(item);
                    progress.item(items.len(), most).await;

                    if items.len() >= most {
                        return window_text(items, ended, Some(status));
                    }
                }
                Err(TooLong) => {
                    return failed(items, status, "an item of the stream holds more than 1 MiB");
                }
            }
        }

        if ended {
            return window_text(items, true, Some(status));
        }

        match chunks.next().await {
            Some(Ok(chunk)) => framing.push(&chunk),
            Some(Err(_)) => return failed(items, status, "the stream was cut"),
            None => {
                framing.finish();
                ended = true;
            }
        }
    }
}

/// The JSON of an item, or its text when it is not JSON.
fn item(json: &[u8]) -> Value {
    serde_json::from_slice(json)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(json).into_owned()))
}

/// The output of a window of `items`, which `ended` says whether the stream reached its end, of the route's `status`,
/// none when its head had not come.
fn window_text(items: &[Value], ended: bool, status: Option<StatusCode>) -> Output {
    Output::window(
        status,
        json!({ "items": items, "ended": ended }).to_string(),
    )
}

/// The output of a stream of `status` that failed after its head for `error`, with the items read before.
fn failed(items: &[Value], status: StatusCode, error: &str) -> Output {
    let text = json!({ "items": items, "ended": true, "error": error });

    Output::failed_after(status, text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_arguments_are_an_object_or_its_text() {
        assert_eq!(
            object(json!({ "id": 3 })),
            json!({ "id": 3 }).as_object().cloned()
        );
        assert_eq!(
            object(json!(r#"{"id": 3}"#)),
            json!({ "id": 3 }).as_object().cloned()
        );
        assert_eq!(object(json!("[1]")), None);
        assert_eq!(object(json!([1])), None);
        assert_eq!(object(json!(null)), None);
    }

    #[test]
    fn a_window_is_cut_to_its_ceiling() {
        let limits = Limits {
            max_items: 10,
            max_wait: Duration::from_secs(3),
        };
        let window = |arguments: Value| super::window(arguments.as_object().unwrap(), limits);

        assert_eq!(window(json!({})), Ok((10, Duration::from_secs(3))));
        assert_eq!(
            window(json!({ "max_items": 0, "max_seconds": 1.5 })),
            Ok((1, Duration::from_millis(1500)))
        );
        assert_eq!(
            window(json!({ "max_items": 1e30, "max_seconds": 1e30 })),
            Ok((10, Duration::from_secs(3)))
        );
        assert_eq!(
            window(json!({ "max_items": "many" })),
            Err("`max_items` is not a number from 0".to_owned())
        );
        assert_eq!(
            window(json!({ "max_seconds": -1 })),
            Err("`max_seconds` is not a number from 0".to_owned())
        );
    }

    /// The head of a stream of `kind` whose body is `body`, answered at once.
    async fn answered(kind: Stream, body: Body) -> Response {
        let content_type = match kind {
            Stream::Events => "text/event-stream",
            Stream::JsonLines => "application/jsonl",
        };

        Response::builder()
            .header(CONTENT_TYPE, content_type)
            .body(body)
            .expect("a response")
    }

    /// A body whose chunks are each `chunk`, always ready, forever.
    fn always(chunk: &'static [u8]) -> Body {
        Body::from_stream(futures_util::stream::repeat(Ok::<_, Infallible>(
            Bytes::from_static(chunk),
        )))
    }

    /// The JSON of `output`, a window.
    fn json_of(output: &Output) -> Value {
        serde_json::from_str(output.text()).expect("a window's JSON")
    }

    /// The window of `head`, `most` items at most, until `wait` from now, with `progress`, which must end within 5 s.
    async fn window_of(
        head: impl Future<Output = Response>,
        kind: Stream,
        most: usize,
        wait: Duration,
        progress: &mut impl Progress,
    ) -> Output {
        let until = Instant::now() + wait;
        let window = read_window(head, kind, most, until, progress);

        tokio::time::timeout(Duration::from_secs(5), window)
            .await
            .expect("the window ends on time")
    }

    /// A client of MCP that never takes the notifications it is sent.
    struct Stuck;

    impl Progress for Stuck {
        async fn item(&mut self, _read: usize, _most: usize) {
            std::future::pending::<()>().await;
        }
    }

    #[tokio::test]
    async fn a_client_that_takes_no_notification_holds_no_window_past_its_end() {
        let body = Body::from("{\"id\":1}\n{\"id\":2}\n");
        let head = answered(Stream::JsonLines, body);
        let output = window_of(
            head,
            Stream::JsonLines,
            5,
            Duration::from_millis(50),
            &mut Stuck,
        )
        .await;

        // The item read in time is kept.
        assert_eq!(
            json_of(&output),
            json!({ "items": [{ "id": 1 }], "ended": false })
        );
    }

    #[test]
    fn an_answer_that_is_no_stream_is_read_within_the_window() {
        // A 500, and a 200 of another type, whose body is always ready: read whole, it would never yield.
        let (sent, received) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a runtime");

            runtime.block_on(async {
                let error = async {
                    Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .body(always(b"x"))
                        .expect("a response")
                };
                let other = async {
                    Response::builder()
                        .header(CONTENT_TYPE, "text/plain")
                        .body(always(b"x"))
                        .expect("a response")
                };
                let wait = Duration::from_millis(100);
                let error = window_of(error, Stream::Events, 5, wait, &mut NoProgress).await;
                let other = window_of(other, Stream::Events, 5, wait, &mut NoProgress).await;

                let _ = sent.send((error, json_of(&other)));
            });
        });

        let (error, other) = received
            .recv_timeout(Duration::from_secs(5))
            .expect("the windows end on time");

        // The 500 is an error, with the body read by the window's end.
        assert!(error.is_error());
        assert_eq!(error.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(error.text().starts_with("xx"), "{}", error.text());
        assert_eq!(other, json!({ "items": [], "ended": false }));
    }

    #[tokio::test]
    async fn an_error_whose_body_never_ends_is_an_error_at_the_windows_end() {
        let wait = Duration::from_millis(50);
        // A problem's first chunk, then nothing more.
        let begun = async {
            let chunks = futures_util::stream::iter([Ok::<_, Infallible>(Bytes::from_static(
                b"{\"status\":500",
            ))])
            .chain(futures_util::stream::pending());

            Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .body(Body::from_stream(chunks))
                .expect("a response")
        };
        let begun = window_of(begun, Stream::Events, 5, wait, &mut NoProgress).await;

        assert!(begun.is_error());
        assert_eq!(begun.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        assert_eq!(begun.text(), "{\"status\":500");

        // No chunk at all.
        let silent = async {
            let chunks = futures_util::stream::pending::<Result<Bytes, Infallible>>();

            Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::from_stream(chunks))
                .expect("a response")
        };
        let silent = window_of(silent, Stream::Events, 5, wait, &mut NoProgress).await;

        assert!(silent.is_error());
        assert_eq!(silent.status(), Some(StatusCode::BAD_GATEWAY));
        assert_eq!(
            silent.text(),
            "502 Bad Gateway: the answer's body did not end within the window"
        );
    }

    #[test]
    fn an_answer_always_ready_is_read_within_the_deadline() {
        // A call that is no stream, under a deadline of 100 ms, whose body is always ready.
        let (sent, received) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a runtime");

            runtime.block_on(async {
                let duration = Duration::from_millis(100);
                let deadline = Timeout {
                    duration,
                    deadline: Some(Deadline {
                        until: Instant::now() + duration,
                        duration,
                    }),
                };
                let head = async { Response::new(always(b"x")) };
                let output = read_answer(head, Some(deadline)).await;

                let _ = sent.send(output.status());
            });
        });

        let status = received
            .recv_timeout(Duration::from_secs(5))
            .expect("the call ends at its deadline");

        assert_eq!(status, Some(StatusCode::SERVICE_UNAVAILABLE));
    }

    #[tokio::test]
    async fn a_head_that_comes_after_the_window_gives_an_empty_window() {
        let late = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            answered(Stream::Events, Body::from("data: 1\n\n")).await
        };
        let never = std::future::pending::<Response>();
        let started = Instant::now();

        let late = window_of(
            late,
            Stream::Events,
            5,
            Duration::from_millis(50),
            &mut NoProgress,
        )
        .await;
        let never = window_of(
            never,
            Stream::Events,
            5,
            Duration::from_millis(50),
            &mut NoProgress,
        )
        .await;

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );

        for output in [late, never] {
            // No route answered in the window: no status.
            assert_eq!(output.status(), None);
            assert_eq!(json_of(&output), json!({ "items": [], "ended": false }));
        }
    }

    #[test]
    fn a_chunk_source_always_ready_holds_no_window_past_its_end() {
        // A source that is always ready never yields: the windows run on a runtime of their own, on a thread of its
        // own, so that one that holds its thread fails here rather than hang.
        let (sent, received) = std::sync::mpsc::channel();

        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a runtime");
            let wait = Duration::from_millis(100);

            runtime.block_on(async {
                // Blank lines, which hold no item, and items always ready, 10 000 at most, so that the memory of the
                // test does not depend on the runner: the window or `max_items` ends it, never the stream.
                let blank = answered(Stream::JsonLines, always(b"\n"));
                let blank = window_of(blank, Stream::JsonLines, 5, wait, &mut NoProgress).await;
                let items = answered(Stream::JsonLines, always(b"{\"id\":1}\n"));
                let items =
                    window_of(items, Stream::JsonLines, 10_000, wait, &mut NoProgress).await;

                // A window already over reads none of the items ready at once.
                let ready = answered(Stream::JsonLines, always(b"{\"id\":1}\n"));
                let ready =
                    window_of(ready, Stream::JsonLines, 5, Duration::ZERO, &mut NoProgress).await;

                let _ = sent.send((json_of(&blank), json_of(&items), json_of(&ready)));
            });
        });

        let (blank, items, ready) = received
            .recv_timeout(Duration::from_secs(5))
            .expect("the windows end on time");

        assert_eq!(blank, json!({ "items": [], "ended": false }));
        assert_eq!(items["ended"], false);
        assert_eq!(ready, json!({ "items": [], "ended": false }));
    }

    #[tokio::test]
    async fn a_chunk_of_more_items_than_the_window_takes_gives_its_first() {
        let chunk: String = (1..=50).map(|id| format!("{{\"id\":{id}}}\n")).collect();
        let head = answered(Stream::JsonLines, Body::from(chunk));
        let output = window_of(
            head,
            Stream::JsonLines,
            20,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;
        let window = json_of(&output);

        assert_eq!(window["items"].as_array().map(Vec::len), Some(20));
        assert_eq!(window["items"][19], json!({ "id": 20 }));
        assert_eq!(window["ended"], false);
    }

    #[tokio::test]
    async fn an_error_mid_stream_ends_the_window_with_the_items_read() {
        let chunks = futures_util::stream::iter([
            Ok(Bytes::from_static(b"{\"id\":1}\n")),
            Err(std::io::Error::other("the store went away")),
        ]);
        let head = answered(Stream::JsonLines, Body::from_stream(chunks));
        let output = window_of(
            head,
            Stream::JsonLines,
            5,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert!(output.is_error());
        assert_eq!(
            json_of(&output),
            json!({ "items": [{ "id": 1 }], "ended": true, "error": "the stream was cut" })
        );
    }

    #[tokio::test]
    async fn a_window_its_streams_last_line_fills_says_the_stream_ended() {
        // The body's last line has no line break: it is read once the body ends, and fills the window.
        let head = answered(Stream::JsonLines, Body::from("{\"id\":1}\n{\"id\":2}"));
        let output = window_of(
            head,
            Stream::JsonLines,
            2,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert_eq!(
            json_of(&output),
            json!({ "items": [{ "id": 1 }, { "id": 2 }], "ended": true })
        );
    }

    #[tokio::test]
    async fn a_problem_event_that_is_no_problem_is_an_item_and_the_stream_goes_on() {
        let body = Body::from("data: 1\n\nevent: problem\ndata: \"just text\"\n\ndata: 2\n\n");
        let head = answered(Stream::Events, body);
        let output = window_of(
            head,
            Stream::Events,
            5,
            Duration::from_secs(5),
            &mut NoProgress,
        )
        .await;

        assert!(!output.is_error(), "{}", output.text());
        assert_eq!(
            json_of(&output),
            json!({ "items": [1, "just text", 2], "ended": true })
        );
    }

    #[test]
    fn an_answer_with_no_body_is_its_status() {
        assert_eq!(status_text(StatusCode::NO_CONTENT), "204 No Content");
        assert_eq!(status_text(StatusCode::from_u16(299).unwrap()), "299");
    }
}
