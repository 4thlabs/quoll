//! `#[cache(...)]` on a `GET` route, served on a port and called by the real client, on paused time: the readers of
//! one key share one run of the handler, the key holds the credential and the arguments, a success alone is kept,
//! and a write of the group forgets the group's answers.

#![cfg(all(feature = "server", feature = "client"))]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quoll::server::{self, RequestId};
use quoll::{Authenticate, Bearer, Created, Error, Response, Result};
use reqwest::StatusCode;
use reqwest::header::{SET_COOKIE, WWW_AUTHENTICATE};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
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
        POST "/notes" => create(note: NewNote) -> Created<Note>;
    }

    group Open {
        #[cache(fresh = 10s)]
        GET "/count" => count() -> u32;
        #[cache(fresh = 10s)]
        GET "/slow" => slow() -> String;
    }
}

const SECOND: Duration = Duration::from_secs(1);

/// The service of both groups: each run of a handler is counted, with the request id it ran with.
#[derive(Clone, Default)]
struct App {
    runs: Arc<AtomicU32>,
    ids: Arc<Mutex<Vec<Option<String>>>>,
}

impl App {
    /// A run of a handler, which takes a second.
    async fn run(&self) -> u32 {
        let run = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
        let id = RequestId::current().map(|id| id.to_string());

        tracing::info!(run, "the handler runs");
        self.ids.lock().unwrap().push(id);
        sleep(SECOND).await;
        run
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
        let run = self.run().await;

        if id == 404 {
            return Err(Error::not_found("no such note"));
        }

        Ok(Response::new(Note {
            id,
            owner: owner.clone(),
            run,
        }))
    }

    async fn session(&self, owner: &String) -> Result<Response<String>> {
        let run = self.run().await;

        Ok(Response::new(owner.clone()).header("set-cookie", format!("session={run}")))
    }

    async fn create(&self, owner: &String, note: NewNote) -> Result<Response<Note>> {
        if note.title.is_empty() {
            return Err(Error::bad_request("a note has a title"));
        }

        Ok(Response::new(Note {
            id: 1,
            owner: owner.clone(),
            run: 0,
        }))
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

/// A served api, with the layers of a server, and its service.
struct Served {
    url: String,
    app: App,
}

impl Served {
    async fn start() -> Self {
        let app = App::default();
        let router = Api::router(ApiServices {
            notes: app.clone(),
            open: app.clone(),
        });
        let router = server::builder()
            .with(server::request_id())
            .with(server::trace())
            .with(server::timeout(5 * SECOND))
            .into_router(router);
        let url = quoll::test::spawn(router).await;

        Self { url, app }
    }

    fn client(&self, token: &str) -> ApiClient {
        quoll::client::builder()
            .with(quoll::client::bearer(token))
            .build::<Api>(&self.url)
            .expect("a client")
    }

    fn runs(&self) -> u32 {
        self.app.runs.load(Ordering::SeqCst)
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
    sleep(2 * SECOND).await;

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
    sleep(SECOND).await;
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
    sleep(2 * SECOND).await;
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
    }))
    .await;

    assert_eq!(first.client("ana").open().count().await.unwrap(), 1);

    let other = quoll::client::builder()
        .build::<Api>(&second)
        .expect("a client");

    assert_eq!(other.open().count().await.unwrap(), 2);
}
