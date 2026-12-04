//! A tool call: the route's HTTP request, made from the call's arguments and the caller's credentials, sent to the
//! router in the same process, and its answer read, whole or for the window of a stream.

use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::response::Response;
use futures_util::StreamExt;
use http::header::{CONTENT_TYPE, COOKIE, HOST, ORIGIN};
use http::{Extensions, HeaderMap, HeaderName, HeaderValue, Request, StatusCode};
use percent_encoding::utf8_percent_encode;
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tower_service::Service;

use super::Limits;
use super::catalog::{Body as BodyKind, Catalog, Place, Scheme, Stream, Tool};
use super::output::Output;
use crate::__private::framing::{EventStream, Framing, JsonLineStream, Piece, TooLong};
use crate::__private::join::write::each_text;
use crate::__private::percent::SEGMENT;
use crate::__private::server::Logged;
use crate::server::RequestId;
use crate::server::timeout::{Timeout, past_deadline};

/// The headers passed on to every route, whatever its schemes: those the cookie scheme's origin check reads.
const ORIGIN_HEADERS: [HeaderName; 3] = [HOST, ORIGIN, HeaderName::from_static("sec-fetch-site")];

/// What a call passes on of its caller's request to the route's.
#[derive(Debug)]
pub(super) struct Caller {
    /// The headers of the document's schemes, and those the origin check reads.
    headers: HeaderMap,
    /// The pairs of the caller's query that the document's query schemes read, as they are written.
    credentials: Vec<String>,
    /// The extensions of the caller's request, its `RequestId` and its `Timeout` among them.
    extensions: Extensions,
}

impl Caller {
    /// What a call passes on: the headers of `headers` that `catalog`'s schemes and the origin check read, the pairs
    /// of the caller's query that its query schemes read, `credentials`, as written, and `extensions`.
    pub(super) fn new(
        catalog: &Catalog,
        headers: &HeaderMap,
        credentials: Vec<String>,
        extensions: Extensions,
    ) -> Self {
        let mut passed = HeaderMap::new();

        for name in passed_headers(catalog) {
            for value in headers.get_all(&name) {
                passed.append(name.clone(), value.clone());
            }
        }

        Self {
            headers: passed,
            credentials,
            extensions,
        }
    }

    /// What `catalog`'s schemes read of `headers`, a caller's: a call of [`Tools::call`](super::Tools::call).
    pub(super) fn of_headers(catalog: &Catalog, headers: &HeaderMap) -> Self {
        Self::new(catalog, headers, Vec::new(), Extensions::new())
    }
}

/// The names of the headers `catalog`'s schemes read, and those of the origin check.
fn passed_headers(catalog: &Catalog) -> Vec<HeaderName> {
    let mut names: Vec<HeaderName> = ORIGIN_HEADERS.to_vec();

    for scheme in catalog.schemes.values() {
        let name = match scheme {
            Scheme::Http(_) | Scheme::OpenId(_) => http::header::AUTHORIZATION,
            Scheme::Header(name) => name.clone(),
            Scheme::Cookie(_) => COOKIE,
            Scheme::Query(_) => continue,
        };

        if !names.contains(&name) {
            names.push(name);
        }
    }

    names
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

/// Calls `tool` on `router` with `arguments`, for `caller`.
pub(super) async fn run(
    router: Router,
    tool: &Tool,
    arguments: Map<String, Value>,
    caller: Caller,
    limits: Limits,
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
    // The deadline of the caller's request bounds the route as `server::timeout` bounds it over HTTP: an MCP call
    // answers its head at once, so that the layer never bounds what the route does.
    let deadline = request
        .extensions()
        .get::<Timeout>()
        .map(|&Timeout(duration)| duration);

    let (Some(stream), Some((most, wait))) = (tool.stream, window) else {
        return match bounded(deadline, async { read(send(router, request).await).await }).await {
            Ok(output) => output,
            Err(deadline) => read(past_deadline(deadline)).await,
        };
    };

    // The window starts with the call, so that the call lasts `max_seconds` at most once the head is read; the head is
    // bounded by the deadline alone, so that the route's 401 or 403 is the answer, whatever the window.
    let until = Instant::now() + wait;
    let response = bounded(deadline, send(router, request))
        .await
        .unwrap_or_else(past_deadline);

    let status = response.status();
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
        return window_text(&[], true);
    }

    if !status.is_success() || !streams {
        return read(response).await;
    }

    match stream {
        Stream::Events => {
            read_window(
                response.into_body(),
                EventStream::default(),
                most,
                until,
                progress,
            )
            .await
        }
        Stream::JsonLines => {
            read_window(
                response.into_body(),
                JsonLineStream::default(),
                most,
                until,
                progress,
            )
            .await
        }
    }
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

/// The request of `tool` that `arguments` make, with `caller`'s credentials and extensions; a mistake of the model's
/// as an error, which says what to write instead.
fn request(
    tool: &Tool,
    arguments: &Map<String, Value>,
    caller: Caller,
) -> Result<Request<Body>, String> {
    let Caller {
        mut headers,
        credentials,
        extensions,
    } = caller;
    let mut query: Vec<(String, String)> = Vec::new();
    let mut path_values: Vec<(&str, String)> = Vec::new();

    for (name, value) in &tool.fixed {
        headers.insert(name.clone(), value.clone());
    }

    for argument in &tool.arguments {
        let key = &argument.key;
        let wire = argument.wire.clone();
        let Some(value) = arguments.get(key).filter(|value| !value.is_null()) else {
            if argument.place == Place::Path {
                return Err(format!(
                    "the argument `{key}` is missing: it is a parameter of the route's path"
                ));
            }

            continue;
        };

        match argument.place {
            Place::Path => path_values.push((argument.wire.as_str(), text(value))),
            Place::Query => match value {
                Value::Array(items) => {
                    query.extend(items.iter().map(|item| (wire.clone(), text(item))))
                }
                _ => query.push((wire, text(value))),
            },
            Place::Joined(join) => {
                let items = match value {
                    Value::Array(items) => items.as_slice(),
                    one => std::slice::from_ref(one),
                };
                let mut joined = String::new();
                let written = each_text(join, items, |first, text| {
                    if !first {
                        joined.push(join.separator());
                    }

                    joined.push_str(text);
                })
                .map_err(|refused| refused.message(join, &format!("the argument `{key}`")))?;

                if written {
                    query.push((wire, joined));
                }
            }
            Place::Fields => match value {
                Value::Object(fields) => {
                    for (field, value) in fields {
                        match value {
                            Value::Null => {}
                            Value::Array(items) => {
                                query.extend(items.iter().map(|item| (field.clone(), text(item))));
                            }
                            _ => query.push((field.clone(), text(value))),
                        }
                    }
                }
                _ => query.push((wire, text(value))),
            },
            Place::Header => {
                let not_a_header = || format!("the argument `{key}` is not a header's value");
                let name: HeaderName = wire.parse().map_err(|_| not_a_header())?;
                let value: HeaderValue = text(value).parse().map_err(|_| not_a_header())?;

                // An argument of the route wins over the caller's header of its name.
                headers.insert(name, value);
            }
        }
    }

    // A JSON body of `null` is the route's to take, as an `Option<T>` does; a text or a form has no `null`.
    let body = match (tool.body, arguments.get("body")) {
        (None, _) => None,
        (Some(BodyKind::Text | BodyKind::Form), Some(Value::Null)) | (Some(_), None) => {
            return Err("the argument `body` is missing: it is the route's body".to_owned());
        }
        (Some(kind), Some(body)) => Some(written_body(kind, body)?),
    };
    let uri = uri(&tool.path, &path_values, &query, &credentials);
    let mut request = Request::new(match &body {
        Some((_, text)) => Body::from(text.clone()),
        None => Body::empty(),
    });

    if let Some((content_type, _)) = body {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    }

    *request.method_mut() = tool.method.clone();
    *request.uri_mut() = uri
        .parse()
        .map_err(|_| "the arguments do not make a URL of the route".to_owned())?;
    *request.headers_mut() = headers;
    *request.extensions_mut() = extensions;

    Ok(request)
}

/// The content type and the text of the body `body`, as `kind` writes it.
fn written_body(kind: BodyKind, body: &Value) -> Result<(&'static str, String), String> {
    match kind {
        BodyKind::Json => Ok(("application/json", body.to_string())),
        BodyKind::Text => Ok(("text/plain; charset=utf-8", text(body))),
        BodyKind::Form => serde_html_form::to_string(body)
            .map(|form| ("application/x-www-form-urlencoded", form))
            .map_err(|error| format!("the argument `body` is not a form's fields: {error}")),
    }
}

/// The path `template` with its parameters replaced by `values`, each encoded, then `query`, encoded, and `written`,
/// pairs of a query as they are written.
fn uri(
    template: &str,
    values: &[(&str, String)],
    query: &[(String, String)],
    written: &[String],
) -> String {
    let mut uri = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        let name = &rest[open + 1..open + close];
        let value = values
            .iter()
            .find(|(wire, _)| *wire == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or_default();

        uri.push_str(&rest[..open]);
        uri.extend(utf8_percent_encode(value, SEGMENT));
        rest = &rest[open + close + 1..];
    }

    uri.push_str(rest);

    let encoded = query.iter().map(|(key, value)| {
        format!(
            "{}={}",
            utf8_percent_encode(key, SEGMENT),
            utf8_percent_encode(value, SEGMENT)
        )
    });
    let pairs: Vec<String> = encoded.chain(written.iter().cloned()).collect();

    if !pairs.is_empty() {
        uri.push('?');
        uri.push_str(&pairs.join("&"));
    }

    uri
}

/// `value` as the text of a parameter: a string as it is, any other value as its JSON.
fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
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

/// What `answer` gives, or the `deadline` it passed when there is one and `answer` comes later.
async fn bounded<T>(
    deadline: Option<Duration>,
    answer: impl Future<Output = T>,
) -> Result<T, Duration> {
    let Some(deadline) = deadline else {
        return Ok(answer.await);
    };

    tokio::time::timeout(deadline, answer)
        .await
        .map_err(|_| deadline)
}

/// The output of `response`, its body read whole. A server error the crate has not logged is logged here, as
/// `server::trace` would log it over HTTP: the MCP request it comes in answers 200.
async fn read(response: Response) -> Output {
    let status = response.status();

    if status.is_server_error() && response.extensions().get::<Logged>().is_none() {
        tracing::error!(
            status = status.as_u16(),
            "a tool's route answered a server error"
        );
    }
    let bytes = match axum::body::to_bytes(response.into_body(), usize::MAX).await {
        Ok(bytes) => bytes,
        Err(error) => return Output::failed_after(status, format!("the answer was cut: {error}")),
    };

    match bytes.is_empty() {
        true => Output::answered(status, status_text(status)),
        false => Output::answered(status, String::from_utf8_lossy(&bytes).into_owned()),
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

/// The items of a stream's `body`, split by `framing`: `most` at most, those that come before `until`.
async fn read_window(
    body: Body,
    mut framing: impl Framing,
    most: usize,
    until: Instant,
    progress: &mut impl Progress,
) -> Output {
    let mut chunks = body.into_data_stream();
    let mut items: Vec<Value> = Vec::new();
    let mut ended = false;

    loop {
        while let Some(piece) = framing.next_item(|piece, json| (piece, item(json))) {
            match piece {
                Ok((Piece::Item, item)) => {
                    items.push(item);
                    progress.item(items.len(), most).await;

                    if items.len() >= most {
                        return window_text(&items, ended);
                    }
                }
                Ok((Piece::Problem, problem)) => {
                    let status = problem["status"]
                        .as_u64()
                        .and_then(|status| u16::try_from(status).ok())
                        .and_then(|status| StatusCode::from_u16(status).ok())
                        .filter(|status| status.is_client_error() || status.is_server_error())
                        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                    let text = json!({ "items": items, "ended": true, "problem": problem });

                    return Output::failed_after(status, text.to_string());
                }
                Err(TooLong) => {
                    return failed(&items, "an item of the stream holds more than 1 MiB");
                }
            }
        }

        if ended {
            return window_text(&items, true);
        }

        match tokio::time::timeout_at(until, chunks.next()).await {
            Err(_) => return window_text(&items, false),
            Ok(Some(Ok(chunk))) => framing.push(&chunk),
            Ok(Some(Err(_))) => return failed(&items, "the stream was cut"),
            Ok(None) => {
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

/// The output of a window of `items`, which `ended` says whether the stream reached its end.
fn window_text(items: &[Value], ended: bool) -> Output {
    Output::answered(
        StatusCode::OK,
        json!({ "items": items, "ended": ended }).to_string(),
    )
}

/// The output of a stream that failed after its 200 for `error`, with the items read before.
fn failed(items: &[Value], error: &str) -> Output {
    let text = json!({ "items": items, "ended": true, "error": error });

    Output::failed_after(StatusCode::OK, text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_and_a_query_are_encoded() {
        let uri = uri(
            "/api/notes/{id}/tags/{tag}",
            &[("id", "3".into()), ("tag", "a b/c".into())],
            &[("q".into(), "x+y&z".into()), ("q".into(), "é".into())],
            &["token=a%20b".into()],
        );

        assert_eq!(
            uri,
            "/api/notes/3/tags/a%20b%2Fc?q=x%2By%26z&q=%C3%A9&token=a%20b"
        );
    }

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

    #[tokio::test]
    async fn a_window_its_streams_last_line_fills_says_the_stream_ended() {
        // The body's last line has no line break: it is read once the body ends, and fills the window.
        let body = Body::from("{\"id\":1}\n{\"id\":2}");
        let until = Instant::now() + Duration::from_secs(5);

        let output = read_window(body, JsonLineStream::default(), 2, until, &mut NoProgress).await;
        let window: Value = serde_json::from_str(output.text()).expect("a window's JSON");

        assert_eq!(
            window,
            json!({ "items": [{ "id": 1 }, { "id": 2 }], "ended": true })
        );
    }

    #[test]
    fn an_answer_with_no_body_is_its_status() {
        assert_eq!(status_text(StatusCode::NO_CONTENT), "204 No Content");
        assert_eq!(status_text(StatusCode::from_u16(299).unwrap()), "299");
    }
}
