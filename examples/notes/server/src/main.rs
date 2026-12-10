use notes_server::App;
use quoll::Bearer;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let app = App::in_memory();
    let password = notes_server::random_hex();
    let demo = app.store.add_user("demo", &password).await?;

    // An agent that runs `notes-server --stdio` gets the tools on its pipes alone, as the demo user.
    if std::env::args().nth(1).as_deref() == Some("--stdio") {
        // stdout carries MCP alone: the logs go to stderr.
        tracing_subscriber::fmt()
            .with_writer(|| quoll::log::Scrubbed::new(std::io::stderr()))
            .init();

        let tools = notes_server::tools(&notes_server::router(app))?;

        tools.with_caller::<App, Bearer>(demo).stdio().await?;
        return Ok(());
    }

    // Every line the subscriber writes goes through `Scrubbed`, which takes the secrets out of it.
    tracing_subscriber::fmt()
        .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
        .init();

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
