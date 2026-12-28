//! The page: the checks of quoll's client in a browser, run one after another against the server that serves it, and
//! their outcomes posted back to it. A check never panics: it gives its error, and the page goes on.

#![cfg(all(target_arch = "wasm32", any(target_os = "unknown", target_os = "none")))]

use std::error::Error as _;
use std::fmt::Debug;
use std::future::IntoFuture;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use contract::{
    Api, ApiClient, Hand, Hops, Key, Keyed, Me, Outcome, Plain, Raw, RawClient, Seen, Session,
    Sessions, Token, Users,
};
use futures_util::future::{Either, select};
use futures_util::{Stream, StreamExt};
use http::{Extensions, StatusCode};
use quoll::client::{self, Followed, Reconnect, TokenSource};
use quoll::{Call, ErrorKind};
use reqwest::{Request, Response};
use reqwest_middleware::{Middleware, Next};
use wasm_bindgen::prelude::wasm_bindgen;

/// What a check gives: what the browser did, when it says something, or why the check failed.
type Checked = Result<Option<String>, String>;

/// What every check is given: the page's origin, and the clients of the two contracts on it.
struct Cx {
    origin: String,
    api: ApiClient,
    raw: RawClient,
}

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    wasm_bindgen_futures::spawn_local(run());
}

/// Runs each check, in order, and posts their outcomes.
macro_rules! checks {
    ($cx:expr, $($check:ident),* $(,)?) => {{
        let mut outcomes = Vec::new();

        $(
            let (error, fact) = match $check($cx).await {
                Ok(fact) => (None, fact),
                Err(error) => (Some(error), None),
            };

            outcomes.push(Outcome { name: stringify!($check).to_owned(), error, fact });
        )*

        outcomes
    }};
}

async fn run() {
    let Some(origin) = web_sys::window().and_then(|window| window.location().origin().ok()) else {
        log("the page has no origin");
        return;
    };
    let (Ok(api), Ok(raw)) = (Api::client(&origin), Raw::client(&origin)) else {
        log("the clients of the page cannot be built");
        return;
    };
    let cx = &Cx { origin, api, raw };

    let outcomes = checks!(
        cx,
        json_call,
        typed_404,
        response_head,
        request_id,
        retry,
        timeout_of_a_call_on_a_slow_head,
        timeout_of_a_call_on_a_trickling_body,
        timeout_middleware_on_a_slow_head,
        timeout_middleware_on_a_trickling_body,
        longest_timeout_on_a_plain_route,
        longest_timeout_on_a_stream,
        follow_reconnects,
        follow_with_the_longest_wait,
        follow_through_a_cut,
        traced,
        json_lines,
        byte_stream_of_the_page,
        byte_stream_of_another_origin,
        byte_stream_after_a_redirect,
        bearer_from,
        dropped_call,
        unreachable_server,
        query_key,
        query_key_of_a_failed_call,
        userinfo_of_a_failed_call,
        userinfo_as_basic,
        redirect_to_another_origin,
        redirect_to_the_same_origin,
        cookie_written_by_the_page,
        cookie_set_by_the_server,
        user_agent,
    );

    if let Err(error) = cx.raw.hand().results(outcomes).await {
        log(&format!("the outcomes cannot be posted: {error:?}"));
    }
}

/// Writes `message` in the console, which the test shows when the page posts nothing.
fn log(message: &str) {
    console_log(message);
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = log)]
    fn console_log(message: &str);
}

/// `Err` of `what`, unless `holds`.
fn expect(holds: bool, what: impl FnOnce() -> String) -> Result<(), String> {
    if holds { Ok(()) } else { Err(what()) }
}

/// The debug form of an error, as a check gives it.
fn shown(error: impl Debug) -> String {
    format!("{error:?}")
}

/// Every request the servers got.
async fn seen(cx: &Cx) -> Result<Vec<Seen>, String> {
    cx.raw.hand().seen().await.map_err(shown)
}

/// A middleware of the page's that writes down the status and the URL of each answer it sees.
#[derive(Clone, Default)]
struct Spy(Arc<Mutex<Vec<(u16, String)>>>);

impl Spy {
    fn answers(&self) -> Vec<(u16, String)> {
        self.0
            .lock()
            .map(|answers| answers.clone())
            .unwrap_or_default()
    }
}

#[async_trait::async_trait(?Send)]
impl Middleware for Spy {
    async fn handle(
        &self,
        request: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        let answer = next.run(request, extensions).await;

        if let (Ok(answer), Ok(mut answers)) = (&answer, self.0.lock()) {
            answers.push((answer.status().as_u16(), answer.url().to_string()));
        }

        answer
    }
}

async fn json_call(cx: &Cx) -> Checked {
    let note = cx.api.plain().note(1).await.map_err(shown)?;

    expect(note.id == 1, || format!("{note:?}"))?;
    Ok(None)
}

async fn typed_404(cx: &Cx) -> Checked {
    let Err(error) = cx.api.plain().note(404).await else {
        return Err("the note 404 was found".to_owned());
    };
    let detail = error.detail().and_then(|problem| problem.detail());

    expect(error.status() == Some(StatusCode::NOT_FOUND), || {
        shown(&error)
    })?;
    expect(detail == Some("no note 404"), || shown(&error))?;
    Ok(None)
}

async fn response_head(cx: &Cx) -> Checked {
    let response = cx.api.plain().note(1).response().await.map_err(shown)?;
    let id = response.headers().get("x-request-id").cloned();

    expect(response.status() == StatusCode::OK, || shown(&response))?;
    expect(id.is_some(), || "no X-Request-Id in the answer".to_owned())?;
    expect(
        response.body().as_ref().is_ok_and(|note| note.id == 1),
        || shown(&response),
    )?;
    Ok(Some(format!(
        "the version read is {:?}",
        response.version()
    )))
}

async fn request_id(cx: &Cx) -> Checked {
    let api = client::builder()
        .with(client::request_id())
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let mut ids = Vec::new();

    for _ in 0..2 {
        let response = api.plain().note(2).response().await.map_err(shown)?;
        let id = response
            .headers()
            .get("x-request-id")
            .and_then(|id| id.to_str().ok())
            .map(str::to_owned)
            .ok_or("no X-Request-Id in the answer")?;

        ids.push(id);
    }

    let sent: Vec<String> = seen(cx)
        .await?
        .into_iter()
        .filter(|seen| seen.uri == "/api/notes/2")
        .filter_map(|seen| seen.headers.get("x-request-id").cloned())
        .collect();
    let v4 = |id: &str| id.len() == 36 && &id[14..15] == "4";

    expect(ids[0] != ids[1], || {
        format!("one id for two calls: {ids:?}")
    })?;
    expect(ids.iter().all(|id| v4(id)), || {
        format!("not UUID v4: {ids:?}")
    })?;
    expect(sent == ids, || {
        format!("the server got {sent:?}, and answered {ids:?}")
    })?;
    Ok(None)
}

async fn retry(cx: &Cx) -> Checked {
    let api = client::builder()
        .with(client::retry(3))
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let note = api.plain().flaky("retry").await.map_err(shown)?;
    let calls = seen(cx)
        .await?
        .iter()
        .filter(|seen| seen.uri == "/api/flaky/retry")
        .count();

    expect(note.id == 7, || format!("{note:?}"))?;
    expect(calls == 2, || format!("{calls} calls, not 2"))?;
    Ok(None)
}

/// `Err` unless `error` is a `Timeout`.
fn timed_out<E: Debug>(called: Result<impl Debug, quoll::Error<E>>) -> Checked {
    match called {
        Ok(value) => Err(format!("no deadline: {value:?}")),
        Err(error) if error.kind() == ErrorKind::Timeout => Ok(None),
        Err(error) => Err(format!("not a timeout: {error:?}")),
    }
}

async fn timeout_of_a_call_on_a_slow_head(cx: &Cx) -> Checked {
    timed_out(
        cx.raw
            .hand()
            .slow()
            .timeout(Duration::from_millis(500))
            .await,
    )
}

async fn timeout_of_a_call_on_a_trickling_body(cx: &Cx) -> Checked {
    timed_out(
        cx.raw
            .hand()
            .trickle()
            .timeout(Duration::from_millis(800))
            .await,
    )
}

/// The client of `Raw` with `client::timeout(duration)`.
fn bounded(cx: &Cx, duration: Duration) -> Result<RawClient, String> {
    client::builder()
        .with(client::timeout(duration))
        .build::<Raw>(&cx.origin)
        .map_err(shown)
}

async fn timeout_middleware_on_a_slow_head(cx: &Cx) -> Checked {
    timed_out(bounded(cx, Duration::from_millis(500))?.hand().slow().await)
}

async fn timeout_middleware_on_a_trickling_body(cx: &Cx) -> Checked {
    timed_out(
        bounded(cx, Duration::from_millis(800))?
            .hand()
            .trickle()
            .await,
    )
}

async fn longest_timeout_on_a_plain_route(cx: &Cx) -> Checked {
    let note = cx
        .api
        .plain()
        .note(3)
        .timeout(Duration::MAX)
        .await
        .map_err(shown)?;

    expect(note.id == 3, || format!("{note:?}"))?;

    let api = client::builder()
        .with(client::timeout(Duration::MAX))
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let note = api.plain().note(3).await.map_err(shown)?;

    expect(note.id == 3, || format!("{note:?}"))?;
    Ok(None)
}

async fn longest_timeout_on_a_stream(cx: &Cx) -> Checked {
    let mut events = cx
        .api
        .plain()
        .events("longest-call")
        .timeout(Duration::MAX)
        .await
        .map_err(shown)?;
    let first = events.next().await.map(|event| event.map_err(shown));

    expect(first == Some(Ok(1)), || format!("{first:?}"))?;

    let api = client::builder()
        .with(client::timeout(Duration::MAX))
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let mut events = api
        .plain()
        .events("longest-middleware")
        .await
        .map_err(shown)?;
    let first = events.next().await.map(|event| event.map_err(shown));

    expect(first == Some(Ok(1)), || format!("{first:?}"))?;
    Ok(None)
}

/// The states of `followed` up to its second item, as text: `connected`, `1`, `reconnecting`, ...
async fn states<E: Debug>(followed: impl Stream<Item = Followed<u32, E>>) -> Vec<String> {
    let mut followed = pin!(followed);
    let mut states = Vec::new();
    let mut items = 0;

    while items < 2 {
        let Some(state) = followed.next().await else {
            states.push("the end".to_owned());
            break;
        };
        let state = match state {
            Followed::Connected => "connected".to_owned(),
            Followed::Item(item) => {
                items += 1;
                item.to_string()
            }
            Followed::Reconnecting { error: None, .. } => "reconnecting".to_owned(),
            other => format!("{other:?}"),
        };

        states.push(state);
    }

    states
}

/// Follows the events of `key` with `reconnect`, and checks that the second call came once the first stream ended.
async fn followed(cx: &Cx, key: &str, reconnect: Reconnect) -> Checked {
    let api = cx.api.clone();
    let route = format!("/api/events/{key}");
    let states = states(reconnect.follow(async move || api.plain().events(key).await)).await;
    let wanted = ["connected", "1", "reconnecting", "connected", "2"];

    expect(states == wanted, || format!("{states:?}"))?;

    let calls: Vec<Seen> = seen(cx)
        .await?
        .into_iter()
        .filter(|seen| seen.uri == route)
        .collect();
    let last_event_id = calls
        .iter()
        .map(|seen| seen.headers.get("last-event-id"))
        .collect::<Vec<_>>();

    Ok(Some(format!(
        "the calls sent `Last-Event-ID` {last_event_id:?}"
    )))
}

async fn follow_reconnects(cx: &Cx) -> Checked {
    followed(
        cx,
        "follow",
        Reconnect::new().first(Duration::from_millis(50)),
    )
    .await
}

async fn follow_with_the_longest_wait(cx: &Cx) -> Checked {
    let reconnect = Reconnect::new()
        .first(Duration::from_millis(50))
        .longest(Duration::MAX)
        .steady(Duration::MAX);

    followed(cx, "longest", reconnect).await
}

async fn follow_through_a_cut(cx: &Cx) -> Checked {
    let raw = cx.raw.clone();
    let reconnect = Reconnect::new().first(Duration::from_millis(50));
    let followed = reconnect.follow(async move || raw.hand().cut("follow").await);
    let mut followed = pin!(followed);
    let mut states = Vec::new();
    let mut cut = None;

    while states.len() < 5 {
        let Some(state) = followed.next().await else {
            states.push("the end".to_owned());
            break;
        };
        let state = match state {
            Followed::Connected => "connected".to_owned(),
            Followed::Item(1) => {
                cx.api.plain().mark("cut-follow").await.map_err(shown)?;
                "1".to_owned()
            }
            Followed::Item(item) => item.to_string(),
            Followed::Reconnecting {
                error: Some(error), ..
            } => {
                cut = Some(format!("{:?}: {error}", error.kind()));
                "reconnecting after an error".to_owned()
            }
            other => format!("{other:?}"),
        };

        states.push(state);
    }

    let wanted = [
        "connected",
        "1",
        "reconnecting after an error",
        "connected",
        "2",
    ];

    expect(states == wanted, || format!("{states:?}"))?;
    Ok(cut.map(|cut| format!("a stream cut is {cut}")))
}

async fn traced(cx: &Cx) -> Checked {
    let api = client::builder()
        .with(client::trace())
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let note = api.plain().note(8).await.map_err(shown)?;

    expect(note.id == 8, || format!("{note:?}"))?;
    Ok(None)
}

async fn json_lines(cx: &Cx) -> Checked {
    let lines = cx.api.plain().lines().await.map_err(shown)?;
    let lines: Vec<_> = lines.map(|line| line.map_err(shown)).collect().await;

    expect(lines == [Ok(1), Ok(2), Ok(3)], || format!("{lines:?}"))?;
    Ok(None)
}

/// The length a stream says, and its bytes.
async fn read(mut stream: quoll::ByteStream) -> Result<(Option<u64>, Vec<u8>), String> {
    let length = stream.length();
    let mut bytes = Vec::new();

    while let Some(chunk) = stream.next().await {
        bytes.extend(chunk.map_err(shown)?);
    }

    Ok((length, bytes))
}

async fn byte_stream_of_the_page(cx: &Cx) -> Checked {
    let (length, bytes) = read(cx.api.plain().bytes().await.map_err(shown)?).await?;

    expect(bytes == b"abcdef", || format!("{bytes:?}"))?;
    expect(length == Some(6), || format!("a length of {length:?}"))?;
    Ok(None)
}

async fn byte_stream_of_another_origin(cx: &Cx) -> Checked {
    let (length, bytes) = read(cx.raw.hand().away_bytes().await.map_err(shown)?).await?;

    expect(bytes == b"abcdef", || format!("{bytes:?}"))?;
    expect(length.is_none(), || format!("a length of {length:?}"))?;
    Ok(None)
}

/// A source whose token has expired, and which gives `fresh` once asked again: whether it was asked.
#[derive(Clone, Default)]
struct Expired(Arc<AtomicBool>);

impl TokenSource for Expired {
    async fn token(&self) -> quoll::Result<String> {
        Ok("stale".to_owned())
    }

    async fn refresh(&self, _refused: &str) -> quoll::Result<String> {
        self.0.store(true, Ordering::SeqCst);
        Ok("fresh".to_owned())
    }
}

async fn byte_stream_after_a_redirect(cx: &Cx) -> Checked {
    let (length, bytes) = read(cx.raw.hand().near_bytes().await.map_err(shown)?).await?;

    expect(bytes == b"abcdef", || format!("{bytes:?}"))?;
    expect(length.is_none(), || format!("a length of {length:?}"))?;
    Ok(None)
}

async fn bearer_from(cx: &Cx) -> Checked {
    let source = Expired::default();
    let api = client::builder()
        .with(client::bearer_from(source.clone()))
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let me = api.me().me().await.map_err(shown)?;

    expect(me == "fresh", || me.clone())?;
    expect(source.0.load(Ordering::SeqCst), || {
        "never refreshed".to_owned()
    })?;
    Ok(None)
}

async fn dropped_call(cx: &Cx) -> Checked {
    let plain = cx.api.plain();

    // The call is dropped at the end of the block, once its handler runs, before the server is asked whether the
    // handler was dropped.
    {
        let call = pin!(plain.held("dropped").into_future());
        let started = pin!(plain.marked("held-dropped").into_future());

        match select(call, started).await {
            Either::Left((answered, _)) => {
                return Err(format!("a held call answered: {answered:?}"));
            }
            Either::Right((Ok(true), _)) => {}
            Either::Right((started, _)) => {
                return Err(format!("the held call never ran: {started:?}"));
            }
        }
    }

    let dropped = plain.marked("dropped-dropped").await.map_err(shown)?;

    expect(dropped, || {
        "the server's handler was not dropped".to_owned()
    })?;
    Ok(None)
}

async fn unreachable_server(cx: &Cx) -> Checked {
    let port = cx.raw.hand().dead().await.map_err(shown)?;
    let api = Api::client(&format!("http://127.0.0.1:{port}")).map_err(shown)?;
    let Err(error) = api.plain().note(1).await else {
        return Err("a server where nothing listens answered".to_owned());
    };

    expect(error.kind() == ErrorKind::Closed, || shown(&error))?;
    Ok(Some(format!("an unreachable server: {error}")))
}

async fn query_key(cx: &Cx) -> Checked {
    let spy = Spy::default();
    let api = client::builder()
        .with(spy.clone())
        .with(client::key::<Token>("q-1"))
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let keyed = api.keyed().keyed().await.map_err(shown)?;
    let answers = spy.answers();

    expect(keyed == "q-1", || keyed.clone())?;

    let [(200, url)] = answers.as_slice() else {
        return Err(format!("the middleware before `key` saw {answers:?}"));
    };

    expect(url.contains("token=q-1"), || {
        format!("the middleware before `key` saw the URL {url}")
    })?;

    Ok(Some(format!(
        "the middleware before `key` sees the answer's URL {url}"
    )))
}

/// Each message of `error`: its `Display`, its `Debug`, and the `Display` and `Debug` of each of its sources.
fn every_message<E: Debug>(error: &quoll::Error<E>) -> Vec<String> {
    let mut messages = vec![error.to_string(), format!("{error:?}")];
    let mut source = error.source();

    while let Some(cause) = source {
        messages.push(cause.to_string());
        messages.push(format!("{cause:?}"));
        source = cause.source();
    }

    messages
}

async fn query_key_of_a_failed_call(cx: &Cx) -> Checked {
    let port = cx.raw.hand().dead().await.map_err(shown)?;
    let api = client::builder()
        .with(client::key::<Token>("q-1"))
        .build::<Api>(&format!("http://127.0.0.1:{port}"))
        .map_err(shown)?;
    let Err(error) = api.keyed().keyed().await else {
        return Err("a server where nothing listens answered".to_owned());
    };
    let messages = every_message(&error);

    expect(
        messages.iter().all(|message| !message.contains("q-1")),
        || format!("the key shows in {messages:?}"),
    )?;
    Ok(None)
}

/// The URL of the page's origin, or of `port`, with the user `ana` and the password `hunter2` in it.
fn with_userinfo(cx: &Cx, port: Option<u16>) -> String {
    let host = match port {
        Some(port) => format!("127.0.0.1:{port}"),
        None => cx.origin.trim_start_matches("http://").to_owned(),
    };

    format!("http://ana:hunter2@{host}")
}

async fn userinfo_of_a_failed_call(cx: &Cx) -> Checked {
    let port = cx.raw.hand().dead().await.map_err(shown)?;
    let api = client::builder()
        .with(client::key::<Token>("q-1"))
        .build::<Api>(&with_userinfo(cx, Some(port)))
        .map_err(shown)?;
    let Err(error) = api.keyed().keyed().await else {
        return Err("a server where nothing listens answered".to_owned());
    };
    let messages = every_message(&error);
    let shown_secret = messages
        .iter()
        .any(|message| message.contains("hunter2") || message.contains("q-1"));

    expect(!shown_secret, || format!("a secret shows in {messages:?}"))?;
    Ok(Some(format!("the error is {:?}: {error}", error.kind())))
}

async fn userinfo_as_basic(cx: &Cx) -> Checked {
    let api = Api::client(&with_userinfo(cx, None)).map_err(shown)?;
    let user = api.users().user().await.map_err(shown)?;

    expect(user == "ana", || user.clone())?;
    Ok(None)
}

/// The client of `Raw` with the credentials of `Hops`, and a spy before and after them.
fn hopping(cx: &Cx) -> Result<(RawClient, Spy, Spy), String> {
    let (first, last) = (Spy::default(), Spy::default());
    let raw = client::builder()
        .with(first.clone())
        .with(client::redirects(5))
        .with(client::bearer("t-1"))
        .with(client::key::<Key>("k-1"))
        .with(last.clone())
        .build::<Raw>(&cx.origin)
        .map_err(shown)?;

    Ok((raw, first, last))
}

/// What `seen` says of the credentials, and of the answers the spies saw.
fn credentials(seen: &Seen, first: &Spy, last: &Spy) -> String {
    format!(
        "{} got X-Api-Key {:?} and Authorization {:?}; the spy before `redirects` saw {:?}, the one after the \
         credentials {:?}",
        seen.server,
        seen.headers.get("x-api-key"),
        seen.headers.get("authorization"),
        first.answers(),
        last.answers(),
    )
}

async fn redirect_to_another_origin(cx: &Cx) -> Checked {
    let (raw, first, last) = hopping(cx)?;
    let seen = raw.hops().away().await.map_err(shown)?;
    let fact = credentials(&seen, &first, &last);

    expect(seen.server == "b", || fact.clone())?;
    expect(
        seen.headers.get("x-api-key").map(String::as_str) == Some("k-1"),
        || fact.clone(),
    )?;
    expect(!seen.headers.contains_key("authorization"), || fact.clone())?;

    // Each spy saw one answer, B's: the browser followed the 307 below them.
    for spy in [&first, &last] {
        let answers = spy.answers();
        let [(200, url)] = answers.as_slice() else {
            return Err(fact);
        };

        expect(
            url.ends_with("/seen") && !url.starts_with(&cx.origin),
            || fact.clone(),
        )?;
    }

    Ok(Some(fact))
}

async fn redirect_to_the_same_origin(cx: &Cx) -> Checked {
    let (raw, first, last) = hopping(cx)?;
    let seen = raw.hops().near().await.map_err(shown)?;
    let fact = credentials(&seen, &first, &last);

    expect(seen.server == "a", || fact.clone())?;
    expect(
        seen.headers.get("x-api-key").map(String::as_str) == Some("k-1"),
        || fact.clone(),
    )?;
    expect(
        seen.headers.get("authorization").map(String::as_str) == Some("Bearer t-1"),
        || fact.clone(),
    )?;
    Ok(Some(fact))
}

async fn cookie_written_by_the_page(cx: &Cx) -> Checked {
    let api = client::builder()
        .with(client::key::<Session>("s-1"))
        .build::<Api>(&cx.origin)
        .map_err(shown)?;
    let Err(error) = api.sessions().whoami().await else {
        return Err("a cookie written by the page was taken".to_owned());
    };
    let sent = seen(cx).await?.iter().any(|seen| seen.uri == "/api/whoami");

    let said = every_message(&error);
    let refused = said
        .iter()
        .find(|message| message.starts_with("a browser sends the cookies the server set"));

    expect(error.kind() == ErrorKind::Middleware, || shown(&error))?;
    expect(!sent, || "the call was sent".to_owned())?;

    let Some(refused) = refused else {
        return Err(format!("no refusal in {said:?}"));
    };

    Ok(Some(format!("refused before it is sent: {refused}")))
}

async fn cookie_set_by_the_server(cx: &Cx) -> Checked {
    cx.api.plain().login().await.map_err(shown)?;

    let whoami = cx.api.sessions().whoami().await.map_err(shown)?;
    let cookie = seen(cx)
        .await?
        .into_iter()
        .rev()
        .find(|seen| seen.uri == "/api/whoami")
        .and_then(|seen| seen.headers.get("cookie").cloned());

    expect(whoami == "s-1", || whoami.clone())?;
    Ok(Some(format!("the call sent the cookie {cookie:?}")))
}

async fn user_agent(cx: &Cx) -> Checked {
    // `on_request` runs after `user_agent`: it sees whether the request leaves with one, which Chromium would drop.
    let written = Arc::new(AtomicBool::new(false));
    let seen_by_the_page = Arc::clone(&written);
    let api = client::builder()
        .with(client::user_agent("quoll-page/1"))
        .with(client::on_request(
            move |request: &mut Request, _: &quoll::Route| {
                if request.headers().contains_key("user-agent") {
                    seen_by_the_page.store(true, Ordering::SeqCst);
                }
            },
        ))
        .build::<Api>(&cx.origin)
        .map_err(shown)?;

    api.plain().note(5).await.map_err(shown)?;
    expect(!written.load(Ordering::SeqCst), || {
        "`user_agent` wrote a User-Agent".to_owned()
    })?;

    let agent = seen(cx)
        .await?
        .into_iter()
        .rev()
        .find(|seen| seen.uri == "/api/notes/5")
        .and_then(|seen| seen.headers.get("user-agent").cloned());

    let Some(agent) = agent else {
        return Err("the browser sent no User-Agent".to_owned());
    };

    expect(!agent.contains("quoll-page"), || {
        format!("the server saw {agent}")
    })?;
    Ok(Some(format!(
        "`client::user_agent(\"quoll-page/1\")` left the browser's User-Agent, {agent}"
    )))
}
