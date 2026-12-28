//! The two servers the page calls: `a`, which serves the page and the contract, and `b`, of another origin, which
//! lets `a`'s pages call it through CORS. Both write down every request they get, which the page reads at
//! `/raw/seen`; the page posts its outcomes to `a`, which hands them to the test.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, LOCATION, SET_COOKIE};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response as AxumResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use contract::{
    Api, ApiServices, KeyedServer, MeServer, Note, Outcome, PlainServer, Seen, Session,
    SessionsServer, Token, UsersServer,
};
use futures_util::{StreamExt, stream};
use quoll::{
    Authenticate, Basic, BasicCredential, Bearer, ByteStream, Error, Events, JsonLines, Response,
    Result, server,
};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};

/// The state both servers share.
#[derive(Clone)]
pub struct App(Arc<Inner>);

struct Inner {
    /// Every request, in order.
    seen: Mutex<Vec<Seen>>,
    /// The number of calls of each counted route, by its key.
    calls: Mutex<HashMap<String, u32>>,
    /// The marks that the handlers and the page set, which the page awaits.
    marks: watch::Sender<BTreeSet<String>>,
    /// Where the page's outcomes go, once.
    outcomes: Mutex<Option<oneshot::Sender<Vec<Outcome>>>>,
    /// The origin of `b`, where `a` redirects.
    b: String,
}

/// The servers, running: their addresses, and the outcomes of the page once it posts them.
pub struct Servers {
    pub a: SocketAddr,
    pub b: SocketAddr,
    pub outcomes: oneshot::Receiver<Vec<Outcome>>,
}

/// Binds both servers on port 0 and serves them, `a` with the page of `page`, until the runtime ends.
///
/// # Panics
///
/// When a port cannot be bound, or `a`'s origin is not one CORS takes: the test cannot run.
pub async fn start(page: &Path) -> Servers {
    let a = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port for a");
    let b = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port for b");
    let (a_address, b_address) = (
        a.local_addr().expect("a's address"),
        b.local_addr().expect("b's address"),
    );
    let (sender, outcomes) = oneshot::channel();
    let app = App(Arc::new(Inner {
        seen: Mutex::default(),
        calls: Mutex::default(),
        marks: watch::Sender::new(BTreeSet::new()),
        outcomes: Mutex::new(Some(sender)),
        b: format!("http://{b_address}"),
    }));

    let a_router = server::builder()
        .with(server::request_id())
        .page(page)
        .into_router(recorded(&app, "a", a_routes(&app)));
    let b_router = server::builder()
        .with(server::cors([format!("http://{a_address}")]).expect("a's origin"))
        .into_router(recorded(&app, "b", b_routes(&app)));

    tokio::spawn(async move { axum::serve(a, a_router).await });
    tokio::spawn(async move { axum::serve(b, b_router).await });

    Servers {
        a: a_address,
        b: b_address,
        outcomes,
    }
}

impl App {
    fn seen(&self) -> MutexGuard<'_, Vec<Seen>> {
        self.0.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets `mark`, and wakes whoever awaits it.
    fn set(&self, mark: String) {
        self.0.marks.send_modify(|marks| {
            marks.insert(mark);
        });
    }

    /// Waits until `mark` is set.
    async fn until(&self, mark: &str) {
        let mut marks = self.0.marks.subscribe();
        let _ = marks.wait_for(|marks| marks.contains(mark)).await;
    }

    /// The number of this call of `route`, from 1.
    fn count(&self, route: String) -> u32 {
        let mut calls = self.0.calls.lock().unwrap_or_else(PoisonError::into_inner);
        let count = calls.entry(route).or_default();

        *count += 1;
        *count
    }
}

/// `router` with every request written down, as `server` got it.
fn recorded(app: &App, server: &'static str, router: Router) -> Router {
    let app = app.clone();

    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let app = app.clone();

        async move {
            app.seen().push(seen(server, &request));
            next.run(request).await
        }
    }))
}

/// What `server` got in `request`.
fn seen(server: &str, request: &Request) -> Seen {
    let mut headers: BTreeMap<String, String> = BTreeMap::new();

    for (name, value) in request.headers() {
        let value = String::from_utf8_lossy(value.as_bytes()).into_owned();

        headers
            .entry(name.as_str().to_owned())
            .and_modify(|values| {
                values.push_str(", ");
                values.push_str(&value);
            })
            .or_insert(value);
    }

    Seen {
        server: server.to_owned(),
        method: request.method().to_string(),
        uri: request
            .uri()
            .path_and_query()
            .map_or_else(String::new, ToString::to_string),
        headers,
    }
}

/// The routes of `a`: the contract's, then the routes of `Raw`, written by hand.
fn a_routes(app: &App) -> Router {
    let api = Api::router(ApiServices {
        plain: app.clone(),
        me: app.clone(),
        keyed: app.clone(),
        sessions: app.clone(),
        users: app.clone(),
    });
    let raw = Router::new()
        .route("/raw/slow", get(slow))
        .route("/raw/trickle", get(trickle))
        .route("/raw/dead", get(dead))
        .route("/raw/seen", get(all_seen))
        .route("/raw/away/bytes", get(away_bytes))
        .route("/raw/cut/{key}", get(cut))
        .route("/raw/near/bytes", get(|| async { redirect("/api/bytes") }))
        .route("/raw/results", post(results))
        .route("/raw/away", get(away))
        .route("/raw/near", get(|| async { redirect("/raw/echo") }))
        .route("/raw/echo", get(|request| echo("a", request)));

    api.merge(raw.with_state(app.clone()))
}

/// The routes of `b`, of another origin.
fn b_routes(app: &App) -> Router {
    Router::new()
        .route("/seen", get(|request| echo("b", request)))
        .route("/bytes", get(|| async { (StatusCode::OK, "abcdef") }))
        .with_state(app.clone())
}

type State = axum::extract::State<App>;

async fn slow() -> impl IntoResponse {
    tokio::time::sleep(Duration::from_secs(30)).await;
    text("late")
}

/// A head at once, then a byte every 100 ms for a minute.
async fn trickle() -> AxumResponse {
    let bytes = stream::unfold(0, |sent| async move {
        if sent == 600 {
            return None;
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
        Some((Ok::<_, Infallible>("a"), sent + 1))
    });

    (
        [(CONTENT_TYPE, "text/plain; charset=utf-8")],
        Body::from_stream(bytes),
    )
        .into_response()
}

/// The event of the number of this call for `key`. After the first, the connection is cut once the page sets the mark
/// `cut-<key>`, which it does when it has read the event: the body fails, and the server drops the connection.
async fn cut(state: State, axum::extract::Path(key): axum::extract::Path<String>) -> AxumResponse {
    let app = state.0;
    let call = app.count(format!("cut/{key}"));
    let event = stream::once(async move { Ok(format!("data: {call}\n\n")) });
    let end = stream::once(async move {
        if call > 1 {
            std::future::pending::<()>().await;
        }

        app.until(&format!("cut-{key}")).await;
        Err(std::io::Error::other("the connection is cut"))
    });

    (
        [(CONTENT_TYPE, "text/event-stream")],
        Body::from_stream(event.chain(end)),
    )
        .into_response()
}

fn text(body: &'static str) -> AxumResponse {
    ([(CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

/// A port where nothing listens: one bound then dropped.
async fn dead() -> Json<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");

    Json(listener.local_addr().expect("an address").port())
}

async fn all_seen(state: State) -> Json<Vec<Seen>> {
    Json(state.0.seen().clone())
}

fn redirect(to: &str) -> AxumResponse {
    (StatusCode::TEMPORARY_REDIRECT, [(LOCATION, to.to_owned())]).into_response()
}

async fn away(state: State) -> AxumResponse {
    redirect(&format!("{}/seen", state.0.0.b))
}

async fn away_bytes(state: State) -> AxumResponse {
    redirect(&format!("{}/bytes", state.0.0.b))
}

/// A handler that answers the request `server` got.
async fn echo(server: &'static str, request: Request) -> Json<Seen> {
    Json(seen(server, &request))
}

async fn results(state: State, Json(outcomes): Json<Vec<Outcome>>) -> StatusCode {
    let sender = state
        .0
        .0
        .outcomes
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();

    if let Some(sender) = sender {
        let _ = sender.send(outcomes);
    }

    StatusCode::NO_CONTENT
}

/// Sets the mark `dropped-<key>` once dropped, as when the client drops its call.
struct Held(App, String);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.set(format!("dropped-{}", self.1));
    }
}

impl PlainServer for App {
    async fn note(&self, id: i64) -> Result<Response<Note>> {
        if id == 404 {
            return Err(Error::not_found("no note 404"));
        }

        Ok(Response::new(Note {
            id,
            title: format!("note {id}"),
        }))
    }

    async fn flaky(&self, key: String) -> Result<Response<Note>> {
        if self.count(format!("flaky/{key}")) == 1 {
            return Err(Error::new(StatusCode::SERVICE_UNAVAILABLE, "try again"));
        }

        Ok(Response::new(Note { id: 7, title: key }))
    }

    async fn held(&self, key: String) -> Result<Response<Note>> {
        self.set(format!("held-{key}"));

        let _held = Held(self.clone(), key);

        std::future::pending().await
    }

    async fn marked(&self, mark: String) -> Result<Response<bool>> {
        let set = tokio::time::timeout(Duration::from_secs(5), self.until(&mark)).await;

        Ok(Response::new(set.is_ok()))
    }

    async fn mark(&self, mark: String) -> Result<Response<()>> {
        self.set(mark);
        Ok(Response::new(()))
    }

    async fn events(&self, key: String) -> Result<Response<Events<u32>>> {
        let call = self.count(format!("events/{key}"));

        Ok(Response::new(Events::new(stream::iter([call]))))
    }

    async fn lines(&self) -> Result<Response<JsonLines<u32>>> {
        Ok(Response::new(JsonLines::new(stream::iter([1, 2, 3]))))
    }

    async fn bytes(&self) -> Result<Response<ByteStream>> {
        let chunks = stream::iter([b"abc".to_vec(), b"def".to_vec()]);

        Ok(Response::new(ByteStream::new(chunks).with_length(6)))
    }

    async fn login(&self) -> Result<Response<()>> {
        Ok(Response::new(()).header(SET_COOKIE, "session=s-1; Path=/; HttpOnly; SameSite=Strict"))
    }
}

impl MeServer for App {
    async fn me(&self, token: &String) -> Result<Response<String>> {
        Ok(Response::new(token.clone()))
    }
}

impl KeyedServer for App {
    async fn keyed(&self, key: &String) -> Result<Response<String>> {
        Ok(Response::new(key.clone()))
    }
}

impl SessionsServer for App {
    async fn whoami(&self, session: &String) -> Result<Response<String>> {
        Ok(Response::new(session.clone()))
    }
}

/// `secret` when it is `wanted`, a 401 otherwise.
fn only(secret: String, wanted: &str) -> Result<String> {
    if secret == wanted {
        Ok(secret)
    } else {
        Err(Error::unauthorized(format!("not `{wanted}`")))
    }
}

impl Authenticate<Bearer> for App {
    type Caller = String;

    async fn authenticate(&self, token: String) -> Result<String> {
        only(token, "fresh")
    }
}

impl Authenticate<Token> for App {
    type Caller = String;

    async fn authenticate(&self, key: String) -> Result<String> {
        only(key, "q-1")
    }
}

impl Authenticate<Basic> for App {
    type Caller = String;

    async fn authenticate(&self, credential: BasicCredential) -> Result<String> {
        if credential.user == "ana" && credential.password == "hunter2" {
            Ok(credential.user)
        } else {
            Err(Error::unauthorized("not `ana:hunter2`"))
        }
    }
}

impl UsersServer for App {
    async fn user(&self, user: &String) -> Result<Response<String>> {
        Ok(Response::new(user.clone()))
    }
}

impl Authenticate<Session> for App {
    type Caller = String;

    async fn authenticate(&self, session: String) -> Result<String> {
        only(session, "s-1")
    }
}
