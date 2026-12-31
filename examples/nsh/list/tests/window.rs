//! The window of `list window` on nsh's headless engine, on its server in process: the app has no page, and calls the
//! client that the binary gives it. The one test of its binary, as the app takes a client once.

use std::net::SocketAddr;

use list_api::{Api, Items, NewItem};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;
use tokio::runtime::Runtime;

/// Adds an item as an agent does, through the MCP endpoint at `address`, and waits for the tool's answer.
async fn add_by_mcp(address: SocketAddr, text: &str) -> Result<(), String> {
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"items_add","arguments":{{"body":{{"text":"{text}"}}}}}}}}"#
    );
    let answer = reqwest::Client::new()
        .post(format!("http://{address}/mcp"))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(call)
        .send()
        .await
        .map_err(|error| error.to_string())?;

    let status = answer.status();
    // Read whole: the tool's answer comes after the head, and a call dropped before it may never add the item.
    let body = answer.text().await.map_err(|error| error.to_string())?;

    match status.is_success() && body.contains(text) {
        true => Ok(()),
        false => Err(format!("the MCP endpoint answered {status}: {body}")),
    }
}

#[test]
fn the_window_shows_its_list_and_what_an_agent_adds() -> Result<(), String> {
    let local = list::start(0).map_err(|error| error.to_string())?;
    let api = Api::client(&local.server).map_err(|error| error.to_string())?;
    // The client and the agent's calls wait on a runtime of the test's, never on the server's.
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    let bread = NewItem {
        text: "Bread".into(),
    };

    runtime
        .block_on(async { api.items().add(bread).await })
        .map_err(|error| error.to_string())?;
    list_app::launched_with(api)?;

    let mut app = Headless::start(EngineConfig::new(Root::of::<list_app::App>()))
        .map_err(|error| error.to_string())?;

    app.wait_for("text:Shared and live: every page sees each change.")?;
    app.wait_for("label:Bread")?;

    runtime.block_on(add_by_mcp(local.mcp, "Milk"))?;
    app.wait_for("label:Milk")
}
