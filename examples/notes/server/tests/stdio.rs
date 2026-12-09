use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

/// The longest the test waits for what the server does at once.
const PATIENCE: Duration = Duration::from_secs(10);

/// The messages an agent sends first: the handshake, the tool list, then a call, each a JSON-RPC line.
fn messages() -> Vec<Value> {
    vec![
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "agent", "version": "1" },
            },
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "notes_create",
                "arguments": { "body": { "title": "Milk", "body": "" } },
            },
        }),
    ]
}

#[tokio::test]
async fn an_agent_gets_the_tools_on_stdio() -> anyhow::Result<()> {
    let mut server = Command::new(env!("CARGO_BIN_EXE_notes-server"))
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = server.stdin.take().expect("the server's stdin");
    let mut stdout = BufReader::new(server.stdout.take().expect("the server's stdout")).lines();

    for message in messages() {
        stdin.write_all(format!("{message}\n").as_bytes()).await?;
    }

    let read = async {
        let mut answers = Vec::new();

        while answers.len() < 3 {
            let line = stdout.next_line().await?.expect("an answer per request");

            answers.push(serde_json::from_str::<Value>(&line)?);
        }

        anyhow::Ok(answers)
    };
    let answers = tokio::time::timeout(PATIENCE, read)
        .await
        .expect("the server answers each request")?;

    assert_eq!(
        answers[0]["result"]["instructions"],
        "Notes, kept per user."
    );

    let names: Vec<&str> = answers[1]["result"]["tools"]
        .as_array()
        .expect("a list of tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();

    assert_eq!(
        names,
        [
            "admin_stats",
            "notes_search",
            "notes_create",
            "notes_remove",
            "notes_get",
            "notes_update",
            "notes_events"
        ]
    );

    // The call is made as the demo user, whose token the server gave its caller.
    assert_eq!(answers[2]["result"]["isError"], false);

    drop(stdin);

    let status = tokio::time::timeout(PATIENCE, server.wait())
        .await
        .expect("the server ends once its stdin closes")?;

    assert!(status.success());
    Ok(())
}
