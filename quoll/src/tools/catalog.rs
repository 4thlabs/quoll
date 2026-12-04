//! The tools of an OpenAPI document of quoll's: one per operation, with where each argument goes in its request, and
//! the security schemes whose credentials a call passes on.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use http::{HeaderName, HeaderValue, Method};
use serde_json::{Map, Value, json};

use super::Limits;
use super::error::{Error, unknown_names};
use crate::__private::join::Join;

/// The longest key of a tool's argument: the Messages API refuses a property key of more characters.
const KEY_LENGTH: usize = 64;

/// What the document says, read once.
#[derive(Debug)]
pub(super) struct Catalog {
    /// Every operation, in the order of the document's paths and methods, the routes of bytes included.
    pub(super) tools: Vec<Arc<Tool>>,
    /// The security schemes, by name.
    pub(super) schemes: BTreeMap<String, Scheme>,
    /// The document's `info`.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(dead_code, reason = "the MCP endpoint says it to its clients")
    )]
    pub(super) info: Info,
}

/// The document's `info`.
#[derive(Debug, Default)]
#[cfg_attr(
    not(feature = "mcp"),
    expect(dead_code, reason = "the MCP endpoint says it to its clients")
)]
pub(super) struct Info {
    pub(super) title: String,
    pub(super) version: String,
    pub(super) description: Option<String>,
}

/// A security scheme, as `components/securitySchemes` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Scheme {
    /// `Authorization`, of the HTTP auth-scheme of this name: `bearer`, `basic` or an app's own.
    Http(String),
    /// A key in the header of this name.
    Header(HeaderName),
    /// A key in the cookie of this name.
    Cookie(String),
    /// A key in the query key of this name.
    Query(String),
    /// A token of the OpenID Connect provider whose discovery document is at this URL, in `Authorization`.
    OpenId(String),
}

/// One tool: an operation of the document.
#[derive(Debug)]
pub(super) struct Tool {
    /// The operation id.
    pub(super) name: String,
    /// The group, the operation's first tag.
    pub(super) group: Option<String>,
    pub(super) description: String,
    pub(super) method: Method,
    /// The path, its parameters in braces: `/api/notes/{id}`.
    pub(super) path: String,
    pub(super) arguments: Vec<Argument>,
    /// The headers the client of the contract always sends, with their value.
    pub(super) fixed: Vec<(HeaderName, HeaderValue)>,
    pub(super) body: Option<Body>,
    pub(super) stream: Option<Stream>,
    /// Why the route is never a tool: it reads or writes bytes.
    pub(super) binary: Option<&'static str>,
    /// The route's security requirements, each the schemes it takes together with their scopes: an empty one when
    /// its credential is optional, and none when it takes no credential.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(
            dead_code,
            reason = "the MCP endpoint reads it for its 401 and its metadata"
        )
    )]
    pub(super) security: Vec<Vec<(String, Vec<String>)>>,
    /// The schema of each argument, by its name, and of the body, before the window of a stream.
    properties: Map<String, Value>,
    required: Vec<String>,
    /// The schemas the properties refer to, by name.
    defs: Map<String, Value>,
}

/// An argument of a tool: a parameter of its route.
#[derive(Debug)]
pub(super) struct Argument {
    /// Its name in the tool's input.
    pub(super) key: String,
    /// Its name in the request.
    pub(super) wire: String,
    pub(super) place: Place,
}

/// Where an argument goes in the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Path,
    /// A query parameter: an array as one pair per item.
    Query,
    /// A query parameter whose array is one pair, its items joined as this says.
    Joined(Join),
    /// A query struct that is not a plain object: one pair per field of its object.
    Fields,
    Header,
}

impl Place {
    /// The suffix of an argument's name when its own is taken.
    fn suffix(self) -> &'static str {
        match self {
            Self::Path => "__path",
            Self::Query | Self::Joined(_) | Self::Fields => "__query",
            Self::Header => "__header",
        }
    }
}

/// The media type of a tool's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Body {
    Json,
    Form,
    Text,
}

/// The framing of a stream result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stream {
    Events,
    JsonLines,
}

/// Where the document's references to its schemas point.
const COMPONENTS: &str = "#/components/schemas/";

/// Where a tool's schema refers to the schemas it bundles.
const DEFS: &str = "#/$defs/";

impl Catalog {
    /// The tools of `document`, an OpenAPI document as `Api::openapi()` writes it.
    pub(super) fn read(document: &Value) -> Self {
        let schemas = document["components"]["schemas"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let tools = document["paths"]
            .as_object()
            .into_iter()
            .flatten()
            .flat_map(|(path, item)| {
                item.as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(method, operation)| {
                        let method =
                            Method::from_bytes(method.to_ascii_uppercase().as_bytes()).ok()?;

                        Some(Arc::new(Tool::read(path, method, operation, &schemas)))
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let schemes = document["components"]["securitySchemes"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, scheme)| Some((name.clone(), Scheme::read(scheme)?)))
            .collect();
        let text = |key: &str| document["info"][key].as_str().map(str::to_owned);
        let info = Info {
            title: text("title").unwrap_or_default(),
            version: text("version").unwrap_or_default(),
            description: text("description"),
        };

        Self {
            tools,
            schemes,
            info,
        }
    }

    /// The indices of the tools `names` names, each an operation id or a group: a route of bytes named by its id is
    /// an error when `for_only` is set, as it is never a tool.
    pub(super) fn find(
        &self,
        names: impl IntoIterator<Item = impl AsRef<str>>,
        for_only: bool,
    ) -> Result<BTreeSet<usize>, Error> {
        let mut found = BTreeSet::new();
        let mut unknown = Vec::new();
        let mut binary = Vec::new();

        for name in names {
            let name = name.as_ref();
            let mut named = false;

            for (index, tool) in self.tools.iter().enumerate() {
                if tool.name == name {
                    named = true;

                    match tool.binary {
                        Some(reason) if for_only => binary.push((name.to_owned(), reason)),
                        _ => {
                            found.insert(index);
                        }
                    }
                } else if tool.group.as_deref() == Some(name) {
                    named = true;
                    found.insert(index);
                }
            }

            if !named {
                unknown.push(name.to_owned());
            }
        }

        if unknown.is_empty() && binary.is_empty() {
            return Ok(found);
        }

        let known: BTreeSet<&str> = self
            .tools
            .iter()
            .flat_map(|tool| [Some(tool.name.as_str()), tool.group.as_deref()])
            .flatten()
            .collect();

        Err(unknown_names(&unknown, &binary, &known))
    }
}

impl Scheme {
    /// The scheme `scheme` describes, when it is one a request carries in a header, a cookie or the query.
    fn read(scheme: &Value) -> Option<Self> {
        let name = || scheme["name"].as_str().map(str::to_owned);

        match (scheme["type"].as_str()?, scheme["in"].as_str()) {
            ("http", _) => Some(Self::Http(scheme["scheme"].as_str()?.to_owned())),
            ("apiKey", Some("header")) => Some(Self::Header(name()?.parse().ok()?)),
            ("apiKey", Some("cookie")) => Some(Self::Cookie(name()?)),
            ("apiKey", Some("query")) => Some(Self::Query(name()?)),
            ("openIdConnect", _) => Some(Self::OpenId(
                scheme["openIdConnectUrl"].as_str()?.to_owned(),
            )),
            _ => None,
        }
    }
}

impl Tool {
    /// The tool of the operation `operation`, of `method` on `path`, whose references point into `schemas`.
    fn read(path: &str, method: Method, operation: &Value, schemas: &Map<String, Value>) -> Self {
        let name = operation["operationId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let group = operation["tags"][0].as_str().map(str::to_owned);
        let text: Vec<&str> = ["summary", "description"]
            .iter()
            .filter_map(|key| operation[key].as_str())
            .collect();
        let description = match text.is_empty() {
            true => format!("{method} {path}"),
            false => text.join("\n\n"),
        };
        let (body, body_schema, takes_bytes) = read_body(&operation["requestBody"]);
        let (stream, gives_bytes) = read_result(&operation["responses"]);
        let binary = match (takes_bytes, gives_bytes) {
            (true, _) => Some("takes bytes, which is never a tool"),
            (_, true) => Some("returns bytes, which is never a tool"),
            _ => None,
        };
        let security = operation["security"]
            .as_array()
            .into_iter()
            .flatten()
            .map(read_requirement)
            .collect();

        let mut tool = Self {
            name,
            group,
            description,
            method,
            path: path.to_owned(),
            arguments: Vec::new(),
            fixed: Vec::new(),
            body,
            stream,
            binary,
            security,
            properties: Map::new(),
            required: Vec::new(),
            defs: Map::new(),
        };

        tool.read_parameters(
            operation["parameters"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );

        if let Some(schema) = body_schema {
            tool.properties.insert("body".to_owned(), schema);
            tool.required.push("body".to_owned());
        }

        let mut defs = bundled(&Value::Object(tool.properties.clone()), schemas);

        tool.properties.values_mut().for_each(to_defs);
        defs.values_mut().for_each(to_defs);
        tool.defs = defs;
        tool
    }

    /// Reads the parameters of the operation, the path's first, then the query's and the headers', so that a path
    /// parameter keeps its name when a query struct's field shares it.
    fn read_parameters(&mut self, parameters: &[Value]) {
        let mut taken: BTreeSet<String> = BTreeSet::new();

        if self.body.is_some() {
            taken.insert("body".to_owned());
        }

        if self.stream.is_some() {
            taken.extend(["max_items".to_owned(), "max_seconds".to_owned()]);
        }

        let mut read: Vec<(Place, &Value)> = Vec::new();

        for parameter in parameters {
            let schema = &parameter["schema"];

            let place = match parameter["in"].as_str() {
                Some("path") => Place::Path,
                Some("header") => {
                    if let Some(fixed) = fixed_header(parameter) {
                        self.fixed.push(fixed);
                        continue;
                    }

                    Place::Header
                }
                Some("query") => {
                    match (parameter["style"].as_str(), parameter["explode"].as_bool()) {
                        (Some("form"), Some(false)) => Place::Joined(Join::Comma),
                        (Some("spaceDelimited"), _) => Place::Joined(Join::Space),
                        (Some("pipeDelimited"), _) => Place::Joined(Join::Pipe),
                        (Some("form"), _) if schema.get("type") != Some(&json!("array")) => {
                            Place::Fields
                        }
                        _ => Place::Query,
                    }
                }
                _ => continue,
            };

            read.push((place, parameter));
        }

        read.sort_by_key(|(place, _)| match place {
            Place::Path => 0,
            Place::Header => 2,
            _ => 1,
        });

        for (place, parameter) in read {
            let wire = parameter["name"].as_str().unwrap_or_default().to_owned();
            let key = free_key(&wire, place.suffix(), &taken);

            let mut schema = parameter["schema"].clone();

            if let (Some(description), Some(object)) =
                (parameter.get("description"), schema.as_object_mut())
            {
                object.insert("description".to_owned(), description.clone());
            }

            if parameter["required"].as_bool() == Some(true) {
                self.required.push(key.clone());
            }

            taken.insert(key.clone());
            self.properties.insert(key.clone(), schema);
            self.arguments.push(Argument { key, wire, place });
        }
    }

    /// The JSON Schema of the tool's input, with the window of a stream under `limits`.
    pub(super) fn input_schema(&self, limits: Limits) -> Value {
        let mut properties = self.properties.clone();

        if self.stream.is_some() {
            let (items, seconds) = limits.defaults();

            properties.insert(
                "max_items".to_owned(),
                json!({
                    "type": "integer",
                    "minimum": 1,
                    "maximum": limits.max_items,
                    "default": items,
                    "description": "The most items to read, before the call answers.",
                }),
            );
            properties.insert(
                "max_seconds".to_owned(),
                json!({
                    "type": "number",
                    "minimum": 0,
                    "maximum": limits.max_wait.as_secs_f64(),
                    "default": seconds,
                    "description": "The longest to wait for the items, in seconds, before the call answers.",
                }),
            );
        }

        let mut schema = json!({ "type": "object", "properties": properties });

        if !self.required.is_empty() {
            schema["required"] = json!(self.required);
        }

        if !self.defs.is_empty() {
            schema["$defs"] = Value::Object(self.defs.clone());
        }

        schema
    }

    /// The description of the tool, which says how a stream answers.
    pub(super) fn full_description(&self) -> String {
        match self.stream {
            Some(_) => format!(
                "{}\n\nA stream: answers the items sent within `max_seconds`, `max_items` at most, as `{{\"items\": \
                 [...], \"ended\": false}}`, `ended` being whether the stream reached its end.",
                self.description
            ),
            None => self.description.clone(),
        }
    }
}

impl Limits {
    /// The window of a stream tool that is not told one: 20 items and 5 s, under the ceiling.
    pub(super) fn defaults(self) -> (usize, f64) {
        (self.max_items.min(20), self.max_wait.as_secs_f64().min(5.0))
    }
}

/// The key of the argument whose parameter is named `wire`: its characters out of the keys of a tool's schema,
/// `[A-Za-z0-9_.-]`, written `_`, 64 at most, then `suffix` as often as the key is `taken` already. `filter[name]` is
/// `filter_name_`; the request still names the parameter as the route does.
fn free_key(wire: &str, suffix: &str, taken: &BTreeSet<String>) -> String {
    let base: String = wire
        .chars()
        .map(|char| match char {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '.' | '-' => char,
            _ => '_',
        })
        .collect();

    (0..)
        .map(|count| {
            let suffixes = suffix.repeat(count);
            let kept = KEY_LENGTH.saturating_sub(suffixes.len()).min(base.len());

            format!("{}{suffixes}", &base[..kept])
        })
        .find(|key| !taken.contains(key))
        .expect("a key with more suffixes than any taken key")
}

/// A fixed header of the contract, which the document describes as a header parameter that holds one value.
fn fixed_header(parameter: &Value) -> Option<(HeaderName, HeaderValue)> {
    let value = parameter["schema"]["const"].as_str()?;
    let name = parameter["name"].as_str()?;

    Some((name.parse().ok()?, value.parse().ok()?))
}

/// The body of `body`, a `requestBody`: its media type, its schema, and whether it is bytes.
fn read_body(body: &Value) -> (Option<Body>, Option<Value>, bool) {
    let Some(content) = body["content"].as_object() else {
        return (None, None, false);
    };

    for (media, read) in [
        ("application/json", Body::Json),
        ("application/x-www-form-urlencoded", Body::Form),
        ("text/plain", Body::Text),
    ] {
        if let Some(described) = content.get(media) {
            return (Some(read), Some(described["schema"].clone()), false);
        }
    }

    (None, None, true)
}

/// The stream of `responses`, and whether its success is bytes.
fn read_result(responses: &Value) -> (Option<Stream>, bool) {
    let successes = responses
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(status, _)| status.starts_with('2'))
        .filter_map(|(_, response)| response["content"].as_object());

    for content in successes {
        if content.contains_key("*/*") {
            return (None, true);
        }

        if content.contains_key("text/event-stream") {
            return (Some(Stream::Events), false);
        }

        if content.contains_key("application/jsonl") {
            return (Some(Stream::JsonLines), false);
        }
    }

    (None, false)
}

/// A security requirement: each scheme it names, with its scopes.
fn read_requirement(requirement: &Value) -> Vec<(String, Vec<String>)> {
    requirement
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, scopes)| {
            let scopes = scopes
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();

            (name.clone(), scopes)
        })
        .collect()
}

/// The schemas of `schemas` that `node` refers to, and those they refer to in turn, by name.
fn bundled(node: &Value, schemas: &Map<String, Value>) -> Map<String, Value> {
    fn walk(node: &Value, schemas: &Map<String, Value>, found: &mut Map<String, Value>) {
        match node {
            Value::Object(object) => {
                let name = object
                    .get("$ref")
                    .and_then(Value::as_str)
                    .and_then(|reference| reference.strip_prefix(COMPONENTS));

                if let Some((name, schema)) = name.and_then(|name| schemas.get_key_value(name))
                    && !found.contains_key(name)
                {
                    found.insert(name.clone(), schema.clone());
                    walk(schema, schemas, found);
                }

                object
                    .values()
                    .for_each(|value| walk(value, schemas, found));
            }
            Value::Array(values) => values.iter().for_each(|value| walk(value, schemas, found)),
            _ => {}
        }
    }

    let mut found = Map::new();

    walk(node, schemas, &mut found);
    found
}

/// Points each reference of `node` to the document's schemas at the tool's own `$defs`.
fn to_defs(node: &mut Value) {
    match node {
        Value::Object(object) => {
            for (key, value) in object.iter_mut() {
                match (key.as_str(), value) {
                    ("$ref", Value::String(reference)) => {
                        if let Some(name) = reference.strip_prefix(COMPONENTS) {
                            *reference = format!("{DEFS}{name}");
                        }
                    }
                    (_, value) => to_defs(value),
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(to_defs),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(operation: Value) -> Tool {
        Tool::read("/api/notes/{id}", Method::GET, &operation, &Map::new())
    }

    fn keys(tool: &Tool) -> Vec<(&str, &str, Place)> {
        tool.arguments
            .iter()
            .map(|argument| {
                (
                    argument.key.as_str(),
                    argument.wire.as_str(),
                    argument.place,
                )
            })
            .collect()
    }

    #[test]
    fn a_taken_name_gets_its_place_as_a_suffix() {
        let tool = tool(json!({
            "operationId": "notes_get",
            "parameters": [
                { "name": "id", "in": "query", "schema": { "type": "string" } },
                { "name": "id", "in": "path", "required": true, "schema": { "type": "integer" } },
                { "name": "body", "in": "header", "schema": { "type": "string" } },
                { "name": "body", "in": "query", "schema": { "type": "string" } },
            ],
            "requestBody": { "content": { "application/json": { "schema": { "type": "object" } } } },
        }));

        assert_eq!(
            keys(&tool),
            [
                ("id", "id", Place::Path),
                ("id__query", "id", Place::Query),
                ("body__query", "body", Place::Query),
                ("body__header", "body", Place::Header),
            ]
        );
        assert_eq!(tool.required, ["id", "body"]);
    }

    #[test]
    fn the_window_of_a_stream_keeps_its_names() {
        let tool = tool(json!({
            "operationId": "notes_events",
            "parameters": [{ "name": "max_items", "in": "query", "schema": { "type": "integer" } }],
            "responses": { "200": { "content": { "text/event-stream": {} } } },
        }));

        assert_eq!(
            keys(&tool),
            [("max_items__query", "max_items", Place::Query)]
        );
    }

    #[test]
    fn a_key_is_written_in_the_grammar_of_a_tools_schema() {
        let tool = tool(json!({
            "parameters": [
                { "name": "filter[name]", "in": "query", "schema": {} },
                { "name": "filter(name)", "in": "query", "schema": {} },
                { "name": "x".repeat(70), "in": "query", "schema": {} },
                { "name": "x".repeat(70), "in": "header", "schema": {} },
            ],
        }));
        let long = "x".repeat(64);
        let suffixed = format!("{}__header", "x".repeat(56));

        assert_eq!(
            keys(&tool),
            [
                ("filter_name_", "filter[name]", Place::Query),
                ("filter_name___query", "filter(name)", Place::Query),
                (long.as_str(), "x".repeat(70).as_str(), Place::Query),
                (suffixed.as_str(), "x".repeat(70).as_str(), Place::Header),
            ]
        );
    }

    #[test]
    fn a_query_parameter_is_read_by_its_style() {
        let tool = tool(json!({
            "parameters": [
                { "name": "tags", "in": "query", "style": "form", "explode": false, "schema": { "type": "array" } },
                { "name": "ids", "in": "query", "style": "pipeDelimited", "explode": false, "schema": {} },
                { "name": "filter", "in": "query", "style": "form", "explode": true, "schema": { "oneOf": [] } },
                { "name": "pages", "in": "query", "schema": { "type": "array" } },
            ],
        }));

        let places: Vec<Place> = tool
            .arguments
            .iter()
            .map(|argument| argument.place)
            .collect();

        assert_eq!(
            places,
            [
                Place::Joined(Join::Comma),
                Place::Joined(Join::Pipe),
                Place::Fields,
                Place::Query
            ]
        );
    }

    #[test]
    fn a_fixed_header_is_sent_and_is_no_argument() {
        let tool = tool(json!({
            "parameters": [
                { "name": "Accept", "in": "header", "schema": { "type": "string", "const": "application/vnd.x+json" } },
            ],
        }));

        assert!(tool.arguments.is_empty());
        assert_eq!(tool.fixed[0].0, "accept");
        assert_eq!(tool.fixed[0].1, "application/vnd.x+json");
    }

    #[test]
    fn the_schemas_referred_to_are_bundled_under_defs() {
        let schemas = json!({
            "Note": { "properties": { "tag": { "$ref": "#/components/schemas/Tag" } } },
            "Tag": { "type": "string", "description": "Not a #/components/schemas/ reference." },
            "Other": { "type": "string" },
        });
        let operation = json!({
            "requestBody": {
                "content": { "application/json": { "schema": { "$ref": "#/components/schemas/Note" } } },
            },
        });
        let tool = Tool::read(
            "/notes",
            Method::POST,
            &operation,
            schemas.as_object().unwrap(),
        );

        assert_eq!(
            tool.input_schema(Limits {
                max_items: 100,
                max_wait: std::time::Duration::from_secs(30),
            }),
            json!({
                "type": "object",
                "properties": { "body": { "$ref": "#/$defs/Note" } },
                "required": ["body"],
                "$defs": {
                    "Note": { "properties": { "tag": { "$ref": "#/$defs/Tag" } } },
                    "Tag": { "type": "string", "description": "Not a #/components/schemas/ reference." },
                },
            })
        );
    }

    #[test]
    fn a_route_with_no_doc_is_described_by_its_method_and_path() {
        assert_eq!(tool(json!({})).description, "GET /api/notes/{id}");
        assert_eq!(
            tool(json!({ "summary": "A note.", "description": "Its text." })).description,
            "A note.\n\nIts text."
        );
    }

    #[test]
    fn a_route_of_bytes_says_why_it_is_no_tool() {
        let takes =
            tool(json!({ "requestBody": { "content": { "application/octet-stream": {} } } }));
        let gives = tool(json!({ "responses": { "200": { "content": { "*/*": {} } } } }));

        assert_eq!(takes.binary, Some("takes bytes, which is never a tool"));
        assert_eq!(gives.binary, Some("returns bytes, which is never a tool"));
    }
}
