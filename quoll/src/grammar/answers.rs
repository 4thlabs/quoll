//! What each reader of RFC 9110's grammar answers to one set of inputs, compared with `answers.txt`: the answers they
//! gave before they shared the grammar, which they keep. `ANSWERS=overwrite` writes the file again, to review in the
//! diff.

use http::{HeaderMap, HeaderValue, header};

use crate::__private::{content_type, headers};
use crate::{auth, grammar};

/// Content types, well and badly formed, an empty parameter among them, which each caller treats its own way.
const CONTENT_TYPES: &[&str] = &[
    "",
    "png",
    "text/plain",
    "Text/Plain; charset=UTF-8",
    "text/plain;",
    "text/plain; ;",
    "text/plain; ; charset=utf-8",
    "text/plain;charset=\"utf-8\"",
    "text/plain;\tcharset=utf-8",
    "text/plain; charset=iso-8859-1",
    "text/plain; format=flowed",
    "text/plain; charset",
    "text/plain; =utf-8",
    "text/plain; x=",
    "text/plain; x=\"\"",
    "text/plain; x=\"\\\"",
    "text/plain; x=\"a\\\\\"",
    "text/plain; x=a\"b",
    "text/plain; x=\"a\"b\"",
    "text/plain; x=\"open",
    "text/plain; note=\"a;b\"; charset=latin1",
    "text/plain; title=\"say \\\"hi\\\"\"",
    "text/plainx",
    "text/csv ;\tcharset=utf-8 ; header=present",
    "application/json",
    "application/json;",
    "application/json; charset",
    "application/json; =x",
    "application/json; profile=\"a;charset=latin1\"",
    "application/json; profile=\"https://example.com/schema;v1\"; charset=utf-8",
    "application/json; note=\"a \\\" ; b\"",
    "Application/JSON ; charset=UTF-8",
    "application/merge-patch+json",
    "image/png",
    "image/png;",
    "image/png ",
    " image/png",
    "image /png",
    "image/ png",
    "image/png/x",
    "image/png, text/plain",
    "image/png; a=b c",
    "image/png; a=\"bad\\\u{7f}\"",
    "image/png; name=\"a.png\"",
    "multipart/mixed; boundary=\"a b; c\"",
    "a\"b;c=d",
];

/// The media types the content types are compared with.
const MEDIA_TYPES: &[&str] = &["text/plain", "application/json", "image/png"];

/// Values of a parameter, and pieces of a content type cut at a `;`.
const PIECES: &[&str] = &[
    "",
    "utf-8",
    "\"utf-8\"",
    "\"\"",
    "\"",
    "\"open",
    "\"a\\\"b\"",
    "\"a\\\"",
    "\"a\"b\"",
    "a\"b",
    "\"a;b\"; c",
    "a; b; c",
    "\"a\\\";b\"; c",
    "x;",
    ";",
];

/// Tokens, token68s and neither.
const TOKENS: &[&str] = &[
    "",
    "abc",
    "X-Page",
    "a b",
    "é",
    "a=",
    "abc==",
    "=",
    "==",
    "a/b+c",
    "a.b_c~d-e",
    "x\"y",
    "!#$%&'*+-.^_`|~",
    "a:b",
    "ab=c",
    "a,b",
    "a\tb",
];

/// What follows the auth-scheme `S` in an `Authorization` header, a list of auth-params or not.
const PARAMS: &[&[u8]] = &[
    b"",
    b"a=b",
    b"a=\"b c\"",
    b"a=\"b\\\"c\"",
    b"a=\"b\\",
    b"a=\"\"",
    b"a=b, c=d",
    b"a=b,,c=d",
    b", a=b ,",
    b"a",
    b"a=",
    b"=b",
    b"a=\"open",
    b"a=b c=d",
    b"a = b",
    b"a=\"\xc3\xa9\"",
    b"a=\"\xe9\"",
    b"a=b;c",
    b"a=\"b\"c",
    b"A=b, a=c",
];

/// Names an error may or may not give as a header.
const HEADER_NAMES: &[&str] = &[
    "Connection",
    "keep-alive",
    "Proxy-Connection",
    "TE",
    "Trailer",
    "Transfer-Encoding",
    "Upgrade",
    "Content-Type",
    "Retry-After",
    "X-Upgrade",
    "bad name",
];

/// Every answer, a line each: the caller, its input and what it gives.
fn answers() -> String {
    let mut lines = Vec::new();

    for value in CONTENT_TYPES {
        lines.push(format!(
            "is_media_type {value:?} {}",
            content_type::is_media_type(value)
        ));

        for media_type in MEDIA_TYPES {
            lines.push(format!(
                "keeps_media_type {value:?} {media_type:?} {}",
                headers::keeps_media_type(value, media_type)
            ));

            let Ok(header) = HeaderValue::from_str(value) else {
                continue;
            };
            let mut map = HeaderMap::new();
            map.insert(header::CONTENT_TYPE, header);

            for utf8 in [false, true] {
                lines.push(format!(
                    "content_type::is {value:?} {media_type:?} {utf8} {}",
                    content_type::is(&map, media_type, utf8)
                ));
            }
        }
    }

    for piece in PIECES {
        let unquoted = grammar::unquoted(piece.as_bytes()).map(String::from_utf8_lossy);
        let (before, after) = grammar::split_param(piece.as_bytes());
        let after = after.map(String::from_utf8_lossy);

        lines.push(format!("unquoted {piece:?} {unquoted:?}"));
        lines.push(format!(
            "split_param {piece:?} {:?} {after:?}",
            String::from_utf8_lossy(before)
        ));
    }

    for text in TOKENS {
        lines.push(format!(
            "is_token {text:?} {} is_token68 {}",
            auth::is_token(text),
            auth::is_token68(text)
        ));
    }

    for rest in PARAMS {
        let mut value = b"S ".to_vec();
        value.extend_from_slice(rest);

        let (parts, ()) = http::Request::get("/")
            .header(header::AUTHORIZATION, value)
            .body(())
            .expect("a request")
            .into_parts();
        let credentials = auth::authorization(&parts, "S")
            .expect("one header")
            .expect("of the scheme");
        let read = |name: &str| match credentials.param(name) {
            Ok(value) => format!("{value:?}"),
            Err(error) => format!("error {:?}", error.to_string()),
        };

        lines.push(format!(
            "param {:?} a={} c={}",
            String::from_utf8_lossy(rest),
            read("a"),
            read("c")
        ));
    }

    for name in HEADER_NAMES {
        let error = crate::Error::bad_request("x").with_header(*name, "v");

        lines.push(format!(
            "error header {name:?} {:?}",
            error.refused_header()
        ));
    }

    lines.push(String::new());
    lines.join("\n")
}

#[test]
fn each_reader_of_the_grammar_answers_as_before() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/grammar/answers.txt");
    let answers = answers();

    if std::env::var("ANSWERS").as_deref() == Ok("overwrite") {
        std::fs::write(path, &answers).expect("the answers are written");
        return;
    }

    let expected = std::fs::read_to_string(path).expect("the answers are read");

    for (line, (answer, expected)) in answers.lines().zip(expected.lines()).enumerate() {
        assert_eq!(answer, expected, "line {}", line + 1);
    }
    assert_eq!(answers.lines().count(), expected.lines().count());
}
