//! `quoll::tools`: the routes of a contract as tools, their definitions read from its document, and their calls sent
//! to its router with `call()`.

#![cfg(feature = "server")]

mod support {
    pub(crate) mod log;
    pub(crate) mod tools;
}

use std::time::Duration;

use http::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN};
use http::request::Parts;
use http::{HeaderValue, StatusCode};
use quoll::tools::{ErrorKind, Format, Output, Tools};
use serde_json::{Value, json};

use support::tools::{Api, router};

fn tools() -> Tools {
    Tools::new(Api::openapi(), router())
}

/// The names of the tools `tools` exposes, sorted.
fn names(tools: &Tools) -> Vec<String> {
    let mut names: Vec<String> = definitions(tools, Format::Anthropic)
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();

    names.sort();
    names
}

fn definitions(tools: &Tools, format: Format) -> Value {
    serde_json::to_value(tools.definitions(format)).unwrap()
}

/// The Anthropic definition of the exposed tool `name`.
fn definition(tools: &Tools, name: &str) -> Value {
    definitions(tools, Format::Anthropic)
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .clone()
}

/// The head of a request that sends the bearer `token`.
fn bearer(token: &str) -> Parts {
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
    caller
}

/// The head of an empty request: a caller with no credential.
fn nobody() -> Parts {
    http::Request::new(()).into_parts().0
}

/// The JSON of `output`'s text.
fn json_of(output: &Output) -> Value {
    serde_json::from_str(output.text()).unwrap_or_else(|_| panic!("not JSON: {}", output.text()))
}

#[test]
fn nothing_is_exposed_by_default() {
    assert!(names(&tools()).is_empty());
}

#[test]
fn all_exposes_every_route_but_the_routes_of_bytes() {
    let names = names(&tools().all());

    assert!(names.contains(&"books_get".to_owned()));
    assert!(names.contains(&"feeds_feed".to_owned()));
    assert!(!names.contains(&"covers_upload".to_owned()));
    assert!(!names.contains(&"covers_cover".to_owned()));
    assert_eq!(names.len(), 29);
}

#[test]
fn only_names_operations_and_groups() {
    let tools = tools().only(["Books", "arguments_token"]).unwrap();

    assert_eq!(
        names(&tools),
        [
            "arguments_token",
            "books_add",
            "books_get",
            "books_remove",
            "books_replace"
        ]
    );
}

#[test]
fn without_and_read_only_narrow_what_is_exposed() {
    let tools = tools()
        .all()
        .without(["Feeds", "Schemes", "arguments_token"])
        .unwrap();

    assert_eq!(
        names(&tools),
        [
            "arguments_articles",
            "arguments_headers",
            "arguments_note",
            "arguments_peek",
            "arguments_shelf",
            "arguments_strict",
            "arguments_tagged",
            "arguments_tidy",
            "books_add",
            "books_get",
            "books_remove",
            "books_replace",
        ]
    );
    assert_eq!(
        names(&tools.read_only()),
        [
            "arguments_articles",
            "arguments_headers",
            "arguments_peek",
            "arguments_shelf",
            "arguments_strict",
            "arguments_tagged",
            "books_get"
        ]
    );
}

#[test]
fn a_name_that_matches_nothing_is_an_error_that_names_it() {
    let error = tools().all().without(["auth_token", "Book"]).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::UnknownTool);
    assert_eq!(
        error.to_string(),
        "no operation or group of the document is named `auth_token`, `Book` (did you mean `Books`?)"
    );

    let error = tools().only(["books_gte"]).unwrap_err();

    assert_eq!(
        error.to_string(),
        "no operation or group of the document is named `books_gte` (did you mean `books_get`?)"
    );
}

#[test]
fn a_route_of_bytes_named_by_only_is_an_error_with_its_reason() {
    let error = tools().only(["covers_upload", "covers_cover"]).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::UnknownTool);
    assert_eq!(
        error.to_string(),
        "`covers_upload` takes bytes, which is never a tool; `covers_cover` returns bytes, which is never a tool"
    );

    // A group of routes of bytes alone exposes nothing: the same error.
    let error = tools().only(["Covers"]).unwrap_err();

    assert_eq!(error.kind(), ErrorKind::UnknownTool);
    assert_eq!(
        error.to_string(),
        "`Covers` holds routes of bytes alone, which are never tools"
    );

    // `without` still names them.
    assert!(tools().all().without(["covers_cover"]).is_ok());
    assert!(tools().all().without(["Covers"]).is_ok());
}

#[test]
fn a_tool_is_described_by_its_doc_and_its_arguments() {
    let tools = tools().all();

    assert_eq!(
        definition(&tools, "books_get"),
        json!({
            "name": "books_get",
            "description": "A book, by its id.\n\nThe whole record, as it was last written.",
            "input_schema": {
                "type": "object",
                "properties": { "id": { "type": "integer", "format": "int64" } },
                "required": ["id"],
            },
        })
    );
    assert_eq!(
        definition(&tools, "books_replace")["input_schema"],
        json!({
            "type": "object",
            "properties": {
                "id": { "type": "integer", "format": "int64" },
                "body": { "$ref": "#/$defs/NewBook" },
            },
            "required": ["id", "body"],
            "$defs": {
                "NewBook": {
                    "type": "object",
                    "properties": { "title": { "type": "string" } },
                    "required": ["title"],
                },
            },
        })
    );
    assert_eq!(
        definition(&tools, "schemes_key")["description"],
        "GET /api/key"
    );
}

#[test]
fn a_taken_name_is_suffixed_with_its_place() {
    let tools = tools().all();
    let shelf = definition(&tools, "arguments_shelf");
    let note = definition(&tools, "arguments_note");

    let keys = |tool: &Value| {
        tool["input_schema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };

    assert_eq!(keys(&shelf), ["id", "id__query", "tag"]);
    assert_eq!(
        shelf["input_schema"]["properties"]["id__query"]["description"],
        "Books of this id, which the path's `id` does not say."
    );
    assert_eq!(keys(&note), ["body", "body__query"]);
}

#[test]
fn a_stream_tool_takes_its_window_under_the_ceiling() {
    let tools = tools().all().stream_limits(50, Duration::from_secs(90));
    let feed = definition(&tools, "feeds_feed");

    assert_eq!(
        feed["input_schema"]["properties"]["max_items"],
        json!({
            "type": "integer",
            "minimum": 1,
            "maximum": 50,
            "default": 20,
            "description": "The most items to read, before the call answers.",
        })
    );
    assert_eq!(
        feed["input_schema"]["properties"]["max_seconds"]["maximum"],
        59.0
    );
    assert_eq!(
        feed["input_schema"]["properties"]["max_seconds"]["default"],
        5.0
    );
    assert!(
        feed["description"]
            .as_str()
            .unwrap()
            .contains("`ended` being whether the stream reached its end")
    );

    let small = tools.stream_limits(0, Duration::from_secs(2));
    let feed = definition(&small, "feeds_feed");

    assert_eq!(
        feed["input_schema"]["properties"]["max_items"]["maximum"],
        1
    );
    assert_eq!(
        feed["input_schema"]["properties"]["max_items"]["default"],
        1
    );
    assert_eq!(
        feed["input_schema"]["properties"]["max_seconds"]["default"],
        2.0
    );
}

#[test]
fn each_format_writes_its_own_shape() {
    let tools = tools().only(["books_get"]).unwrap();
    let schema = definition(&tools, "books_get")["input_schema"].clone();
    let description = "A book, by its id.\n\nThe whole record, as it was last written.";

    assert_eq!(
        definitions(&tools, Format::OpenAi),
        json!([{
            "type": "function",
            "name": "books_get",
            "description": description,
            "parameters": schema,
            "strict": false,
        }])
    );
    assert_eq!(
        definitions(&tools, Format::OpenAiChat),
        json!([{
            "type": "function",
            "function": {
                "name": "books_get",
                "description": description,
                "parameters": schema,
                "strict": false,
            },
        }])
    );
}

#[tokio::test]
async fn a_call_is_the_routes_request_with_the_callers_credential() {
    let tools = tools().all();

    let output = tools
        .call("books_get", json!({ "id": 3 }), &bearer("secret"))
        .await;

    assert!(!output.is_error());
    assert_eq!(output.status(), Some(StatusCode::OK));
    assert_eq!(json_of(&output), json!({ "id": 3, "title": "book 3" }));

    let output = tools.call("books_get", json!({ "id": 3 }), &nobody()).await;

    assert!(output.is_error());
    assert_eq!(output.status(), Some(StatusCode::UNAUTHORIZED));
    assert_eq!(json_of(&output)["status"], 401);
}

#[tokio::test]
async fn an_error_of_the_route_is_its_problem() {
    let tools = tools().all();

    let output = tools
        .call("books_get", json!({ "id": 42 }), &bearer("secret"))
        .await;

    assert!(output.is_error());
    assert_eq!(output.status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(json_of(&output)["detail"], "no such book");

    // The router's own 400.
    let output = tools
        .call("books_get", json!({ "id": "x" }), &bearer("secret"))
        .await;

    assert_eq!(output.status(), Some(StatusCode::BAD_REQUEST));
    assert!(
        output
            .text()
            .contains("the path parameter `id` is not valid")
    );
}

#[tokio::test]
async fn a_body_a_created_and_a_no_content_answer() {
    let tools = tools().all();
    let caller = bearer("secret");

    let output = tools
        .call("books_add", json!({ "body": { "title": "Dune" } }), &caller)
        .await;

    assert_eq!(output.status(), Some(StatusCode::CREATED));
    assert_eq!(json_of(&output), json!({ "id": 10, "title": "Dune" }));

    let output = tools
        .call("books_remove", json!({ "id": 3 }), &caller)
        .await;

    assert_eq!(output.status(), Some(StatusCode::NO_CONTENT));
    assert_eq!(output.text(), "204 No Content");
    assert!(!output.is_error());
}

#[tokio::test]
async fn path_query_header_and_suffixed_arguments_reach_their_places() {
    let tools = tools().all();
    let (none, ()) = http::Request::new(()).into_parts();

    let shelf = tools
        .call(
            "arguments_shelf",
            json!({ "id": 7, "id__query": 3, "tag": "a b&c" }),
            &none,
        )
        .await;

    assert_eq!(json_of(&shelf)["id"], 7);
    assert_eq!(
        json_of(&shelf)["filter"],
        json!({ "id": 3, "tag": "a b&c" })
    );

    let note = tools
        .call(
            "arguments_note",
            json!({ "body__query": "in the query", "body": "in the body" }),
            &none,
        )
        .await;

    assert_eq!(json_of(&note)["body"], "in the query");
    assert_eq!(json_of(&note)["text"], "in the body");

    let headers = tools
        .call("arguments_headers", json!({ "X-Page": 4 }), &none)
        .await;

    assert_eq!(json_of(&headers)["page"], 4);

    let tagged = tools
        .call(
            "arguments_tagged",
            json!({ "tags": ["a", "b"], "ids": [1, 2] }),
            &none,
        )
        .await;

    assert_eq!(json_of(&tagged)["ids"], json!([1, 2]));
    assert_eq!(json_of(&tagged)["tags"], json!(["a", "b"]));
}

#[tokio::test]
async fn a_key_of_brackets_is_an_argument_of_the_tool_schemas_grammar() {
    let tools = tools().all();
    let articles = definition(&tools, "arguments_articles");
    let keys: Vec<&String> = articles["input_schema"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .collect();

    assert_eq!(keys, ["filter_name_", "page_size_"]);

    // The request names the parameters as the route does.
    let output = tools
        .call(
            "arguments_articles",
            json!({ "filter_name_": "dune", "page_size_": 5 }),
            &nobody(),
        )
        .await;

    assert_eq!(json_of(&output)["body"], "dune");
    assert_eq!(json_of(&output)["page"], 5);
}

#[tokio::test]
async fn a_joined_value_that_holds_its_separator_is_a_mistake_of_the_model() {
    let tools = tools().all();

    let output = tools
        .call(
            "arguments_tagged",
            json!({ "tags": ["a", "b,c"], "ids": [1] }),
            &nobody(),
        )
        .await;

    assert_eq!(output.status(), None);
    assert_eq!(
        output.text(),
        "the argument `tags`: the value `b,c` of the query key `tags` of `arguments_tagged` holds the separator `,`: the server would read it as two values"
    );
}

#[tokio::test]
async fn a_form_body_is_written_as_a_form() {
    let tools = tools().all();
    let (none, ()) = http::Request::new(()).into_parts();

    let output = tools
        .call(
            "arguments_token",
            json!({ "body": { "user": "ana", "password": "pw" } }),
            &none,
        )
        .await;

    assert_eq!(output.text(), r#""secret""#);

    let output = tools
        .call(
            "arguments_token",
            json!({ "body": { "user": "ana", "password": "no" } }),
            &none,
        )
        .await;

    assert_eq!(output.status(), Some(StatusCode::UNAUTHORIZED));
}

#[tokio::test]
async fn the_arguments_may_be_the_json_text_of_an_object() {
    let tools = tools().all();

    let output = tools
        .call("books_get", r#"{"id": 2}"#, &bearer("secret"))
        .await;

    assert_eq!(json_of(&output)["id"], 2);
}

#[tokio::test]
async fn a_mistake_of_the_model_reaches_no_route() {
    let tools = tools().only(["Books"]).unwrap();
    let caller = bearer("secret");

    for arguments in [json!([3]), json!(3), json!("[3]")] {
        let output = tools.call("books_get", arguments, &caller).await;

        assert!(output.is_error());
        assert_eq!(output.status(), None);
        assert_eq!(
            output.text(),
            "the arguments of the tool `books_get` are not a JSON object: write them as one, `{}` when there are none"
        );
    }

    // What the client refuses to write, as it refuses it: the path's segment is the model's mistake.
    for (arguments, refusal) in [
        (
            json!({}),
            "the argument `id`: the path parameter `id` of `books_get` is `None`, which no segment of a path stands for",
        ),
        (
            json!({ "id": ".." }),
            "the argument `id`: the path parameter `id` of `books_get` is `..`, which is not a segment of a path: it would call another route",
        ),
    ] {
        let output = tools.call("books_get", arguments, &caller).await;

        assert_eq!(output.status(), None);
        assert_eq!(output.text(), refusal);
    }
}

#[tokio::test]
async fn a_route_gets_the_credentials_of_its_own_schemes_alone() {
    let tools = tools().all();
    let mut caller = bearer("secret");

    caller
        .headers
        .insert("x-api-key", HeaderValue::from_static("secret"));
    caller.headers.insert(
        COOKIE,
        HeaderValue::from_static("theme=dark; session=secret"),
    );

    // A public route reads no credential of the caller's, a header named as a scheme's included.
    let peek = tools.call("arguments_peek", json!({}), &caller).await;

    assert_eq!(peek.text(), r#""none""#);

    // A route of a header scheme gets its header, and one of a cookie scheme the caller's whole `Cookie`.
    let key = tools.call("schemes_key", json!({}), &caller).await;
    let session = tools
        .call("schemes_session", json!({ "body": "hi" }), &caller)
        .await;

    assert_eq!(key.text(), r#""ana""#);
    assert_eq!(session.text(), r#""ana: hi""#);
}

#[tokio::test]
async fn a_json_body_of_null_is_the_routes_to_take() {
    let tools = tools().all();
    let (none, ()) = http::Request::new(()).into_parts();

    // An `Option<T>` body takes `null`, as it does over HTTP.
    let output = tools
        .call("arguments_tidy", json!({ "body": null }), &none)
        .await;

    assert_eq!(output.status(), Some(StatusCode::OK));
    assert_eq!(json_of(&output)["body"], "none");

    // A body that is no `Option<T>` refuses it itself, missing as `null`.
    for arguments in [json!({ "body": null }), json!({})] {
        let output = tools.call("books_add", arguments, &bearer("secret")).await;

        assert!(
            output
                .status()
                .is_some_and(|status| status.is_client_error())
        );
    }

    // A text has no `null`: the model forgot its body.
    let output = tools
        .call("arguments_note", json!({ "body": null }), &none)
        .await;

    assert_eq!(output.status(), None);
    assert_eq!(
        output.text(),
        "the argument `body` is the route's text: write it as a string"
    );
}

#[tokio::test(start_paused = true)]
async fn a_streams_window_bounds_its_head() {
    let tools = tools().all();

    // A head that takes 50 ms, a head refused after 50 ms, and a head that never comes, each with a window of 30 ms:
    // the call ends with the window, an empty one.
    for (name, caller) in [
        ("feeds_private", bearer("late")),
        ("feeds_private", bearer("slow")),
        ("feeds_stuck", nobody()),
    ] {
        let started = tokio::time::Instant::now();
        let call = tools.call(name, json!({ "max_seconds": 0.03 }), &caller);
        let output = tokio::time::timeout(Duration::from_secs(1), call)
            .await
            .unwrap_or_else(|_| panic!("{name} holds the call past its window"));

        // No head came: no status, as no route answered.
        assert_eq!(output.status(), None, "{name}");
        assert!(!output.is_error(), "{name}");
        assert_eq!(json_of(&output), json!({ "items": [], "ended": false }));
        assert_eq!(started.elapsed(), Duration::from_millis(30), "{name}");
    }
}

#[tokio::test]
async fn a_server_error_of_the_route_is_logged() {
    let tools = tools().all();
    let (log, _capture) = support::log::capture(false);

    let output = tools.call("schemes_upstream", json!({}), &nobody()).await;

    assert_eq!(output.status(), Some(StatusCode::BAD_GATEWAY));
    assert!(
        log.text()
            .contains("a tool's route answered a server error status=502"),
        "{}",
        log.text()
    );
}

#[tokio::test]
async fn a_call_in_a_handler_is_its_own_operation_in_the_log() {
    let (log, _capture) = support::log::capture(false);
    let tools = tools().all();
    // An app's own route, which calls a tool for its user.
    let chat = axum::Router::new()
        .route(
            "/chat",
            axum::routing::post(move |caller: Parts| async move {
                tools
                    .call("schemes_upstream", json!({}), &caller)
                    .await
                    .text()
                    .to_owned()
            }),
        )
        .layer(quoll::server::trace());
    let url = quoll::test::spawn(chat).await;

    let answer = reqwest::Client::new()
        .post(format!("{url}/chat"))
        .send()
        .await
        .unwrap();

    assert_eq!(answer.status(), StatusCode::OK);

    let text = log.text();
    let answered = text
        .lines()
        .find(|line| line.contains("answered status=200"))
        .unwrap_or_else(|| panic!("the chat's answer is logged: {text}"));

    assert!(answered.contains("path=\"/chat\""), "{answered}");
    assert!(!answered.contains("schemes_upstream"), "{answered}");
}

#[tokio::test]
async fn arguments_that_serde_cannot_write_say_why() {
    // A map whose keys are no strings, which JSON cannot write.
    let arguments = std::collections::HashMap::from([((1, 2), 3)]);

    let output = tools().all().call("books_get", arguments, &nobody()).await;

    assert_eq!(output.status(), None);
    assert_eq!(
        output.text(),
        "the arguments of the tool `books_get` cannot be written as JSON: key must be a string"
    );
}

#[tokio::test]
async fn an_unexposed_tool_answers_as_an_unknown_one() {
    let tools = tools().only(["Books"]).unwrap();

    let unexposed = tools.call("schemes_key", json!({}), &nobody()).await;
    let unknown = tools.call("schemes_nope", json!({}), &nobody()).await;

    assert_eq!(unexposed.text(), "Unknown tool: schemes_key");
    assert_eq!(unknown.text(), "Unknown tool: schemes_nope");
    assert_eq!(unexposed.status(), None);
    assert!(unexposed.is_error());

    // A route of bytes, which is never a tool.
    let bytes = tools
        .call("covers_cover", json!({ "id": 1 }), &nobody())
        .await;

    assert_eq!(bytes.text(), "Unknown tool: covers_cover");
}

#[tokio::test]
async fn each_schemes_credential_is_passed_on() {
    let tools = tools().all();

    let (mut key, ()) = http::Request::new(()).into_parts();

    key.headers
        .insert("x-api-key", HeaderValue::from_static("secret"));

    let output = tools.call("schemes_key", json!({}), &key).await;

    assert_eq!(output.text(), r#""ana""#);

    let (mut session, ()) = http::Request::new(()).into_parts();

    session.headers.insert(
        COOKIE,
        HeaderValue::from_static("theme=dark; session=secret"),
    );

    let output = tools
        .call("schemes_session", json!({ "body": "hi" }), &session)
        .await;

    assert_eq!(output.text(), r#""ana: hi""#);

    let output = tools.call("schemes_me", json!({}), &bearer("scoped")).await;

    assert_eq!(output.text(), r#""reader""#);

    // The scope the route needs, which `ana` does not have.
    let output = tools.call("schemes_me", json!({}), &bearer("secret")).await;

    assert_eq!(output.status(), Some(StatusCode::FORBIDDEN));
}

#[tokio::test]
async fn a_cookie_call_from_another_site_gets_the_routes_403() {
    let tools = tools().all();
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert(COOKIE, HeaderValue::from_static("session=secret"));
    caller
        .headers
        .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));

    let output = tools
        .call("schemes_session", json!({ "body": "hi" }), &caller)
        .await;

    assert_eq!(output.status(), Some(StatusCode::FORBIDDEN));

    // Without `Sec-Fetch-Site`, `Origin` is compared with `Host`, both passed on.
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert(COOKIE, HeaderValue::from_static("session=secret"));
    caller
        .headers
        .insert(HOST, HeaderValue::from_static("books.example.com"));
    caller
        .headers
        .insert(ORIGIN, HeaderValue::from_static("https://evil.example"));

    let output = tools
        .call("schemes_session", json!({ "body": "hi" }), &caller)
        .await;

    assert_eq!(output.status(), Some(StatusCode::FORBIDDEN));

    caller.headers.insert(
        ORIGIN,
        HeaderValue::from_static("https://books.example.com"),
    );

    let output = tools
        .call("schemes_session", json!({ "body": "hi" }), &caller)
        .await;

    assert_eq!(output.status(), Some(StatusCode::OK));
}

#[tokio::test]
async fn a_header_argument_wins_over_the_callers_header() {
    let tools = tools().all();
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert("x-page", HeaderValue::from_static("9"));

    let output = tools
        .call("arguments_headers", json!({ "X-Page": 4 }), &caller)
        .await;

    assert_eq!(json_of(&output)["page"], 4);

    // A header that no scheme reads is not passed on.
    let output = tools.call("arguments_headers", json!({}), &caller).await;

    assert_eq!(output.status(), Some(StatusCode::BAD_REQUEST));
}

#[tokio::test]
async fn a_stream_gives_the_items_of_its_window() {
    let tools = tools().all();
    let (none, ()) = http::Request::new(()).into_parts();

    let output = tools.call("feeds_feed", json!({ "count": 3 }), &none).await;

    assert!(!output.is_error());
    assert_eq!(
        json_of(&output),
        json!({
            "items": [
                { "id": 1, "title": "book 1" },
                { "id": 2, "title": "book 2" },
                { "id": 3, "title": "book 3" },
            ],
            "ended": true,
        })
    );

    let output = tools
        .call("feeds_lines", json!({ "count": 30, "max_items": 2 }), &none)
        .await;

    assert_eq!(json_of(&output)["items"].as_array().unwrap().len(), 2);
    assert_eq!(json_of(&output)["ended"], false);

    // The default, 20 items.
    let output = tools
        .call("feeds_feed", json!({ "count": 30 }), &none)
        .await;

    assert_eq!(json_of(&output)["items"].as_array().unwrap().len(), 20);
}

#[tokio::test]
async fn a_larger_window_than_the_ceiling_is_cut_to_it() {
    let tools = tools().all().stream_limits(5, Duration::from_secs(30));

    let output = tools
        .call(
            "feeds_feed",
            json!({ "count": 30, "max_items": 1000 }),
            &nobody(),
        )
        .await;

    assert_eq!(json_of(&output)["items"].as_array().unwrap().len(), 5);
    assert_eq!(json_of(&output)["ended"], false);
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_does_not_end_is_read_for_its_seconds() {
    let tools = tools().all();

    let output = tools
        .call("feeds_held", json!({ "max_seconds": 3 }), &nobody())
        .await;

    assert!(!output.is_error());
    assert_eq!(json_of(&output)["items"].as_array().unwrap().len(), 2);
    assert_eq!(json_of(&output)["ended"], false);
}

#[tokio::test]
async fn a_stream_that_fails_gives_its_items_and_its_problem() {
    let tools = tools().all();

    let output = tools.call("feeds_failing", json!({}), &nobody()).await;

    assert!(output.is_error());
    assert_eq!(output.status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(
        json_of(&output)["items"],
        json!([{ "id": 1, "title": "book 1" }])
    );
    assert_eq!(json_of(&output)["ended"], true);
    assert_eq!(json_of(&output)["problem"]["detail"], "the shelf is gone");

    let output = tools.call("feeds_cut", json!({}), &nobody()).await;

    assert!(output.is_error());
    assert_eq!(
        json_of(&output)["items"],
        json!([{ "id": 1, "title": "book 1" }])
    );
    assert_eq!(json_of(&output)["error"], "the stream was cut");
}

#[tokio::test]
async fn a_wrong_window_is_a_mistake_of_the_model() {
    let tools = tools().all();

    let output = tools
        .call(
            "feeds_feed",
            json!({ "count": 1, "max_items": "all" }),
            &nobody(),
        )
        .await;

    assert_eq!(output.status(), None);
    assert_eq!(output.text(), "`max_items` is not a number from 0");
}

#[test]
fn the_future_of_a_call_is_send_and_holds_nothing_it_is_given() {
    fn is_send_static<F: std::future::Future + Send + 'static>(_: F) {}

    let tools = tools().all();
    let name = String::from("books_get");
    let arguments = json!({ "id": 1 });
    let caller = bearer("secret");
    let call = tools.call(&name, &arguments, &caller);

    drop((name, arguments, caller, tools));
    is_send_static(call);
}

/// A route of bytes whose id, written in the grammar of a name, is a tool's.
mod names_of_bytes {
    use http::StatusCode;
    use quoll::Bytes;
    use quoll::tools::Tools;
    use quoll::{Response, Result};
    use serde_json::json;

    // `files_` and 58 characters: the 64 a tool's name keeps at most.
    const LONG: &str = "files_a_route_whose_operation_id_takes_every_character_of_a_name";

    quoll::api! {
        pub api Store = "/files";

        pub group Files {
            GET "/a" => créer() -> Bytes;
            GET "/b" => cr_er() -> String;
            GET "/c" => a_route_whose_operation_id_takes_every_character_of_a_name() -> Bytes;
            GET "/d" => a_route_whose_operation_id_takes_every_character_of_a_name_cut() -> String;
            GET "/e" => sanit_ze() -> Bytes;
            GET "/f" => sanitïze() -> String;
        }
    }

    #[derive(Clone)]
    struct App;

    impl FilesServer for App {
        async fn créer(&self) -> Result<Response<Bytes>> {
            Ok(Response::new(Bytes::new(Vec::new())))
        }

        async fn cr_er(&self) -> Result<Response<String>> {
            Ok(Response::new("cr_er".into()))
        }

        async fn a_route_whose_operation_id_takes_every_character_of_a_name(
            &self,
        ) -> Result<Response<Bytes>> {
            Ok(Response::new(Bytes::new(Vec::new())))
        }

        async fn a_route_whose_operation_id_takes_every_character_of_a_name_cut(
            &self,
        ) -> Result<Response<String>> {
            Ok(Response::new("long".into()))
        }

        async fn sanit_ze(&self) -> Result<Response<Bytes>> {
            Ok(Response::new(Bytes::new(Vec::new())))
        }

        async fn sanitïze(&self) -> Result<Response<String>> {
            Ok(Response::new("sanitïze".into()))
        }
    }

    fn tools() -> Tools {
        Tools::new(
            Store::openapi(),
            Store::router(StoreServices { files: App }),
        )
    }

    #[test]
    fn a_route_of_bytes_takes_no_tools_name() {
        let tools = tools()
            .only(["files_cr_er"])
            .expect("the tool of `files_cr_er` is named after its id");

        assert_eq!(super::names(&tools), ["files_cr_er"]);
    }

    #[tokio::test]
    async fn a_tool_named_as_a_route_of_bytes_is_the_tool() {
        assert_eq!(LONG.len(), 64);

        // The tool cut to 64 characters, and the tool written in the grammar of a name, each as a route of bytes's id.
        for (name, answer) in [(LONG, "long"), ("files_sanit_ze", "sanitïze")] {
            let output = tools().all().call(name, json!({}), &super::nobody()).await;

            assert_eq!(output.status(), Some(StatusCode::OK), "{}", output.text());
            assert_eq!(super::json_of(&output), json!(answer));

            let tools = tools()
                .only([name])
                .unwrap_or_else(|error| panic!("`{name}` names its tool: {error}"));

            assert_eq!(super::names(&tools), [name]);
        }
    }
}

mod refused_arguments {
    use quoll::tools::Tools;
    use quoll::{Response, Result};
    use serde_json::json;

    quoll::api! {
        pub api Shop = "/shop";

        pub group Items {
            GET "/sorted?sort[by]={by}" => sorted(#[join(",")] by: Vec<String>) -> String;
        }
    }

    #[derive(Clone)]
    struct App;

    impl ItemsServer for App {
        async fn sorted(&self, by: Vec<String>) -> Result<Response<String>> {
            Ok(Response::new(by.join(" ")))
        }
    }

    #[tokio::test]
    async fn a_refused_value_names_the_argument_the_model_wrote() {
        let tools = Tools::new(Shop::openapi(), Shop::router(ShopServices { items: App })).all();

        let output = tools
            .call(
                "items_sorted",
                json!({ "sort_by_": ["name", "price,date"] }),
                &super::nobody(),
            )
            .await;

        assert_eq!(output.status(), None);
        assert_eq!(
            output.text(),
            "the argument `sort_by_`: the value `price,date` of the query key `sort[by]` of `items_sorted` holds the \
             separator `,`: the server would read it as two values"
        );
    }
}

mod names_and_ids {
    use quoll::tools::Tools;
    use quoll::{Response, Result};

    quoll::api! {
        pub api Desk = "/desk";

        pub group Notes {
            // Its id, `notes_créer`, is written `notes_cr_er`: the next route's id, whose tool is `notes_cr_er_2`.
            GET "/a" => créer() -> String;
            GET "/b" => cr_er() -> String;
        }
    }

    #[derive(Clone)]
    struct App;

    impl NotesServer for App {
        async fn créer(&self) -> Result<Response<String>> {
            Ok(Response::new("créer".into()))
        }

        async fn cr_er(&self) -> Result<Response<String>> {
            Ok(Response::new("cr_er".into()))
        }
    }

    fn tools() -> Tools {
        Tools::new(Desk::openapi(), Desk::router(DeskServices { notes: App }))
    }

    #[test]
    fn a_name_names_one_tool_a_tools_name_first() {
        let only = |names: &[&str]| super::names(&tools().only(names).unwrap());

        assert_eq!(only(&["notes_cr_er"]), ["notes_cr_er"]);
        assert_eq!(only(&["notes_cr_er_2"]), ["notes_cr_er_2"]);
        // An operation id names its tool when no tool has it as its name.
        assert_eq!(only(&["notes_créer"]), ["notes_cr_er"]);
        assert_eq!(only(&["Notes"]), ["notes_cr_er", "notes_cr_er_2"]);
        assert_eq!(
            super::names(&tools().all().without(["notes_cr_er"]).unwrap()),
            ["notes_cr_er_2"]
        );
    }
}

mod windows {
    use std::time::Duration;

    use futures_util::StreamExt;
    use http::StatusCode;
    use http::request::Parts;
    use quoll::tools::Tools;
    use quoll::{Events, Response, Result};
    use serde_json::{Value, json};

    quoll::api! {
        pub api Board = "/board";

        pub group Ticks {
            GET "/empty" => empty() -> Events<u32>;
            GET "/held" => held() -> Events<u32>;
            GET "/fed" => fed() -> Events<u32>;
            GET "/count" => count() -> u32;
            POST "/notes" => create() -> u32;
        }
    }

    /// The times `ticks_fed` was called.
    static FED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// The notes `ticks_create` saved.
    static SAVED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[derive(Clone)]
    struct App;

    impl TicksServer for App {
        async fn empty(&self) -> Result<Response<Events<u32>>> {
            let ticks = futures_util::stream::empty();

            Ok(Response::new(Events::new(ticks)).with_status(quoll::Status::NO_CONTENT))
        }

        async fn count(&self) -> Result<Response<u32>> {
            Ok(Response::new(2))
        }

        /// Saves a note at once, as a write that needs one poll: the count of notes saved.
        async fn create(&self) -> Result<Response<u32>> {
            let saved = SAVED.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;

            Ok(Response::new(u32::try_from(saved).unwrap()))
        }

        /// One tick, counted as sent.
        async fn fed(&self) -> Result<Response<Events<u32>>> {
            FED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

            Ok(Response::new(Events::new(futures_util::stream::iter([1]))))
        }

        /// Two ticks, then nothing more.
        async fn held(&self) -> Result<Response<Events<u32>>> {
            let ticks = futures_util::stream::iter([1, 2]).chain(futures_util::stream::pending());

            Ok(Response::new(Events::new(ticks)))
        }
    }

    fn tools() -> Tools {
        Tools::new(
            Board::openapi(),
            Board::router(BoardServices { ticks: App }),
        )
        .all()
    }

    #[tokio::test]
    async fn a_window_gives_the_routes_status() {
        let output = tools()
            .call("ticks_empty", json!({}), &super::nobody())
            .await;

        assert_eq!(output.status(), Some(StatusCode::NO_CONTENT));
        assert!(!output.is_error());
    }

    #[tokio::test]
    async fn a_window_of_no_seconds_sends_nothing() {
        // Its end is the call's start: an end already past, as a deadline that has passed.
        let output = tools()
            .call("ticks_fed", json!({ "max_seconds": 0 }), &super::nobody())
            .await;

        assert_eq!(output.text(), r#"{"ended":false,"items":[]}"#);
        assert_eq!(output.status(), None);
        assert!(!output.is_error());
        assert_eq!(FED.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_head_kept_past_its_deadline_gives_the_503_at_once() {
        let (log, _capture) = super::support::log::capture(false);
        let kept = std::sync::Arc::new(std::sync::Mutex::new(None));
        // An app's route that keeps the head of its request, under a deadline of none: it has passed once the route
        // returns, which tokio lets it do, as it polls the route before its clock.
        let keeper = {
            let kept = kept.clone();

            axum::Router::new()
                .route(
                    "/keep",
                    axum::routing::post(move |caller: Parts| async move {
                        *kept.lock().unwrap() = Some(caller);
                    }),
                )
                .layer(quoll::server::timeout(Duration::ZERO))
        };
        let url = quoll::test::spawn(keeper).await;

        reqwest::Client::new()
            .post(format!("{url}/keep"))
            .send()
            .await
            .unwrap();

        let caller = kept.lock().unwrap().take().expect("the head is kept");
        let tools = tools();

        for name in ["ticks_held", "ticks_count", "ticks_create"] {
            let output = tools.call(name, json!({}), &caller).await;

            assert_eq!(
                output.status(),
                Some(StatusCode::SERVICE_UNAVAILABLE),
                "{name}"
            );
            assert!(output.is_error(), "{name}");
        }

        // No request was sent: the note is not saved, so that the model's retry writes it once. No route ran, so none
        // is logged as late.
        assert_eq!(SAVED.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!log.text().contains("ERROR"), "{}", log.text());
    }

    #[tokio::test]
    async fn a_window_in_a_handler_ends_at_its_deadline() {
        let tools = tools();
        // An app's own route, under a deadline of 300 ms, which reads a stream for up to 5 s.
        let chat = axum::Router::new()
            .route(
                "/chat",
                axum::routing::post(move |caller: Parts| async move {
                    tools
                        .call("ticks_held", json!({ "max_seconds": 5 }), &caller)
                        .await
                        .text()
                        .to_owned()
                }),
            )
            .layer(quoll::server::timeout(Duration::from_millis(300)));
        let url = quoll::test::spawn(chat).await;
        let started = std::time::Instant::now();

        let answer = reqwest::Client::new()
            .post(format!("{url}/chat"))
            .send()
            .await
            .unwrap();

        assert_eq!(answer.status(), StatusCode::OK);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );

        let window: Value = serde_json::from_str(&answer.text().await.unwrap()).unwrap();

        assert_eq!(window, json!({ "items": [1, 2], "ended": false }));
    }
}

/// A call made in a handler of a route with path parameters of its own, to a route that reads its own with axum's
/// `Path`.
mod paths_of_the_caller {
    use axum::extract::Path;
    use http::request::Parts;
    use quoll::tools::Tools;
    use serde_json::json;

    quoll::api! {
        pub api Lab = "/lab";

        pub group Echo {
            GET "/echo/{word}" => echo(word: String) -> String;
        }
    }

    /// The tools of a hand-written router whose route reads its parameter with `Path<String>`, which counts the
    /// parameters a request holds.
    fn tools() -> Tools {
        let lab = axum::Router::new().route(
            "/lab/echo/{word}",
            axum::routing::get(|Path(word): Path<String>| async move { axum::Json(word) }),
        );

        Tools::new(Lab::openapi(), lab).all()
    }

    /// The text of the tool call a handler at `/chat/{case}` makes, called at `path`.
    async fn called_from(path: &str) -> String {
        let chat = axum::Router::new().route(
            "/chat/{case}",
            axum::routing::get(|parts: Parts| async move {
                tools()
                    .call("echo_echo", json!({ "word": "hi" }), &parts)
                    .await
                    .into_text()
            }),
        );
        let url = quoll::test::spawn(chat).await;

        reqwest::get(format!("{url}{path}"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_route_reads_its_own_path_parameters_alone() {
        assert_eq!(called_from("/chat/first").await, r#""hi""#);
    }

    #[tokio::test]
    async fn a_parameter_of_the_caller_that_is_no_utf_8_reaches_no_route() {
        assert_eq!(called_from("/chat/%FF").await, r#""hi""#);
    }
}
