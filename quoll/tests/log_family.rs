//! The family of the lines `log::Scrubbed` reads: each format a log line takes, times each place a secret sits in it,
//! and the clean texts that must stay. The formats are the fmt layer's full, compact, pretty, JSON and ANSI, logfmt,
//! the `Debug` of a `reqwest::Error`, and the `Debug` of a struct with a `url::Url` field.
//!
//! In each cell the scrubbed line holds no secret, keeps its host, and still parses as JSON where the raw one did; its
//! ANSI codes and the fields beside the secret, `status=500`, `page=2`, `state=s1`, are all there.

use std::io::Write;
use std::sync::Arc;

use quoll::log::Scrubbed;
use tracing::Subscriber;

use crate::support::written::Written;

mod support {
    pub(crate) mod written;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Format {
    Full,
    Compact,
    Pretty,
    Json,
    Ansi,
    Logfmt,
    DebugOfReqwest,
    DebugOfAStruct,
}

const FORMATS: [Format; 8] = [
    Format::Full,
    Format::Compact,
    Format::Pretty,
    Format::Json,
    Format::Ansi,
    Format::Logfmt,
    Format::DebugOfReqwest,
    Format::DebugOfAStruct,
];

/// A subscriber of `format` writing to `written`, through `Scrubbed` or not.
fn subscriber(
    format: Format,
    written: Written,
    scrubbed: bool,
) -> Box<dyn Subscriber + Send + Sync> {
    let writer = move || -> Box<dyn Write> {
        if scrubbed {
            Box::new(Scrubbed::new(written.clone()))
        } else {
            Box::new(written.clone())
        }
    };
    let builder = tracing_subscriber::fmt()
        .with_writer(writer)
        .without_time()
        .with_target(false);

    match format {
        Format::Compact => Box::new(builder.compact().with_ansi(false).finish()),
        Format::Pretty => Box::new(builder.pretty().with_ansi(false).finish()),
        Format::Json => Box::new(builder.json().finish()),
        Format::Ansi => Box::new(builder.with_ansi(true).finish()),
        _ => Box::new(builder.with_ansi(false).finish()),
    }
}

/// A place a secret sits in: the text that holds it, the secret, and the host that must stay.
struct Place {
    name: &'static str,
    text: &'static str,
    secret: &'static str,
    host: Option<&'static str>,
}

const PLACES: [Place; 19] = [
    Place {
        name: "userinfo",
        text: "https://ana:pw-u1@h.example/p?page=2",
        secret: "pw-u1",
        host: Some("h.example"),
    },
    Place {
        name: "query key",
        text: "https://h.example/p?page=2&token=tok-q1",
        secret: "tok-q1",
        host: Some("h.example"),
    },
    Place {
        name: "fragment key of a hash route",
        text: "https://h.example/#/cb?access_token=tok-f1&state=s1",
        secret: "tok-f1",
        host: Some("h.example"),
    },
    Place {
        name: "bearer, header",
        text: "authorization: Bearer tok-h1x",
        secret: "tok-h1x",
        host: None,
    },
    Place {
        name: "bearer, JSON",
        text: "{\"authorization\":\"bearer abcdefgh\"}",
        secret: "abcdefgh",
        host: None,
    },
    Place {
        name: "bearer, prose",
        text: "the server refused bearer QwErTyUiOpAsDfGh",
        secret: "QwErTyUiOpAsDfGh",
        host: None,
    },
    Place {
        name: "logfmt field",
        text: "password=pw-l1 status=500",
        secret: "pw-l1",
        host: None,
    },
    Place {
        name: "JSON member",
        text: "{\"client_secret\":\"pw-j1\",\"status\":500}",
        secret: "pw-j1",
        host: None,
    },
    Place {
        name: "single-quoted value",
        text: "login with password='pw-s1'",
        secret: "pw-s1",
        host: None,
    },
    Place {
        name: "spaced name, TOML",
        text: "password = \"pw-t1\"",
        secret: "pw-t1",
        host: None,
    },
    Place {
        name: "spaced name, JSON",
        text: "{\"token\" : \"tok-t2\", \"status\" : 500}",
        secret: "tok-t2",
        host: None,
    },
    Place {
        name: "JSON member with an escape",
        text: "{\"password\":\"pw-e1\\\"pw-e2\"}",
        secret: "pw-e2",
        host: None,
    },
    Place {
        name: "quoted value with blanks",
        text: "password: \"pw-b1 pw-b2\"",
        secret: "pw-b2",
        host: None,
    },
    Place {
        name: "compound name",
        text: "https://h.example/a?user[password]=pw-c1&page=2",
        secret: "pw-c1",
        host: Some("h.example"),
    },
    Place {
        name: "dotted name",
        text: "db.password=pw-c2 status=500",
        secret: "pw-c2",
        host: None,
    },
    Place {
        name: "basic, header",
        text: "authorization: Basic cHctYmFzaWM6eA==",
        secret: "cHctYmFzaWM6eA==",
        host: None,
    },
    Place {
        name: "api key, header",
        text: "x-api-key: pw-k1",
        secret: "pw-k1",
        host: None,
    },
    Place {
        name: "cookie, header",
        text: "cookie: session=pw-ck1; theme=dark",
        secret: "pw-ck1",
        host: None,
    },
    Place {
        name: "headers, JSON",
        text: "{\"authorization\":\"Basic cHctaGo6eA==\",\"set-cookie\":\"sid=pw-sc1; Path=/\"}",
        secret: "pw-sc1",
        host: None,
    },
];

/// URLs with an `@` and no secret, their host, and whether the scrub changes them: the decided fallback after a port,
/// and a user.
const CLEAN_URLS: [(&str, &str, bool); 11] = [
    (
        "https://mastodon.social/@ana/110312",
        "mastodon.social",
        false,
    ),
    ("https://medium.com/@ana/my-post-123", "medium.com", false),
    (
        "https://www.npmjs.com/package/@types/node",
        "www.npmjs.com",
        false,
    ),
    (
        "https://unpkg.com/@scope/pkg@1.2.3/dist/x.js",
        "unpkg.com",
        false,
    ),
    (
        "https://cdn.jsdelivr.net/npm/@scope/pkg@1.2.3/x.js",
        "cdn.jsdelivr.net",
        false,
    ),
    (
        "https://api.example/users?email=ana@x.example",
        "api.example",
        false,
    ),
    (
        "http://localhost:8080/users?email=ana@x.example",
        "localhost:8080",
        false,
    ),
    (
        "https://www.google.com/maps/@48.85,2.35,15z",
        "www.google.com",
        false,
    ),
    ("http://localhost:3000/@ana", "localhost:3000", true),
    (
        "https://gitlab.example:8443/@ana/project",
        "gitlab.example:8443",
        true,
    ),
    (
        "ssh://git@github.com:22/org/repo.git",
        "github.com:22",
        true,
    ),
];

/// Prose with `bearer` and no token.
const PROSE: [&str; 7] = [
    "the bearer of the token",
    "bearer authentication failed",
    "missing bearer token",
    "expected a bearer token in the Authorization header",
    "authorization header must start with bearer",
    "bearer token expired",
    "WWW-Authenticate: Bearer realm=\"api\", error=\"invalid_token\"",
];

#[derive(Debug)]
#[expect(dead_code, reason = "only its Debug is read")]
struct Call {
    target: String,
    upstream: Option<reqwest::Url>,
    status: u16,
}

#[derive(Debug)]
#[expect(dead_code, reason = "only its Debug is read")]
struct Entry {
    key: &'static str,
    auth: &'static str,
}

/// The raw and the scrubbed lines `emit` writes in `format`.
fn rendered(format: Format, emit: &dyn Fn()) -> (String, String) {
    let raw = Written::default();
    let scrubbed = Written::default();

    tracing::subscriber::with_default(subscriber(format, raw.clone(), false), emit);
    tracing::subscriber::with_default(subscriber(format, scrubbed.clone(), true), emit);
    (raw.take(), scrubbed.take())
}

/// A logfmt line that holds `text`, raw and scrubbed.
fn logfmt(text: &str) -> (String, String) {
    let quoted = text.replace('\\', "\\\\").replace('"', "\\\"");
    let line = format!("level=warn msg=\"call failed: {quoted}\" detail=\"{quoted}\" status=500\n");
    let mut writer = Scrubbed::new(Vec::new());

    writer
        .write_all(line.as_bytes())
        .expect("a Vec takes every write");
    (line, String::from_utf8(writer.into_inner()).expect("UTF-8"))
}

/// The lines of `text` in `format`, raw and scrubbed; `None` for the `Debug` of a reqwest error with no URL.
fn lines(
    format: Format,
    text: &'static str,
    error: Option<&Arc<reqwest::Error>>,
) -> Option<(String, String)> {
    match format {
        Format::Logfmt => Some(logfmt(text)),
        Format::DebugOfReqwest => {
            let error = Arc::clone(error?);

            Some(rendered(Format::Full, &move || {
                tracing::warn!(error = ?error, status = 500, "call failed");
            }))
        }
        Format::DebugOfAStruct => {
            let call = Call {
                target: text.to_owned(),
                upstream: reqwest::Url::parse(text)
                    .ok()
                    .filter(|_| text.contains("://")),
                status: 500,
            };

            Some(rendered(Format::Full, &move || {
                tracing::warn!(call = ?call, status = 500, "call failed");
            }))
        }
        _ => Some(rendered(format, &move || {
            tracing::warn!(
                detail = %text,
                quoted = ?text,
                status = 500,
                "call failed: {text},status=500 url: \"{text}\""
            );
        })),
    }
}

/// The ANSI codes of `line`, in order.
fn ansi_codes(line: &str) -> Vec<&str> {
    let mut codes = Vec::new();
    let mut rest = line;

    while let Some(at) = rest.find('\u{1b}') {
        let end = rest[at..].find('m').map_or(rest.len(), |m| at + m + 1);

        codes.push(&rest[at..end]);
        rest = &rest[end..];
    }
    codes
}

/// What is wrong with `scrubbed` against `raw`: a secret shown, a line broken, or a host lost.
fn faults(
    format: Format,
    raw: &str,
    scrubbed: &str,
    secret: Option<&str>,
    host: Option<&str>,
) -> Vec<&'static str> {
    let mut found = Vec::new();
    let parses = |text: &str| {
        text.lines()
            .all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok())
    };
    let neighbour_lost = [
        "status=500",
        "page=2",
        "state=s1",
        "status: 500",
        "\"status\":500",
    ]
    .iter()
    .any(|neighbour| raw.matches(neighbour).count() != scrubbed.matches(neighbour).count());

    if secret.is_some_and(|secret| scrubbed.contains(secret)) {
        found.push("LEAK");
    }

    if format == Format::Json && parses(raw) && !parses(scrubbed)
        || ansi_codes(raw) != ansi_codes(scrubbed)
        || neighbour_lost
    {
        found.push("BREAK");
    }

    if host.is_some_and(|host| raw.matches(host).count() != scrubbed.matches(host).count()) {
        found.push("HOST");
    }
    found
}

/// The reqwest error of a call of each place's URL, on a port where nothing listens.
async fn errors() -> Vec<Option<Arc<reqwest::Error>>> {
    let client = reqwest::Client::new();
    let mut errors = Vec::new();

    for place in &PLACES {
        let error = match place.host {
            Some(host) => {
                let url = place.text.replace(host, "127.0.0.1:1");

                Some(Arc::new(
                    client.get(&url).send().await.expect_err("refused"),
                ))
            }
            None => None,
        };

        errors.push(error);
    }
    errors
}

#[tokio::test]
async fn each_secret_in_each_format_is_masked_and_the_line_kept() {
    let errors = errors().await;

    for format in FORMATS {
        for (place, error) in PLACES.iter().zip(&errors) {
            let host = match format {
                Format::DebugOfReqwest => place.host.map(|_| "127.0.0.1:1"),
                _ => place.host,
            };
            let Some((raw, scrubbed)) = lines(format, place.text, error.as_ref()) else {
                continue;
            };

            // reqwest moves a URL's userinfo into a sensitive `Authorization` header: its error never held it.
            let held = format != Format::DebugOfReqwest || place.name != "userinfo";

            assert_eq!(
                raw.contains(place.secret),
                held,
                "{format:?}, {}: the raw line: {raw}",
                place.name
            );
            assert_eq!(
                faults(format, &raw, &scrubbed, Some(place.secret), host),
                Vec::<&str>::new(),
                "{format:?}, {}:\n{raw}\n{scrubbed}",
                place.name
            );
        }
    }
}

#[test]
fn a_clean_url_keeps_its_host_but_for_the_decided_fallback() {
    for format in FORMATS
        .into_iter()
        .filter(|&format| format != Format::DebugOfReqwest)
    {
        for (url, host, changed) in CLEAN_URLS {
            let (raw, scrubbed) = lines(format, url, None).expect("a line");
            let found = faults(format, &raw, &scrubbed, None, Some(host));

            assert_eq!(
                raw != scrubbed,
                changed,
                "{format:?}, {url}:\n{raw}\n{scrubbed}"
            );
            assert!(
                !found.contains(&"BREAK"),
                "{format:?}, {url}:\n{raw}\n{scrubbed}"
            );

            // After a port, an `@` in the path reads as a password's end: the host the fallback takes.
            let fallback = url.contains(":3000/@") || url.contains(":8443/@");

            assert_eq!(
                found.contains(&"HOST"),
                fallback,
                "{format:?}, {url}:\n{raw}\n{scrubbed}"
            );
        }
    }
}

#[test]
fn prose_with_bearer_is_left_as_it_is() {
    for format in FORMATS
        .into_iter()
        .filter(|&format| format != Format::DebugOfReqwest)
    {
        for text in PROSE {
            let (raw, scrubbed) = lines(format, text, None).expect("a line");

            assert_eq!(raw, scrubbed, "{format:?}, {text}");
        }
    }
}

#[test]
fn fields_named_key_and_auth_are_kept() {
    let line = "level=warn msg=\"a cached value failed to load\" key=user:42 auth=basic\n";
    let mut writer = Scrubbed::new(Vec::new());

    writer
        .write_all(line.as_bytes())
        .expect("a Vec takes every write");
    assert_eq!(writer.into_inner(), line.as_bytes(), "logfmt");

    let entry = Entry {
        key: "user:42",
        auth: "basic",
    };
    let (raw, scrubbed) = rendered(Format::Full, &move || {
        tracing::warn!(entry = ?entry, "a cached value failed to load");
    });

    assert_eq!(raw, scrubbed, "Debug");

    for format in [
        Format::Full,
        Format::Compact,
        Format::Pretty,
        Format::Json,
        Format::Ansi,
    ] {
        let (raw, scrubbed) = rendered(format, &|| {
            tracing::warn!(
                key = "user:42",
                auth = "basic",
                "a cached value failed to load"
            );
        });

        assert_eq!(raw, scrubbed, "{format:?}");
    }
}
