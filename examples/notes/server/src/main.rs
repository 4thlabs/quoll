use std::time::Duration;

use axum::http::Request;
use axum::http::header::AUTHORIZATION;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // An agent that runs this binary as its MCP server, `notes-server --stdio`, gets the tools on its pipes alone.
    if std::env::args().nth(1).as_deref() == Some("--stdio") {
        return stdio().await;
    }

    // Every line the subscriber writes goes through `Scrubbed`, which takes the secrets out of it.
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
        .init();

    let app = notes_server::App::in_memory();
    let password = notes_server::random_hex();

    app.store.add_user("demo", &password).await?;

    let key = app.store.add_operator("ops")?;

    println!("throwaway credentials of a demo, made anew at each start:");
    println!("sign in as demo, password {password}, at POST /api/token");
    println!("an operator's X-Api-Key: {key}");

    // A release sets NOTES_PAGE=web/dist, the page `cargo quoll build` bundles, to serve it beside the api on one
    // origin. `cargo quoll dev` does not set it: Vite serves the page there, and proxies `/api` here.
    let mut server = notes_server::server();

    if let Some(page) = std::env::var_os("NOTES_PAGE") {
        println!("the page of {} at http://localhost:8080/", page.display());
        server = server.page(page);
    }

    // An agent calls the same routes at `/mcp`, with the token of a user.
    let api = notes_server::router(app);
    let mcp = notes_server::tools(&api)?.mcp("/mcp")?;

    println!("the MCP endpoint of its tools at http://localhost:8080/mcp");

    // Until Ctrl-C or SIGTERM, then up to 5 s for the requests it serves.
    server.serve("0.0.0.0:8080", api.merge(mcp)).await?;
    Ok(())
}

/// The tools on stdin and stdout, every call made as a demo user, until the agent closes stdin. stdout carries MCP
/// alone: the logs go to stderr, and nothing is printed.
async fn stdio() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stderr()))
        .init();

    // One session for the whole process, which no lifetime of the page's sessions cuts short.
    let app = notes_server::App {
        store: notes_server::Store::in_memory(),
        sessions: notes_server::Sessions::with_lifetime(Duration::MAX),
    };
    let user = app
        .store
        .add_user("demo", notes_server::random_hex())
        .await?;

    // An app's own command line gives the token of its signed-in user, which it keeps: this one opens a session.
    let token = app.sessions.open(user);
    let (mut caller, ()) = Request::new(()).into_parts();

    caller
        .headers
        .insert(AUTHORIZATION, format!("Bearer {token}").parse()?);

    let api = notes_server::router(app);

    notes_server::tools(&api)?.stdio(caller).await?;
    Ok(())
}
