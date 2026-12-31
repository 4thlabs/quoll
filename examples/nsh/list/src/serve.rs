//! `list serve`: the server alone, over the network.

use quoll::server;

use crate::Serve;

/// Serves the api, and the page when it is given, at the address of `args`, until Ctrl-C or `SIGTERM`.
///
/// # Errors
///
/// When an origin of `--cors` is not one, or the address cannot be listened on, or the page's directory holds no
/// `index.html`.
pub fn serve(args: Serve) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;

    runtime.block_on(async move {
        let mut server = server::builder().with(server::trace());

        // `cargo quoll dev` names the origin of nsh's page, which calls the api from another origin.
        if !args.cors.is_empty() {
            server = server.with(server::cors(args.cors.iter().map(String::as_str))?);
        }

        // A release names `app/dist/List`, the page that `cargo quoll build` makes, in a folder named after the app,
        // to serve it beside the api on one origin, with no CORS.
        if let Some(page) = args.page {
            tracing::info!("the page of {} at http://{}/", page.display(), args.address);
            server = server.page(page);
        }

        server
            .serve(
                args.address.as_str(),
                list_server::router(list_server::PAUSE),
            )
            .await?;
        Ok(())
    })
}
