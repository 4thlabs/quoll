//! The app on nsh's headless engine, as a page of the server's, which serves on a free port with no pause between
//! the pieces of an answer: the page's origin is the server's, as in a release.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{Method, header};
use axum::middleware::{self, Next};
use list_api::{Api, ApiClient, Items, NewItem};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use tokio::runtime::Runtime;
use tokio::sync::Semaphore;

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
        Self::start_with(list_server::router(Duration::ZERO))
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

    fn tick(&self, id: u64) {
        self.runtime
            .block_on(async { self.api.items().tick(id, true).await })
            .expect("the server ticks an item");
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

/// The api, but its stream of changes, which answers a 404: calling it again would fail the same way, so `follow`
/// stops.
fn without_changes() -> axum::Router {
    let refused = axum::routing::get(|| async { quoll::Error::not_found("no changes here") });

    axum::Router::new()
        .route("/api/items/events", refused)
        .fallback_service(list_server::router(Duration::ZERO))
}

/// `router`, but its stream of changes, which answers and then sends nothing: the page is live, and sees no change.
fn silent_changes(router: axum::Router) -> axum::Router {
    let silent = axum::routing::get(|| async {
        let nothing = futures_util::stream::pending::<Result<Bytes, Infallible>>();

        (
            [(header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(nothing),
        )
    });

    axum::Router::new()
        .route("/api/items/events", silent)
        .fallback_service(router)
}

/// The api, whose server holds each add and tick until the test lets it through, and counts them.
#[derive(Clone)]
struct Gate {
    open: Arc<Semaphore>,
    writes: Arc<AtomicUsize>,
}

impl Gate {
    /// A gate that lets nothing through yet.
    fn closed() -> Self {
        Self {
            open: Arc::new(Semaphore::new(0)),
            writes: Arc::default(),
        }
    }

    fn router(&self) -> axum::Router {
        let gate = self.clone();

        list_server::router(Duration::ZERO).layer(middleware::from_fn(
            move |request: Request, next: Next| {
                let gate = gate.clone();

                async move {
                    if request.method() != Method::GET {
                        gate.writes.fetch_add(1, Ordering::SeqCst);
                        gate.open.acquire().await.expect("the gate stays").forget();
                    }

                    next.run(request).await
                }
            },
        ))
    }

    /// Lets `count` adds or ticks through, the ones held first.
    fn let_through(&self, count: usize) {
        self.open.add_permits(count);
    }

    /// How many adds and ticks reached the server.
    fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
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
    app.wait_for("text:400 Bad Request: the text of an item is blank")?;
    // The add failed, not the stream: the header still says the list is live.
    app.wait_for("text:Shared and live: every page sees each change.")?;

    // The next add that succeeds takes the problem away.
    app.type_text("label:New item", "Bread")?;
    app.press("Add")?;
    app.wait_for("label:Bread")?;
    app.wait_for_gone(
        "text:400 Bad Request: the text of an item is blank",
        Duration::from_secs(5),
    )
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
    served.tick(eggs.id);
    app.wait_for("label:Eggs, done")
}

#[test]
fn the_answer_shows_whole() -> Result<(), String> {
    let served = Served::start();
    let milk = served.add("Milk");

    served.add("Bread");
    served.tick(milk.id);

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

    app.wait_for(
        "text:Not live any more: 404 Not Found: no changes here. Reload to follow the list again.",
    )
}

#[test]
fn an_add_on_its_way_takes_no_other() -> Result<(), String> {
    let gate = Gate::closed();
    let served = Served::start_with(gate.router());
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
fn a_tick_on_its_way_takes_no_other() -> Result<(), String> {
    let gate = Gate::closed();
    let served = Served::start_with(gate.router());

    gate.let_through(1);
    served.add("Milk");

    let mut app = served.open();

    app.wait_for("label:Milk")?;
    app.press("label:Milk")?;
    app.press("label:Milk")?;
    gate.let_through(1);
    app.wait_for("label:Milk, done")?;

    assert_eq!(
        gate.writes(),
        2,
        "the add, then one tick, reached the server"
    );
    Ok(())
}

#[test]
fn a_tick_answered_waits_for_the_stream() -> Result<(), String> {
    let gate = Gate::closed();
    let served = Served::start_with(silent_changes(gate.router()));

    gate.let_through(10);
    served.add("Milk");

    let mut app = served.open();

    // A problem on the page, which the tick's answer takes away: then the page has the answer.
    app.press("Add")?;
    app.wait_for("text:400 Bad Request: the text of an item is blank")?;
    app.press("label:Milk")?;
    app.wait_for_gone(
        "text:400 Bad Request: the text of an item is blank",
        Duration::from_secs(5),
    )?;

    // The stream has not brought the tick: the row still waits for it, and takes no other press.
    let opacity = app
        .screen()
        .view_style("label:Milk")?
        .map(|style| style.opacity);

    assert_eq!(
        opacity,
        Some(0.6),
        "the row shows that its tick is on its way"
    );
    app.press("label:Milk")?;

    // An add after the press, whose row shows once it is answered: a tick sent by that press would be counted.
    app.type_text("label:New item", "Eggs")?;
    app.press("Add")?;
    app.wait_for("label:Eggs")?;

    // Milk, the blank add, the tick, and Eggs.
    assert_eq!(gate.writes(), 4, "one tick reached the server");
    Ok(())
}
