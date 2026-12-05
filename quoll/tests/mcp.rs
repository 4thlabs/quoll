//! `Tools::mcp`: the tools of a contract served as MCP on its server's router, called by rmcp's own client and by
//! hand-made requests: the tool list, the calls and their credentials, the 401 of a protected tool and the metadata
//! of RFC 9728, the `Origin` check, the deadline, the request id and the progress of a stream.

#![cfg(feature = "mcp")]

mod support {
    pub(crate) mod log;
    pub(crate) mod tools;
}

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::header::{ACCEPT, CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, ORIGIN, WWW_AUTHENTICATE};
use http::{HeaderName, HeaderValue, StatusCode};
use quoll::server;
use quoll::tools::{ErrorKind, Tools};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, NumberOrString, ProgressNotificationParam,
    ProgressToken, RequestMetaObject,
};
use rmcp::service::{NotificationContext, RunningService, ServiceError};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use support::tools::{Api, router};

fn tools() -> Tools {
    Tools::new(Api::openapi(), router())
}

/// Serves the api with `tools`'s endpoint at `/mcp`, behind `request_id` and a `timeout` of 300 ms: its URL.
async fn serve(tools: Tools) -> String {
    let api = router().merge(tools.mcp("/mcp").expect("the endpoint is served"));
    let served = server::builder()
        .with(server::request_id())
        .with(server::timeout(Duration::from_millis(300)))
        .into_router(api);

    quoll::test::spawn(served).await
}

/// A client of MCP that keeps the progress notifications it gets.
#[derive(Clone)]
struct Watcher {
    progress: mpsc::UnboundedSender<ProgressNotificationParam>,
}

impl ClientHandler for Watcher {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        let _ = self.progress.send(params);
    }
}

type Client = RunningService<RoleClient, Watcher>;

/// rmcp's client of the endpoint at `url`, with `token` as its bearer token and `headers`; and the progress it gets.
async fn client(
    url: &str,
    token: Option<&str>,
    headers: &[(&'static str, &'static str)],
) -> (Client, mpsc::UnboundedReceiver<ProgressNotificationParam>) {
    let mut config = StreamableHttpClientTransportConfig::with_uri(url.to_owned());

    if let Some(token) = token {
        config = config.auth_header(token.to_owned());
    }

    let headers: HashMap<HeaderName, HeaderValue> = headers
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            )
        })
        .collect();
    let config = config.custom_headers(headers);
    let (progress, received) = mpsc::unbounded_channel();
    let client = Watcher { progress }
        .serve(StreamableHttpClientTransport::from_config(config))
        .await
        .expect("the client connects");

    (client, received)
}

async fn call(
    client: &Client,
    name: &str,
    arguments: Value,
) -> Result<CallToolResult, ServiceError> {
    let arguments = arguments.as_object().cloned().unwrap_or_default();

    client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(arguments))
        .await
}

/// The text of `result`'s one content block.
fn text(result: &CallToolResult) -> String {
    let value = serde_json::to_value(&result.content).unwrap();

    value[0]["text"].as_str().unwrap().to_owned()
}

/// A JSON-RPC request of MCP, `method` with `params`.
fn message(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

fn initialize() -> Value {
    message(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" },
        }),
    )
}

fn tools_call(name: &str, arguments: Value) -> Value {
    message(
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

/// Posts `body` to the endpoint of `url` with `headers`, as a client of MCP writes it.
async fn post(url: &str, body: &Value, headers: &[(HeaderName, &str)]) -> reqwest::Response {
    post_at(&format!("{url}/mcp"), body, headers).await
}

/// Posts `body` to `endpoint`, the endpoint's URL with its query, with `headers`.
async fn post_at(
    endpoint: &str,
    body: &Value,
    headers: &[(HeaderName, &str)],
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(endpoint)
        .header(ACCEPT, "application/json, text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .body(body.to_string());

    for (name, value) in headers {
        request = request.header(name, *value);
    }

    request.send().await.expect("the server answers")
}

/// The JSON-RPC answer of `response`, whose body is server-sent events.
async fn answer(response: reqwest::Response) -> Value {
    let body = response.text().await.unwrap();

    body.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|message| message.get("id").is_some())
        .unwrap_or_else(|| panic!("no answer in {body}"))
}

#[tokio::test]
async fn tools_list_gives_the_exposed_tools_with_their_hints() {
    let url = serve(tools().only(["Books", "Schemes"]).unwrap()).await;
    let (client, _) = client(&format!("{url}/mcp"), None, &[]).await;

    let listed = client.list_all_tools().await.unwrap();
    let listed = serde_json::to_value(&listed).unwrap();
    let tool = |name: &str| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
            .clone()
    };

    assert_eq!(listed.as_array().unwrap().len(), 13);
    assert_eq!(
        tool("books_get")["annotations"],
        json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true })
    );
    assert_eq!(
        tool("books_remove")["annotations"],
        json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true })
    );
    // A write that is no `DELETE` says nothing of what it destroys, which MCP reads as destructive.
    assert_eq!(
        tool("books_add")["annotations"],
        json!({ "readOnlyHint": false, "idempotentHint": false })
    );
    assert_eq!(
        tool("books_replace")["annotations"],
        json!({ "readOnlyHint": false, "idempotentHint": true })
    );
    assert_eq!(
        tool("books_get")["description"],
        "A book, by its id.\n\nThe whole record, as it was last written."
    );
    assert_eq!(tool("books_get")["inputSchema"]["required"], json!(["id"]));

    // What ChatGPT reads of each route's security: its openid scheme, and whether it may go without.
    assert_eq!(
        tool("schemes_me")["_meta"]["securitySchemes"],
        json!([{ "type": "oauth2", "scopes": ["books.read"] }])
    );
    assert_eq!(
        tool("schemes_maybe")["_meta"]["securitySchemes"],
        json!([{ "type": "noauth" }, { "type": "oauth2", "scopes": [] }])
    );
    assert_eq!(
        tool("schemes_slow")["_meta"]["securitySchemes"],
        json!([{ "type": "noauth" }])
    );
    assert!(tool("books_get").get("_meta").is_none());

    let info = client.peer_info().unwrap();

    assert_eq!(info.server_info.as_ref().unwrap().name, "quoll");
    assert_eq!(
        info.instructions.as_deref(),
        Some("The books of a library.")
    );
}

#[tokio::test]
async fn a_call_reaches_the_route_with_the_mcp_requests_credential() {
    let url = serve(tools().all()).await;
    let (ana, _) = client(&format!("{url}/mcp"), Some("secret"), &[]).await;

    let result = call(&ana, "books_get", json!({ "id": 3 })).await.unwrap();

    assert_eq!(result.is_error, Some(false));
    assert_eq!(
        serde_json::from_str::<Value>(&text(&result)).unwrap(),
        json!({ "id": 3, "title": "book 3" })
    );

    // The router's own 400, as an error of the tool.
    let result = call(&ana, "books_get", json!({ "id": "x" })).await.unwrap();

    assert_eq!(result.is_error, Some(true));
    assert!(text(&result).contains("the path parameter `id` is not valid"));

    // A token the route does not take: its 401, as an error of the tool, `Bearer` being no openid scheme.
    let (stranger, _) = client(&format!("{url}/mcp"), Some("wrong"), &[]).await;
    let result = call(&stranger, "books_get", json!({ "id": 3 }))
        .await
        .unwrap();

    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        serde_json::from_str::<Value>(&text(&result)).unwrap()["status"],
        401
    );
    assert!(result.meta.is_none());
}

#[tokio::test]
async fn an_unexposed_tool_is_the_same_protocol_error_as_an_unknown_one() {
    let url = serve(tools().only(["Books"]).unwrap()).await;
    let (client, _) = client(&format!("{url}/mcp"), Some("secret"), &[]).await;

    for name in ["schemes_key", "nope"] {
        let Err(ServiceError::McpError(error)) = call(&client, name, json!({})).await else {
            panic!("{name} is a protocol error");
        };

        assert_eq!(error.code.0, -32602);
        assert_eq!(error.message, format!("Unknown tool: {name}"));
    }
}

#[tokio::test]
async fn a_query_schemes_key_is_read_from_the_mcp_url() {
    let url = serve(tools().all()).await;
    let (client, _) = client(&format!("{url}/mcp?token=secret"), None, &[]).await;

    let result = call(&client, "schemes_by_token", json!({})).await.unwrap();

    assert_eq!(text(&result), r#""ana""#);
}

#[tokio::test]
async fn a_public_host_is_served() {
    let url = serve(tools().all()).await;

    let response = post(&url, &initialize(), &[(HOST, "books.example.com")]).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        answer(response).await["result"]["serverInfo"]["name"],
        "quoll"
    );
}

#[tokio::test]
async fn a_cookie_call_from_another_site_gets_the_routes_403() {
    let url = serve(tools().all()).await;
    let body = tools_call("schemes_session", json!({ "body": "hi" }));

    let response = post(
        &url,
        &body,
        &[
            (COOKIE, "session=secret"),
            (HeaderName::from_static("sec-fetch-site"), "cross-site"),
        ],
    )
    .await;
    let answer = answer(response).await;

    assert_eq!(answer["result"]["isError"], true);
    assert!(
        answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("the request comes from another origin")
    );

    let response = post(&url, &body, &[(COOKIE, "session=secret")]).await;

    assert_eq!(
        crate::answer(response).await["result"]["content"][0]["text"],
        r#""ana: hi""#
    );
}

#[tokio::test]
async fn a_protected_call_with_no_credential_answers_401_with_its_challenge() {
    let url = serve(tools().all()).await;
    let metadata = format!("{url}/.well-known/oauth-protected-resource/mcp");

    let response = post(&url, &tools_call("schemes_me", json!({})), &[]).await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()[WWW_AUTHENTICATE],
        format!(r#"Bearer resource_metadata="{metadata}", scope="books.read""#).as_str()
    );
    assert_eq!(response.headers()[CONTENT_TYPE], "application/problem+json");

    // With a credential, even one the route refuses, the call goes on to the route.
    let response = post(
        &url,
        &tools_call("schemes_me", json!({})),
        &[(http::header::AUTHORIZATION, "Bearer scoped")],
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        answer(response).await["result"]["content"][0]["text"],
        r#""reader""#
    );

    // Everything else passes: the handshake, the list, a public tool and a tool of another scheme.
    for body in [
        initialize(),
        message("tools/list", json!({})),
        tools_call("schemes_maybe", json!({})),
        tools_call("schemes_key", json!({})),
    ] {
        let response = post(&url, &body, &[]).await;

        assert_eq!(response.status(), StatusCode::OK, "{body}");
    }
}

#[tokio::test]
async fn a_protected_call_whose_head_rmcp_refuses_gets_rmcps_answer_before_the_401() {
    let url = serve(tools().all()).await;
    let body = tools_call("schemes_me", json!({})).to_string();
    let status = |accept: &'static str, content_type: &'static str| {
        let request = reqwest::Client::new()
            .post(format!("{url}/mcp"))
            .header(ACCEPT, accept)
            .header(CONTENT_TYPE, content_type)
            .body(body.clone());

        async move { request.send().await.expect("the server answers").status() }
    };
    let both = "application/json, text/event-stream";

    // Signed in, the client would get these all the same.
    assert_eq!(
        status("application/json", "application/json").await,
        StatusCode::NOT_ACCEPTABLE
    );
    assert_eq!(
        status(both, "text/plain").await,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        status(both, "application/json").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_credential_the_routes_scheme_reads_as_none_gets_the_401() {
    let url = serve(tools().all()).await;
    let call = tools_call("schemes_either", json!({}));

    // `Basic` is no token of the openid scheme, and an empty cookie is none, as the route reads them.
    for (name, value) in [
        (http::header::AUTHORIZATION, "Basic YW5hOnB3"),
        (COOKIE, "session="),
    ] {
        let response = post(&url, &call, &[(name.clone(), value)]).await;

        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{name}: {value}"
        );
    }

    // A query key read decoded, as the route reads it.
    let response = post_at(&format!("{url}/mcp?%74oken=secret"), &call, &[]).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        answer(response).await["result"]["content"][0]["text"],
        r#""ana""#
    );
}

#[tokio::test]
async fn a_query_key_the_scheme_refuses_reaches_the_route_as_written() {
    let url = serve(tools().all()).await;
    let call = tools_call("schemes_either", json!({}));

    // The route gives its own answer, as it does over HTTP, not the one of a request with no key.
    // A key given twice is refused even when both values are one: the gate and the route read every pair.
    for (query, refusal) in [
        ("token=a&token=b", "more than once"),
        ("token=secret&token=secret", "more than once"),
        ("token=", "empty"),
    ] {
        let response = post_at(&format!("{url}/mcp?{query}"), &call, &[]).await;
        let result = answer(response).await;
        let text = result["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();

        assert_eq!(result["result"]["isError"], true, "{query}");
        assert!(text.contains(refusal), "{query}: {text}");
    }
}

#[tokio::test]
async fn a_query_key_goes_to_the_routes_of_its_scheme_alone() {
    let url = serve(tools().all()).await;

    // A public route whose query struct refuses a key it does not name never sees the credential.
    let strict = post_at(
        &format!("{url}/mcp?token=secret"),
        &tools_call("arguments_strict", json!({ "a": "x" })),
        &[],
    )
    .await;
    let strict = answer(strict).await;

    assert_eq!(strict["result"]["isError"], false, "{strict}");
    assert_eq!(strict["result"]["content"][0]["text"], r#""x""#);
}

#[tokio::test]
async fn the_route_of_a_request_with_no_host_gets_its_authority() {
    let url = serve(tools().all()).await;
    let authority = url.trim_start_matches("http://");
    let body = tools_call("schemes_session", json!({ "body": "hi" })).to_string();
    // An absolute URI and no `Host`, as hyper gives a request of HTTP/2: the cookie route's origin check reads the
    // authority as the host the page called.
    let request = format!(
        "POST {url}/mcp HTTP/1.1\r\n\
         accept: application/json, text/event-stream\r\n\
         content-type: application/json\r\n\
         cookie: session=secret\r\n\
         origin: {url}\r\n\
         content-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
    let mut response = String::new();

    tokio::io::AsyncWriteExt::write_all(&mut stream, request.as_bytes())
        .await
        .unwrap();
    tokio::io::AsyncReadExt::read_to_string(&mut stream, &mut response)
        .await
        .unwrap();

    assert!(response.contains(r#"\"ana: hi\""#), "{response}");
}

#[tokio::test]
async fn only_a_request_of_tools_call_gets_the_401() {
    let url = serve(tools().all()).await;
    let mut notification = tools_call("schemes_me", json!({}));

    notification.as_object_mut().unwrap().remove("id");

    let mut null_id = tools_call("schemes_me", json!({}));
    let mut float_id = tools_call("schemes_me", json!({}));

    null_id["id"] = Value::Null;
    float_id["id"] = json!(1.5);

    for body in [
        json!([tools_call("schemes_me", json!({}))]),
        notification,
        null_id,
        float_id,
    ] {
        let response = post(&url, &body, &[]).await;

        assert_ne!(response.status(), StatusCode::UNAUTHORIZED, "{body}");
    }
}

#[tokio::test]
async fn a_request_past_its_limit_is_413() {
    let url = serve(tools().all()).await;
    let text = "x".repeat(5 * 1024 * 1024);

    let response = post(
        &url,
        &tools_call("schemes_me", json!({ "padding": text })),
        &[],
    )
    .await;

    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

/// The first line of the answer to a chunked MCP request of `body`, which has no `Content-Length`, that layer refusing
/// it before the endpoint reads it, to the endpoint of `tools` behind `server::body_limit(1024)`.
async fn chunked_under_a_limit(tools: Tools, body: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let api = router().merge(tools.mcp("/mcp").expect("the endpoint is served"));
    let served = server::builder()
        .with(server::body_limit(1024))
        .into_router(api);
    let url = quoll::test::spawn(served).await;
    let address = url.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAccept: application/json, text/event-stream\r\n\
         Content-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
         {:x}\r\n{body}\r\n0\r\n\r\n",
        body.len()
    );

    stream.write_all(request.as_bytes()).await.unwrap();

    let mut answer = String::new();

    stream.read_to_string(&mut answer).await.unwrap();
    answer.lines().next().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn the_endpoint_reads_no_more_than_the_servers_body_limit() {
    let padded = |name: &str| tools_call(name, json!({ "padding": "x".repeat(2048) })).to_string();

    // With the gate of an openid scheme, and with none: one bound, before rmcp reads.
    assert_eq!(
        chunked_under_a_limit(tools().all(), &padded("schemes_me")).await,
        "HTTP/1.1 413 Payload Too Large"
    );
    assert_eq!(
        chunked_under_a_limit(tools().only(["Books"]).unwrap(), &padded("books_get")).await,
        "HTTP/1.1 413 Payload Too Large"
    );
}

#[tokio::test]
async fn the_route_sees_its_own_matched_path() {
    let matched = Arc::new(Mutex::new(Vec::new()));
    let probe = {
        let matched = matched.clone();

        axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let matched = matched.clone();

                async move {
                    if let Some(path) = request.extensions().get::<axum::extract::MatchedPath>() {
                        matched.lock().unwrap().push(path.as_str().to_owned());
                    }

                    if let Some(uri) = request.extensions().get::<axum::extract::OriginalUri>() {
                        matched.lock().unwrap().push(uri.path().to_owned());
                    }

                    if let Some(nested) = request.extensions().get::<axum::extract::NestedPath>() {
                        matched
                            .lock()
                            .unwrap()
                            .push(format!("nested {}", nested.as_str()));
                    }

                    next.run(request).await
                }
            },
        )
    };
    let api = router().layer(probe);
    let tools = Tools::new(Api::openapi(), api.clone()).all();
    // The app nests the endpoint: the route's request is not nested, whatever the MCP request was.
    let app = axum::Router::new().nest("/{tenant}", api.merge(tools.mcp("/mcp").unwrap()));
    let url = quoll::test::spawn(app).await;
    let (client, _) = client(&format!("{url}/acme/mcp"), None, &[]).await;

    call(&client, "schemes_request_id", json!({}))
        .await
        .unwrap();

    assert_eq!(
        matched.lock().unwrap().as_slice(),
        ["/api/request-id", "/api/request-id"]
    );
}

#[tokio::test]
async fn an_expired_token_on_an_openid_route_carries_its_challenge_for_chatgpt() {
    let url = serve(tools().all()).await;
    let (client, _) = client(&format!("{url}/mcp"), Some("expired"), &[]).await;

    let result = call(&client, "schemes_me", json!({})).await.unwrap();
    let meta = serde_json::to_value(result.meta.unwrap()).unwrap();

    assert_eq!(result.is_error, Some(true));
    assert_eq!(
        meta["mcp/www_authenticate"],
        json!([format!(
            r#"Bearer resource_metadata="{url}/.well-known/oauth-protected-resource/mcp", scope="books.read""#
        )])
    );
}

#[tokio::test]
async fn the_metadata_document_names_the_issuer_and_the_scopes() {
    let url = serve(tools().all()).await;

    let response = reqwest::get(format!("{url}/.well-known/oauth-protected-resource/mcp"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({
            "resource": format!("{url}/mcp"),
            "authorization_servers": ["https://accounts.example.com"],
            "scopes_supported": ["books.read"],
            "bearer_methods_supported": ["header"],
            "resource_name": "quoll",
        })
    );

    // From a public host, its URL is https.
    let response = reqwest::Client::new()
        .get(format!("{url}/.well-known/oauth-protected-resource/mcp"))
        .header(HOST, "books.example.com")
        .header("x-forwarded-proto", "http")
        .send()
        .await
        .unwrap();

    assert_eq!(
        response.json::<Value>().await.unwrap()["resource"],
        "https://books.example.com/mcp"
    );
}

#[tokio::test]
async fn the_metadata_of_a_path_is_at_the_well_known_uri_built_from_it() {
    // RFC 9728, section 3.1: the well-known path goes between the host and the resource's path, as it is written; the
    // slash of a resource with no path is removed.
    for (path, metadata) in [
        ("/mcp/", "/.well-known/oauth-protected-resource/mcp/"),
        ("/", "/.well-known/oauth-protected-resource"),
    ] {
        let api = router().merge(tools().all().mcp(path).expect("the endpoint is served"));
        let url = quoll::test::spawn(api).await;

        let response = reqwest::get(format!("{url}{metadata}")).await.unwrap();

        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            response.json::<Value>().await.unwrap()["resource"],
            format!("{url}{path}")
        );

        let response = post_at(
            &format!("{url}{path}"),
            &tools_call("schemes_me", json!({})),
            &[],
        )
        .await;

        assert_eq!(
            response.headers()[WWW_AUTHENTICATE],
            format!(r#"Bearer resource_metadata="{url}{metadata}", scope="books.read""#).as_str()
        );
    }
}

#[tokio::test]
async fn no_openid_route_exposed_serves_no_metadata_and_no_401() {
    let url = serve(tools().only(["Books"]).unwrap()).await;

    let response = reqwest::get(format!("{url}/.well-known/oauth-protected-resource/mcp"))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = post(&url, &tools_call("books_get", json!({ "id": 1 })), &[]).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(answer(response).await["result"]["isError"], true);
}

mod no_issuer {
    quoll::api! {
        pub api Api = "/api";

        pub scheme Login = openid "https://accounts.example.com";

        pub group Me {
            #[auth(Login)]
            GET "/me" => me() -> String;
            GET "/health" => health() -> String;
        }
    }

    pub struct App;

    impl quoll::Authenticate<Login> for App {
        type Caller = String;

        async fn authenticate(&self, token: String) -> quoll::Result<String> {
            Ok(token)
        }
    }

    impl MeServer for App {
        async fn me(&self, user: &String) -> quoll::Result<quoll::Response<String>> {
            Ok(quoll::Response::new(user.clone()))
        }

        async fn health(&self) -> quoll::Result<quoll::Response<String>> {
            Ok(quoll::Response::new("ok".into()))
        }
    }
}

#[test]
fn an_openid_scheme_with_no_issuer_is_refused_when_a_route_of_it_is_exposed() {
    let tools = Tools::new(
        no_issuer::Api::openapi(),
        no_issuer::Api::router(no_issuer::ApiServices { me: no_issuer::App }),
    );

    let error = tools.clone().all().mcp("/mcp").unwrap_err();

    assert_eq!(error.kind(), ErrorKind::NoIssuer);
    assert_eq!(
        error.to_string(),
        "the openid scheme `Login` gives `https://accounts.example.com` as its discovery URL, which does not end in \
         `/.well-known/openid-configuration`: write the provider's discovery URL, the issuer followed by that suffix"
    );

    // The scheme of no exposed route gives no metadata, and is not read.
    assert!(tools.only(["me_health"]).unwrap().mcp("/mcp").is_ok());
}

#[test]
fn a_path_the_router_cannot_serve_is_an_error() {
    for path in ["mcp", "", "/{tenant}/mcp"] {
        let error = tools().all().mcp(path).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::InvalidPath, "{path}");
    }
}

#[tokio::test]
async fn a_slow_route_answers_the_503_of_the_deadline_as_an_error_of_the_tool() {
    let url = serve(tools().all()).await;
    let (client, _) = client(&format!("{url}/mcp"), None, &[]).await;

    let result = call(&client, "schemes_slow", json!({})).await.unwrap();
    let problem: Value = serde_json::from_str(&text(&result)).unwrap();

    assert_eq!(result.is_error, Some(true));
    assert_eq!(problem["status"], 503);
    assert_eq!(
        problem["detail"],
        "the server took longer than 300ms to answer"
    );
}

#[tokio::test]
async fn a_tools_deadline_counts_from_the_mcp_requests_start() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let api = router().merge(tools().all().mcp("/mcp").expect("the endpoint is served"));
    let served = server::builder()
        .with(server::timeout(Duration::from_secs(1)))
        .into_router(api);
    let url = quoll::test::spawn(served).await;
    let address = url.trim_start_matches("http://");
    let body = tools_call("schemes_slow", json!({})).to_string();
    let started = std::time::Instant::now();
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();

    // The client sends its body 900 ms after its head, which the endpoint reads whole before the call.
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {address}\r\nAccept: application/json, text/event-stream\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );

    stream.write_all(head.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    stream.write_all(body.as_bytes()).await.unwrap();

    let mut answer = Vec::new();
    let mut buffer = [0; 4096];

    while !String::from_utf8_lossy(&answer).contains("isError") {
        let read = stream.read(&mut buffer).await.unwrap();

        assert!(read > 0, "{}", String::from_utf8_lossy(&answer));
        answer.extend_from_slice(&buffer[..read]);
    }

    // The route's 503 comes at the request's deadline, 1 s from its start, not at 1.9 s, 1 s from the call's.
    assert!(String::from_utf8_lossy(&answer).contains("503"));
    assert!(
        started.elapsed() < Duration::from_millis(1600),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_tools_route_logs_in_the_mcp_requests_span() {
    // rmcp spawns a task per stateless request, in a span made in the MCP request's: the route logs in it.
    let (log, _capture) = support::log::capture(false);
    let api = router()
        .merge(tools().all().mcp("/mcp").expect("the endpoint is served"))
        .layer(server::trace())
        .layer(server::request_id());
    let url = quoll::test::spawn(api).await;
    let response = post_at(
        &format!("{url}/mcp"),
        &tools_call("schemes_upstream", json!({})),
        &[(HeaderName::from_static("x-request-id"), "mcp-1")],
    )
    .await;
    let result = answer(response).await;

    assert_eq!(result["result"]["isError"], true, "{result}");

    let text = log.text();
    let logged = text
        .lines()
        .find(|line| line.contains("a tool's route answered a server error"))
        .unwrap_or_else(|| panic!("the route's error is logged: {text}"));

    assert!(logged.contains("path=\"/mcp\""), "{logged}");
    assert!(logged.contains("request_id=mcp-1"), "{logged}");
}

#[tokio::test]
async fn a_tools_503_names_the_deadline_that_ends_it() {
    // A layer of 1 s, then 500 ms later one of 800 ms: the first ends the call, at 1 s, before the second, at 1.3 s.
    let delay = axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            next.run(request).await
        },
    );
    let api = router()
        .merge(tools().all().mcp("/mcp").expect("the endpoint is served"))
        .layer(server::timeout(Duration::from_millis(800)))
        .layer(delay)
        .layer(server::timeout(Duration::from_secs(1)));
    let url = quoll::test::spawn(api).await;
    let response = post_at(
        &format!("{url}/mcp"),
        &tools_call("schemes_slow", json!({})),
        &[],
    )
    .await;
    let result = answer(response).await;
    let text = result["result"]["content"][0]["text"].as_str().unwrap();

    assert_eq!(result["result"]["isError"], true, "{result}");
    assert!(text.contains("longer than 1s"), "{text}");
}

#[tokio::test]
async fn an_endpoint_nested_under_a_parameter_gives_the_route_its_own_path() {
    // The app nests its api and the endpoint under `/{id}`: the route of `books_get` reads its own `id`, not the
    // nest's, though axum adds the nest's parameters to the route's.
    let api = router().merge(tools().all().mcp("/mcp").expect("the endpoint is served"));
    let url = quoll::test::spawn(axum::Router::new().nest("/{id}", api)).await;
    let response = post_at(
        &format!("{url}/7/mcp"),
        &tools_call("books_get", json!({ "id": 1 })),
        &[(http::header::AUTHORIZATION, "Bearer secret")],
    )
    .await;
    let result = answer(response).await;

    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_eq!(
        serde_json::from_str::<Value>(result["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()["id"],
        1
    );
}

#[tokio::test]
async fn the_route_reads_the_id_of_the_mcp_request() {
    let url = serve(tools().all()).await;
    let (client, _) = client(&format!("{url}/mcp"), None, &[("x-request-id", "abc-123")]).await;

    let result = call(&client, "schemes_request_id", json!({}))
        .await
        .unwrap();

    assert_eq!(text(&result), r#""abc-123""#);
}

#[tokio::test]
async fn a_stream_tool_sends_a_progress_notification_per_item() {
    let url = serve(tools().all()).await;
    let (client, mut progress) = client(&format!("{url}/mcp"), None, &[]).await;
    let mut meta = RequestMetaObject::default();

    meta.set_progress_token(ProgressToken(NumberOrString::Number(7)));

    let mut request = CallToolRequestParams::new("feeds_feed").with_arguments(
        json!({ "count": 3, "max_items": 5 })
            .as_object()
            .unwrap()
            .clone(),
    );

    request.meta = Some(meta);

    let result = client.call_tool(request).await.unwrap();
    let window: Value = serde_json::from_str(&text(&result)).unwrap();

    assert_eq!(window["items"].as_array().unwrap().len(), 3);
    assert_eq!(window["ended"], true);

    // rmcp's client numbers the request's token itself, the same for each notification.
    let mut seen = Vec::new();

    for _ in 0..3 {
        let notification = progress.recv().await.expect("a notification per item");

        seen.push((notification.progress, notification.total));
    }

    assert_eq!(seen, [(1.0, Some(5.0)), (2.0, Some(5.0)), (3.0, Some(5.0))]);
}

#[tokio::test]
async fn a_stream_whose_head_never_comes_gives_its_window_not_the_deadline() {
    // The endpoint's deadline is 300 ms, and the window 50 ms: the window bounds the whole call, its head included.
    let url = serve(tools().all()).await;
    let started = std::time::Instant::now();
    let call = async {
        let body = tools_call("feeds_stuck", json!({ "max_seconds": 0.05 }));

        answer(post(&url, &body, &[]).await).await
    };
    let result = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("the call ends");

    assert!(
        started.elapsed() < Duration::from_millis(250),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_eq!(
        result["result"]["content"][0]["text"],
        r#"{"ended":false,"items":[]}"#
    );
}

#[tokio::test]
async fn no_origin_is_checked_by_default() {
    let url = serve(tools().all()).await;

    let response = post(&url, &initialize(), &[(ORIGIN, "https://evil.example")]).await;

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_origin_the_app_does_not_list_gets_a_403_problem() {
    let tools = tools()
        .all()
        .allowed_origins(["https://claude.ai"])
        .unwrap();
    let url = serve(tools).await;

    for origin in [None, Some("https://claude.ai")] {
        let headers: Vec<(HeaderName, &str)> =
            origin.map(|origin| (ORIGIN, origin)).into_iter().collect();
        let response = post(&url, &initialize(), &headers).await;

        assert_eq!(response.status(), StatusCode::OK, "{origin:?}");
    }

    for origin in ["https://claude.ai:8443", "null", "https://evil.example"] {
        let response = post(&url, &initialize(), &[(ORIGIN, origin)]).await;

        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(response.headers()[CONTENT_TYPE], "application/problem+json");
        assert_eq!(
            response.json::<Value>().await.unwrap()["detail"],
            format!("the origin `{origin}` is not allowed to call this MCP endpoint")
        );
    }

    // Before the 401 of a protected tool.
    let response = post(
        &url,
        &tools_call("schemes_me", json!({})),
        &[(ORIGIN, "https://evil.example")],
    )
    .await;

    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // The metadata is read by any page.
    let response = reqwest::Client::new()
        .get(format!("{url}/.well-known/oauth-protected-resource/mcp"))
        .header(ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn an_empty_list_of_origins_refuses_every_browser() {
    let tools = tools().all().allowed_origins(Vec::<&str>::new()).unwrap();
    let url = serve(tools).await;

    let response = post(&url, &initialize(), &[(ORIGIN, "https://claude.ai")]).await;

    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = post(&url, &initialize(), &[]).await;

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_pattern_of_subdomains_lets_in_the_subdomains_alone() {
    let tools = tools()
        .all()
        .allowed_origins(["https://*.example.com"])
        .unwrap();
    let url = serve(tools).await;

    for origin in ["https://app.example.com", "https://a.b.example.com"] {
        let response = post(&url, &initialize(), &[(ORIGIN, origin)]).await;

        assert_eq!(response.status(), StatusCode::OK, "{origin}");
    }

    for origin in [
        "https://example.com",
        "https://app.example.com.evil.example",
        "https://appexample.com",
        "https://evil-example.com",
        "http://app.example.com",
        "https://app.example.com:8443",
    ] {
        let response = post(&url, &initialize(), &[(ORIGIN, origin)]).await;

        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
    }
}

#[test]
fn an_origin_that_is_not_one_is_refused_at_start_up() {
    for origin in [
        "https://claude.ai/",
        "*",
        "claude.ai",
        "https://app-*.example.com",
        "https://*.com",
    ] {
        let error = tools().all().allowed_origins([origin]).unwrap_err();

        assert_eq!(error.origin(), origin);
    }
}
