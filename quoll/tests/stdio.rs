//! `Tools::stdio`: the tools of a contract served as MCP on a child process's stdin and stdout, called by rmcp's own
//! client through its pipes: the handshake and the tool list, the caller's credentials, the progress of a stream, a
//! cancelled call, an unknown tool and the end of stdin.
//!
//! The child is this test's own binary, run with `QUOLL_STDIO_TOKEN` set: its stdout carries the protocol alone, so
//! the test has no libtest harness, which would write there first, and runs its tests itself.

use std::future::Future;
use std::panic::{self, AssertUnwindSafe};
use std::pin::Pin;
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use http::header::AUTHORIZATION;
use quoll::tools::Tools;
use quoll::{Authenticate, Bearer, Error, Events, Response, Result};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, NumberOrString, ProgressNotificationParam,
    ProgressToken, RequestMetaObject,
};
use rmcp::service::{NotificationContext, RunningService, ServiceError};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, Command};
use tokio::sync::mpsc;

/// The token of the child's caller, empty for none: set, the binary is the child.
const TOKEN: &str = "QUOLL_STDIO_TOKEN";

/// What the route `hang` writes on stderr when it starts, and when its call is dropped.
const HANG_STARTED: &str = "hang: started";
const HANG_DROPPED: &str = "hang: dropped";

/// The longest a test waits for what the child does at once.
const PATIENCE: Duration = Duration::from_secs(10);

quoll::api! {
    /// The notes of a test, served over stdio.
    pub api Api = "/api";

    pub scheme Login = openid "https://accounts.example.com/.well-known/openid-configuration";

    #[auth(Bearer)]
    pub group Notes {
        /// A note of the caller, by its id.
        GET "/notes/{id}" => get(id: i64) -> String;
    }

    pub group Feeds {
        /// Notes as they come, without end.
        GET "/feed" => feed() -> Events<String>;
        /// Never answers.
        GET "/hang" => hang() -> String;
    }

    #[auth(Login)]
    pub group Account {
        /// The caller's name.
        GET "/me" => me() -> String;
    }
}

struct App;

fn known(token: &str) -> Result<String> {
    match token {
        "secret" => Ok("ana".into()),
        _ => Err(Error::unauthorized("unknown or expired token")),
    }
}

impl Authenticate<Bearer> for App {
    type Caller = String;

    async fn authenticate(&self, token: String) -> Result<String> {
        known(&token)
    }
}

impl Authenticate<Login> for App {
    type Caller = String;

    async fn authenticate(&self, token: String) -> Result<String> {
        known(&token)
    }
}

impl NotesServer for App {
    async fn get(&self, user: &String, id: i64) -> Result<Response<String>> {
        Ok(Response::new(format!("note {id} of {user}")))
    }
}

/// Writes [`HANG_DROPPED`] when the call that holds it is dropped.
struct Hanging;

impl Drop for Hanging {
    fn drop(&mut self) {
        eprintln!("{HANG_DROPPED}");
    }
}

impl FeedsServer for App {
    async fn feed(&self) -> Result<Response<Events<String>>> {
        let notes = stream::iter(1..).map(|id: i64| format!("note {id}"));

        Ok(Response::new(Events::new(notes)))
    }

    async fn hang(&self) -> Result<Response<String>> {
        let _hanging = Hanging;

        eprintln!("{HANG_STARTED}");
        std::future::pending().await
    }
}

impl AccountServer for App {
    async fn me(&self, user: &String) -> Result<Response<String>> {
        Ok(Response::new(user.clone()))
    }
}

fn router() -> axum::Router {
    Api::router(ApiServices {
        notes: App,
        feeds: App,
        account: App,
    })
}

/// The tools of the child, and of the endpoint it is compared with.
fn tools() -> Tools {
    Tools::new(Api::openapi(), router()).all()
}

/// The child: the tools on stdio, each call made with `token`, until stdin closes.
fn child(token: &str) -> ExitCode {
    let runtime = tokio::runtime::Runtime::new().expect("the child's runtime is built");
    let (mut caller, ()) = http::Request::new(()).into_parts();

    if !token.is_empty() {
        let value = format!("Bearer {token}").parse().expect("a header value");

        caller.headers.insert(AUTHORIZATION, value);
    }

    match runtime.block_on(tools().stdio(caller)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("the server failed: {error}");
            ExitCode::FAILURE
        }
    }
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

/// The child, served on stdio, and rmcp's client of it on its pipes.
struct Served {
    client: Client,
    progress: mpsc::UnboundedReceiver<ProgressNotificationParam>,
    process: Child,
    stderr: Lines<BufReader<ChildStderr>>,
}

/// Starts this binary as the child, whose caller holds `token`, empty for none.
fn start(token: &str) -> (Child, Lines<BufReader<ChildStderr>>) {
    let mut process = Command::new(std::env::current_exe().expect("the test's binary"))
        .env(TOKEN, token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("the child starts");
    let stderr = process.stderr.take().expect("the child's stderr");

    (process, BufReader::new(stderr).lines())
}

/// The child served with `token`, empty for none, and initialized by rmcp's client.
async fn serve(token: &str) -> Served {
    let (mut process, stderr) = start(token);
    let stdin = process.stdin.take().expect("the child's stdin");
    let stdout = process.stdout.take().expect("the child's stdout");
    let (progress, received) = mpsc::unbounded_channel();
    let client = Watcher { progress }
        .serve((stdout, stdin))
        .await
        .expect("the client initializes the child");

    Served {
        client,
        progress: received,
        process,
        stderr,
    }
}

type Client = RunningService<RoleClient, Watcher>;

/// Calls the tool `name` with `arguments`, through `client`.
async fn call(
    client: &Client,
    name: &str,
    arguments: Value,
) -> std::result::Result<CallToolResult, ServiceError> {
    let arguments = arguments.as_object().cloned().unwrap_or_default();

    client
        .call_tool(CallToolRequestParams::new(name.to_owned()).with_arguments(arguments))
        .await
}

impl Served {
    /// Waits for the child to write `line` on stderr.
    async fn stderr_says(&mut self, line: &str) {
        let read = async {
            while let Some(read) = self.stderr.next_line().await.expect("the child's stderr") {
                if read == line {
                    return;
                }
            }

            panic!("the child closed its stderr before `{line}`");
        };

        tokio::time::timeout(PATIENCE, read)
            .await
            .unwrap_or_else(|_| panic!("the child did not write `{line}`"));
    }

    /// Closes the child's stdin, as its client ends: the code it exits with.
    async fn close(mut self) -> std::process::ExitStatus {
        self.client.cancel().await.expect("the client ends");

        tokio::time::timeout(PATIENCE, self.process.wait())
            .await
            .expect("the child ends once its stdin closes")
            .expect("the child's status")
    }
}

/// The text of `result`'s one content block.
fn text(result: &CallToolResult) -> String {
    let value = serde_json::to_value(&result.content).unwrap();

    value[0]["text"].as_str().unwrap().to_owned()
}

async fn initialize_gives_the_instructions_and_the_tools_of_the_endpoint() {
    let served = serve("").await;
    let info = served.client.peer_info().expect("the server's info");

    assert_eq!(
        info.instructions.as_deref(),
        Some("The notes of a test, served over stdio.")
    );

    let on_stdio = served.client.list_all_tools().await.unwrap();

    // The same `Tools`, served over streamable HTTP.
    let api = router().merge(tools().mcp("/mcp").expect("the endpoint is served"));
    let url = quoll::test::spawn(api).await;
    let over_http = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "{url}/mcp"
        )))
        .await
        .expect("the client connects");
    let on_http = over_http.list_all_tools().await.unwrap();

    assert_eq!(
        serde_json::to_value(&on_stdio).unwrap(),
        serde_json::to_value(&on_http).unwrap()
    );
    assert_eq!(on_stdio.len(), 4);
    assert!(served.close().await.success());
}

async fn a_call_is_made_as_the_caller_given() {
    let served = serve("secret").await;
    let result = call(&served.client, "notes_get", json!({ "id": 3 }))
        .await
        .unwrap();

    assert_eq!(result.is_error, Some(false));
    assert_eq!(text(&result), r#""note 3 of ana""#);

    let result = call(&served.client, "account_me", json!({})).await.unwrap();

    assert_eq!(text(&result), r#""ana""#);
    assert!(served.close().await.success());
}

async fn a_caller_with_no_credential_gets_the_routes_401_and_the_server_goes_on() {
    let served = serve("").await;

    for (name, arguments) in [("notes_get", json!({ "id": 3 })), ("account_me", json!({}))] {
        let result = call(&served.client, name, arguments).await.unwrap();

        assert_eq!(result.is_error, Some(true), "{name}");
        assert!(text(&result).contains("401"), "{name}: {}", text(&result));
        // No URL to sign in at: the challenge of an openid route is HTTP's alone.
        assert!(result.meta.is_none(), "{name}");
    }

    let result = call(&served.client, "feeds_feed", json!({ "max_items": 1 }))
        .await
        .unwrap();

    assert_eq!(result.is_error, Some(false));
    assert!(served.close().await.success());
}

async fn a_stream_tool_sends_its_progress_and_stops_at_its_window() {
    let mut served = serve("").await;
    let mut meta = RequestMetaObject::default();

    meta.set_progress_token(ProgressToken(NumberOrString::Number(7)));

    let arguments = json!({ "max_items": 3 }).as_object().unwrap().clone();
    let mut request = CallToolRequestParams::new("feeds_feed").with_arguments(arguments);

    request.meta = Some(meta);

    let result = served.client.call_tool(request).await.unwrap();
    let window: Value = serde_json::from_str(&text(&result)).unwrap();

    // A stream without end, cut at its window.
    assert_eq!(
        window,
        json!({ "items": ["note 1", "note 2", "note 3"], "ended": false })
    );

    let mut seen = Vec::new();

    for _ in 0..3 {
        let notification = served
            .progress
            .recv()
            .await
            .expect("a notification per item");

        seen.push((notification.progress, notification.total));
    }

    // rmcp's client runs its handler in a task of its own for each notification, in any order.
    seen.sort_by(|a, b| a.0.total_cmp(&b.0));

    assert_eq!(seen, [(1.0, Some(3.0)), (2.0, Some(3.0)), (3.0, Some(3.0))]);
    assert!(served.close().await.success());
}

async fn a_cancelled_call_ends() {
    let mut served = serve("").await;

    {
        // rmcp's client cancels a call whose future is dropped.
        let call = call(&served.client, "feeds_hang", json!({}));
        let started = async { served.stderr.next_line().await.expect("the child's stderr") };

        tokio::select! {
            result = call => panic!("a call that never ends gave {result:?}"),
            line = started => assert_eq!(line.as_deref(), Some(HANG_STARTED)),
        }
    }

    // The route's call is dropped while stdin is still open.
    served.stderr_says(HANG_DROPPED).await;

    let result = call(&served.client, "notes_get", json!({ "id": 3 }))
        .await
        .unwrap();

    assert!(text(&result).contains("401"));
    assert!(served.close().await.success());
}

async fn an_unknown_tool_is_invalid_params() {
    let served = serve("secret").await;
    let Err(ServiceError::McpError(error)) = call(&served.client, "nope", json!({})).await else {
        panic!("an unknown tool is a protocol error");
    };

    assert_eq!(error.code.0, -32602);
    assert_eq!(error.message, "Unknown tool: nope");
    assert!(served.close().await.success());
}

async fn stdin_closed_before_initialize_ends_the_server_with_ok() {
    let (mut process, _stderr) = start("");

    drop(process.stdin.take());

    let status = tokio::time::timeout(PATIENCE, process.wait())
        .await
        .expect("the child ends once its stdin closes")
        .expect("the child's status");

    assert!(status.success());
}

type Test = fn() -> Pin<Box<dyn Future<Output = ()>>>;

macro_rules! tests {
    ($($test:ident),* $(,)?) => {
        [$((stringify!($test), (|| Box::pin($test())) as Test)),*]
    };
}

/// Runs each test whose name holds one of the arguments that are no flag, all of them with none, as libtest does.
fn main() -> ExitCode {
    if let Ok(token) = std::env::var(TOKEN) {
        return child(&token);
    }

    let tests = tests![
        initialize_gives_the_instructions_and_the_tools_of_the_endpoint,
        a_call_is_made_as_the_caller_given,
        a_caller_with_no_credential_gets_the_routes_401_and_the_server_goes_on,
        a_stream_tool_sends_its_progress_and_stops_at_its_window,
        a_cancelled_call_ends,
        an_unknown_tool_is_invalid_params,
        stdin_closed_before_initialize_ends_the_server_with_ok,
    ];
    let arguments: Vec<String> = std::env::args().skip(1).collect();

    if arguments.iter().any(|argument| argument == "--list") {
        for (name, _) in tests {
            println!("{name}: test");
        }

        return ExitCode::SUCCESS;
    }

    let filters: Vec<&String> = arguments
        .iter()
        .filter(|argument| !argument.starts_with('-'))
        .collect();
    let chosen: Vec<_> = tests
        .into_iter()
        .filter(|(name, _)| {
            filters.is_empty() || filters.iter().any(|filter| name.contains(*filter))
        })
        .collect();
    let mut failed = Vec::new();

    println!("\nrunning {} tests", chosen.len());

    for (name, test) in &chosen {
        let runtime = tokio::runtime::Runtime::new().expect("the test's runtime is built");
        let passed = panic::catch_unwind(AssertUnwindSafe(|| runtime.block_on(test()))).is_ok();

        println!("test {name} ... {}", if passed { "ok" } else { "FAILED" });

        if !passed {
            failed.push(*name);
        }
    }

    let outcome = if failed.is_empty() { "ok" } else { "FAILED" };

    println!(
        "\ntest result: {outcome}. {} passed; {} failed\n",
        chosen.len() - failed.len(),
        failed.len()
    );

    if failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(101)
    }
}
