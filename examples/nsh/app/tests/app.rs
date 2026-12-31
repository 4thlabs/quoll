//! The app on nsh's headless engine, as a page of the server's, which serves on a free port with no pause between
//! the pieces of an answer: the page's origin is the server's, as in a release.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::Method;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use list_api::{Api, ApiClient, Items, NewItem};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use tokio::runtime::Runtime;
use tokio::sync::{Semaphore, watch};

/// What the header says once the stream of changes stopped for good, refused.
const STOPPED: &str =
    "text:Not live any more: 404 Not Found: no changes here. Reload to follow the list again.";

/// The problem of an add whose text is blank.
const BLANK: &str = "text:400 Bad Request: the text of an item is blank";

/// What the answer about Milk, done, and Bread shows: its Markdown's texts end to end, a bullet before each item.
const ANSWER: &str = "The list•Milk, done•Bread, to do1 of 2 done.";

/// The server, on a runtime of its own that lives as long as the test, and a client of the test's.
struct Served {
    runtime: Runtime,
    url: String,
    api: ApiClient,
}

impl Served {
    fn start() -> Self {
        Self::start_with(api())
    }

    fn start_with(router: axum::Router) -> Self {
        // The app is built with no address: it calls its page's origin, the server's.
        assert_eq!(
            option_env!("LIST_URL"),
            None,
            "the tests build the app without LIST_URL"
        );

        let runtime = Runtime::new().expect("a tokio runtime starts");
        let url = runtime.block_on(quoll::test::spawn(router));
        let api = Api::client(&url).expect("the server's URL is one");

        Self { runtime, url, api }
    }

    fn add(&self, text: &str) -> list_api::Item {
        let item = NewItem { text: text.into() };

        self.runtime
            .block_on(async { self.api.items().add(item).await })
            .expect("the server adds an item")
    }

    fn toggle(&self, id: u64) {
        self.runtime
            .block_on(async { self.api.items().toggle(id).await })
            .expect("the server toggles an item");
    }

    fn open(&self) -> Headless {
        let mut app = self.open_page();

        // The list is read, and its changes followed.
        app.wait_for("text:Shared and live: every page sees each change.")
            .expect("the app follows the list");
        app
    }

    /// The app as a page of the server, before it has read anything.
    fn open_page(&self) -> Headless {
        let config = EngineConfig::new(Root::of::<list_app::App>());

        Headless::start_at_page(config, &format!("{}/", self.url)).expect("the app starts")
    }
}

/// The api, with no pause between the pieces of an answer.
fn api() -> axum::Router {
    list_server::router(Duration::ZERO)
}

/// The answer of a stream of changes that is refused: calling it again would fail the same way, so `follow` stops.
fn no_changes() -> quoll::Error {
    quoll::Error::not_found("no changes here")
}

/// The api, but its stream of changes, which is refused.
fn without_changes() -> axum::Router {
    axum::Router::new()
        .route(
            "/api/items/events",
            axum::routing::get(|| async { no_changes() }),
        )
        .fallback_service(api())
}

/// The stream of changes of a router, which the test cuts: the stream opens, then ends, and each call after is refused.
#[derive(Clone)]
struct Cut {
    cut: watch::Sender<bool>,
}

impl Cut {
    fn not_yet() -> Self {
        Self {
            cut: watch::Sender::new(false),
        }
    }

    fn around(&self, router: axum::Router) -> axum::Router {
        let cut = self.cut.clone();

        router.layer(middleware::from_fn(move |request: Request, next: Next| {
            let mut cut = cut.subscribe();

            async move {
                if request.uri().path() != "/api/items/events" {
                    return next.run(request).await;
                }

                if *cut.borrow() {
                    return no_changes().into_response();
                }

                let (head, body) = next.run(request).await.into_parts();
                // The test's end, which drops the sender, ends the stream too.
                let until_cut = async move { cut.wait_for(|cut| *cut).await.is_ok() };
                let body = body.into_data_stream().take_until(until_cut);

                Response::from_parts(head, Body::from_stream(body))
            }
        }))
    }

    fn now(&self) {
        self.cut.send_replace(true);
    }
}

/// The adds and toggles of a router, which it holds until the test lets them through, and counts.
#[derive(Clone)]
struct Gate {
    open: Arc<Semaphore>,
    /// The adds and toggles that reached the server.
    writes: watch::Sender<usize>,
    /// The adds and toggles that the server answered.
    answered: watch::Sender<usize>,
}

impl Gate {
    /// A gate that lets nothing through yet.
    fn closed() -> Self {
        Self {
            open: Arc::new(Semaphore::new(0)),
            writes: watch::Sender::new(0),
            answered: watch::Sender::new(0),
        }
    }

    fn around(&self, router: axum::Router) -> axum::Router {
        let gate = self.clone();

        router.layer(middleware::from_fn(move |request: Request, next: Next| {
            let gate = gate.clone();

            async move {
                if request.method() == Method::GET {
                    return next.run(request).await;
                }

                gate.writes.send_modify(|writes| *writes += 1);
                gate.open.acquire().await.expect("the gate stays").forget();

                let response = next.run(request).await;

                gate.answered.send_modify(|answered| *answered += 1);
                response
            }
        }))
    }

    /// Lets `count` adds or toggles through, the ones held first.
    fn let_through(&self, count: usize) {
        self.open.add_permits(count);
    }

    /// How many adds and toggles reached the server.
    fn writes(&self) -> usize {
        *self.writes.borrow()
    }

    /// Waits until the server has answered `count` adds and toggles in all, 5 s at most. It waits on the server's
    /// side, as an answer that the stream shows changes nothing on screen.
    async fn answered(&self, count: usize) -> Result<(), String> {
        let mut answered = self.answered.subscribe();

        tokio::time::timeout(Duration::from_secs(5), answered.wait_for(|n| *n >= count))
            .await
            .map_err(|_| format!("the server did not answer {count} adds and toggles in 5 s"))?
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

#[test]
fn the_list_shows_what_is_on_it() -> Result<(), String> {
    let served = Served::start();

    served.add("Milk");

    let mut app = served.open();

    app.wait_for("label:Milk")
}

#[test]
fn an_empty_list_says_so() -> Result<(), String> {
    let served = Served::start();
    let mut app = served.open();

    app.wait_for("text:Nothing on the list yet.")
}

#[test]
fn a_blank_item_shows_the_problem() -> Result<(), String> {
    let served = Served::start();
    let mut app = served.open();

    app.press("Add")?;
    app.wait_for(BLANK)?;
    // The add failed, not the stream: the header still says the list is live.
    app.wait_for("text:Shared and live: every page sees each change.")?;

    // The next add that succeeds takes the problem away.
    app.type_text("label:New item", "Bread")?;
    app.press("Add")?;
    app.wait_for("label:Bread")?;
    app.wait_for_gone(BLANK, Duration::from_secs(5))
}

#[test]
fn an_item_added_by_the_app_is_on_the_server() -> Result<(), String> {
    let served = Served::start();
    let mut app = served.open();

    app.type_text("label:New item", "Bread")?;
    app.press("Add")?;
    app.wait_for("label:Bread")?;

    let items = served
        .runtime
        .block_on(async { served.api.items().list().await })
        .map_err(|error| error.to_string())?;

    assert_eq!(items.len(), 1);
    assert_eq!(items[0].text, "Bread");
    Ok(())
}

#[test]
fn a_press_ticks_an_item() -> Result<(), String> {
    let served = Served::start();

    served.add("Milk");

    let mut app = served.open();

    app.wait_for("label:Milk")?;
    app.press("label:Milk")?;
    app.wait_for("label:Milk, done")
}

#[test]
fn the_changes_of_another_page_show_live() -> Result<(), String> {
    let served = Served::start();
    let mut app = served.open();

    let eggs = served.add("Eggs");

    app.wait_for("label:Eggs")?;
    served.toggle(eggs.id);
    app.wait_for("label:Eggs, done")
}

#[test]
fn the_answer_shows_whole() -> Result<(), String> {
    let served = Served::start();
    let milk = served.add("Milk");

    served.add("Bread");
    served.toggle(milk.id);

    let mut app = served.open();
    let answer = |screen: &nsh_testing::Screen| screen.match_texts("id:answer").unwrap_or_default();

    app.press("Sum up")?;
    app.wait_until("the whole answer", Duration::from_secs(5), |screen| {
        answer(screen) == [ANSWER]
    })?;
    // The answer's stream has ended: no piece came after the last one.
    app.wait_for_gone("text:Writing…", Duration::from_secs(5))?;

    assert_eq!(answer(app.screen()), [ANSWER]);
    Ok(())
}

#[test]
fn a_stream_that_stops_says_so() -> Result<(), String> {
    let served = Served::start_with(without_changes());
    let mut app = served.open_page();

    app.wait_for(STOPPED)
}

#[test]
fn nothing_takes_a_press_while_the_list_is_not_live() -> Result<(), String> {
    let cut = Cut::not_yet();
    let served = Served::start_with(cut.around(api()));

    served.add("Milk");

    let mut app = served.open();

    app.wait_for("label:Milk")?;
    app.type_text("label:New item", "Bread")?;
    cut.now();
    app.wait_for(STOPPED)?;

    for selector in ["label:Milk", "Add"] {
        let pressed = app.press(selector);

        assert!(
            pressed
                .as_ref()
                .is_err_and(|error| error.contains("is disabled")),
            "`{selector}` took the press: {pressed:?}"
        );
    }

    // The draft stays, for when the list is live again.
    app.wait_for("text:Bread")
}

#[test]
fn the_answer_of_a_toggle_leaves_the_row_to_the_stream() -> Result<(), String> {
    let gate = Gate::closed();
    let cut = Cut::not_yet();
    let served = Served::start_with(cut.around(gate.around(api())));

    // Milk, and a blank add, whose error the toggle's answer takes away.
    gate.let_through(2);
    served.add("Milk");

    let mut app = served.open();

    app.wait_for("label:Milk")?;
    app.press("Add")?;
    app.wait_for(BLANK)?;
    app.press("label:Milk")?;
    cut.now();
    app.wait_for(STOPPED)?;
    gate.let_through(1);
    app.wait_for_gone(BLANK, Duration::from_secs(5))?;

    assert_eq!(
        app.screen().count("label:Milk, done")?,
        0,
        "the answer turned the row"
    );
    assert!(app.screen().matches("label:Milk")?);
    Ok(())
}

#[test]
fn the_answer_of_an_add_leaves_the_list_to_the_stream() -> Result<(), String> {
    let gate = Gate::closed();
    let cut = Cut::not_yet();
    let served = Served::start_with(cut.around(gate.around(api())));
    let mut app = served.open();

    app.type_text("label:New item", "Bread")?;
    app.press("Add")?;
    cut.now();
    app.wait_for(STOPPED)?;
    gate.let_through(1);
    // The answer clears the draft: the text is gone once it came, as no row shows it.
    app.wait_for_gone("text:Bread", Duration::from_secs(5))?;

    assert_eq!(
        app.screen().count("label:Bread")?,
        0,
        "the answer added the row"
    );

    let items = served
        .runtime
        .block_on(async { served.api.items().list().await })
        .map_err(|error| error.to_string())?;

    assert_eq!(items.len(), 1, "the server added Bread");
    Ok(())
}

#[test]
fn an_add_on_its_way_takes_no_other() -> Result<(), String> {
    let gate = Gate::closed();
    let served = Served::start_with(gate.around(api()));
    let mut app = served.open();

    app.type_text("label:New item", "Milk")?;
    app.press("Add")?;
    app.press("Add")?;
    app.submit("label:New item")?;
    // Typed while the add is on its way: the answer leaves it.
    app.type_text("label:New item", " and eggs")?;
    gate.let_through(1);
    app.wait_for("label:Milk")?;
    app.wait_for("text:Milk and eggs")?;

    assert_eq!(gate.writes(), 1, "one add reached the server");
    Ok(())
}

#[test]
fn two_presses_turn_an_item_back() -> Result<(), String> {
    let gate = Gate::closed();
    let served = Served::start_with(gate.around(api()));

    gate.let_through(1);
    served.add("Milk");

    let mut app = served.open();

    app.wait_for("label:Milk")?;
    app.press("label:Milk")?;
    app.press("label:Milk")?;
    gate.let_through(2);
    served.runtime.block_on(gate.answered(3))?;

    // Added after both turns: the stream brings it after them, so the row shows them once Eggs shows.
    gate.let_through(1);
    served.add("Eggs");
    app.wait_for("label:Eggs")?;

    assert_eq!(
        app.screen().count("label:Milk, done")?,
        0,
        "the row is back"
    );
    assert!(app.screen().matches("label:Milk")?);

    let items = served
        .runtime
        .block_on(async { served.api.items().list().await })
        .map_err(|error| error.to_string())?;

    assert!(!items[0].done, "the server turned Milk twice");
    assert_eq!(gate.writes(), 4, "Milk, two toggles and Eggs");
    Ok(())
}
