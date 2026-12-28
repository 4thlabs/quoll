use std::time::Duration;

use quoll::server;

/// The wait between two pieces of an answer, so that the page shows the text as it comes.
const PAUSE: Duration = Duration::from_millis(120);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Every line the subscriber writes goes through `Scrubbed`, which takes the secrets out of it.
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
        .init();

    let mut server = server::builder().with(server::trace());

    // `cargo quoll dev` sets LIST_CORS to the origin of nsh's page, which calls the api from another origin. Its
    // origins are separated by commas.
    if let Ok(origins) = std::env::var("LIST_CORS") {
        server = server.with(server::cors(origins.split(',').map(str::trim))?);
    }

    // A release sets LIST_PAGE=app/dist/List, the page `cargo quoll build` makes, in a folder named after the app,
    // to serve it beside the api on one origin, with no CORS.
    if let Some(page) = std::env::var_os("LIST_PAGE") {
        println!("the page of {} at http://127.0.0.1:8080/", page.display());
        server = server.page(page);
    }

    // Until Ctrl-C or SIGTERM.
    server
        .serve("127.0.0.1:8080", list_server::router(PAUSE))
        .await?;
    Ok(())
}
