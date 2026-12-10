//! Whom a tool call is made for: no one, or the request that `Tools::for_request` gives.

#![cfg(feature = "mcp")]

use quoll::tools::{ErrorKind, Tools};
use quoll::{Response, Result};

quoll::api! {
    #[client(none)]
    pub api Lab = "/lab";

    pub group Notes {
        /// A note for everyone.
        GET "/open" => open() -> String;
    }
}

struct App;

impl NotesServer for App {
    async fn open(&self) -> Result<Response<String>> {
        Ok(Response::new("for everyone".into()))
    }
}

#[test]
fn the_mcp_endpoint_refuses_tools_given_a_request() {
    let tools = Tools::new(Lab::openapi(), Lab::router(LabServices { notes: App })).all();
    let (request, ()) = http::Request::new(()).into_parts();

    let error = tools.for_request(&request).mcp("/mcp").unwrap_err();

    assert_eq!(error.kind(), ErrorKind::HasCaller);
    assert!(error.to_string().contains("given a caller"), "{error}");

    // The tools it was given on have none.
    assert!(tools.mcp("/mcp").is_ok());
}
