//! The checks of the scan on random lines, on a fixed seed that `SCAN_SEED` changes, `SCAN_CASES` lines each.
//!
//! - The generator's oracle: records whose secrets the generator knows, written in six formats and nested in strings
//!   up to three deep. The line expected is the same record written with its secrets masked: the oracle never asks
//!   the scan.
//! - The properties: on lines of random pieces, the delimiters of the scrubbed line are a subsequence of the line's,
//!   its ANSI codes are kept, and a JSON line still parses.
//! - The prefilter: where it finds no name, the full scan masks nothing.

use super::*;

/// A xorshift generator, so that a failing seed fails again.
struct Rng(u64);

impl Rng {
    /// The generator of `SCAN_SEED`, or of `seed`.
    fn seeded(seed: u64) -> Self {
        Self(env("SCAN_SEED", seed))
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, count: usize) -> usize {
        (self.next() % count as u64) as usize
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.below(list.len())]
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// The number in the variable `name`, or `default`.
fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn cases() -> u64 {
    env("SCAN_CASES", 200_000)
}

/// The value of a field.
#[derive(Debug, Clone)]
enum Value {
    /// A secret, and how it shows once masked.
    Secret(String, String),
    Plain(String),
    Number(u64),
    /// A secret once masked: how it shows, and the secret, whose bytes decide its quoting.
    Shown(String, String),
    /// A record written in a format of its own, as the text of a string.
    Text(Box<Record>, Format),
}

#[derive(Debug, Clone)]
struct Record {
    fields: Vec<(String, Value)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// tracing's fmt line.
    Logfmt,
    Debug,
    Json,
    /// The `Debug` of a `HeaderMap`.
    Headers,
    Query,
    /// An `authorization` header.
    Header,
}

const FORMATS: [Format; 6] = [
    Format::Logfmt,
    Format::Debug,
    Format::Json,
    Format::Headers,
    Format::Query,
    Format::Header,
];

const SENSITIVE_NAMES: &[&str] = &[
    "password",
    "token",
    "secret",
    "api_key",
    "passwd",
    "client_secret",
    "x-api-key",
    "db.password",
    "user[password]",
    "access_token",
];
const QUERY_NAMES: &[&str] = &["token", "access_token", "password", "key", "sig"];
const PLAIN_NAMES: &[&str] = &[
    "status", "user", "detail", "hint", "path", "code", "region", "message",
];
/// Plain values that look like the start of a pair, a quote or an escape.
const TRICKY: &[&str] = &[
    "expected token: ",
    "bad password:",
    "token:",
    "password = ",
    "the token expired",
    "password reset",
    "invalid secret : ",
    "a, b",
    "o'brien",
    "say \"hi\"",
    "C:\\temp\\new",
    "ok",
    "line\nnext",
    "tab\there",
    "é ☕",
    "{\"password\":",
    "[db]",
    "a::b",
    "not a token=",
    "hint: \"x\"",
];
const KNOWN_SCHEMES: &[&str] = &["Basic", "Bearer", "bearer", "Digest", "Negotiate"];
const UNKNOWN_SCHEMES: &[&str] = &["Token", "token", "Custom", "ApiKey", "permission"];

/// A secret that begins with `S<id>a` and ends with `S<id>z`, so that any part of it that shows is found. A bare one
/// holds only what a query or logfmt writes unquoted.
fn secret(rng: &mut Rng, id: usize, bare: bool) -> String {
    const QUOTED: &[&str] = &[
        "a", "Z", "7", " ", ",", ";", "#", "&", "'", "\"", "\\", ":", "=", "/", ".", "{", "}", "(",
        ")", "[", "]", "é", "\t", "\n", "x y", "-", "_",
    ];
    const BARE: &[&str] = &["a", "Z", "7", "-", "_", ".", "~", "+", "/", "q"];

    let parts = if bare { BARE } else { QUOTED };
    let body: String = (0..rng.below(12)).map(|_| rng.pick(parts)).collect();

    format!("S{id}a{body}S{id}z")
}

fn record(rng: &mut Rng, ids: &mut usize, depth: usize, format: Format) -> Record {
    let mut fields = Vec::new();

    for _ in 0..1 + rng.below(4) {
        *ids += 1;
        let id = *ids;

        if format == Format::Header {
            let known = rng.chance(50);
            let scheme = rng.pick(if known {
                KNOWN_SCHEMES
            } else {
                UNKNOWN_SCHEMES
            });
            let body = rng.pick(&["", "9944b0", "ghp_16C7e42F29", "dXNlcjpwYXNz=="]);
            let shown = if known {
                format!("{scheme} {MASKED}")
            } else {
                MASKED.to_owned()
            };

            fields.push((
                "authorization".to_owned(),
                Value::Secret(format!("{scheme} S{id}a{body}S{id}z"), shown),
            ));
            break;
        }

        let value = match rng.below(10) {
            0..=3 => {
                let names = if format == Format::Query {
                    QUERY_NAMES
                } else {
                    SENSITIVE_NAMES
                };
                let name = rng.pick(names);
                let bare = format == Format::Query || format == Format::Logfmt && rng.chance(50);

                fields.push((
                    name.to_owned(),
                    Value::Secret(secret(rng, id, bare), MASKED.to_owned()),
                ));
                continue;
            }
            4 if depth < 3 && format != Format::Query => {
                let inner = [
                    Format::Logfmt,
                    Format::Debug,
                    Format::Json,
                    Format::Headers,
                    Format::Header,
                ][rng.below(5)];

                Value::Text(Box::new(record(rng, ids, depth + 1, inner)), inner)
            }
            5 => Value::Number(rng.next() % 100_000),
            _ if format == Format::Query || !rng.chance(50) => {
                Value::Plain(format!("v{}", rng.below(1000)))
            }
            _ => Value::Plain(rng.pick(TRICKY).to_owned()),
        };
        let names = if format == Format::Query {
            &["page", "city", "sort"]
        } else {
            PLAIN_NAMES
        };

        fields.push((rng.pick(names).to_owned(), value));
    }

    Record { fields }
}

/// The record with each secret as it shows once masked.
fn masked(record: &Record) -> Record {
    let fields = record
        .fields
        .iter()
        .map(|(name, value)| {
            let value = match value {
                Value::Secret(secret, shown) => Value::Shown(shown.clone(), secret.clone()),
                Value::Text(inner, format) => Value::Text(Box::new(masked(inner)), *format),
                other => other.clone(),
            };

            (name.clone(), value)
        })
        .collect();

    Record { fields }
}

/// Whether tracing's fmt writes `text` unquoted: a `%` field with nothing that a `?` field would quote.
fn bare(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-~+/".contains(&byte))
}

fn json(text: &str) -> String {
    serde_json::to_string(text).expect("a string is JSON")
}

/// `record` as `format` writes it.
fn render(record: &Record, format: Format) -> String {
    let field = |(name, value): &(String, Value)| -> String {
        let (text, quoting) = match value {
            Value::Number(number) => {
                return match format {
                    Format::Logfmt | Format::Query => format!("{name}={number}"),
                    Format::Debug => format!("{name}: {number}"),
                    Format::Json => format!("{}:{number}", json(name)),
                    Format::Headers | Format::Header => format!("{}: {number}", json(name)),
                };
            }
            Value::Secret(text, _) | Value::Plain(text) => (text.clone(), text.clone()),
            Value::Shown(shown, secret) => (shown.clone(), secret.clone()),
            Value::Text(inner, inner_format) => {
                let text = render(inner, *inner_format);

                (text.clone(), text)
            }
        };

        match format {
            // A secret masked keeps the quoting of the secret it was.
            Format::Logfmt if bare(&quoting) => format!("{name}={text}"),
            Format::Logfmt => format!("{name}={text:?}"),
            Format::Debug => format!("{name}: {text:?}"),
            Format::Json => format!("{}:{}", json(name), json(&text)),
            Format::Headers => format!("{name:?}: {text:?}"),
            Format::Query => format!("{name}={text}"),
            Format::Header => format!("{name}: {text}"),
        }
    };
    let fields: Vec<String> = record.fields.iter().map(field).collect();

    match format {
        Format::Logfmt => format!("WARN app::sync: call failed {}", fields.join(" ")),
        Format::Debug => format!("Call {{ {} }}", fields.join(", ")),
        Format::Json => format!("{{{}}}", fields.join(",")),
        Format::Headers => format!("{{{}}}", fields.join(", ")),
        Format::Query => format!("GET https://h.example/p?{} failed", fields.join("&")),
        Format::Header => fields.join(" "),
    }
}

/// A line of tracing's JSON formatter around `message`.
fn json_line(message: &str) -> String {
    format!(
        "{{\"level\":\"WARN\",\"fields\":{{\"message\":{},\"status\":500}},\"target\":\"app\"}}",
        json(message)
    )
}

/// A record in a random format, written as it is and masked, in a JSON line of tracing for half of them.
fn written(rng: &mut Rng) -> (String, String) {
    let mut ids = 0;
    let format = FORMATS[rng.below(FORMATS.len())];
    let record = record(rng, &mut ids, 0, format);
    let (raw, expected) = (render(&record, format), render(&masked(&record), format));

    if format == Format::Json || rng.chance(50) {
        (json_line(&raw), json_line(&expected))
    } else {
        (raw, expected)
    }
}

#[test]
fn a_record_is_scrubbed_as_the_generator_masks_it() {
    let mut rng = Rng::seeded(0x9e37_79b9_7f4a_7c15);

    for _ in 0..cases() {
        let (raw, expected) = written(&mut rng);

        assert_eq!(scrubbed(&raw, &[]), expected, "{raw:?}");
    }
}

/// A line made of the pieces the scan reads, and of the delimiters of every format.
fn pieces(rng: &mut Rng) -> String {
    const PIECES: &[&str] = &[
        "https://",
        "http://",
        "x://",
        "ana:pw@",
        "@",
        ":",
        "/",
        "?",
        "#",
        "&",
        "=",
        "token",
        "key",
        "password",
        "access_token",
        "Bearer ",
        "bearer ",
        "\"",
        "\\\"",
        "\\",
        "'",
        " ",
        "\t",
        "\n",
        "\u{1b}[3m",
        "\u{1b}[0m",
        "\u{1b}[2m",
        "\u{1b}[1;31m",
        ",",
        ";",
        "abc",
        "eyJ.x-y_z",
        "h.example",
        ":8080",
        "{",
        "}",
        "(",
        ")",
        "Some(",
        "é",
        "☕",
        "\u{0}",
        "REDACTED",
        "%40",
        "[::1]",
        "[",
        "]",
        ".",
        " = ",
        "authorization",
        "Basic ",
        "cookie",
        "\\\\\"",
        "::",
        "Token ",
        "Digest ",
        "a=1; ",
        "pin",
        "session",
    ];

    (0..rng.below(40)).map(|_| rng.pick(PIECES)).collect()
}

fn delimiters(text: &str) -> Vec<u8> {
    text.bytes().filter(|&byte| is_quoting(byte)).collect()
}

/// Whether `small` is a subsequence of `big`.
fn subsequence(small: &[u8], big: &[u8]) -> bool {
    let mut big = big.iter();

    small.iter().all(|byte| big.any(|each| each == byte))
}

fn ansi(text: &str) -> Vec<&[u8]> {
    let bytes = text.as_bytes();
    let mut sequences = Vec::new();
    let mut at = 0;

    while at < bytes.len() {
        let length = ansi_at(bytes, at);

        if length > 0 {
            sequences.push(&bytes[at..at + length]);
            at += length;
        } else {
            at += 1;
        }
    }
    sequences
}

/// `written` scrubbed parses as JSON.
fn still_parses(written: &str) {
    let scrubbed = scrubbed(written, &[]);

    serde_json::from_str::<serde_json::Value>(&scrubbed)
        .unwrap_or_else(|error| panic!("{error}: {written} -> {scrubbed}"));
}

#[test]
fn a_scrubbed_line_keeps_its_delimiters_its_ansi_codes_and_parses_as_json() {
    let mut rng = Rng::seeded(0x2545_f491_4f6c_dd1d);

    for _ in 0..cases() {
        let text = pieces(&mut rng);
        let scrubbed = scrubbed(&text, &[]);

        assert!(
            subsequence(&delimiters(&scrubbed), &delimiters(&text)),
            "{text:?} -> {scrubbed:?}"
        );
        assert_eq!(ansi(&scrubbed), ansi(&text), "{text:?} -> {scrubbed:?}");

        // As a JSON formatter writes it: the text escaped in a string, twice escaped in a string of a string.
        still_parses(
            &serde_json::json!({ "message": text, "nested": serde_json::json!({ "url": text }).to_string() })
                .to_string(),
        );

        // The text as a key, after a sensitive one: `{"password":"x","<text>":1}`.
        let mut map = serde_json::Map::new();

        map.insert("password".into(), serde_json::json!(text));
        map.insert(text.clone(), serde_json::json!(1));
        map.insert("token".into(), serde_json::json!(text));
        still_parses(&serde_json::Value::Object(map).to_string());

        // As tracing's JSON writes fields: a sensitive name, and a value of each type.
        let number = rng.next() % 100_000;

        still_parses(
            &serde_json::json!({
                "token": number, "password": null, "secret": true, "key": [number], "api_key": { "a": number },
                "access_token": text, "fields": { "message": text, "auth": -1.5 }
            })
            .to_string(),
        );
    }
}

#[test]
fn where_the_prefilter_finds_no_name_the_full_scan_masks_nothing() {
    let mut rng = Rng::seeded(0x1234_5678_9abc_def1);
    let app = ["a[pin]", "user.pin", "Session"];

    for _ in 0..cases() {
        let (raw, _) = written(&mut rng);
        let lines = [pieces(&mut rng), json_line(&pieces(&mut rng)), raw];

        for line in &lines {
            for keys in [&[][..], &app[..]] {
                let mut masks = Vec::new();

                if !may_hold_a_name(line.as_bytes(), keys) {
                    scan_values(line.as_bytes(), keys, &mut masks);
                }
                assert!(masks.is_empty(), "{line:?} with {keys:?}: {masks:?}");
            }
        }
    }
}
