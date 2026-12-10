use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

/// The longest the test waits for what the server does at once.
const PATIENCE: Duration = Duration::from_secs(10);

/// What an agent sends: the handshake, the tool list, then a call, each a line of JSON-RPC.
fn messages() -> [Value; 4] {
    [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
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
async fn an_agent_runs_the_server_on_its_pipes() -> anyhow::Result<()> {
    let mut server = Command::new(env!("CARGO_BIN_EXE_notes-server"))
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = server.stdin.take().context("the server's stdin")?;
    let stdout = server.stdout.take().context("the server's stdout")?;
    let mut lines = BufReader::new(stdout).lines();

    for message in messages() {
        stdin.write_all(format!("{message}\n").as_bytes()).await?;
    }

    // The answers come in any order.
    let mut answers: HashMap<i64, Value> = HashMap::new();

    while answers.len() < 3 {
        let line = timeout(PATIENCE, lines.next_line())
            .await??
            .context("an answer per request")?;
        let answer: Value = serde_json::from_str(&line).context("stdout carries MCP alone")?;
        let id = answer["id"].as_i64().context("the id of a request")?;

        answers.insert(id, answer);
    }

    assert_eq!(
        answers[&1]["result"]["instructions"],
        "Notes, kept per user."
    );

    let tools = answers[&2]["result"]["tools"]
        .as_array()
        .context("a list of tools")?;

    assert!(tools.iter().any(|tool| tool["name"] == "notes_create"));

    // The demo user's note: a call made for no one would be a 401.
    let created = &answers[&3]["result"];

    assert_eq!(created["isError"], false, "{created}");

    let note = created["content"][0]["text"].as_str().context("a note")?;

    assert_eq!(serde_json::from_str::<Value>(note)?["title"], "Milk");

    drop(stdin);

    let status = timeout(PATIENCE, server.wait()).await??;

    assert!(status.success());
    Ok(())
}
