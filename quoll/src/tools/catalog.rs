//! The tools of a contract: one per route, read from the `&'static Api` its OpenAPI document was built from, with
//! where each argument goes in the route's request and the schemes whose credentials a call passes on. The document
//! gives what the model reads: each tool's description and the schemas of its arguments. It gives the fields of a query
//! struct too, which the `Api` holds as one schema: the document's parameters are written from that schema, with the
//! names serde writes, and a struct that takes keys beside its fields, a flattened map, is one parameter, written
//! whole.

use std::collections::BTreeSet;
use std::sync::Arc;

use http::header::{AUTHORIZATION, COOKIE, ORIGIN};
use http::request::Parts;
use http::{HeaderName, Method};
use serde_json::{Map, Value, json};

use super::error::{Error, invalid_headers, unknown_names};
use super::window::{self, Limits};
use crate::__private::auth::{self, pair_key};
use crate::__private::join::Join;
use crate::__private::openapi::{
    Api, Body as RouteBody, Group, Param, Place as RoutePlace, Reply, Route,
};
use crate::openapi::{Document, SecurityScheme};

/// The longest name of a tool and key of an argument: OpenAI's Chat Completions refuses a longer name, and the
/// Messages API a longer property key.
const NAME_LENGTH: usize = 64;

/// What a call passes on of its caller's request to the route's, whatever the route: those the cookie scheme's origin
/// check reads, beside `Host`. On a route of a cookie scheme they are places the scheme reads, the caller's alone.
pub(super) const ORIGIN_HEADERS: [HeaderName; 2] =
    [ORIGIN, HeaderName::from_static("sec-fetch-site")];

/// The places of a request that the schemes of `tool`'s route read, each once: `Authorization`, a header scheme's
/// header, `Cookie` with the `Origin` and `Sec-Fetch-Site` its origin check reads, and the query keys of its query
/// schemes.
#[derive(Debug, Default)]
pub(super) struct Places<'a> {
    /// The headers the schemes read.
    pub(super) headers: Vec<HeaderName>,
    /// The query keys the schemes read, decoded.
    pub(super) keys: Vec<&'a str>,
}

impl<'a> Places<'a> {
    /// The places the schemes of `tool`'s route read.
    pub(super) fn of(tool: &'a Tool) -> Self {
        let mut places = Self::default();

        for (_, scheme) in &tool.schemes {
            let (names, key) = scheme.places();

            if let Some(key) = key
                && !places.keys.contains(&key)
            {
                places.keys.push(key);
            }

            for name in names {
                if !places.headers.contains(&name) {
                    places.headers.push(name);
                }
            }
        }

        places
    }

    /// Whether a scheme reads `pair`, a pair of a query as it is written: its key, decoded as the scheme decodes it,
    /// is one of theirs.
    pub(super) fn read(&self, pair: &str) -> bool {
        pair_key(pair).is_some_and(|key| self.keys.contains(&key.as_str()))
    }
}

/// What the contract says, read once.
#[derive(Debug)]
pub(super) struct Catalog {
    /// Every tool, in the order of the document's paths and methods: no route of bytes, so that no lookup of a tool
    /// meets one.
    pub(super) tools: Vec<Arc<Tool>>,
    /// The routes of bytes, which are never tools, kept for the error of the steps that name one.
    bytes: Vec<BytesRoute>,
    /// The document's `info`.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(dead_code, reason = "the MCP endpoint says it to its clients")
    )]
    pub(super) info: Info,
    /// The document the tools are read from, read again when [`Tools::from_request`](super::Tools::from_request)
    /// names more headers.
    pub(super) document: Document,
    /// The headers whose value is the caller's, never an argument, as
    /// [`Tools::from_request`](super::Tools::from_request) names them.
    pub(super) from_request: Vec<HeaderName>,
}

/// The tools the steps expose, in the order of the document: where a call, over MCP or not, finds its tool by name.
#[derive(Debug, Clone, Default)]
pub(super) struct Exposed(Vec<Arc<Tool>>);

/// The tool of `exposed` named `name`: none for a tool that does not exist or is not exposed, alike. The one lookup of
/// a call's tool, through [`Tools::call`](super::Tools::call) and over MCP.
pub(super) fn named<'a>(
    exposed: impl IntoIterator<Item = &'a Arc<Tool>>,
    name: &str,
) -> Option<&'a Arc<Tool>> {
    exposed.into_iter().find(|tool| tool.name == name)
}

impl Exposed {
    /// The exposed tools, in the order of the document.
    pub(super) fn iter(&self) -> impl Iterator<Item = &Arc<Tool>> {
        self.0.iter()
    }
}

impl<'a> FromIterator<&'a Arc<Tool>> for Exposed {
    fn from_iter<I: IntoIterator<Item = &'a Arc<Tool>>>(tools: I) -> Self {
        Self(tools.into_iter().cloned().collect())
    }
}

/// A route of bytes, which is never a tool.
#[derive(Debug)]
struct BytesRoute {
    id: &'static str,
    group: &'static str,
    /// Why it is never a tool.
    reason: &'static str,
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

/// A security scheme, as it describes itself: where a request carries its credential.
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

/// One tool: a route of the contract.
#[derive(Debug)]
pub(super) struct Tool {
    /// The tool's name: the operation id, in the grammar of a tool's name.
    pub(super) name: String,
    /// The route, as the macro describes it.
    pub(super) route: &'static Route,
    /// The api of the route, whose prefix and fixed headers its request carries.
    pub(super) api: &'static Api,
    /// The route's group.
    pub(super) group: &'static str,
    pub(super) description: String,
    pub(super) method: Method,
    pub(super) arguments: Vec<Argument>,
    pub(super) body: Option<Body>,
    pub(super) stream: Option<Stream>,
    /// The schemes the route takes, any of them, by name, in the order of its `#[auth(...)]`.
    pub(super) schemes: Vec<(String, Scheme)>,
    /// The route's headers whose value is the caller's, never an argument: those of its header parameters that
    /// [`Tools::from_request`](super::Tools::from_request) names.
    pub(super) from_caller: Vec<HeaderName>,
    /// The scopes the route needs, on each of its schemes.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(
            dead_code,
            reason = "the MCP endpoint reads it for its 401 and its metadata"
        )
    )]
    pub(super) scopes: Vec<String>,
    /// Whether a request with no credential passes the route's authentication.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(dead_code, reason = "the MCP endpoint reads it for its 401")
    )]
    pub(super) public: bool,
    /// The schema of each argument, by its key, and of the body, before the window of a stream.
    properties: Map<String, Value>,
    required: Vec<String>,
    /// The schemas the properties refer to, by name.
    defs: Map<String, Value>,
}

/// An argument of a tool: a parameter of its route.
#[derive(Debug)]
pub(super) struct Argument {
    /// Its key in the tool's input.
    pub(super) key: String,
    /// Its name in the request.
    pub(super) wire: String,
    pub(super) place: Place,
}

/// Where an argument goes in the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Path,
    /// A key of the query, with the route's other keys.
    Query,
    /// A key of the query whose list is joined into its one value.
    Joined(Join),
    /// A field of the route's query struct, which is the whole query.
    Field,
    /// The route's query struct, whole, when its schema is not a plain object.
    Struct,
    Header,
}

impl Place {
    /// The suffix of an argument's key when its own is taken.
    fn suffix(self) -> &'static str {
        match self {
            Self::Path => "__path",
            Self::Query | Self::Joined(_) | Self::Field | Self::Struct => "__query",
            Self::Header => "__header",
        }
    }

    /// The suffix of a key taken `count` times already: none, then the place, `__query`, then the place and a number
    /// from 2, `__query_2`, as a tool's name gets `_2`, so that a key keeps 64 characters however often it is taken.
    fn key_suffix(self, count: usize) -> String {
        match count {
            0 => String::new(),
            1 => self.suffix().to_owned(),
            count => format!("{}_{count}", self.suffix()),
        }
    }

    /// The rank of the place among the arguments: a path parameter keeps its key first, then the query, then the
    /// headers.
    fn rank(self) -> u8 {
        match self {
            Self::Path => 0,
            Self::Header => 2,
            _ => 1,
        }
    }
}

/// The body of a tool's route, which the writer writes from its argument.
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
    /// The tools of `document`, `Api::openapi()`, the headers of `from_request` the caller's.
    pub(super) fn read(document: Document, from_request: Vec<HeaderName>) -> Self {
        let json = document.value();
        let schemas = json["components"]["schemas"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let mut names = BTreeSet::new();
        let mut tools = Vec::new();
        let mut bytes = Vec::new();

        for (path, item) in json["paths"].as_object().into_iter().flatten() {
            for operation in item
                .as_object()
                .into_iter()
                .flatten()
                .map(|(_, operation)| operation)
            {
                let id = operation["operationId"].as_str().unwrap_or_default();
                let Some((group, route)) = document.route(id) else {
                    continue;
                };

                if let Some(reason) = never_a_tool(route) {
                    bytes.push(BytesRoute {
                        id: route.info.id,
                        group: group.name,
                        reason,
                    });
                    continue;
                }

                let tool = Tool::read(
                    document.api(),
                    group,
                    route,
                    (path, operation),
                    &schemas,
                    &from_request,
                );
                let name = free_name(
                    id,
                    &[],
                    |count| match count {
                        0 => String::new(),
                        count => format!("_{}", count + 1),
                    },
                    &names,
                );

                names.insert(name.clone());
                tools.push(Arc::new(Tool { name, ..tool }));
            }
        }

        let text = |key: &str| json["info"][key].as_str().map(str::to_owned);
        let info = Info {
            title: text("title").unwrap_or_default(),
            version: text("version").unwrap_or_default(),
            description: text("description"),
        };

        Self {
            tools,
            bytes,
            info,
            document,
            from_request,
        }
    }

    /// The headers `names` names, each a header parameter of a route of the document that no scheme of a route reads.
    ///
    /// # Errors
    ///
    /// An [`Error`] that names every name of `names` that is a header a scheme of a route reads, whose credential a
    /// call takes from its caller already, and every name that is no header parameter of a route, with the closest one.
    pub(super) fn headers(
        &self,
        names: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Vec<HeaderName>, Error> {
        let mut found = Vec::new();
        let mut unknown = Vec::new();
        let mut credentials = Vec::new();

        for name in names {
            let name = name.as_ref();
            let header = HeaderName::from_bytes(name.as_bytes()).ok();
            let read_by = header.as_ref().and_then(|header| {
                self.tools
                    .iter()
                    .find(|tool| Places::of(tool).headers.contains(header))
            });

            match (header, read_by) {
                (_, Some(tool)) => credentials.push((name.to_owned(), tool.name.clone())),
                (Some(header), None) if self.takes(&header) => {
                    if !found.contains(&header) {
                        found.push(header);
                    }
                }
                _ => unknown.push(name.to_owned()),
            }
        }

        if unknown.is_empty() && credentials.is_empty() {
            return Ok(found);
        }

        let known: BTreeSet<&str> = self
            .tools
            .iter()
            .flat_map(|tool| header_params(tool.route))
            .collect();

        Err(invalid_headers(&unknown, &credentials, &known))
    }

    /// Whether a route of the document takes `header` as a parameter.
    fn takes(&self, header: &HeaderName) -> bool {
        self.tools.iter().any(|tool| {
            header_params(tool.route).any(|name| name.eq_ignore_ascii_case(header.as_str()))
        })
    }

    /// The indices of the tools `names` names. Each name names one kind, the first that has it: a tool's name, then an
    /// operation id, then a group, then a route of bytes's id. A route of bytes, or a group of them alone, is an error
    /// when `for_only` is set, as it is never a tool.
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
            let tools = |matches: &dyn Fn(&Tool) -> bool| -> Vec<usize> {
                self.tools
                    .iter()
                    .enumerate()
                    .filter(|(_, tool)| matches(tool))
                    .map(|(index, _)| index)
                    .collect()
            };
            let by_name = tools(&|tool| tool.name == name);
            let by_id = tools(&|tool| tool.route.info.id == name);
            let by_group = tools(&|tool| tool.group == name);
            let named = [by_name, by_id, by_group]
                .into_iter()
                .find(|indices| !indices.is_empty());
            let group_of_bytes = self.bytes.iter().any(|route| route.group == name);
            let bytes = self.bytes.iter().find(|route| route.id == name);

            match (named, bytes) {
                (Some(indices), _) => found.extend(indices),
                // A group whose routes are all of bytes, which names nothing to expose.
                (None, _) if group_of_bytes && for_only => binary.push((
                    name.to_owned(),
                    "holds routes of bytes alone, which are never tools",
                )),
                (None, _) if group_of_bytes => {}
                (None, Some(route)) if for_only => binary.push((name.to_owned(), route.reason)),
                (None, Some(_)) => {}
                (None, None) => unknown.push(name.to_owned()),
            }
        }

        if unknown.is_empty() && binary.is_empty() {
            return Ok(found);
        }

        let known: BTreeSet<&str> = self
            .tools
            .iter()
            .flat_map(|tool| [tool.name.as_str(), tool.group])
            .chain(self.bytes.iter().flat_map(|route| [route.id, route.group]))
            .collect();

        Err(unknown_names(&unknown, &binary, &known))
    }
}

impl Scheme {
    /// Where a request carries the scheme's credential: the headers it reads, and its query key.
    fn places(&self) -> (Vec<HeaderName>, Option<&str>) {
        match self {
            Self::Http(_) | Self::OpenId(_) => (vec![AUTHORIZATION], None),
            Self::Header(name) => (vec![name.clone()], None),
            // An argument that passes the origin check for the caller would pass on the caller's cookie.
            Self::Cookie(_) => ([COOKIE].into_iter().chain(ORIGIN_HEADERS).collect(), None),
            Self::Query(key) => (Vec::new(), Some(key)),
        }
    }

    /// Whether `request` carries a credential of the scheme, valid or not, read as the scheme reads it: one it
    /// refuses, given twice or not well formed, is the route's to answer, and one it reads as none is none.
    #[cfg_attr(
        not(feature = "mcp"),
        expect(dead_code, reason = "the MCP endpoint's gate reads it for its 401")
    )]
    pub(super) fn carried(&self, request: &Parts) -> bool {
        let read = match self {
            Self::Http(scheme) => crate::auth::authorization(request, scheme)
                .map(|credentials| credentials.map(|_| String::new())),
            Self::OpenId(_) => auth::openid(request),
            Self::Header(header) => auth::header(request, header.as_str()),
            Self::Cookie(cookie) => auth::cookie(request, cookie),
            Self::Query(key) => auth::query(request, key),
        };

        !matches!(read, Ok(None))
    }

    /// The scheme `scheme` describes, as the document writes it: none for a scheme it does not know.
    fn of(scheme: &SecurityScheme) -> Option<Self> {
        let scheme = serde_json::to_value(scheme).ok()?;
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
    /// The tool of `route`, of `group` in `api`, which the document writes at `path` as `operation`, whose references
    /// point into `schemas`, the headers of `from_request` the caller's. Its name is its operation id, which
    /// [`Catalog::read`] rewrites.
    fn read(
        api: &'static Api,
        group: &'static Group,
        route: &'static Route,
        (path, operation): (&str, &Value),
        schemas: &Map<String, Value>,
        from_request: &[HeaderName],
    ) -> Self {
        let method = route.info.method.method();
        let text: Vec<&str> = ["summary", "description"]
            .iter()
            .filter_map(|key| operation[key].as_str())
            .collect();
        let description = match text.is_empty() {
            true => format!("{method} {path}"),
            false => text.join("\n\n"),
        };
        let (body, body_schema) = match &route.body {
            Some(RouteBody::Json(_)) => (
                Some(Body::Json),
                Some(body_schema(route, operation, "application/json")),
            ),
            Some(RouteBody::Form(_)) => (
                Some(Body::Form),
                Some(body_schema(
                    route,
                    operation,
                    "application/x-www-form-urlencoded",
                )),
            ),
            Some(RouteBody::Text) => (Some(Body::Text), Some(json!({ "type": "string" }))),
            Some(RouteBody::Bytes) | None => (None, None),
        };
        let stream = match route.reply {
            Reply::Events(_) => Some(Stream::Events),
            Reply::JsonLines(_) => Some(Stream::JsonLines),
            _ => None,
        };
        let schemes = route
            .auth
            .iter()
            .flat_map(|auth| auth.schemes)
            .filter_map(|scheme| Some((scheme.name.to_owned(), Scheme::of(&(scheme.openapi)())?)))
            .collect();
        let scopes = route
            .auth
            .iter()
            .flat_map(|auth| auth.scopes)
            .map(|&scope| scope.to_owned())
            .collect();

        let mut tool = Self {
            name: route.info.id.to_owned(),
            route,
            api,
            group: group.name,
            description,
            method,
            arguments: Vec::new(),
            body,
            stream,
            schemes,
            from_caller: Vec::new(),
            scopes,
            public: route.auth.as_ref().is_none_or(|auth| auth.optional),
            properties: Map::new(),
            required: Vec::new(),
            defs: Map::new(),
        };

        tool.read_parameters(
            operation["parameters"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
            from_request,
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

    /// Reads the route's parameters, with the schema of each from `described`, the document's parameters of the
    /// operation: the path's first, then the query's and the headers', so that a path parameter keeps its key when a
    /// query struct's field shares it. A header that a scheme of the route reads is left out, and so is a header of
    /// `from_request`, which the call takes from the caller.
    fn read_parameters(&mut self, described: &[Value], from_request: &[HeaderName]) {
        let replaced = Places::of(self).headers;
        let mut taken: BTreeSet<String> = BTreeSet::new();

        if self.body.is_some() {
            taken.insert("body".to_owned());
        }

        if self.stream.is_some() {
            taken.extend(window::ARGUMENTS.map(str::to_owned));
        }

        let mut read: Vec<(Place, String, Value)> = self
            .route
            .params
            .iter()
            .flat_map(|param| parameters(param, described))
            .collect();

        read.sort_by_key(|(place, _, _)| place.rank());

        for (place, wire, parameter) in read {
            let header = match place {
                Place::Header => HeaderName::from_bytes(wire.as_bytes()).ok(),
                _ => None,
            };

            // A header a scheme of the route reads is always the caller's, whatever the model writes: it is not
            // offered.
            if header.as_ref().is_some_and(|name| replaced.contains(name)) {
                continue;
            }

            // Nor is a header the app gives from the caller's request, which the model never writes.
            if let Some(name) = header.filter(|name| from_request.contains(name)) {
                if !self.from_caller.contains(&name) {
                    self.from_caller.push(name);
                }

                continue;
            }

            let key = free_name(&wire, &['.'], |count| place.key_suffix(count), &taken);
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
            properties.extend(limits.schema());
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

    /// Whether the route only reads: a `GET` or a `HEAD`, which the steps' `read_only` keeps and MCP's hints say.
    pub(super) fn read_only(&self) -> bool {
        matches!(self.method, Method::GET | Method::HEAD)
    }

    /// The description of the tool, which says how a stream answers.
    pub(super) fn full_description(&self) -> String {
        match self.stream {
            Some(_) => format!("{}\n\n{}", self.description, window::DESCRIPTION),
            None => self.description.clone(),
        }
    }
}

/// The names of `route`'s header parameters, as the contract writes them.
fn header_params(route: &Route) -> impl Iterator<Item = &'static str> {
    route.params.iter().filter_map(|param| match param.place {
        RoutePlace::Header { .. } => Some(param.name),
        _ => None,
    })
}

/// Why `route` is never a tool, when it reads or writes bytes.
fn never_a_tool(route: &Route) -> Option<&'static str> {
    match (&route.body, &route.reply) {
        (Some(RouteBody::Bytes), _) => Some("takes bytes, which is never a tool"),
        (_, Reply::Bytes | Reply::ByteStream) => Some("returns bytes, which is never a tool"),
        _ => None,
    }
}

/// `wire` in the grammar of a tool's name, `[A-Za-z0-9_-]`, with the characters of `extra`: each other character
/// written `_`, 64 at most, then `suffix(count)` for the `count`th time the result is `taken` already. The key of an
/// argument takes `.` too, as the Messages API's keys do: `filter[name]` is `filter_name_`, and the request still names
/// the parameter as the route does.
fn free_name(
    wire: &str,
    extra: &[char],
    suffix: impl Fn(usize) -> String,
    taken: &BTreeSet<String>,
) -> String {
    let base: String = wire
        .chars()
        .map(|char| match char {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '_' | '-' => char,
            char if extra.contains(&char) => char,
            _ => '_',
        })
        .collect();

    (0..)
        .map(|count| {
            let suffix = suffix(count);
            let kept = NAME_LENGTH.saturating_sub(suffix.len()).min(base.len());

            format!("{}{suffix}", &base[..kept])
        })
        .find(|name| !taken.contains(name))
        .expect("a name with more suffixes than any taken name")
}

/// The arguments of `param`, with where each goes, its name in the request and the document's parameter that
/// describes it, among `described`: one, or one per field of a query struct the document unfolds.
fn parameters(param: &Param, described: &[Value]) -> Vec<(Place, String, Value)> {
    // A header's name is compared without case, as HTTP does; a path parameter's and a query key's are not, as `id`
    // and `ID` are two keys.
    let of = |place: &str, name: &str| {
        described
            .iter()
            .find(|parameter| {
                parameter["in"] == place
                    && parameter["name"].as_str().is_some_and(|described| {
                        described == name
                            || (place == "header" && described.eq_ignore_ascii_case(name))
                    })
            })
            .cloned()
            .unwrap_or_default()
    };
    let one = |place: Place, in_: &str| vec![(place, param.name.to_owned(), of(in_, param.name))];

    match param.place {
        RoutePlace::Path => one(Place::Path, "path"),
        RoutePlace::Query { .. } => one(Place::Query, "query"),
        RoutePlace::Joined(join) => one(Place::Joined(join), "query"),
        RoutePlace::Header { .. } => one(Place::Header, "header"),
        // The query struct is the whole query: the document's query parameters are its fields, or itself, written as a
        // form, when its schema is not a plain object.
        RoutePlace::QueryStruct => {
            let query = described
                .iter()
                .filter(|parameter| parameter["in"] == "query");
            let whole = |parameter: &&Value| {
                parameter["name"] == param.name && parameter["style"] == "form"
            };

            query
                .map(|parameter| {
                    let place = if whole(&parameter) {
                        Place::Struct
                    } else {
                        Place::Field
                    };
                    let name = parameter["name"].as_str().unwrap_or_default().to_owned();

                    (place, name, parameter.clone())
                })
                .collect()
        }
    }
}

/// The schema of `route`'s body of `media_type`, as `operation` describes it, without the fixed fields of the route:
/// the writer adds them, as the client does, and the model never writes them.
fn body_schema(route: &Route, operation: &Value, media_type: &str) -> Value {
    let schema = &operation["requestBody"]["content"][media_type]["schema"];

    match (route.info.fields.is_empty(), &schema["allOf"]) {
        (false, Value::Array(parts)) => parts.first().cloned().unwrap_or_default(),
        _ => schema.clone(),
    }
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

    fn key(wire: &str, place: Place, taken: &[&str]) -> String {
        let taken = taken.iter().map(|&key| key.to_owned()).collect();

        free_name(wire, &['.'], |count| place.key_suffix(count), &taken)
    }

    fn name(id: &str, taken: &[&str]) -> String {
        let taken = taken.iter().map(|&name| name.to_owned()).collect();

        free_name(
            id,
            &[],
            |count| match count {
                0 => String::new(),
                count => format!("_{}", count + 1),
            },
            &taken,
        )
    }

    #[test]
    fn a_taken_key_gets_its_place_as_a_suffix() {
        assert_eq!(key("id", Place::Path, &[]), "id");
        assert_eq!(key("id", Place::Query, &["id"]), "id__query");
        assert_eq!(key("body", Place::Header, &["body"]), "body__header");
        assert_eq!(key("id", Place::Field, &["id", "id__query"]), "id__query_2");
    }

    #[test]
    fn a_key_taken_many_times_keeps_64_characters_at_most() {
        let mut taken = vec!["id".to_owned()];

        for _ in 0..20 {
            let next = key(
                "id",
                Place::Query,
                &taken.iter().map(String::as_str).collect::<Vec<_>>(),
            );

            assert!(next.len() <= 64, "{next}");
            taken.push(next);
        }
    }

    #[test]
    fn a_key_is_written_in_the_grammar_of_a_tools_schema() {
        let long = "x".repeat(70);

        assert_eq!(key("filter[name]", Place::Query, &[]), "filter_name_");
        assert_eq!(
            key("filter(name)", Place::Query, &["filter_name_"]),
            "filter_name___query"
        );
        assert_eq!(key("v1.2", Place::Query, &[]), "v1.2");
        assert_eq!(key(&long, Place::Query, &[]), "x".repeat(64));
        assert_eq!(
            key(&long, Place::Header, &[&"x".repeat(64)]),
            format!("{}__header", "x".repeat(56))
        );
    }

    #[test]
    fn a_name_is_written_in_the_grammar_of_a_tools_name() {
        let long = format!("notes_{}", "x".repeat(70));

        assert_eq!(name("notes_get", &[]), "notes_get");
        assert_eq!(name("notes_créer", &[]), "notes_cr_er");
        assert_eq!(name("v1.2_get", &[]), "v1_2_get");
        assert_eq!(name("v1.2_get", &["v1_2_get"]), "v1_2_get_2");
        assert_eq!(name("v1.2_get", &["v1_2_get", "v1_2_get_2"]), "v1_2_get_3");
        assert_eq!(name(&long, &[]).len(), 64);
        assert_eq!(name(&long, &[&long[..64]]), format!("{}_2", &long[..62]));
    }

    #[test]
    fn the_schemas_referred_to_are_bundled_under_defs() {
        let schemas = json!({
            "Note": { "properties": { "tag": { "$ref": "#/components/schemas/Tag" } } },
            "Tag": { "type": "string", "description": "Not a #/components/schemas/ reference." },
            "Other": { "type": "string" },
        });
        let mut node = json!({ "body": { "$ref": "#/components/schemas/Note" } });
        let mut defs = bundled(&node, schemas.as_object().unwrap());

        to_defs(&mut node);
        defs.values_mut().for_each(to_defs);

        assert_eq!(node, json!({ "body": { "$ref": "#/$defs/Note" } }));
        assert_eq!(
            Value::Object(defs),
            json!({
                "Note": { "properties": { "tag": { "$ref": "#/$defs/Tag" } } },
                "Tag": { "type": "string", "description": "Not a #/components/schemas/ reference." },
            })
        );
    }
}
