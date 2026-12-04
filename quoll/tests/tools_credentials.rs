//! A route's credentials come from its caller alone: no argument of the model's, whatever its shape, carries one. A
//! query struct written whole, through its flattened map, and a plain query struct each try to carry the key of the
//! route's scheme, and the route reads the caller's credential or none. A header argument cannot try: the macro
//! refuses one that a scheme of its route reads.

#![cfg(feature = "server")]

use std::collections::BTreeMap;

use http::{HeaderMap, StatusCode};
use quoll::tools::Tools;
use quoll::{Authenticate, Error, Response, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A query struct whose fields the document lists, one named as the scheme's key.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Plain {
    /// A label.
    pub a: Option<String>,
    /// A key of the struct's own, named as the scheme's.
    pub token: Option<String>,
}

/// A query struct that takes keys beside its fields: it is written whole.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Loose {
    /// A label.
    pub a: Option<String>,
    /// Any other key.
    #[serde(flatten)]
    pub extra: BTreeMap<String, String>,
}

quoll::api! {
    pub api Vault = "/vault";

    pub scheme Token = query "token";

    pub group Things {
        #[auth(Token)]
        GET "/plain" => plain(query filter: Plain) -> String;
        #[auth(Token)]
        GET "/loose" => loose(query filter: Loose) -> String;
    }
}

#[derive(Clone)]
struct App;

/// The user a credential stands for: `ana` for `secret`, `bob` for `other`.
struct User(String);

fn known(credential: &str) -> Result<User> {
    match credential {
        "secret" => Ok(User("ana".into())),
        "other" => Ok(User("bob".into())),
        _ => Err(Error::unauthorized("unknown credential")),
    }
}

impl Authenticate<Token> for App {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        known(&token)
    }
}

impl ThingsServer for App {
    async fn plain(&self, user: &User, _filter: Plain) -> Result<Response<String>> {
        Ok(Response::new(user.0.clone()))
    }

    /// The user, then the struct's other keys.
    async fn loose(&self, user: &User, filter: Loose) -> Result<Response<String>> {
        let keys: Vec<String> = filter
            .extra
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();

        Ok(Response::new(format!("{} {}", user.0, keys.join("&"))))
    }
}

fn tools() -> Tools {
    Tools::new(
        Vault::openapi(),
        Vault::router(VaultServices { things: App }),
    )
    .all()
}

/// The arguments of each tool that write the scheme's key, `secret`, where the model can write one.
fn written_keys() -> [(&'static str, Value); 2] {
    [
        ("things_plain", json!({ "a": "x", "token": "secret" })),
        (
            "things_loose",
            json!({ "filter": { "a": "x", "token": "secret" } }),
        ),
    ]
}

#[tokio::test]
async fn a_key_the_model_writes_is_no_credential() {
    let tools = tools();

    for (name, arguments) in written_keys() {
        let output = tools.call(name, arguments, &HeaderMap::new()).await;

        assert_eq!(
            output.status(),
            Some(StatusCode::UNAUTHORIZED),
            "{name}: {}",
            output.text()
        );
    }
}

#[cfg(feature = "mcp")]
mod over_mcp {
    use http::header::{ACCEPT, CONTENT_TYPE};

    use super::*;

    /// The answer of the endpoint of `url` to a `tools/call` of `name` with `arguments`, sent with `query`.
    async fn call(url: &str, query: &str, name: &str, arguments: Value) -> Value {
        let message = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        });
        let body = reqwest::Client::new()
            .post(format!("{url}/mcp?{query}"))
            .header(ACCEPT, "application/json, text/event-stream")
            .header(CONTENT_TYPE, "application/json")
            .body(message.to_string())
            .send()
            .await
            .expect("the server answers")
            .text()
            .await
            .unwrap();

        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|message| message.get("id").is_some())
            .unwrap_or_else(|| panic!("no answer in {body}"))
    }

    #[tokio::test]
    async fn the_route_reads_the_callers_key_once_not_the_models() {
        let router = Vault::router(VaultServices { things: App });
        let endpoint = tools().mcp("/mcp").expect("the endpoint is served");
        let url = quoll::test::spawn(router.merge(endpoint)).await;

        // The caller's key alone: the model's does not make it a key given twice. The struct's other keys are the
        // route's, and its map reads the caller's key, as it does over HTTP.
        let answer = call(
            &url,
            "token=other",
            "things_loose",
            json!({ "filter": { "a": "x", "page": "2", "token": "secret" } }),
        )
        .await;

        assert_eq!(answer["result"]["isError"], false, "{answer}");
        assert_eq!(
            answer["result"]["content"][0]["text"],
            r#""bob page=2&token=other""#
        );
    }
}
