//! The list for the agents of this machine: the routes of the server in process as MCP tools, on a port of 127.0.0.1,
//! with no token. The port serves the tools alone, not the api.

use std::net::{Ipv4Addr, SocketAddr};

use anyhow::Context;
use axum::Router;
use list_api::Api;
use quoll::server;
use quoll::tools::Tools;
use tokio::net::TcpListener;
use tokio::runtime::Handle;

/// Serves the tools of `api` at `/mcp` on the port `port` of 127.0.0.1, on `runtime`, and gives its address. The
/// endpoint stops with the runtime: Ctrl-C and `SIGTERM` stay the window's.
///
/// # Errors
///
/// When the port cannot be listened on, as when another program has it.
pub(crate) fn serve(runtime: &Handle, port: u16, api: Router) -> anyhow::Result<SocketAddr> {
    // No origin: a browser sends one with each call, and so no page calls the tools, whatever name it reaches the
    // port by. An agent sends none.
    let no_page: [&str; 0] = [];
    let tools = Tools::new(Api::openapi(), api)
        .all()
        .allowed_origins(no_page)?
        .mcp("/mcp")?;
    let listener = runtime
        .block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, port)))
        .with_context(|| {
            format!("the MCP endpoint cannot listen on 127.0.0.1:{port}: give another port with --mcp-port")
        })?;
    let address = listener.local_addr()?;

    runtime.spawn(async move {
        let served = server::builder()
            .shutdown(std::future::pending())
            .serve_on(listener, tools)
            .await;

        if let Err(error) = served {
            tracing::warn!(%error, "the MCP endpoint stopped");
        }
    });
    Ok(address)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use list_api::Items;
    use tokio::runtime::Runtime;

    use super::*;

    const CALL: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"items_add","arguments":{"body":{"text":"Milk"}}}}"#;

    fn call(address: SocketAddr) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("http://{address}/mcp"))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(CALL)
    }

    /// A runtime, the api, and the address of its tools, on a free port.
    fn served() -> (Runtime, Router, SocketAddr) {
        let runtime = Runtime::new().expect("a tokio runtime starts");
        let api = list_server::router(Duration::ZERO);
        let address = serve(runtime.handle(), 0, api.clone()).expect("the tools are served");

        (runtime, api, address)
    }

    #[test]
    fn an_agent_and_the_window_share_the_list() {
        let (runtime, api, address) = served();

        runtime.block_on(async {
            let answer = call(address).send().await.unwrap();

            assert_eq!(answer.status(), 200);
            assert!(answer.text().await.unwrap().contains("Milk"));

            // What the window reads, on the same router.
            let window = Api::client(&quoll::test::spawn(api).await).unwrap();
            let items = window.items().list().await.unwrap();

            assert_eq!(items.len(), 1);
            assert_eq!(items[0].text, "Milk");
        });
    }

    #[test]
    fn no_page_calls_the_tools_and_the_api_is_not_on_the_port() {
        let (runtime, _, address) = served();

        runtime.block_on(async {
            for origin in ["https://example.com", "null", &format!("http://{address}")] {
                let refused = call(address).header("origin", origin).send().await.unwrap();

                assert_eq!(refused.status(), 403, "{origin}");
            }

            let api = reqwest::get(format!("http://{address}/api/items"))
                .await
                .unwrap();

            assert_eq!(api.status(), 404);
        });
    }

    #[test]
    fn a_port_taken_names_the_flag() {
        let (runtime, api, address) = served();
        let error = serve(runtime.handle(), address.port(), api).unwrap_err();

        assert!(format!("{error:#}").contains("--mcp-port"), "{error:#}");
    }
}
