//! The request a tool call sends is the one the contract's own client sends for the same values: both are written by
//! one writer. Each route kind, every body and every result, is called through the typed client and through
//! `Tools::call` into a router that records what it receives, and the two requests are compared.

#![cfg(all(feature = "server", feature = "client"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::Request;
use http::header::AUTHORIZATION;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use quoll::tools::Tools;
use quoll::{Accepted, Created, Events, Form, JsonLines, Text, client, test};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// An item of the shop.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    /// Its name.
    pub name: String,
    /// How many are left.
    pub count: Option<u32>,
}

/// A query struct, its fields in the order the document sorts them.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Filter {
    /// The label of the items.
    pub label: Option<String>,
    /// The page.
    pub page: Option<u32>,
}

/// A query struct that takes keys beside its fields, which the document cannot list.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Loose {
    /// The label of the items.
    pub label: Option<String>,
    /// Any other key.
    #[serde(flatten)]
    pub extra: BTreeMap<String, String>,
}

quoll::api! {
    /// A shop.
    #[header("X-Api-Version" = "2")]
    pub api Shop = "/shop";

    pub scheme Key = header "X-Api-Key";

    pub group Items {
        GET "/items/{id}/names/{name}?q={q}&page={page}&tag={tags}"
            => get(id: i64, name: String, q: Option<String>, page: Option<u32>, tags: Vec<String>) -> Item;
        GET "/joined?labels={labels}&ids={ids}&words={words}"
            => joined(#[join(",")] labels: Vec<String>, #[join("|")] ids: Vec<u32>, #[join(" ")] words: Vec<String>)
            -> Vec<Item>;
        GET "/search" => search(query filter: Filter) -> Vec<Item>;
        GET "/loose" => loose(query filter: Loose) -> Vec<Item>;
        GET "/cased?id={lower}&ID={upper}" => cased(lower: u32, upper: Option<String>) -> Item;
        GET "/paged" => paged(header("X-Page") page: u32, header("X-Note") note: Option<String>) -> Text;
        POST "/items" => add(item: Item) -> Created<Item>;
        #[body("kind" = "a")]
        POST "/kinds" => kind(item: Item) -> Accepted<Item>;
        #[header("Content-Type" = "application/json; charset=utf-8")]
        #[header("X-Route" = "patch")]
        PATCH "/items" => patch(item: Option<Item>) -> Item;
        #[body("kind" = "b")]
        POST "/forms" => form(item: Form<Item>);
        PUT "/notes/{id}" => note(id: i64, text: Text) -> Text;
        DELETE "/items/{id}" => remove(id: i64);
        GET "/events" => events() -> Events<Item>;
        GET "/lines" => lines() -> JsonLines<Item>;
        #[auth(Key)]
        GET "/keyed" => keyed() -> Item;
    }
}

/// A request as the recorder received it: its method, its path and query, the headers the contract writes, and its
/// body, a JSON one written again with its keys sorted.
type Recorded = (String, String, BTreeMap<String, Vec<String>>, Vec<u8>);

/// The headers of a request that the transport writes, not the contract: left out of a comparison.
const TRANSPORT: [&str; 5] = [
    "host",
    "content-length",
    "user-agent",
    "accept-encoding",
    "connection",
];

/// A router that records each request it receives and answers 204.
fn recorder() -> (axum::Router, Arc<Mutex<Vec<Recorded>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&recorded);
    let router = axum::Router::new().fallback(move |request: Request| {
        let kept = Arc::clone(&kept);

        async move {
            let (parts, body) = request.into_parts();
            let body: Bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let mut headers: BTreeMap<String, Vec<String>> = BTreeMap::new();

            for (name, value) in &parts.headers {
                // reqwest asks for anything when the route asks for nothing.
                let any = name == "accept" && value == "*/*";

                if !TRANSPORT.contains(&name.as_str()) && !any {
                    headers
                        .entry(name.as_str().to_owned())
                        .or_default()
                        .push(value.to_str().unwrap().to_owned());
                }
            }

            let uri = parts.uri.path_and_query().unwrap().as_str().to_owned();
            // A JSON body as the value it holds: the order of an object's keys is the model's, which serde_json sorts,
            // and the route reads the same value whatever it is.
            let json = headers
                .get("content-type")
                .is_some_and(|types| types[0].starts_with("application/json"));
            let body = match json {
                true => serde_json::from_slice::<Value>(&body)
                    .unwrap()
                    .to_string()
                    .into_bytes(),
                false => body.to_vec(),
            };

            kept.lock()
                .unwrap()
                .push((parts.method.to_string(), uri, headers, body));

            StatusCode::NO_CONTENT
        }
    });

    (router, recorded)
}

/// The one request `recorded` holds, taken.
fn taken(recorded: &Mutex<Vec<Recorded>>, what: &str) -> Recorded {
    let mut recorded = recorded.lock().unwrap();

    assert_eq!(recorded.len(), 1, "one request of {what}");
    recorded.remove(0)
}

fn item() -> Item {
    Item {
        name: "milk & jar".into(),
        count: Some(3),
    }
}

#[tokio::test]
async fn a_tool_call_sends_the_request_of_the_contracts_client() {
    let (router, recorded) = recorder();
    let url = test::spawn(router.clone()).await;
    let shop = client::builder()
        .with(client::key::<Key>("k-1"))
        .build::<Shop>(&url)
        .unwrap();
    let tools = Tools::new(Shop::openapi(), router).all();
    let mut caller = HeaderMap::new();

    caller.insert(
        HeaderName::from_static("x-api-key"),
        HeaderValue::from_static("k-1"),
    );
    // No route takes a bearer token: none gets it.
    caller.insert(AUTHORIZATION, HeaderValue::from_static("Bearer other"));

    let items = shop.items();
    let calls: Vec<(&str, Value)> = vec![
        (
            "items_get",
            json!({ "id": 3, "name": "a b/c", "q": "x+y", "tag": ["p", "q&r"] }),
        ),
        (
            "items_joined",
            json!({ "labels": ["bug", "a b"], "ids": [1, 2], "words": ["x+y", "z"] }),
        ),
        ("items_search", json!({ "label": "new", "page": 2 })),
        (
            "items_loose",
            json!({ "filter": { "label": "a", "x": "1" } }),
        ),
        ("items_paged", json!({ "X-Page": 7 })),
        (
            "items_add",
            json!({ "body": { "name": "milk & jar", "count": 3 } }),
        ),
        (
            "items_kind",
            json!({ "body": { "name": "milk & jar", "count": 3 } }),
        ),
        (
            "items_patch",
            json!({ "body": { "name": "milk & jar", "count": 3 } }),
        ),
        ("items_patch", json!({ "body": null })),
        (
            "items_form",
            json!({ "body": { "name": "milk & jar", "count": null } }),
        ),
        ("items_note", json!({ "id": 4, "body": "a note" })),
        ("items_remove", json!({ "id": 5 })),
        ("items_events", json!({ "max_seconds": 0 })),
        ("items_lines", json!({ "max_seconds": 0 })),
        ("items_keyed", json!({})),
    ];

    for (index, (name, arguments)) in calls.into_iter().enumerate() {
        match index {
            0 => drop(
                items
                    .get(
                        3,
                        "a b/c".into(),
                        Some("x+y".into()),
                        None,
                        vec!["p".into(), "q&r".into()],
                    )
                    .await,
            ),
            1 => drop(
                items
                    .joined(
                        vec!["bug".into(), "a b".into()],
                        vec![1, 2],
                        vec!["x+y".into(), "z".into()],
                    )
                    .await,
            ),
            2 => drop(
                items
                    .search(Filter {
                        label: Some("new".into()),
                        page: Some(2),
                    })
                    .await,
            ),
            3 => drop(
                items
                    .loose(Loose {
                        label: Some("a".into()),
                        extra: BTreeMap::from([("x".into(), "1".into())]),
                    })
                    .await,
            ),
            4 => drop(items.paged(7, None).await),
            5 => drop(items.add(item()).await),
            6 => drop(items.kind(item()).await),
            7 => drop(items.patch(Some(item())).await),
            8 => drop(items.patch(None).await),
            9 => drop(
                items
                    .form(Form(Item {
                        name: "milk & jar".into(),
                        count: None,
                    }))
                    .await,
            ),
            10 => drop(items.note(4, Text("a note".into())).await),
            11 => drop(items.remove(5).await),
            12 => drop(items.events().await),
            13 => drop(items.lines().await),
            14 => drop(items.keyed().await),
            _ => unreachable!("a call per case"),
        }

        let sent = taken(&recorded, &format!("the client's {name}"));
        let output = tools.call(name, arguments, &caller).await;
        let bridged = taken(&recorded, &format!("{name}: {}", output.text()));

        assert_eq!(bridged, sent, "{name}: {}", output.text());
    }
}

#[tokio::test]
async fn the_fixed_fields_of_a_body_are_no_argument_of_its_tool() {
    let (router, _) = recorder();
    let tools = Tools::new(Shop::openapi(), router)
        .only(["items_kind"])
        .unwrap();
    let definitions =
        serde_json::to_value(tools.definitions(quoll::tools::Format::Anthropic)).unwrap();
    let schema = &definitions[0]["input_schema"];

    // The type's own schema, which the document puts in an `allOf` with the fixed fields.
    assert_eq!(
        schema["properties"]["body"],
        json!({ "$ref": "#/$defs/ItemInput" })
    );
    assert!(!schema.to_string().contains("\"kind\""), "{schema}");
}

#[tokio::test]
async fn an_integral_float_is_written_as_its_integer() {
    let (router, recorded) = recorder();
    let tools = Tools::new(Shop::openapi(), router).all();

    tools
        .call(
            "items_get",
            json!({ "id": 3.0, "name": "n", "page": 2.0 }),
            &HeaderMap::new(),
        )
        .await;

    assert_eq!(
        taken(&recorded, "items_get").1,
        "/shop/items/3/names/n?page=2"
    );
}

#[tokio::test]
async fn the_keys_of_a_flattened_map_reach_the_route() {
    let (router, recorded) = recorder();
    let tools = Tools::new(Shop::openapi(), router).all();

    let output = tools
        .call(
            "items_loose",
            json!({ "filter": { "label": "a", "x": "1" } }),
            &HeaderMap::new(),
        )
        .await;

    assert_eq!(
        output.status(),
        Some(StatusCode::NO_CONTENT),
        "{}",
        output.text()
    );
    assert_eq!(taken(&recorded, "items_loose").1, "/shop/loose?label=a&x=1");
}

#[tokio::test]
async fn a_number_or_a_boolean_is_the_text_of_a_text_body() {
    let (router, recorded) = recorder();
    let tools = Tools::new(Shop::openapi(), router).all();

    for (body, text) in [(json!(42), "42"), (json!(true), "true"), (json!(2.0), "2")] {
        let output = tools
            .call(
                "items_note",
                json!({ "id": 4, "body": body }),
                &HeaderMap::new(),
            )
            .await;

        assert_eq!(
            output.status(),
            Some(StatusCode::NO_CONTENT),
            "{}",
            output.text()
        );
        assert_eq!(taken(&recorded, "items_note").3, text.as_bytes());
    }

    // A text has no `None`, and a list or an object is no text: the model wrote what the route cannot read.
    for body in [json!(null), json!(["a"]), json!({ "a": 1 })] {
        let output = tools
            .call(
                "items_note",
                json!({ "id": 4, "body": body }),
                &HeaderMap::new(),
            )
            .await;

        assert_eq!(output.status(), None, "{body}");
        assert!(
            output.text().contains("write it as a string"),
            "{}",
            output.text()
        );
    }

    let output = tools
        .call("items_note", json!({ "id": 4 }), &HeaderMap::new())
        .await;

    assert_eq!(output.status(), None);
    assert!(recorded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn query_keys_that_differ_by_case_keep_their_own_schemas() {
    let (router, recorded) = recorder();
    let tools = Tools::new(Shop::openapi(), router)
        .only(["items_cased"])
        .unwrap();
    let definitions =
        serde_json::to_value(tools.definitions(quoll::tools::Format::Anthropic)).unwrap();
    let schema = &definitions[0]["input_schema"];

    assert_eq!(schema["properties"]["id"]["type"], "integer", "{schema}");
    assert_eq!(schema["properties"]["ID"]["type"], "string", "{schema}");
    assert_eq!(schema["required"], json!(["id"]), "{schema}");

    tools
        .call(
            "items_cased",
            json!({ "id": 1, "ID": "a" }),
            &HeaderMap::new(),
        )
        .await;

    assert_eq!(taken(&recorded, "items_cased").1, "/shop/cased?id=1&ID=a");
}
