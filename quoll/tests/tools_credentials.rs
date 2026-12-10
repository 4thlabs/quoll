//! A route's credentials come from its caller alone: no argument of the model's, whatever its shape, carries one. A
//! query struct written whole, through its flattened map, and a plain query struct each try to carry the key of the
//! route's scheme, and the route reads the caller's credential or none. The macro refuses a header argument that the
//! crate's schemes or the contract's read, but not one that an app's own scheme reads, whose header it cannot know:
//! the tool does not offer it, and a header of that name the contract fixes is replaced too. The `Origin` and
//! `Sec-Fetch-Site` that a cookie scheme's origin check reads are the caller's too, and the tool does not offer them.

#![cfg(feature = "server")]

use std::collections::BTreeMap;

use http::StatusCode;
use http::header::{COOKIE, HOST, ORIGIN};
use http::request::Parts;
use quoll::openapi::SecurityScheme;
use quoll::tools::{Format, Tools};
use quoll::{Authenticate, Error, Response, Result, Scheme, ServerScheme};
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

/// An app's own scheme, a key in `X-Signature`, whose header the macro does not know.
pub struct Signature;

impl Scheme for Signature {
    const NAME: &'static str = "Signature";
}

impl ServerScheme for Signature {
    type Credential = String;

    fn read(request: &Parts) -> Result<Option<String>> {
        let Some(value) = request.headers.get("x-signature") else {
            return Ok(None);
        };

        value
            .to_str()
            .map(|value| Some(value.to_owned()))
            .map_err(|_| Error::unauthorized("the signature is not text"))
    }

    fn openapi() -> SecurityScheme {
        SecurityScheme::header("X-Signature")
    }
}

quoll::api! {
    #[client(none)]
    pub api Vault = "/vault";

    pub scheme Token = query "token";
    pub scheme Session = cookie "session";

    pub group Things {
        #[auth(Token)]
        GET "/plain" => plain(query filter: Plain) -> String;
        #[auth(Token)]
        GET "/loose" => loose(query filter: Loose) -> String;
        #[auth(Signature)]
        POST "/signed" => signed(header("X-Signature") signature: Option<String>) -> String;
        #[auth(Signature)]
        #[header("X-Signature" = "secret")]
        POST "/fixed" => fixed() -> String;
        #[auth(Session)]
        POST "/site" => site(header("Origin") origin: Option<String>, header("Sec-Fetch-Site") site: Option<String>)
            -> String;
        POST "/echo" => echo(header("Origin") origin: Option<String>) -> String;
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

impl Authenticate<Signature> for App {
    type Caller = User;

    async fn authenticate(&self, signature: String) -> Result<User> {
        known(&signature)
    }
}

impl Authenticate<Session> for App {
    type Caller = User;

    async fn authenticate(&self, session: String) -> Result<User> {
        known(&session)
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

    async fn signed(&self, user: &User, _signature: Option<String>) -> Result<Response<String>> {
        Ok(Response::new(user.0.clone()))
    }

    async fn fixed(&self, user: &User) -> Result<Response<String>> {
        Ok(Response::new(user.0.clone()))
    }

    async fn site(
        &self,
        user: &User,
        _origin: Option<String>,
        _site: Option<String>,
    ) -> Result<Response<String>> {
        Ok(Response::new(user.0.clone()))
    }

    /// The `Origin` the route sees.
    async fn echo(&self, origin: Option<String>) -> Result<Response<String>> {
        Ok(Response::new(origin.unwrap_or_default()))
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
fn written_keys() -> [(&'static str, Value); 3] {
    [
        ("things_plain", json!({ "a": "x", "token": "secret" })),
        (
            "things_loose",
            json!({ "filter": { "a": "x", "token": "secret" } }),
        ),
        ("things_signed", json!({ "X-Signature": "secret" })),
    ]
}

#[tokio::test]
async fn a_key_the_model_writes_is_no_credential() {
    let tools = tools();

    for (name, arguments) in written_keys() {
        let output = tools.call(name, arguments).await;

        assert_eq!(
            output.status(),
            Some(StatusCode::UNAUTHORIZED),
            "{name}: {}",
            output.text()
        );
    }
}

#[tokio::test]
async fn a_scheme_header_the_contract_fixes_is_no_credential_either() {
    let output = tools().call("things_fixed", json!({})).await;

    assert_eq!(
        output.status(),
        Some(StatusCode::UNAUTHORIZED),
        "{}",
        output.text()
    );
}

#[tokio::test]
async fn a_scheme_header_the_contract_fixes_is_the_callers() {
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert("x-signature", "secret".parse().unwrap());

    let output = tools()
        .for_request(&caller)
        .call("things_fixed", json!({}))
        .await;

    assert_eq!(output.status(), Some(StatusCode::OK), "{}", output.text());
    assert_eq!(output.text(), r#""ana""#);
}

#[test]
fn a_tool_offers_no_argument_that_a_scheme_of_its_route_reads() {
    let definitions = serde_json::to_value(tools().definitions(Format::Anthropic)).unwrap();
    let properties = |name: &str| {
        let tool = definitions
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("no tool {name}"));

        tool["input_schema"]["properties"].clone()
    };

    assert_eq!(properties("things_signed"), json!({}));
    assert_eq!(properties("things_site"), json!({}));

    // `Origin` is no place of a route with no cookie scheme: the model may write it.
    assert_eq!(
        properties("things_echo")
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["Origin"]
    );
}

#[tokio::test]
async fn the_callers_header_wins_over_the_models_of_its_name() {
    let tools = tools();
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert("x-signature", "other".parse().unwrap());

    let output = tools
        .for_request(&caller)
        .call("things_signed", json!({ "X-Signature": "secret" }))
        .await;

    assert_eq!(output.status(), Some(StatusCode::OK), "{}", output.text());
    assert_eq!(output.text(), r#""bob""#);
}

/// The status of a call of the cookie route `things_site` with `arguments`, for a caller with the cookie and `headers`.
async fn site(arguments: Value, headers: &[(&'static str, &'static str)]) -> Option<StatusCode> {
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert(COOKIE, "session=secret".parse().unwrap());
    caller
        .headers
        .insert(HOST, "app.example.com".parse().unwrap());

    for (name, value) in headers {
        caller.headers.insert(*name, value.parse().unwrap());
    }

    tools()
        .for_request(&caller)
        .call("things_site", arguments)
        .await
        .status()
}

#[tokio::test]
async fn the_origin_check_of_a_cookie_route_reads_the_callers_headers() {
    let forbidden = Some(StatusCode::FORBIDDEN);
    let ok = Some(StatusCode::OK);

    // A caller from another site is refused, as over HTTP, whatever the model writes.
    let cross_site = [("sec-fetch-site", "cross-site")];

    assert_eq!(site(json!({}), &cross_site).await, forbidden);
    assert_eq!(
        site(json!({ "Sec-Fetch-Site": "same-origin" }), &cross_site).await,
        forbidden
    );
    assert_eq!(
        site(json!({ "Sec-Fetch-Site": "none" }), &cross_site).await,
        forbidden
    );

    let other_origin = [("origin", "https://evil.example.com")];

    assert_eq!(
        site(json!({ "Origin": "http://app.example.com" }), &other_origin).await,
        forbidden
    );

    // A caller from no browser passes, whatever the model writes.
    assert_eq!(
        site(json!({ "Sec-Fetch-Site": "cross-site" }), &[]).await,
        ok
    );
    assert_eq!(
        site(json!({ "Origin": "https://evil.example.com" }), &[]).await,
        ok
    );
}

#[tokio::test]
async fn a_header_argument_origin_wins_on_a_route_of_no_cookie_scheme() {
    let tools = tools();
    let (mut caller, ()) = http::Request::new(()).into_parts();

    caller
        .headers
        .insert(ORIGIN, "https://caller.example.com".parse().unwrap());

    let model = tools
        .for_request(&caller)
        .call(
            "things_echo",
            json!({ "Origin": "https://model.example.com" }),
        )
        .await;
    let callers = tools
        .for_request(&caller)
        .call("things_echo", json!({}))
        .await;

    assert_eq!(model.text(), r#""https://model.example.com""#);
    assert_eq!(callers.text(), r#""https://caller.example.com""#);
}

#[tokio::test]
async fn an_http2_callers_host_is_its_uris_authority() {
    // An HTTP/2 request names its host in its URI's authority, which its headers do not hold.
    let (caller, ()) = http::Request::builder()
        .version(http::Version::HTTP_2)
        .method("POST")
        .uri("https://app.example.com/chat")
        .header(COOKIE, "session=secret")
        .header(ORIGIN, "https://app.example.com")
        .body(())
        .unwrap()
        .into_parts();

    let output = tools()
        .for_request(&caller)
        .call("things_site", json!({}))
        .await;

    assert_eq!(output.status(), Some(StatusCode::OK), "{}", output.text());

    // A head with neither a `Host` nor an authority, as HTTP/1.0 may send: the route refuses it, as over HTTP.
    let (caller, ()) = http::Request::builder()
        .version(http::Version::HTTP_10)
        .method("POST")
        .uri("/chat")
        .header(COOKIE, "session=secret")
        .header(ORIGIN, "https://app.example.com")
        .body(())
        .unwrap()
        .into_parts();

    let output = tools()
        .for_request(&caller)
        .call("things_site", json!({}))
        .await;

    assert_eq!(output.status(), Some(StatusCode::FORBIDDEN));
}

#[tokio::test]
async fn a_query_schemes_key_comes_from_the_callers_uri() {
    let (caller, ()) = http::Request::builder()
        .uri("/chat?token=secret")
        .body(())
        .unwrap()
        .into_parts();

    let output = tools()
        .for_request(&caller)
        .call("things_plain", json!({}))
        .await;

    assert_eq!(output.status(), Some(StatusCode::OK), "{}", output.text());
    assert_eq!(output.text(), r#""ana""#);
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
