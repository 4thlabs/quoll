//! [`Tools::mcp`]: the tools served as MCP over streamable HTTP, on the server's own router, with the protected
//! resource metadata of RFC 9728 for an `openid` scheme, so that a connector signs its user in.
//!
//! rmcp serves the protocol, stateless and with server-sent events, its own `Host` and `Origin` checks off. quoll's
//! gate runs before it: the app's own `Origin` check, then the 401 of a protected tool called with no credential.
//!
//! [`stdio`] serves the same server, [`Bridge`], on stdin and stdout.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::StreamExt;
use http::header::{CACHE_CONTROL, ORIGIN, WWW_AUTHENTICATE};
use http::request::Parts;
use http::{HeaderValue, Method, StatusCode};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientJsonRpcMessage, ClientRequest,
    ContentBlock, Implementation, InitializeResult, JsonRpcMessage, ListToolsResult, MetaObject,
    PaginatedRequestParams, ProgressNotificationParam, ProgressToken, ServerCapabilities,
    Tool as McpTool, ToolAnnotations,
};
use rmcp::service::{Peer, RequestContext};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Map, Value, json};

use super::call::{self, Caller, Credentials, Delivery, Progress};
use super::catalog::{self, Catalog, Exposed, Scheme, Tool};
use super::output::{Output, unknown_tool};
use super::{Error, ErrorKind, Limits, Tools};
use crate::__private::auth;
use crate::server::InvalidOrigin;
use crate::server::Origins;
use crate::server::body_limit::{BodyLimit, too_large};

mod stdio;

/// The most an MCP request holds, which the gate reads whole for a `tools/call`: rmcp's own bound.
const REQUEST_LIMIT: usize = 4 * 1024 * 1024;

/// What the URL of an OpenID Connect provider's discovery document ends with, after its issuer.
const DISCOVERY: &str = "/.well-known/openid-configuration";

/// Where RFC 9728 serves the metadata of a protected resource, before the resource's path.
const METADATA: &str = "/.well-known/oauth-protected-resource";

impl Tools {
    /// Checks the `Origin` of each request of the MCP endpoint that [`mcp`](Self::mcp) serves against `origins`: a
    /// request with no `Origin`, as from Claude Code or another app's server, passes; one of `origins` passes; any
    /// other answers a 403 problem. With no call of it, the endpoint checks no `Origin`.
    ///
    /// An origin is written as [`server::cors`](crate::server::cors) reads it, `https://claude.ai` or
    /// `http://localhost:5173`, and `https://*.example.com` stands for the subdomains of `example.com`, at any depth,
    /// the domain itself not included. An empty list refuses every browser. The list is the endpoint's own: a page of
    /// another origin that calls the endpoint also needs it in `server::cors`, which answers the preflight of its
    /// JSON.
    ///
    /// `definitions()` and `call()` read no `Origin`.
    ///
    /// # Errors
    ///
    /// [`InvalidOrigin`] for the first of `origins` that is not an origin, as `*`, `null`, `https://example.com/app` or
    /// `https://app-*.example.com`, or that is too wide, as `https://*.com`.
    pub fn allowed_origins(
        mut self,
        origins: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Self, InvalidOrigin> {
        self.origins = Some(Origins::parse(origins)?);
        Ok(self)
    }

    /// The router of the MCP endpoint at `path`, which serves the exposed tools over streamable HTTP, merged with the
    /// api's at the root: `api.merge(tools.mcp("/mcp")?)`.
    ///
    /// - Each `tools/call` goes to the route, as [`call`](Self::call) does, with the MCP request's credentials of the
    ///   route's own schemes, a query scheme's key from its URL included, its `Host`, or its URI's authority when it
    ///   has none, as over HTTP/2, its `Origin` and its `Sec-Fetch-Site`, and its extensions: the route reads the
    ///   `RequestId` of `server::request_id`. A call ends as [the time bound of a
    ///   call](super#the-time-bound-of-a-call) says: a tool that is no stream by the deadline of `server::timeout`,
    ///   counted from the MCP request's start, a stream tool by its window alone.
    /// - The paths axum matched for the MCP request, its path parameters and the path it is nested under are left
    ///   out, so that a layer of the api sees the route's own.
    /// - A stream tool sends a progress notification per item, when the call asks for them.
    /// - `initialize` gives the api's doc, the document's `info.description`, as the endpoint's `instructions`, which a
    ///   client gives its model.
    /// - It is stateless: it keeps nothing per client.
    /// - It checks no `Host`, as the api's own routes do not, and no `Origin` unless
    ///   [`allowed_origins`](Self::allowed_origins) lists them.
    ///
    /// When an exposed route takes an `openid` scheme, the router also serves the metadata of RFC 9728 at
    /// `/.well-known/oauth-protected-resource` and `path`, as RFC 9728 builds it from the resource: `/mcp/` keeps its
    /// slash, and `/` adds nothing. It names the scheme's issuer, and a `tools/call` of a route that requires it, sent
    /// with none of the route's credentials, answers a 401 whose `WWW-Authenticate` points at it: the sign-in of a
    /// connector of Claude or ChatGPT starts there. rmcp's own 406 or 415, for a head it refuses, comes first. The
    /// metadata's URL is `https://` and the request's `Host`, `http://` for a loopback host: a proxy keeps the `Host`
    /// and the path.
    ///
    /// ```
    /// use quoll::tools::Tools;
    ///
    /// quoll::api! {
    ///     pub api Api = "/api";
    ///
    ///     pub group Health {
    ///         /// Whether the server answers.
    ///         GET "/health" => check() -> String;
    ///     }
    /// }
    ///
    /// # struct App;
    /// # impl HealthServer for App {
    /// #     async fn check(&self) -> quoll::Result<quoll::Response<String>> {
    /// #         Ok(quoll::Response::new("ok".into()))
    /// #     }
    /// # }
    /// # fn main() -> Result<(), quoll::tools::Error> {
    /// let api = Api::router(ApiServices { health: App });
    /// let tools = Tools::new(Api::openapi(), api.clone()).all();
    /// let router = api.merge(tools.mcp("/mcp")?);
    /// # let _ = router;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// An [`Error`] of:
    ///
    /// - [`ErrorKind::InvalidPath`] for a `path` that does not start with `/`, that has a parameter, or that holds a
    ///   character a request's path does not name as it is, a space, a `?`, a `#`, a `%` or a `"`;
    /// - [`ErrorKind::HasCaller`] for tools given a caller, by [`with_caller`](Self::with_caller) or
    ///   [`for_request`](Self::for_request): the endpoint serves many callers, each with their own credential;
    /// - [`ErrorKind::NoIssuer`] for an `openid` scheme of an exposed route whose URL does not end in
    ///   `/.well-known/openid-configuration`, from which no issuer is read.
    pub fn mcp(self, path: impl Into<String>) -> Result<Router, Error> {
        let path = path.into();
        let path = path.as_str();

        check_path(path)?;

        if self.caller.is_some() {
            return Err(Error::new(
                ErrorKind::HasCaller,
                "the MCP endpoint cannot serve tools given a caller, as each of its requests carries its own \
                 credential: call `mcp` on the tools that no caller was given",
            ));
        }

        let exposed = self.exposed();
        let signs_in = SignIn::of(&self.catalog, &exposed, path)?;
        let bridge = Bridge::new(&self, signs_in.clone());
        let gate = Arc::new(Gate {
            origins: self.origins,
            exposed,
            sign_in: signs_in.clone(),
        });
        let config = StreamableHttpServerConfig::default()
            .disable_allowed_hosts()
            .with_legacy_session_mode(false)
            .with_json_response(false);
        let service = StreamableHttpService::new(
            move || Ok(bridge.clone()),
            Arc::new(NeverSessionManager::default()),
            config,
        );
        let mut router = Router::new()
            .route_service(path, service)
            .route_layer(middleware::from_fn_with_state(gate, check));

        if let Some(sign_in) = signs_in {
            let metadata_path = sign_in.metadata_path.clone();
            let sign_in = Arc::new(sign_in);

            router =
                router.route(
                    &metadata_path,
                    get(move |request: Request| async move {
                        sign_in.metadata(&request.into_parts().0)
                    }),
                );
        }

        Ok(router)
    }
}

/// Refuses a `path` that axum would panic on, or that has a parameter, which the route's own `Path` would then read.
fn check_path(path: &str) -> Result<(), Error> {
    let parameter =
        path.contains(['{', '}', '*']) || path.split('/').any(|segment| segment.starts_with(':'));
    // The characters of a path that a request names as they are, RFC 3986's `pchar` but `%` and `/`: a query, a
    // fragment or a space would never match, and a `"` would break the challenge that names the path.
    let plain = path
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&byte));

    if path.starts_with('/') && !parameter && plain {
        return Ok(());
    }

    Err(Error::new(
        ErrorKind::InvalidPath,
        format!(
            "the MCP endpoint cannot be served at `{path}`: write a path that starts with `/` and has no parameter, as \
             `/mcp`"
        ),
    ))
}

/// Whether `tool`'s route takes an `openid` scheme.
fn takes_openid(tool: &Tool) -> bool {
    tool.schemes
        .iter()
        .any(|(_, scheme)| matches!(scheme, Scheme::OpenId(_)))
}

/// The scopes `tool`'s route asks for on its `openid` schemes: none when it takes none.
fn openid_scopes(tool: &Tool) -> impl Iterator<Item = &str> {
    let scopes = match takes_openid(tool) {
        true => tool.scopes.as_slice(),
        false => &[],
    };

    scopes.iter().map(String::as_str)
}

/// The sign-in of the endpoint's clients, through the `openid` schemes of its exposed routes: what its metadata
/// document says.
#[derive(Debug, Clone)]
struct SignIn {
    /// The endpoint's path, the path of its resource.
    path: String,
    /// Where the metadata document is served.
    metadata_path: String,
    /// The issuers of the `openid` schemes, in the order of their names.
    issuers: Vec<String>,
    /// The scopes the exposed routes ask for on them.
    scopes: Vec<String>,
    /// The document's title, the resource's name.
    name: String,
}

impl SignIn {
    /// The sign-in of the `openid` schemes of `exposed`, the tools of an endpoint at `path`: none when none takes one.
    fn of(catalog: &Catalog, exposed: &Exposed, path: &str) -> Result<Option<Self>, Error> {
        let openid: BTreeMap<&str, &str> = exposed
            .iter()
            .flat_map(|tool| &tool.schemes)
            .filter_map(|(name, scheme)| match scheme {
                Scheme::OpenId(url) => Some((name.as_str(), url.as_str())),
                _ => None,
            })
            .collect();
        let mut issuers = Vec::new();

        for (name, url) in openid {
            let Some(issuer) = url.strip_suffix(DISCOVERY) else {
                return Err(Error::new(
                    ErrorKind::NoIssuer,
                    format!(
                        "the openid scheme `{name}` gives `{url}` as its discovery URL, which does not end in \
                         `{DISCOVERY}`: write the provider's discovery URL, the issuer followed by that suffix"
                    ),
                ));
            };

            if !issuers.iter().any(|known| known == issuer) {
                issuers.push(issuer.to_owned());
            }
        }

        if issuers.is_empty() {
            return Ok(None);
        }

        let scopes: BTreeSet<&str> = exposed
            .iter()
            .flat_map(|tool| openid_scopes(tool))
            .collect();

        Ok(Some(Self {
            path: path.to_owned(),
            // RFC 9728, section 3.1: the well-known path goes between the host and the resource's path, as written,
            // and only the slash of a resource with no path is removed.
            metadata_path: match path {
                "/" => METADATA.to_owned(),
                path => format!("{METADATA}{path}"),
            },
            issuers,
            scopes: scopes.into_iter().map(str::to_owned).collect(),
            name: catalog.info.title.clone(),
        }))
    }

    /// The challenge a 401 of `tool` carries, to `request`, when its route takes an `openid` scheme: the one rule of
    /// the gate's 401 and of a tool result's `_meta`.
    fn challenge_for(&self, tool: &Tool, request: &Parts) -> Option<String> {
        takes_openid(tool).then(|| self.challenge(tool, request))
    }

    /// The challenge of a 401 to `request` for `tool`, which points at the metadata and names the route's scopes.
    fn challenge(&self, tool: &Tool, request: &Parts) -> String {
        let mut challenge = String::from("Bearer");
        let mut parameters = Vec::new();

        if let Some(base) = base_url(request) {
            parameters.push(format!(
                r#"resource_metadata="{base}{}""#,
                self.metadata_path
            ));
        }

        let scopes: BTreeSet<&str> = openid_scopes(tool).collect();

        if !scopes.is_empty() {
            let scopes: Vec<&str> = scopes.into_iter().collect();

            parameters.push(format!(r#"scope="{}""#, scopes.join(" ")));
        }

        if !parameters.is_empty() {
            challenge.push(' ');
            challenge.push_str(&parameters.join(", "));
        }

        challenge
    }

    /// The metadata document of RFC 9728, for `request`, which names the host.
    fn metadata(&self, request: &Parts) -> Response {
        let Some(base) = base_url(request) else {
            return crate::Error::bad_request(
                "the request names no host, of which the resource's URL is made",
            )
            .into_response();
        };
        let mut document = json!({
            "resource": format!("{base}{}", self.path),
            "authorization_servers": self.issuers,
            "bearer_methods_supported": ["header"],
        });

        if !self.scopes.is_empty() {
            document["scopes_supported"] = json!(self.scopes);
        }

        if !self.name.is_empty() {
            document["resource_name"] = json!(self.name);
        }

        // A shared cache would keep the answer to a forged `Host` for the next request.
        (
            [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            axum::Json(document),
        )
            .into_response()
    }
}

/// The URL of the server `request` is sent to, `https://` and its host, or `http://` for a loopback host: never from
/// `X-Forwarded-Host` nor `X-Forwarded-Proto`, which anyone may send.
fn base_url(request: &Parts) -> Option<String> {
    let host = auth::authority(request)?;
    let scheme = if is_loopback(host.host()) {
        "http"
    } else {
        "https"
    };

    Some(format!("{scheme}://{host}"))
}

/// Whether `host` is a loopback host: `localhost`, a name under it, `127.0.0.1` or `[::1]`.
fn is_loopback(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let address = host.trim_start_matches('[').trim_end_matches(']');

    host == "localhost"
        || host.ends_with(".localhost")
        || address
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// A request that holds `credentials` alone, those a route gets, which the readers of its schemes read as the route
/// will.
fn holding(credentials: &Credentials<'_>) -> Parts {
    let (mut request, ()) = http::Request::new(()).into_parts();

    if let Ok(uri) = format!("/?{}", credentials.query.join("&")).parse() {
        request.uri = uri;
    }

    request.headers = credentials.headers.clone();
    request
}

/// What quoll checks of a request of the endpoint before rmcp reads it.
struct Gate {
    /// The origins the app allows, or none when it checks no `Origin`.
    origins: Option<Origins>,
    /// The exposed tools, of which a `tools/call` names one.
    exposed: Exposed,
    sign_in: Option<SignIn>,
}

/// Refuses a request of an `Origin` the app does not allow; reads the body of a `POST` whole, up to the request's
/// `body_limit` and 4 MiB, before rmcp reads it; then refuses a `tools/call` of a protected tool sent with none of its
/// route's credentials, with the 401 that starts a client's sign-in, unless rmcp refuses its head; passes any other to
/// rmcp.
async fn check(State(gate): State<Arc<Gate>>, request: Request, next: Next) -> Response {
    if let (Some(origins), Some(origin)) = (&gate.origins, request.headers().get(ORIGIN))
        && !origins.allows(origin)
    {
        let origin = String::from_utf8_lossy(origin.as_bytes());

        return crate::Error::new(
            StatusCode::FORBIDDEN,
            format!("the origin `{origin}` is not allowed to call this MCP endpoint"),
        )
        .into_response();
    }

    if request.method() != Method::POST {
        return next.run(request).await;
    }

    // One bound for every message, whatever the gate does: rmcp reads the bytes given here.
    let (parts, body) = request.into_parts();
    let limit = parts.extensions.get::<BodyLimit>().copied();
    let body = match whole_body(body, limit).await {
        Ok(body) => body,
        Err(refused) => return refused.into_response(),
    };

    if let Some((tool, challenge)) = gate.uncredited_call(&parts, &body) {
        // rmcp's own refusal of the head, a 406 or a 415, comes first: signed in, the client would get it all the
        // same. It is asked with no body, which it reads after the head.
        let refused = next
            .clone()
            .run(Request::from_parts(parts.clone(), Body::empty()))
            .await;

        if matches!(
            refused.status(),
            StatusCode::NOT_ACCEPTABLE | StatusCode::UNSUPPORTED_MEDIA_TYPE
        ) {
            return refused;
        }

        return crate::Error::unauthorized(format!(
            "the tool `{}` needs a credential, which the request does not carry: sign in",
            tool.name
        ))
        .with_header(WWW_AUTHENTICATE, challenge)
        .into_response();
    }

    next.run(Request::from_parts(parts, Body::from(body))).await
}

impl Gate {
    /// The protected tool that `body`, the JSON-RPC of `request`, calls, with the challenge of its 401, when its route
    /// requires an `openid` scheme and `request` carries no credential of its schemes. The message is read as rmcp
    /// reads it: a batch, a notification or a message it refuses gets rmcp's answer.
    fn uncredited_call(&self, request: &Parts, body: &[u8]) -> Option<(&Arc<Tool>, String)> {
        let sign_in = self.sign_in.as_ref()?;
        let message: ClientJsonRpcMessage = serde_json::from_slice(body).ok()?;
        let JsonRpcMessage::Request(request_message) = message else {
            return None;
        };
        let ClientRequest::CallToolRequest(call) = request_message.request else {
            return None;
        };
        let tool = catalog::named(self.exposed.iter(), call.params.name.as_ref())?;
        let challenge = sign_in.challenge_for(tool, request)?;

        (!tool.public && !carries_credential(request, tool)).then_some((tool, challenge))
    }
}

/// Whether `request` carries a credential of a scheme `tool`'s route takes, valid or not: what the route gets of it,
/// read as each of its schemes reads it.
fn carries_credential(request: &Parts, tool: &Tool) -> bool {
    let credentials = holding(&Credentials::of(tool, &Caller::of(request)));

    tool.schemes
        .iter()
        .any(|(_, scheme)| scheme.carried(&credentials))
}

/// What every call of the server shares.
struct Shared {
    catalog: Arc<Catalog>,
    router: Router,
    limits: Limits,
    /// Whom a call is made for that no HTTP request carries: the caller the tools were given, or no one.
    caller: Arc<Caller>,
    /// The exposed tools, in the order of the document.
    exposed: Exposed,
    /// Their definitions, as `tools/list` gives them.
    tools: Vec<McpTool>,
    /// The sign-in of the endpoint's clients: none on stdin and stdout, which have no URL to point them at.
    sign_in: Option<SignIn>,
}

/// The MCP server of the exposed tools, which rmcp runs for each request of the endpoint, or once on
/// stdin and stdout.
#[derive(Clone)]
struct Bridge(Arc<Shared>);

impl Bridge {
    /// The server of the tools that `tools` exposes, each call made for their caller, whose clients sign in as
    /// `sign_in` says.
    fn new(tools: &Tools, sign_in: Option<SignIn>) -> Self {
        let exposed = tools.exposed();
        let definitions = exposed
            .iter()
            .map(|tool| definition(tool, tools.limits))
            .collect();

        Self(Arc::new(Shared {
            catalog: Arc::clone(&tools.catalog),
            router: tools.router.clone(),
            limits: tools.limits,
            caller: tools.caller.clone().unwrap_or_default(),
            exposed,
            tools: definitions,
            sign_in,
        }))
    }
}

/// The definition of `tool` that `tools/list` gives: its annotations from the method, and the `securitySchemes` of
/// its route, which ChatGPT reads.
fn definition(tool: &Tool, limits: Limits) -> McpTool {
    let Value::Object(schema) = tool.input_schema(limits) else {
        unreachable!("a tool's input schema is an object");
    };
    let method = &tool.method;
    let read_only = tool.read_only();
    let mut annotations = ToolAnnotations::new()
        .read_only(read_only)
        .idempotent(matches!(
            *method,
            Method::GET | Method::HEAD | Method::PUT | Method::DELETE
        ));

    // MCP reads a tool with no `destructiveHint` as destructive: a `PUT`, a `PATCH` or a `POST` may overwrite or
    // remove, which the method does not say, so they keep that default, and a `DELETE` says it.
    if read_only || *method == Method::DELETE {
        annotations = annotations.destructive(*method == Method::DELETE);
    }

    let definition = McpTool::new(tool.name.clone(), tool.full_description(), Arc::new(schema))
        .annotate(annotations);
    let schemes = security_schemes(tool);

    if schemes.is_empty() {
        return definition;
    }

    let mut meta = Map::new();

    meta.insert("securitySchemes".to_owned(), Value::Array(schemes));
    definition.with_meta(MetaObject(meta))
}

/// The `securitySchemes` of `tool` as ChatGPT reads them: `noauth` for a route that may go without a credential, and
/// `oauth2` with its scopes for each `openid` scheme it takes.
fn security_schemes(tool: &Tool) -> Vec<Value> {
    let mut schemes = Vec::new();

    if tool.public {
        schemes.push(json!({ "type": "noauth" }));
    }

    if takes_openid(tool) {
        schemes.push(json!({ "type": "oauth2", "scopes": tool.scopes }));
    }

    schemes
}

impl ServerHandler for Bridge {
    fn get_info(&self) -> InitializeResult {
        let info = &self.0.catalog.info;
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        let result = InitializeResult::new(capabilities).with_server_info(Implementation::new(
            info.title.clone(),
            info.version.clone(),
        ));

        match &info.description {
            Some(description) => result.with_instructions(description.clone()),
            None => result,
        }
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.0.tools.clone()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let shared = &self.0;
        let Some(tool) = catalog::named(shared.exposed.iter(), &request.name) else {
            return Err(ErrorData::invalid_params(unknown_tool(&request.name), None));
        };
        let parts = context.extensions.get::<Parts>();
        let of_request = parts.map(Caller::of);
        let caller = of_request.as_ref().unwrap_or(&shared.caller);
        let mut progress = McpProgress {
            peer: context.peer.clone(),
            token: context.meta.get_progress_token(),
        };
        let arguments = request.arguments.map_or(Value::Null, Value::Object);
        let arguments = match call::arguments(&request.name, arguments) {
            Ok(arguments) => arguments,
            Err(mistake) => return Ok(result(&mistake).into()),
        };
        let call = call::run(
            shared.router.clone(),
            tool,
            arguments,
            caller,
            shared.limits,
            Delivery::Stream,
            &mut progress,
        );

        let output = tokio::select! {
            output = call => output,
            () = context.ct.cancelled() => {
                return Err(ErrorData::internal_error("the call was cancelled", None));
            }
        };

        let mut result = result(&output);

        // ChatGPT shows its sign-in for a tool whose result carries the route's challenge, as a token that expired.
        if let (Some(StatusCode::UNAUTHORIZED), Some(sign_in), Some(parts)) =
            (output.status(), &shared.sign_in, parts)
            && let Some(challenge) = sign_in.challenge_for(tool, parts)
        {
            let mut meta = Map::new();

            meta.insert("mcp/www_authenticate".to_owned(), json!([challenge]));
            result = result.with_meta(Some(MetaObject(meta)));
        }

        Ok(result.into())
    }
}

/// The tool result of `output`.
fn result(output: &Output) -> CallToolResult {
    let content = vec![ContentBlock::text(output.text())];

    match output.is_error() {
        true => CallToolResult::error(content),
        false => CallToolResult::success(content),
    }
}

/// The bytes of `body`, an MCP request's: a 413 past `limit`, the request's `body_limit`, or past [`REQUEST_LIMIT`],
/// whichever is smaller, and a 400 when it cannot be read, as when its client goes away.
async fn whole_body(body: Body, limit: Option<BodyLimit>) -> Result<Vec<u8>, crate::Error> {
    let mut chunks = body.into_data_stream();
    let mut read = Vec::new();
    let most = limit.map_or(REQUEST_LIMIT, |BodyLimit(limit)| limit.min(REQUEST_LIMIT));

    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|error| {
            crate::Error::bad_request(format!("the MCP request could not be read: {error}"))
        })?;

        if read.len() + chunk.len() > most {
            return Err(too_large(Some(most)));
        }

        read.extend_from_slice(&chunk);
    }

    Ok(read)
}

/// The progress notifications of a stream tool's call, when the call asks for them with a token.
struct McpProgress {
    peer: Peer<RoleServer>,
    token: Option<ProgressToken>,
}

impl Progress for McpProgress {
    async fn item(&mut self, read: usize, most: usize) {
        let Some(token) = &self.token else {
            return;
        };

        #[expect(
            clippy::cast_precision_loss,
            reason = "a count of items, far under 2^52"
        )]
        let notification =
            ProgressNotificationParam::new(token.clone(), read as f64).with_total(most as f64);

        // A notification is a courtesy: a client gone is told nothing, and its call ends with the window.
        if let Err(error) = self.peer.notify_progress(notification).await {
            tracing::debug!(%error, "a progress notification was not sent");
        }
    }
}

#[cfg(test)]
mod tests {
    use http::header::HOST;

    use super::*;

    #[tokio::test]
    async fn a_body_is_read_up_to_its_limit() {
        let whole = vec![b'x'; REQUEST_LIMIT];

        assert_eq!(
            whole_body(Body::from(whole.clone()), None).await.unwrap(),
            whole
        );

        let past = whole_body(Body::from(vec![b'x'; REQUEST_LIMIT + 1]), None).await;

        assert_eq!(
            past.unwrap_err().status(),
            Some(StatusCode::PAYLOAD_TOO_LARGE)
        );
    }

    #[tokio::test]
    async fn a_body_that_fails_is_a_400() {
        let chunks: [Result<&[u8], std::io::Error>; 2] = [
            Ok(b"{\"jsonrpc\""),
            Err(std::io::Error::other("the client went away")),
        ];
        let failed = whole_body(Body::from_stream(futures_util::stream::iter(chunks)), None)
            .await
            .unwrap_err();

        assert_eq!(failed.status(), Some(StatusCode::BAD_REQUEST));
        assert!(failed.to_string().contains("could not be read"), "{failed}");
    }

    #[test]
    fn a_path_is_checked_before_axum_reads_it() {
        assert_eq!(check_path("/mcp"), Ok(()));
        assert_eq!(check_path("/api/mcp/"), Ok(()));
        assert_eq!(check_path("/v1/mcp-tools_2.0"), Ok(()));

        for path in [
            "",
            "mcp",
            "/{tenant}/mcp",
            "/mcp/*rest",
            "/:tenant/mcp",
            "/mcp?v=1",
            "/mcp#x",
            "/my mcp",
            "/m\"cp",
            "/m%20cp",
            "/mcp/é",
        ] {
            let error = check_path(path).unwrap_err();

            assert_eq!(error.kind(), ErrorKind::InvalidPath, "{path}");
        }
    }

    #[test]
    fn a_loopback_host_is_served_over_http() {
        for host in [
            "localhost",
            "LOCALHOST",
            "app.localhost",
            "127.0.0.1",
            "127.2.3.4",
            "[::1]",
        ] {
            assert!(is_loopback(host), "{host}");
        }

        for host in ["example.com", "localhost.example.com", "10.0.0.1", "[::2]"] {
            assert!(!is_loopback(host), "{host}");
        }
    }

    #[test]
    fn the_base_url_is_read_from_host_alone() {
        let request = |host: &str| {
            let (parts, ()) = http::Request::builder()
                .uri("/mcp")
                .header(HOST, host)
                .header("x-forwarded-host", "evil.example")
                .header("x-forwarded-proto", "http")
                .body(())
                .unwrap()
                .into_parts();

            base_url(&parts)
        };

        assert_eq!(
            request("notes.example.com").as_deref(),
            Some("https://notes.example.com")
        );
        assert_eq!(
            request("127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(request("not a host"), None);
    }
}
