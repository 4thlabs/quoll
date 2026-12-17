//! `Tools::from_request`: a header parameter whose value is the caller's, never the model's. It is no argument of its
//! tool, and a call, made for the head that `for_request` gives or over the MCP endpoint, gives the route the caller's values of it, whatever the
//! arguments or the contract's fixed headers write there. A name that no route takes, or that a scheme reads, is
//! refused when the tools are built.

#![cfg(feature = "server")]

use http::request::Parts;
use quoll::tools::{ErrorKind, Format, Tools};
use quoll::{Response, Result, Text};
use serde_json::{Value, json};

quoll::api! {
    /// The runs of a team of agents.
    pub api Flow = "/flow";

    pub group Tasks {
        /// Reports the progress of a run.
        #[header("X-Flow-Run" = "fixed")]
        POST "/report" => report(header("X-Flow-Run") run: String, header("X-Step") step: Option<String>, text: Text)
            -> String;
        /// The state of a run, or of none.
        GET "/state" => state(header("x-flow-run") run: Option<String>) -> String;
    }
}

quoll::api! {
    /// A contract whose scheme reads a header.
    pub api Guarded = "/guarded";

    pub scheme Key = header "X-Api-Key";

    #[auth(Key)]
    pub group Keyed {
        GET "/keyed" => keyed(header("X-Note") note: Option<String>) -> String;
    }
}

struct App;

impl TasksServer for App {
    async fn report(
        &self,
        run: String,
        step: Option<String>,
        text: Text,
    ) -> Result<Response<String>> {
        Ok(Response::new(format!(
            "{run}/{}/{}",
            step.unwrap_or_default(),
            text.0
        )))
    }

    async fn state(&self, run: Option<String>) -> Result<Response<String>> {
        Ok(Response::new(run.unwrap_or_else(|| "no run".to_owned())))
    }
}

fn router() -> axum::Router {
    Flow::router(FlowServices { tasks: App })
}

fn tools() -> Tools {
    Tools::new(Flow::openapi(), router())
}

/// The head of a request that sends each header of `headers`, in order.
fn caller(headers: &[(&'static str, &'static str)]) -> Parts {
    let (mut caller, ()) = http::Request::new(()).into_parts();

    for (name, value) in headers {
        caller.headers.append(*name, value.parse().unwrap());
    }

    caller
}

/// The input schema of the tool `name` of `tools`.
fn schema(tools: &Tools, name: &str) -> Value {
    let definitions = serde_json::to_value(tools.definitions(Format::Anthropic)).unwrap();

    definitions
        .as_array()
        .unwrap()
        .iter()
        .find(|definition| definition["name"] == name)
        .unwrap_or_else(|| panic!("no tool `{name}` in {definitions}"))["input_schema"]
        .clone()
}

#[test]
fn a_header_from_the_request_is_no_argument_of_its_tool() {
    let before = tools().all();

    assert_eq!(
        schema(&before, "tasks_report")["required"],
        json!(["X-Flow-Run", "body"])
    );

    let tools = tools().all().from_request(["X-Flow-Run"]).unwrap();
    let report = schema(&tools, "tasks_report");
    let state = schema(&tools, "tasks_state");

    assert_eq!(
        report["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["X-Step", "body"]
    );
    assert_eq!(report["required"], json!(["body"]));
    // A header is named without case, as HTTP names it.
    assert_eq!(state["properties"], json!({}));
    assert!(state.get("required").is_none());
}

#[tokio::test]
async fn a_call_gives_the_route_the_callers_header_whatever_the_arguments_write() {
    let tools = tools().all().from_request(["x-flow-run"]).unwrap();
    let arguments = json!({ "body": "done", "X-Step": "tests", "X-Flow-Run": "flow-13" });

    // The contract's fixed `fixed` and the model's `flow-13` are both taken out.
    let output = tools
        .for_request(&caller(&[("x-flow-run", "flow-12")]))
        .call("tasks_report", &arguments)
        .await;

    assert!(!output.is_error(), "{}", output.text());
    assert_eq!(output.text(), r#""flow-12/tests/done""#);

    let output = tools
        .for_request(&caller(&[("X-Flow-Run", "flow-12")]))
        .call("tasks_state", json!({}))
        .await;

    assert_eq!(output.text(), r#""flow-12""#);
}

#[tokio::test]
async fn a_caller_without_the_header_gets_the_routes_own_answer() {
    let tools = tools().all().from_request(["X-Flow-Run"]).unwrap();
    let arguments = json!({ "body": "done", "X-Flow-Run": "flow-13" });

    // No fallback on the model's value nor on the contract's: the route reads a request without the header.
    let output = tools
        .for_request(&caller(&[]))
        .call("tasks_report", &arguments)
        .await;

    assert!(output.is_error());
    assert_eq!(output.status(), Some(http::StatusCode::BAD_REQUEST));

    let output = tools
        .for_request(&caller(&[]))
        .call("tasks_state", json!({}))
        .await;

    assert_eq!(output.text(), r#""no run""#);

    // A call made for no request has none either.
    let output = tools.call("tasks_state", json!({})).await;

    assert_eq!(output.text(), r#""no run""#);

    // Each of the caller's values is passed on: two are the route's to refuse, as over HTTP.
    let twice = caller(&[("x-flow-run", "flow-12"), ("x-flow-run", "flow-13")]);
    let output = tools
        .for_request(&twice)
        .call("tasks_report", &arguments)
        .await;

    assert_eq!(output.status(), Some(http::StatusCode::BAD_REQUEST));
}

#[test]
fn the_steps_keep_their_tools_and_add_their_headers() {
    let tools = tools()
        .only(["tasks_state"])
        .unwrap()
        .from_request(["X-Step"])
        .unwrap()
        .from_request(["X-Flow-Run", "X-Step"])
        .unwrap();
    let definitions = serde_json::to_value(tools.definitions(Format::Anthropic)).unwrap();

    assert_eq!(definitions.as_array().unwrap().len(), 1);
    assert_eq!(definitions[0]["input_schema"]["properties"], json!({}));

    let tools = tools.all();

    assert_eq!(
        schema(&tools, "tasks_report")["properties"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["body"]
    );
}

#[test]
fn a_header_no_route_takes_or_a_scheme_reads_is_refused() {
    let error = Tools::new(Flow::openapi(), router())
        .from_request(["X-Flow-Rnu", "Content-Type", "not a header"])
        .unwrap_err();

    assert_eq!(error.kind(), ErrorKind::InvalidHeader);
    assert_eq!(
        error.to_string(),
        "no route of the document takes a header named `X-Flow-Rnu` (did you mean `X-Flow-Run`?), `Content-Type`, \
         `not a header`"
    );

    let error = Tools::new(Guarded::openapi(), axum::Router::new())
        .from_request(["X-Note", "x-api-key"])
        .unwrap_err();

    assert_eq!(error.kind(), ErrorKind::InvalidHeader);
    assert_eq!(
        error.to_string(),
        "`x-api-key` is read by a scheme of `keyed_keyed`, whose credential a call takes from its caller already"
    );
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn the_mcp_requests_header_reaches_the_route() {
    use http::header::{ACCEPT, CONTENT_TYPE};

    let tools = tools().all().from_request(["X-Flow-Run"]).unwrap();
    let api = router().merge(tools.mcp("/mcp").unwrap());
    let url = quoll::test::spawn(api).await;
    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "tasks_report", "arguments": { "body": "done", "X-Flow-Run": "flow-13" } },
    });
    let body = reqwest::Client::new()
        .post(format!("{url}/mcp"))
        .header(ACCEPT, "application/json, text/event-stream")
        .header(CONTENT_TYPE, "application/json")
        .header("X-Flow-Run", "flow-12")
        .body(call.to_string())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let answer = body
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
        .find(|message| message.get("id").is_some())
        .unwrap_or_else(|| panic!("no answer in {body}"));

    assert_eq!(answer["result"]["isError"], false, "{answer}");
    assert_eq!(answer["result"]["content"][0]["text"], r#""flow-12//done""#);
}
