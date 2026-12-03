//! `#[cache(...)]` on a `GET` route, served on a port and called by the real client, on paused time: the readers of
//! one key share one run of the handler, the key holds the credential and the arguments, of one scheme or another or
//! of none, a success alone is kept, and a write of the group forgets the group's answers, a write cut after its
//! change included.

#![cfg(all(feature = "server", feature = "client"))]

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quoll::server::{self, RequestId};
use quoll::{
    Authenticate, Basic, BasicCredential, Bearer, Created, Error, Response, Result, Scoped,
};
use reqwest::StatusCode;
use reqwest::header::{SET_COOKIE, WWW_AUTHENTICATE};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{advance, sleep};

mod support {
    pub(crate) mod log;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
struct Note {
    id: i64,
    owner: String,
    /// The run of the handler that answered it.
    run: u32,
    /// The number of writes made when the run started.
    version: u32,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct NewNote {
    title: String,
}

quoll::api! {
    /// Notes whose reads are kept.
    api Api = "/api";

    #[auth(Bearer)]
    group Notes {
        #[cache(fresh = 10s, stale = 1min)]
        GET "/notes/{id}" => get(id: i64) -> Note;
        #[cache(fresh = 10s)]
        GET "/session" => session() -> String;
        /// Answers a 503 that sets a cookie.
        #[cache(fresh = 10s)]
        GET "/flaky" => flaky() -> String;
        /// Takes 4 s.
        #[cache(fresh = 10s)]
        GET "/report" => report() -> u32;
        POST "/notes" => create(note: NewNote) -> Created<Note>;
        /// Makes its change, then takes longer than the server's timeout.
        PUT "/notes/{id}" => rename(id: i64, title: String);
    }

    /// Answers kept by a credential of one scheme or another, or by none.
    #[auth(Bearer | Basic)]
    group Desk {
        #[cache(fresh = 10s)]
        GET "/desk" => desk() -> String;
        #[auth(Bearer | Basic, scopes("admin"))]
        #[cache(fresh = 10s)]
        GET "/desk/admin" => admin() -> String;
        #[auth(Bearer | Basic, optional)]
        #[cache(fresh = 10s)]
        GET "/desk/hello" => hello() -> String;
    }

    group Open {
        #[cache(fresh = 10s)]
        GET "/count" => count() -> u32;
        #[cache(fresh = 10s)]
        GET "/slow" => slow() -> String;
    }
}

const SECOND: Duration = Duration::from_secs(1);

/// The service of the groups `Notes` and `Open`: each run of a handler is counted as it starts and as it ends, with
/// the request id it ran with, and each write that succeeds.
#[derive(Clone)]
struct App {
    runs: Arc<watch::Sender<u32>>,
    ended: Arc<watch::Sender<u32>>,
    /// The runs of `get` that left: returned, panicked or cut.
    left: Arc<watch::Sender<u32>>,
    ids: Arc<Mutex<Vec<Option<String>>>>,
    version: Arc<AtomicU32>,
    /// Whether the note 9 is gone, which no write of the group says.
    gone: Arc<AtomicBool>,
    /// Whether the store of the note 9 is down.
    down: Arc<AtomicBool>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            runs: Arc::new(watch::Sender::new(0)),
            ended: Arc::new(watch::Sender::new(0)),
            left: Arc::new(watch::Sender::new(0)),
            ids: Arc::default(),
            version: Arc::default(),
            gone: Arc::default(),
            down: Arc::default(),
        }
    }
}

impl App {
    /// A run of a handler, which takes a second. Its end is told as the handler goes on to its answer, which the
    /// cache keeps in that same poll of the key's worker: the test told of it runs after.
    async fn run(&self) -> u32 {
        self.runs.send_modify(|runs| *runs += 1);

        let run = *self.runs.borrow();
        let id = RequestId::current().map(|id| id.to_string());

        tracing::info!(run, "the handler runs");
        self.ids.lock().unwrap().push(id);
        sleep(SECOND).await;
        self.ended.send_modify(|ended| *ended += 1);
        run
    }
}

/// Counts a run of `get` that leaves, as it is dropped: in the poll of the key's worker that keeps or logs what the run
/// answered, before the test told of it runs.
struct Leaves(Arc<watch::Sender<u32>>);

impl Drop for Leaves {
    fn drop(&mut self) {
        self.0.send_modify(|left| *left += 1);
    }
}

impl Authenticate<Bearer> for App {
    type Caller = String;

    async fn authenticate(&self, token: String) -> Result<String> {
        match token.as_str() {
            "ana" | "bob" => Ok(token),
            _ => Err(Error::unauthorized("unknown token")),
        }
    }
}

impl NotesServer for App {
    async fn get(&self, owner: &String, id: i64) -> Result<Response<Note>> {
        let _leaves = Leaves(Arc::clone(&self.left));
        let version = self.version.load(Ordering::SeqCst);
        let run = self.run().await;

        if id == 404 || (id == 9 && self.gone.load(Ordering::SeqCst)) {
            return Err(Error::not_found("no such note"));
        }

        let down = self.down.load(Ordering::SeqCst);

        if id == 9 && down {
            return Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "the store is down",
            ));
        }

        if id == 7 && down {
            return Err(Error::internal(std::io::Error::other("the disk is gone")));
        }

        if id == 8 && down {
            sleep(60 * SECOND).await;
        }

        assert!(!(id == 6 && down), "the handler of note 6 panicked");

        Ok(Response::new(Note {
            id,
            owner: owner.clone(),
            run,
            version,
        }))
    }

    async fn session(&self, owner: &String) -> Result<Response<String>> {
        let run = self.run().await;

        Ok(Response::new(owner.clone()).header("set-cookie", format!("session={run}")))
    }

    async fn flaky(&self, _owner: &String) -> Result<Response<String>> {
        let run = self.run().await;
        let down = Error::new(StatusCode::SERVICE_UNAVAILABLE, "the store is down");

        Err(down.with_header("set-cookie", format!("session={run}")))
    }

    async fn report(&self, _owner: &String) -> Result<Response<u32>> {
        let run = self.run().await;

        sleep(3 * SECOND).await;
        Ok(Response::new(run))
    }

    async fn create(&self, owner: &String, note: NewNote) -> Result<Response<Note>> {
        if note.title.is_empty() {
            return Err(Error::bad_request("a note has a title"));
        }

        if note.title == "crash" {
            return Err(Error::internal(std::io::Error::other(
                "the store failed after the change",
            )));
        }

        let version = self.version.fetch_add(1, Ordering::SeqCst) + 1;

        Ok(Response::new(Note {
            id: 1,
            owner: owner.clone(),
            run: 0,
            version,
        }))
    }

    async fn rename(&self, _owner: &String, _id: i64, _title: String) -> Result<Response<()>> {
        self.version.fetch_add(1, Ordering::SeqCst);
        sleep(10 * SECOND).await;

        Ok(Response::new(()))
    }
}

impl OpenServer for App {
    async fn count(&self) -> Result<Response<u32>> {
        Ok(Response::new(self.run().await))
    }

    async fn slow(&self) -> Result<Response<String>> {
        self.run().await;
        sleep(10 * SECOND).await;

        Ok(Response::new("late".into()))
    }
}

/// Who a request of the group `Desk` comes from.
struct User {
    name: String,
    admin: bool,
}

impl Scoped for User {
    fn has_scope(&self, scope: &str) -> bool {
        scope == "admin" && self.admin
    }
}

/// The service of the group `Desk`, which counts the runs of its handlers.
#[derive(Clone, Default)]
struct Front {
    runs: Arc<AtomicU32>,
}

impl Front {
    fn answer(&self, user: Option<&User>) -> Result<Response<String>> {
        let run = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
        let name = user.map_or("anonymous", |user| user.name.as_str());

        Ok(Response::new(format!("{name} {run}")))
    }
}

impl Authenticate<Bearer> for Front {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        match token.as_str() {
            "ana" => Ok(User {
                name: token,
                admin: false,
            }),
            "admin" => Ok(User {
                name: token,
                admin: true,
            }),
            _ => Err(Error::unauthorized("unknown token")),
        }
    }
}

impl Authenticate<Basic> for Front {
    type Caller = User;

    async fn authenticate(&self, login: BasicCredential) -> Result<User> {
        if login.user != "ana" || login.password != "secret" {
            return Err(Error::unauthorized("unknown login"));
        }

        Ok(User {
            name: login.user,
            admin: false,
        })
    }
}

impl DeskServer for Front {
    async fn desk(&self, user: &User) -> Result<Response<String>> {
        self.answer(Some(user))
    }

    async fn admin(&self, user: &User) -> Result<Response<String>> {
        self.answer(Some(user))
    }

    async fn hello(&self, user: Option<&User>) -> Result<Response<String>> {
        self.answer(user)
    }
}

/// A served api, with the layers of a server, and its services.
struct Served {
    url: String,
    app: App,
    desk: Front,
}

impl Served {
    async fn start() -> Self {
        Self::with_timeouts(&[5 * SECOND]).await
    }

    /// A served api with a `server::timeout` of each duration, the first outermost.
    async fn with_timeouts(durations: &[Duration]) -> Self {
        let (app, desk) = (App::default(), Front::default());
        let router = Api::router(ApiServices {
            notes: app.clone(),
            open: app.clone(),
            desk: desk.clone(),
        });
        let builder = server::builder()
            .with(server::request_id())
            .with(server::trace());
        let router = durations
            .iter()
            .fold(builder, |builder, &duration| {
                builder.with(server::timeout(duration))
            })
            .into_router(router);
        let url = quoll::test::spawn(router).await;

        Self { url, app, desk }
    }

    fn client(&self, token: &str) -> ApiClient {
        quoll::client::builder()
            .with(quoll::client::bearer(token))
            .build::<Api>(&self.url)
            .expect("a client")
    }

    fn basic(&self, user: &str, password: &str) -> ApiClient {
        quoll::client::builder()
            .with(quoll::client::basic(user, password))
            .build::<Api>(&self.url)
            .expect("a client")
    }

    fn anonymous(&self) -> ApiClient {
        quoll::client::builder()
            .build::<Api>(&self.url)
            .expect("a client")
    }

    fn desk_runs(&self) -> u32 {
        self.desk.runs.load(Ordering::SeqCst)
    }

    fn runs(&self) -> u32 {
        *self.app.runs.borrow()
    }

    fn left(&self) -> u32 {
        *self.app.left.borrow()
    }

    /// Once `count` runs of `get` have left.
    async fn gets_left(&self, count: u32) {
        let mut left = self.app.left.subscribe();

        left.wait_for(|left| *left >= count).await.unwrap();
    }

    /// Once `count` runs of the handlers of `App` have started.
    async fn started(&self, count: u32) {
        let mut runs = self.app.runs.subscribe();

        runs.wait_for(|runs| *runs >= count).await.unwrap();
    }

    /// Once `count` runs of the handlers of `App` have ended, their answers kept.
    async fn ended(&self, count: u32) {
        let mut ended = self.app.ended.subscribe();

        ended.wait_for(|ended| *ended >= count).await.unwrap();
    }

    fn ids(&self) -> Vec<Option<String>> {
        self.app.ids.lock().unwrap().clone()
    }

    /// A request of `path` with `token`, with no client of the api's: its headers are read.
    fn raw(&self, method: reqwest::Method, path: &str, token: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .request(method, format!("{}/api{path}", self.url))
            .bearer_auth(token)
    }
}

#[tokio::test(start_paused = true)]
async fn two_readers_of_a_key_share_one_run() {
    let served = Served::start().await;
    let ana = served.client("ana");

    let notes = ana.notes();
    let (first, second) = tokio::join!(notes.get(1), notes.get(1));

    assert_eq!(first.unwrap(), second.unwrap());
    assert_eq!(served.runs(), 1);
    assert_eq!(ana.notes().get(1).await.unwrap().run, 1, "fresh: kept");
    assert_eq!(served.runs(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_arguments_are_in_the_key() {
    let served = Served::start().await;
    let ana = served.client("ana");

    assert_eq!(ana.notes().get(1).await.unwrap().id, 1);
    assert_eq!(ana.notes().get(2).await.unwrap().id, 2);
    assert_eq!(ana.notes().get(1).await.unwrap().run, 1);
    assert_eq!(served.runs(), 2);
}

#[tokio::test(start_paused = true)]
async fn two_credentials_never_share_an_answer() {
    let served = Served::start().await;
    let (ana, bob) = (served.client("ana"), served.client("bob"));

    assert_eq!(ana.notes().get(1).await.unwrap().owner, "ana");
    assert_eq!(bob.notes().get(1).await.unwrap().owner, "bob");
    assert_eq!(served.runs(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_route_without_authentication_shares_its_answers() {
    let served = Served::start().await;

    assert_eq!(served.client("ana").open().count().await.unwrap(), 1);
    assert_eq!(served.client("bob").open().count().await.unwrap(), 1);
    assert_eq!(served.runs(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_refused_credential_gets_its_401_and_reads_nothing() {
    let served = Served::start().await;

    served.client("ana").notes().get(1).await.unwrap();

    let refused = served
        .raw(reqwest::Method::GET, "/notes/1", "mallory")
        .send()
        .await
        .unwrap();

    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(refused.headers()[WWW_AUTHENTICATE], "Bearer");
    assert_eq!(served.runs(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_is_not_a_success_is_not_kept() {
    let served = Served::start().await;
    let ana = served.client("ana");

    let notes = ana.notes();
    let (first, second) = tokio::join!(notes.get(404), notes.get(404));

    assert_eq!(first.unwrap_err().status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(second.unwrap_err().status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(served.runs(), 1, "its readers share it");

    let again = ana.notes().get(404).await.unwrap_err();

    assert_eq!(again.status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(served.runs(), 2, "not kept");
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_sets_a_cookie_goes_to_its_own_request_alone() {
    let served = Served::start().await;
    let session = || served.raw(reqwest::Method::GET, "/session", "ana").send();

    let answers = futures_util::future::join_all((0..3).map(|_| session())).await;
    let mut cookies: Vec<String> = answers
        .iter()
        .map(|answer| {
            let answer = answer.as_ref().unwrap();

            assert_eq!(answer.status(), StatusCode::OK);
            answer.headers()[SET_COOKIE].to_str().unwrap().to_owned()
        })
        .collect();

    cookies.sort();
    cookies.dedup();
    assert_eq!(cookies.len(), 3, "each its own cookie: {cookies:?}");
    assert_eq!(served.runs(), 3);

    session().await.unwrap();
    assert_eq!(served.runs(), 4, "nothing kept");
}

#[tokio::test(start_paused = true)]
async fn a_write_forgets_the_answers_of_its_group_and_a_refused_one_does_not() {
    let served = Served::start().await;
    let (ana, bob) = (served.client("ana"), served.client("bob"));

    ana.notes().get(1).await.unwrap();
    bob.notes().get(1).await.unwrap();

    let refused = ana
        .notes()
        .create(NewNote {
            title: String::new(),
        })
        .await
        .unwrap_err();

    assert_eq!(refused.status(), Some(StatusCode::BAD_REQUEST));
    assert_eq!(ana.notes().get(1).await.unwrap().run, 1, "kept");

    ana.notes()
        .create(NewNote {
            title: "milk".into(),
        })
        .await
        .unwrap();

    assert_eq!(ana.notes().get(1).await.unwrap().run, 3, "forgotten");
    assert_eq!(bob.notes().get(1).await.unwrap().run, 4, "for every caller");
}

#[tokio::test(start_paused = true)]
async fn a_run_has_the_span_and_the_id_of_the_request_that_asks_it() {
    let (log, _capture) = support::log::capture(false);
    let served = Served::start().await;
    let get = |id: &'static str| {
        served
            .raw(reqwest::Method::GET, "/notes/1", "ana")
            .header("x-request-id", id)
            .send()
    };

    let (first, second) = tokio::join!(get("first"), get("second"));

    assert_eq!(first.unwrap().status(), StatusCode::OK);
    assert_eq!(second.unwrap().status(), StatusCode::OK);

    // Stale: the third reads the kept answer at once, and its own run reloads it.
    advance(30 * SECOND).await;
    assert_eq!(get("third").await.unwrap().status(), StatusCode::OK);
    served.ended(2).await;

    assert_eq!(served.ids(), [Some("first".into()), Some("third".into())]);

    let log = log.text();
    let runs: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("the handler runs"))
        .collect();

    assert_eq!(runs.len(), 2, "{log}");
    assert!(runs[0].contains("request_id=first"), "{log}");
    assert!(runs[1].contains("request_id=third"), "{log}");
}

#[tokio::test(start_paused = true)]
async fn a_run_survives_the_cancellation_of_its_request() {
    let served = Served::start().await;
    let ana = served.client("ana");

    let left = tokio::time::timeout(SECOND / 2, ana.notes().get(1)).await;

    assert!(left.is_err(), "the caller gave up");
    served.ended(1).await;
    assert_eq!(
        ana.notes().get(1).await.unwrap().run,
        1,
        "kept by the run it left"
    );
    assert_eq!(served.runs(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_run_past_the_deadline_answers_503_and_keeps_nothing() {
    let served = Served::start().await;
    let open = served.client("ana");

    let late = open.open().slow().await.unwrap_err();

    assert_eq!(late.status(), Some(StatusCode::SERVICE_UNAVAILABLE));
    assert_eq!(served.runs(), 1);

    let again = open.open().slow().await.unwrap_err();

    assert_eq!(again.status(), Some(StatusCode::SERVICE_UNAVAILABLE));
    assert_eq!(served.runs(), 2, "nothing kept");
}

#[tokio::test(start_paused = true)]
async fn a_head_reads_the_answer_of_its_get() {
    let served = Served::start().await;

    let head = served
        .raw(reqwest::Method::HEAD, "/notes/1", "ana")
        .send()
        .await
        .unwrap();

    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(served.client("ana").notes().get(1).await.unwrap().run, 1);
    assert_eq!(served.runs(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stale_answer_is_served_then_recomputed() {
    let served = Served::start().await;
    let ana = served.client("ana");

    assert_eq!(ana.notes().get(1).await.unwrap().run, 1);
    advance(30 * SECOND).await;
    assert_eq!(ana.notes().get(1).await.unwrap().run, 1, "stale, at once");
    served.ended(2).await;
    assert_eq!(ana.notes().get(1).await.unwrap().run, 2, "recomputed");

    advance(2 * 60 * SECOND).await;
    assert_eq!(
        ana.notes().get(1).await.unwrap().run,
        3,
        "expired: the read waits"
    );
}

#[tokio::test(start_paused = true)]
async fn each_router_has_its_own_caches() {
    let first = Served::start().await;
    let app = first.app.clone();
    let second = quoll::test::spawn(Api::router(ApiServices {
        notes: app.clone(),
        open: app,
        desk: Front::default(),
    }))
    .await;

    assert_eq!(first.client("ana").open().count().await.unwrap(), 1);

    let other = quoll::client::builder()
        .build::<Api>(&second)
        .expect("a client");

    assert_eq!(other.open().count().await.unwrap(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_write_cut_after_its_change_forgets_the_answers_of_its_group() {
    let served = Served::start().await;
    let ana = served.client("ana");

    assert_eq!(ana.notes().get(1).await.unwrap().version, 0);

    let cut = ana.notes().rename(1, "milk".into()).await.unwrap_err();

    assert_eq!(cut.status(), Some(StatusCode::SERVICE_UNAVAILABLE));
    assert_eq!(
        ana.notes().get(1).await.unwrap().version,
        1,
        "the new value"
    );
}

#[tokio::test(start_paused = true)]
async fn a_write_while_a_load_runs_leaves_that_load_unkept() {
    let served = Served::start().await;
    let ana = served.client("ana");
    let notes = ana.notes();

    let (read, ()) = tokio::join!(notes.get(1), async {
        served.started(1).await;
        notes
            .create(NewNote {
                title: "milk".into(),
            })
            .await
            .unwrap();
    });

    assert_eq!(
        read.unwrap().version,
        0,
        "its readers get the load's answer"
    );
    assert_eq!(
        notes.get(1).await.unwrap().version,
        1,
        "the answer of before the write is not served after it"
    );
    assert_eq!(served.runs(), 2);
}

#[tokio::test(start_paused = true)]
async fn requests_with_no_credential_share_the_answers_of_an_optional_route() {
    let served = Served::start().await;
    let anonymous = served.anonymous();

    assert_eq!(anonymous.desk().hello().await.unwrap(), "anonymous 1");
    assert_eq!(anonymous.desk().hello().await.unwrap(), "anonymous 1");
    assert_eq!(served.client("ana").desk().hello().await.unwrap(), "ana 2");

    let refused = served
        .raw(reqwest::Method::GET, "/desk/hello", "mallory")
        .send()
        .await
        .unwrap();

    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(served.desk_runs(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_credentials_of_two_schemes_are_two_keys() {
    let served = Served::start().await;
    let (bearer, basic) = (served.client("ana"), served.basic("ana", "secret"));

    assert_eq!(bearer.desk().desk().await.unwrap(), "ana 1");
    assert_eq!(
        basic.desk().desk().await.unwrap(),
        "ana 2",
        "another credential of the same caller"
    );
    assert_eq!(basic.desk().desk().await.unwrap(), "ana 2", "kept");
    assert_eq!(bearer.desk().desk().await.unwrap(), "ana 1", "kept");
}

#[tokio::test(start_paused = true)]
async fn a_cached_route_checks_its_scopes_at_each_request() {
    let served = Served::start().await;

    assert_eq!(
        served.client("admin").desk().admin().await.unwrap(),
        "admin 1"
    );
    assert_eq!(
        served.client("admin").desk().admin().await.unwrap(),
        "admin 1"
    );

    let refused = served.client("ana").desk().admin().await.unwrap_err();

    assert_eq!(refused.status(), Some(StatusCode::FORBIDDEN));
    assert_eq!(served.desk_runs(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stale_reload_that_answers_a_4xx_replaces_the_answer_and_logs_nothing() {
    let (log, _capture) = support::log::capture(false);
    let served = Served::start().await;
    let ana = served.client("ana");

    assert_eq!(ana.notes().get(9).await.unwrap().run, 1);
    served.app.gone.store(true, Ordering::SeqCst);

    // Stale: the kept answer at once, and a reload that answers 404, which no reader waits for.
    advance(30 * SECOND).await;
    assert_eq!(ana.notes().get(9).await.unwrap().run, 1);
    served.ended(2).await;
    assert_eq!(served.runs(), 2);

    let log = log.text();

    assert!(!log.contains("WARN"), "{log}");

    let gone = ana.notes().get(9).await.unwrap_err();

    assert_eq!(gone.status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(served.runs(), 3, "the 404 is kept for no time");
}

#[tokio::test(start_paused = true)]
async fn a_stale_reload_that_answers_a_5xx_is_a_failure_and_the_stale_answer_is_still_served() {
    let (log, _capture) = support::log::capture(false);
    let served = Served::start().await;
    let ana = served.client("ana");

    assert_eq!(ana.notes().get(9).await.unwrap().run, 1);
    served.app.down.store(true, Ordering::SeqCst);

    // Stale: the kept answer at once, and a reload that answers 503, which no reader waits for.
    advance(30 * SECOND).await;
    assert_eq!(ana.notes().get(9).await.unwrap().run, 1);
    served.ended(2).await;
    assert_eq!(served.runs(), 2);

    let errors = failures(&log.text(), "ERROR");

    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("request_id="), "{errors:?}");
    assert!(failures(&log.text(), "WARN").is_empty(), "{}", log.text());
    assert_eq!(
        ana.notes().get(9).await.unwrap().run,
        1,
        "the stale answer, still served"
    );
}

#[tokio::test(start_paused = true)]
async fn a_5xx_goes_to_every_reader_of_its_load_and_is_not_kept() {
    let served = Served::start().await;
    let ana = served.client("ana");

    served.app.down.store(true, Ordering::SeqCst);

    let notes = ana.notes();
    let (first, second) = tokio::join!(notes.get(9), notes.get(9));

    assert_eq!(
        first.unwrap_err().status(),
        Some(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        second.unwrap_err().status(),
        Some(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(served.runs(), 1, "its readers share it");

    served.app.down.store(false, Ordering::SeqCst);
    assert_eq!(ana.notes().get(9).await.unwrap().run, 2, "not kept");
}

#[tokio::test(start_paused = true)]
async fn a_5xx_that_sets_a_cookie_goes_to_its_own_request_alone() {
    let served = Served::start().await;
    let flaky = || served.raw(reqwest::Method::GET, "/flaky", "ana").send();

    let (first, second) = tokio::join!(flaky(), flaky());
    let cookies: Vec<String> = [first.unwrap(), second.unwrap()]
        .iter()
        .map(|answer| {
            assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
            answer.headers()[SET_COOKIE].to_str().unwrap().to_owned()
        })
        .collect();

    assert_ne!(cookies[0], cookies[1], "each its own cookie");
    assert_eq!(served.runs(), 2);
}

/// The lines of `log` at `level`.
fn failures(log: &str, level: &str) -> Vec<String> {
    log.lines()
        .filter(|line| line.split_whitespace().nth(1) == Some(level))
        .map(str::to_owned)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_timeout_of_any_length_bounds_a_load_by_the_shortest_layer() {
    let unbounded = Served::with_timeouts(&[Duration::MAX]).await;
    let late = unbounded.client("ana").open().slow().await.unwrap();

    assert_eq!(late, "late", "no bound, and no overflow");

    for durations in [[5 * SECOND, Duration::MAX], [Duration::MAX, 5 * SECOND]] {
        let nested = Served::with_timeouts(&durations).await;
        let cut = nested.client("ana").open().slow().await.unwrap_err();

        assert_eq!(
            cut.status(),
            Some(StatusCode::SERVICE_UNAVAILABLE),
            "{durations:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_load_that_starts_after_an_orphan_is_bounded_from_its_own_start() {
    let served = Served::start().await;
    let ana = served.client("ana");
    let notes = ana.notes();
    let report = || notes.report();

    // The timeout is 5 s. A asks the first load, 0 to 4 s, and a write as it runs makes it an orphan. B asks the
    // second load then, its own timeout at 5 s. The second load starts at 4 s, once the orphan ends, and runs to 8 s,
    // bounded at 9 s. C joins it at 4 s, its own timeout at 9 s.
    let (a, (b, c)) = tokio::join!(report(), async {
        served.started(1).await;
        ana.notes()
            .create(NewNote {
                title: "milk".into(),
            })
            .await
            .unwrap();

        tokio::join!(report(), async {
            served.started(2).await;
            report().await
        })
    });

    assert_eq!(a.unwrap(), 1, "the orphan answers its reader");
    assert_eq!(
        b.unwrap_err().status(),
        Some(StatusCode::SERVICE_UNAVAILABLE),
        "B's own timeout, at 5 s"
    );
    assert_eq!(c.unwrap(), 2, "C's, at 8 s: the load is bounded at 9 s");
    assert_eq!(report().await.unwrap(), 2, "kept");
    assert_eq!(served.runs(), 2);
}

#[tokio::test(start_paused = true)]
async fn each_failure_of_a_stale_reload_is_one_error_in_its_requests_span() {
    let (log, _capture) = support::log::capture(false);
    let served = Served::start().await;
    let get = |id: &'static str, note: i64| {
        served
            .raw(reqwest::Method::GET, &format!("/notes/{note}"), "ana")
            .header("x-request-id", id)
            .send()
    };

    // An internal 500, a public 503, a run past its bound, a panic.
    for note in [7, 9, 8, 6] {
        served.app.down.store(false, Ordering::SeqCst);
        get("first", note).await.unwrap();

        let (before, left) = (log.text().len(), served.left());

        served.app.down.store(true, Ordering::SeqCst);
        advance(30 * SECOND).await;

        let stale = get("stale-reader", note).await.unwrap();

        assert_eq!(
            stale.status(),
            StatusCode::OK,
            "note {note}: stale, at once"
        );
        served.gets_left(left + 1).await;

        let text = log.text()[before..].to_owned();
        let errors = failures(&text, "ERROR");

        assert_eq!(errors.len(), 1, "note {note}: {text}");
        assert!(
            errors[0].contains("request_id=stale-reader"),
            "note {note}: {text}"
        );
        assert!(failures(&text, "WARN").is_empty(), "note {note}: {text}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_readers_of_a_failed_load_log_it_once() {
    let (log, _capture) = support::log::capture(false);
    let served = Served::start().await;
    let ana = served.client("ana");

    served.app.down.store(true, Ordering::SeqCst);

    // A panic, and an internal 500.
    for note in [6, 7] {
        let before = log.text().len();
        let notes = ana.notes();
        let (first, second) = tokio::join!(notes.get(note), notes.get(note));

        assert_eq!(
            first.unwrap_err().status(),
            Some(StatusCode::INTERNAL_SERVER_ERROR)
        );
        assert_eq!(
            second.unwrap_err().status(),
            Some(StatusCode::INTERNAL_SERVER_ERROR)
        );

        let text = log.text()[before..].to_owned();

        assert_eq!(failures(&text, "ERROR").len(), 1, "note {note}: {text}");
        assert!(failures(&text, "WARN").is_empty(), "note {note}: {text}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_that_answers_a_5xx_forgets_the_answers_of_its_group() {
    let served = Served::start().await;
    let ana = served.client("ana");

    assert_eq!(ana.notes().get(1).await.unwrap().run, 1);

    let failed = ana
        .notes()
        .create(NewNote {
            title: "crash".into(),
        })
        .await
        .unwrap_err();

    assert_eq!(failed.status(), Some(StatusCode::INTERNAL_SERVER_ERROR));
    assert_eq!(
        ana.notes().get(1).await.unwrap().run,
        2,
        "it may have made its change"
    );
}
