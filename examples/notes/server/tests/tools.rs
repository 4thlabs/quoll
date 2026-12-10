use axum::http::{Request, StatusCode};
use notes_server::User;
use quoll::tools::Format;
use serde_json::{Value, json};

#[test]
fn an_agent_gets_every_route_but_the_login() -> anyhow::Result<()> {
    let tools = notes_server::tools(&notes_server::router(notes_server::App::in_memory()))?;
    let definitions = serde_json::to_value(tools.definitions(Format::Anthropic))?;
    let names: Vec<&str> = definitions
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
    assert_eq!(
        definitions[4]["description"],
        "A note of the caller, by its id."
    );
    Ok(())
}

#[tokio::test]
async fn a_tool_call_carries_the_users_token() -> anyhow::Result<()> {
    let app = notes_server::App::in_memory();
    let token = app.sessions.open(User {
        id: 1,
        name: "ana".into(),
    });
    let tools = notes_server::tools(&notes_server::router(app))?;
    let (mut caller, ()) = Request::new(()).into_parts();

    caller
        .headers
        .insert("authorization", format!("Bearer {token}").parse()?);

    let created = tools
        .for_request(&caller)
        .call(
            "notes_create",
            json!({ "body": { "title": "Milk", "body": "" } }),
        )
        .await;

    assert_eq!(created.status(), Some(StatusCode::CREATED));

    let note: Value = serde_json::from_str(created.text())?;
    let read = tools
        .for_request(&caller)
        .call("notes_get", json!({ "id": note["id"] }))
        .await;

    assert_eq!(serde_json::from_str::<Value>(read.text())?["title"], "Milk");

    let refused = tools.call("notes_get", json!({ "id": 1 })).await;

    assert_eq!(refused.status(), Some(StatusCode::UNAUTHORIZED));
    Ok(())
}
