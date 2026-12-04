//! `cors(origins)`: the pages of other origins a browser lets call the api.

use std::convert::Infallible;
use std::error::Error as StdError;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::Request;
use axum::response::Response;
use http::{HeaderName, HeaderValue, Method, Uri, header};
use tower_http::cors::{AllowHeaders, AllowOrigin, Cors};
use tower_service::Service;

use super::skeleton::layer_and_service;

/// How long a browser keeps the answer of a preflight, rather than asking again before each call.
const MAX_AGE: Duration = Duration::from_secs(60 * 60);

/// CORS for the pages of `origins`, on tower-http's `Cors`: a browser lets a page of one of them call the api and
/// read its answers, and a page of any other origin neither.
///
/// - An origin is written `https://app.example.com` or `http://localhost:5173`: a scheme, `http` or `https`, a host
///   and a port when it is not the scheme's default, with no path, no user and no query. The scheme and the host are
///   read case aside, an IPv6 address is compressed, `[::1]`, and a default port is dropped, as a browser sends them.
///   A host a browser reads as an IPv4 address is written as one, `127.0.0.1`.
/// - `https://*.example.com` stands for the subdomains of `example.com`, at any depth: `https://app.example.com` and
///   `https://a.b.example.com`, but not `https://example.com`, which is listed apart. The scheme and the port are
///   kept: `http://app.example.com` and `https://app.example.com:8443` are not among them, and
///   `https://*.example.com:8443` stands for the subdomains on that port. The `*` is the whole leftmost label, once,
///   and the domain after it has two labels or more and is no IP address. There is no list of public suffixes:
///   `https://*.github.io` trusts every site there, and a pattern trusts a subdomain whose DNS record someone else
///   took over.
/// - Every method a contract serves is allowed: `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE` and `OPTIONS`. Any
///   header a page asks for is allowed too, as the routes' headers, a scheme's and `X-Request-Id` are the
///   application's: the origins listed are trusted.
/// - A preflight is an `OPTIONS` request with an `Origin` and an `Access-Control-Request-Method`, which the layer
///   answers itself. Any other `OPTIONS` request is a call of the route, which answers it, with the headers of CORS.
/// - A page reads `Location`, `WWW-Authenticate`, `Retry-After`, `Allow` and `X-Request-Id` in an answer, beside the
///   headers every page reads.
/// - Credentials are not allowed: a page of another origin sends a token or a key in a header, which needs none, and
///   no cookie. A cookie scheme trusts the server's own origin alone: a call of another origin with its cookie whose
///   method is not `GET`, `HEAD` or `OPTIONS` is answered 403, whether its origin is listed here or not.
/// - A browser keeps the answer of a preflight for an hour.
///
/// ```
/// use quoll::server;
///
/// # fn api_router() -> axum::Router { axum::Router::new() }
/// # fn main() -> Result<(), server::InvalidOrigin> {
/// let router = server::builder()
///     .with(server::cors(["https://app.example.com"])?)
///     .into_router(api_router());
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// [`InvalidOrigin`] for the first of `origins` that is not an origin, as `*`, `null`, `https://example.com/app` or
/// `https://app-*.example.com`, or that is too wide, as `https://*.com`.
pub fn cors(
    origins: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<CorsLayer, InvalidOrigin> {
    let origins = Origins::parse(origins)?;

    let layer = tower_http::cors::CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            origins.allows(origin)
        }))
        .allow_methods([
            Method::GET,
            Method::HEAD,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(AllowHeaders::mirror_request())
        .expose_headers([
            header::LOCATION,
            header::WWW_AUTHENTICATE,
            header::RETRY_AFTER,
            header::ALLOW,
            HeaderName::from_static("x-request-id"),
        ])
        .max_age(MAX_AGE);

    Ok(CorsLayer(layer))
}

/// A list of origins and patterns of subdomains, parsed once, which tells whether a request's `Origin` is one of them.
#[derive(Debug, Clone)]
pub(crate) struct Origins(Vec<Allowed>);

/// An entry of [`Origins`].
#[derive(Debug, Clone)]
enum Allowed {
    /// An origin, as a browser writes it.
    Exact(HeaderValue),
    /// The subdomains of a domain, at any depth: `start` is `https://`, and `end` is `.example.com` or
    /// `.example.com:8443`.
    Subdomains { start: String, end: String },
}

impl Origins {
    /// Parses each entry of `origins`: an origin, `https://app.example.com`, or the subdomains of a domain,
    /// `https://*.example.com`.
    ///
    /// # Errors
    ///
    /// [`InvalidOrigin`] for the first entry that is neither.
    pub(crate) fn parse(
        origins: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Self, InvalidOrigin> {
        origins
            .into_iter()
            .map(|origin| Allowed::parse(origin.as_ref()))
            .collect::<Result<Vec<_>, _>>()
            .map(Origins)
    }

    /// Whether `origin`, the `Origin` of a request as a browser sends it, is one of the list's.
    pub(crate) fn allows(&self, origin: &HeaderValue) -> bool {
        self.0
            .iter()
            .any(|allowed| allowed.allows(origin.as_bytes()))
    }
}

impl Allowed {
    /// `entry` as an origin, or as the subdomains of a domain when its host's leftmost label is `*`.
    fn parse(entry: &str) -> Result<Self, InvalidOrigin> {
        let not_an_origin = || InvalidOrigin::new(entry, Refusal::NotAnOrigin);
        let pattern = entry
            .split_once("://")
            .and_then(|(scheme, rest)| Some((scheme, rest.strip_prefix("*.")?)));

        let Some((scheme, domain)) = pattern else {
            if entry.contains('*') {
                return Err(not_an_origin());
            }

            return origin_parts(entry)
                .and_then(|parts| parts.value())
                .map(Allowed::Exact)
                .ok_or_else(not_an_origin);
        };

        if domain.contains('*') {
            return Err(not_an_origin());
        }

        // The domain is read as an origin of its own: its case, its default port and no path, as an exact entry.
        let parts = origin_parts(&format!("{scheme}://{domain}")).ok_or_else(not_an_origin)?;
        let host = &parts.host;

        // No IP address, and no empty label: `*..example.com`, or a final dot, which no browser sends.
        if host.starts_with('[')
            || host.parse::<Ipv4Addr>().is_ok()
            || host.split('.').any(str::is_empty)
        {
            return Err(not_an_origin());
        }

        if !host.contains('.') {
            return Err(InvalidOrigin::new(entry, Refusal::TooWide));
        }

        Ok(Allowed::Subdomains {
            start: format!("{}://", parts.scheme),
            end: format!(".{host}{}", parts.port_text()),
        })
    }

    /// Whether `origin` is this entry's: the same bytes for an origin, as tower-http's `AllowOrigin::list` compares
    /// them, and for subdomains, labels between the scheme and the domain, each one a browser could send.
    fn allows(&self, origin: &[u8]) -> bool {
        match self {
            Allowed::Exact(value) => value.as_bytes() == origin,
            Allowed::Subdomains { start, end } => origin
                .strip_prefix(start.as_bytes())
                .and_then(|rest| rest.strip_suffix(end.as_bytes()))
                .is_some_and(|labels| labels.split(|byte| *byte == b'.').all(is_label)),
        }
    }
}

/// Whether `label` is a label of a host as a browser sends it: lowercase letters, digits, `-` and `_`, punycode
/// included, and not empty.
fn is_label(label: &[u8]) -> bool {
    !label.is_empty()
        && label.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

/// An origin as a browser writes it in `Origin`.
struct OriginParts {
    /// `http` or `https`.
    scheme: &'static str,
    /// The host, as [`host_value`] writes it.
    host: String,
    /// The port, unless it is the scheme's default.
    port: Option<u16>,
}

impl OriginParts {
    /// `:8443`, or nothing for the scheme's default.
    fn port_text(&self) -> String {
        self.port.map(|port| format!(":{port}")).unwrap_or_default()
    }

    /// `https://app.example.com:8443`, as a header's value.
    fn value(&self) -> Option<HeaderValue> {
        HeaderValue::try_from(format!(
            "{}://{}{}",
            self.scheme,
            self.host,
            self.port_text()
        ))
        .ok()
    }
}

/// `origin` as a browser writes it in `Origin`: its scheme and its host in lowercase, and its port unless it is the
/// scheme's default. `None` for what is not an origin.
fn origin_parts(origin: &str) -> Option<OriginParts> {
    let uri: Uri = origin.parse().ok()?;
    let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
        return None;
    };

    // `http` reads a URI with no path as one whose path is `/`: the text tells them apart.
    if origin.len() != scheme.len() + "://".len() + authority.as_str().len() {
        return None;
    }

    let (scheme, default_port) = match scheme.to_ascii_lowercase().as_str() {
        "http" => ("http", 80),
        "https" => ("https", 443),
        _ => return None,
    };

    if authority.as_str().contains('@') || authority.host().is_empty() {
        return None;
    }

    // `http` does not check the port: `:`, `:99999` or `:+80` would read as no port, the scheme's default.
    let port = match &authority.as_str()[authority.host().len()..] {
        "" => None,
        after_host => {
            let digits = after_host.strip_prefix(':').filter(|digits| {
                !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
            })?;

            Some(digits.parse::<u16>().ok()?)
        }
    };

    Some(OriginParts {
        scheme,
        host: host_value(authority.host())?,
        port: port.filter(|port| *port != default_port),
    })
}

/// `host` as a browser writes it in `Origin`, which the URL standard serializes: a name in lowercase, an IPv6 address
/// compressed, `[::1]`. `None` for a host a browser would read as an IPv4 address written otherwise than as one,
/// `127.1` or `0x7f.0.0.1`, and for an IPv6 address that is not one.
fn host_value(host: &str) -> Option<String> {
    if let Some(address) = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
    {
        let address: Ipv6Addr = address.parse().ok()?;

        return Some(format!("[{}]", ipv6_text(address)));
    }

    let host = host.to_ascii_lowercase();
    // The URL standard reads a host whose last label is a number as an IPv4 address.
    let last = host
        .trim_end_matches('.')
        .rsplit('.')
        .next()
        .unwrap_or_default();
    let numeric = !last.is_empty()
        && (last.bytes().all(|byte| byte.is_ascii_digit()) || last.starts_with("0x"));

    if numeric && host.parse::<Ipv4Addr>().is_err() {
        return None;
    }

    Some(host)
}

/// An IPv6 address as the URL standard writes it: its eight pieces in lowercase hex, the first of its longest runs of
/// two zero pieces or more as `::`, and never an IPv4 address inside, as Rust's `Display` writes `::ffff:1.2.3.4`.
fn ipv6_text(address: Ipv6Addr) -> String {
    let pieces = address.segments();
    let mut longest = (0, 0);
    let mut index = 0;

    while index < pieces.len() {
        let start = index;

        while index < pieces.len() && pieces[index] == 0 {
            index += 1;
        }

        if index - start > longest.1 {
            longest = (start, index - start);
        }

        index += 1;
    }

    let hex = |pieces: &[u16]| {
        pieces
            .iter()
            .map(|piece| format!("{piece:x}"))
            .collect::<Vec<_>>()
            .join(":")
    };
    let (start, length) = longest;

    if length < 2 {
        return hex(&pieces);
    }

    format!(
        "{}::{}",
        hex(&pieces[..start]),
        hex(&pieces[start + length..])
    )
}

/// An origin given to [`cors`] that is not one, or a pattern of subdomains that is too wide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidOrigin {
    origin: String,
    refusal: Refusal,
}

/// Why an entry is an [`InvalidOrigin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Neither an origin nor a pattern of subdomains.
    NotAnOrigin,
    /// A pattern whose domain is one label, `https://*.com`.
    TooWide,
}

impl InvalidOrigin {
    fn new(origin: &str, refusal: Refusal) -> Self {
        InvalidOrigin {
            origin: origin.to_owned(),
            refusal,
        }
    }

    /// The origin, as it was given.
    pub fn origin(&self) -> &str {
        &self.origin
    }
}

impl fmt::Display for InvalidOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let origin = &self.origin;

        match self.refusal {
            Refusal::NotAnOrigin => write!(
                f,
                "`{origin}` is not an origin: write `https://host`, `https://host:port` or `https://*.host`, \
                 with no path"
            ),
            Refusal::TooWide => write!(
                f,
                "`{origin}` is too wide: a `*` stands for the subdomains of a domain, as \
                 `https://*.example.com`"
            ),
        }
    }
}

impl StdError for InvalidOrigin {}

/// The layer [`cors`] gives.
#[derive(Debug, Clone)]
pub struct CorsLayer(tower_http::cors::CorsLayer);

/// The service of [`CorsLayer`].
#[derive(Debug, Clone)]
pub struct CorsService<S>(Cors<RestoreOptions<S>>);

/// Whether `request` is a preflight, as a browser sends one before a call: tower-http's `Cors` takes any `OPTIONS`
/// request for one, which would answer a route's own `OPTIONS` in its place.
fn is_preflight(request: &Request) -> bool {
    let headers = request.headers();

    request.method() == Method::OPTIONS
        && headers.contains_key(header::ORIGIN)
        && headers.contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
}

/// Marks an `OPTIONS` call of a route, given to tower-http's `Cors` as a `GET`, so that it gets the headers of a call
/// and reaches the route, where [`RestoreOptions`] gives it back its method.
#[derive(Debug, Clone, Copy)]
struct ActualOptions;

/// The route under [`CorsService`], which gives an `OPTIONS` call back its method.
#[derive(Debug, Clone)]
struct RestoreOptions<S>(S);

impl<S: Service<Request>> Service<Request> for RestoreOptions<S> {
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request) -> S::Future {
        if request.extensions_mut().remove::<ActualOptions>().is_some() {
            *request.method_mut() = Method::OPTIONS;
        }

        self.0.call(request)
    }
}

layer_and_service! {
    CorsLayer => CorsService, ready when 0 is;
    where {
        S: Service<Request, Response = Response, Error = Infallible> + Send + 'static,
        S::Future: Send + 'static,
    }

    fn layer(&self, inner) {
        CorsService(self.0.layer(RestoreOptions(inner)))
    }

    fn call(&mut self, mut request) {
        if request.method() == Method::OPTIONS && !is_preflight(&request) {
            *request.method_mut() = Method::GET;
            request.extensions_mut().insert(ActualOptions);
        }

        Box::pin(self.0.call(request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(origin: &str) -> Result<String, InvalidOrigin> {
        match Allowed::parse(origin)? {
            Allowed::Exact(value) => Ok(value.to_str().expect("ASCII").to_owned()),
            Allowed::Subdomains { start, end } => Ok(format!("{start}*{end}")),
        }
    }

    fn allows(entry: &str, origin: &str) -> bool {
        Origins::parse([entry])
            .expect(entry)
            .allows(&HeaderValue::from_str(origin).expect(origin))
    }

    #[test]
    fn an_origin_is_written_as_a_browser_sends_it() {
        assert_eq!(
            written("https://app.example.com").as_deref(),
            Ok("https://app.example.com")
        );
        assert_eq!(
            written("HTTPS://App.Example.COM:443").as_deref(),
            Ok("https://app.example.com")
        );
        assert_eq!(
            written("http://localhost:80").as_deref(),
            Ok("http://localhost")
        );
        assert_eq!(
            written("http://localhost:5173").as_deref(),
            Ok("http://localhost:5173")
        );
        assert_eq!(
            written("https://[::1]:8443").as_deref(),
            Ok("https://[::1]:8443")
        );
        assert_eq!(
            written("http://127.0.0.1:5173").as_deref(),
            Ok("http://127.0.0.1:5173")
        );
    }

    #[test]
    fn an_ipv6_address_is_written_compressed_as_a_browser_sends_it() {
        for (given, sent) in [
            ("http://[0:0:0:0:0:0:0:1]:5173", "http://[::1]:5173"),
            ("http://[::1]", "http://[::1]"),
            (
                "http://[2001:0DB8:0:0:1:0:0:1]",
                "http://[2001:db8::1:0:0:1]",
            ),
            ("http://[2001:db8:0:0:0:0:0:0]", "http://[2001:db8::]"),
            ("http://[0:0:0:0:0:0:0:0]", "http://[::]"),
            ("http://[1:0:1:0:1:0:1:0]", "http://[1:0:1:0:1:0:1:0]"),
            ("http://[::ffff:1.2.3.4]", "http://[::ffff:102:304]"),
        ] {
            assert_eq!(written(given).as_deref(), Ok(sent), "{given}");
        }
    }

    #[test]
    fn what_is_not_an_origin_is_refused() {
        for origin in [
            "",
            "*",
            "null",
            "app.example.com",
            "ftp://example.com",
            "https://example.com/",
            "https://example.com/app",
            "https://example.com?x=1",
            "https://ana@example.com",
            "https://",
            "https://app.example.com:",
            "https://app.example.com:99999",
            "https://app.example.com:+80",
            "http://127.1",
            "http://0x7f.0.0.1",
            "http://127.000.0.1",
            "http://[::1::2]",
        ] {
            let error = written(origin).expect_err(origin);

            assert_eq!(error.origin(), origin);
        }
    }

    #[test]
    fn a_pattern_of_subdomains_is_read_as_its_domain_is() {
        for (given, read) in [
            ("https://*.example.com", "https://*.example.com"),
            ("HTTPS://*.Example.COM:443", "https://*.example.com"),
            ("https://*.example.com:8443", "https://*.example.com:8443"),
            ("http://*.example.com:80", "http://*.example.com"),
            (
                "https://*.xn--bcher-kva.example",
                "https://*.xn--bcher-kva.example",
            ),
            ("https://*.co.uk", "https://*.co.uk"),
            ("https://*.github.io", "https://*.github.io"),
        ] {
            assert_eq!(written(given).as_deref(), Ok(read), "{given}");
        }
    }

    #[test]
    fn a_star_anywhere_else_is_not_an_origin() {
        for entry in [
            "*",
            "*.com",
            "https://*",
            "https://*.",
            "http://localhost:*",
            "https://*.example.com:*",
            "https://app-*.example.com",
            "https://*-preview.example.com",
            "https://app.*.example.com",
            "https://*.*.example.com",
            "https://*.1.2.3.4",
            "https://*.[::1]",
            "https://*..example.com",
            "https://*.example.com.",
            "https://*.example.com/",
            "https://*.bücher.example",
            "ftp://*.example.com",
        ] {
            let error = written(entry).expect_err(entry);

            assert_eq!(error.origin(), entry);
            assert_eq!(
                error.to_string(),
                format!(
                    "`{entry}` is not an origin: write `https://host`, `https://host:port` or \
                     `https://*.host`, with no path"
                ),
            );
        }
    }

    #[test]
    fn a_pattern_over_one_label_is_too_wide() {
        for entry in ["https://*.com", "http://*.localhost:5173"] {
            let error = written(entry).expect_err(entry);

            assert_eq!(error.origin(), entry);
            assert_eq!(
                error.to_string(),
                format!(
                    "`{entry}` is too wide: a `*` stands for the subdomains of a domain, as \
                     `https://*.example.com`"
                ),
            );
        }
    }

    #[test]
    fn a_pattern_allows_the_subdomains_of_its_domain_alone() {
        for (origin, allowed) in [
            ("https://app.example.com", true),
            ("https://a.b.example.com", true),
            ("https://xn--bcher-kva.example.com", true),
            ("https://my_app-2.example.com", true),
            ("https://example.com", false),
            ("http://app.example.com", false),
            ("https://app.example.com:8443", false),
            ("https://app.example.com:443", false),
            ("https://evil-example.com", false),
            ("https://app.example.com.evil.com", false),
            ("https://APP.example.com", false),
            ("https://.example.com", false),
            ("https://a..example.com", false),
            ("https://evil.com:443@app.example.com", false),
            ("https://evil.com/.example.com", false),
            ("null", false),
        ] {
            assert_eq!(allows("https://*.example.com", origin), allowed, "{origin}");
        }
    }

    #[test]
    fn a_pattern_keeps_its_port_and_its_domain() {
        assert!(allows(
            "https://*.example.com:8443",
            "https://app.example.com:8443"
        ));
        assert!(!allows(
            "https://*.example.com:8443",
            "https://app.example.com"
        ));
        assert!(!allows(
            "https://*.example.com:8443",
            "https://app.example.com:8444"
        ));
        assert!(allows(
            "https://*.xn--bcher-kva.example",
            "https://app.xn--bcher-kva.example"
        ));
        assert!(!allows(
            "https://*.xn--bcher-kva.example",
            "https://xn--bcher-kva.example"
        ));
    }

    #[test]
    fn an_origin_allows_itself_as_a_browser_sends_it() {
        assert!(allows(
            "HTTPS://App.Example.COM:443",
            "https://app.example.com"
        ));
        assert!(!allows(
            "https://app.example.com",
            "https://App.example.com"
        ));
        assert!(!allows(
            "https://app.example.com",
            "https://a.app.example.com"
        ));
    }

    #[test]
    fn the_error_says_what_to_write() {
        let error = cors(["https://example.com/app"]).expect_err("a path");

        assert_eq!(
            error.to_string(),
            "`https://example.com/app` is not an origin: write `https://host`, `https://host:port` or `https://*.host`, with no path"
        );
    }
}
