//! RFC 9110's grammar of header fields, as quoll reads and writes them: tokens, token68s, quoted strings, the
//! parameters of a media type, and the hop-by-hop headers. Each check is a `const fn`, which a fixed header's check
//! calls at compile time too.
//!
//! The grammar alone is here. Each reader keeps its own rules on top of it: whether it skips an empty parameter, as
//! `content_type::is` does, or refuses it, as `headers::keeps_media_type` does, which bytes a quoted string may hold,
//! and which spaces it trims. The macro checks a fixed header before any code is compiled, with a mirror of
//! [`unquoted`] and [`split_param`] in `quoll-macros/src/model/headers.rs`, and of [`is_token`] and [`HOP_BY_HOP`] in
//! `quoll-macros/src/model.rs`.

/// The hop-by-hop headers, of RFC 9110's section 7.6.1, in lowercase: they say how a connection carries a message, and
/// belong to that connection alone.
pub(crate) const HOP_BY_HOP: [&str; 7] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Whether `byte` may be in a token, RFC 9110's `tchar`: an ASCII letter or digit, or one of ``!#$%&'*+-.^_`|~``.
pub(crate) const fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// The length of the token `bytes` starts with: 0 when it starts with none.
pub(crate) const fn token_len(bytes: &[u8]) -> usize {
    let mut len = 0;

    while len < bytes.len() && is_tchar(bytes[len]) {
        len += 1;
    }

    len
}

/// Whether `bytes` is a token: one `tchar` or more.
pub(crate) const fn is_token(bytes: &[u8]) -> bool {
    !bytes.is_empty() && token_len(bytes) == bytes.len()
}

/// Whether `bytes` is a `token68`, RFC 6750's `b64token`: `1*( ALPHA / DIGIT / "-" / "." / "_" / "~" / "+" / "/" )
/// *"="`.
pub(crate) const fn is_token68(bytes: &[u8]) -> bool {
    let mut end = bytes.len();

    while end > 0 && bytes[end - 1] == b'=' {
        end -= 1;
    }

    let mut i = 0;

    while i < end {
        let byte = bytes[i];

        if !(byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/'))
        {
            return false;
        }

        i += 1;
    }

    end > 0
}

/// Where the quoted string whose opening `"` is before `bytes` ends: the index of its closing `"`, each quoted pair,
/// `\` and the byte after it, read as one character. `None` when nothing closes it. The bytes it holds are the
/// reader's to check.
pub(crate) const fn closing_quote(bytes: &[u8]) -> Option<usize> {
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i),
            _ => i += 1,
        }
    }

    None
}

/// The text of a parameter's value: a token, which holds no quote, or what a quoted string holds, whose last quote
/// closes it and whose quotes inside are escaped, `"a \" b"`. `None` for any other, a quoted string left open, or
/// closed by an escaped quote, `"\"`, or a token with a quote in it.
pub(crate) const fn unquoted(value: &[u8]) -> Option<&[u8]> {
    let [b'"', inner @ ..] = value else {
        let mut i = 0;

        while i < value.len() {
            if value[i] == b'"' {
                return None;
            }

            i += 1;
        }

        return Some(value);
    };

    match closing_quote(inner) {
        Some(end) if end == inner.len() - 1 => Some(inner.split_at(end).0),
        _ => None,
    }
}

/// `bytes` up to the first `;` outside a quoted string, as in `profile="a;b"`, and what follows it, `None` when there
/// is none. A quoted string left open runs to the end.
pub(crate) const fn split_param(bytes: &[u8]) -> (&[u8], Option<&[u8]>) {
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b';' => {
                let (before, after) = bytes.split_at(i);

                return (before, Some(after.split_at(1).1));
            }
            b'"' => match closing_quote(bytes.split_at(i + 1).1) {
                Some(end) => i += end + 2,
                None => return (bytes, None),
            },
            _ => i += 1,
        }
    }

    (bytes, None)
}

/// A parameter of a media type, `name=value`, cut at its first `=`: its name and the text of its value, as
/// [`unquoted`] reads it, each without the spaces and tabs around it. `None` when it has no `=`, when its name or its
/// value is empty, or when its value is not one.
pub(crate) const fn parameter(param: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut at = 0;

    while at < param.len() && param[at] != b'=' {
        at += 1;
    }

    if at == param.len() {
        return None;
    }

    let (name, value) = param.split_at(at);
    let (name, value) = (trim(name), trim(value.split_at(1).1));

    if name.is_empty() || value.is_empty() {
        return None;
    }

    match unquoted(value) {
        Some(text) => Some((name, text)),
        None => None,
    }
}

/// `bytes` without the spaces and tabs at either end.
pub(crate) const fn trim(mut bytes: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = bytes {
        bytes = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = bytes {
        bytes = rest;
    }

    bytes
}

#[cfg(test)]
mod tests {
    use http::{HeaderMap, HeaderValue, header};

    use super::*;
    use crate::__private::{content_type, headers};
    use crate::auth;

    #[test]
    fn a_value_is_a_token_or_a_closed_quoted_string() {
        assert_eq!(unquoted(b"utf-8"), Some(&b"utf-8"[..]));
        assert_eq!(unquoted(br#""utf-8""#), Some(&b"utf-8"[..]));
        assert_eq!(unquoted(br#""a \" ; b""#), Some(&br#"a \" ; b"#[..]));
        assert_eq!(unquoted(br#""""#), Some(&b""[..]));
        assert_eq!(unquoted(br#""open"#), None);
        assert_eq!(unquoted(br#""\""#), None, "closed by an escaped quote");
        assert_eq!(unquoted(br#""a"b""#), None, "a quote inside");
        assert_eq!(unquoted(br#"a"b"#), None, "a quote in a token");
    }

    #[test]
    fn a_parameter_is_cut_at_a_semicolon_outside_a_quoted_string() {
        assert_eq!(split_param(b"a; b"), (&b"a"[..], Some(&b" b"[..])));
        assert_eq!(
            split_param(br#""a;b"; c"#),
            (&br#""a;b""#[..], Some(&b" c"[..]))
        );
        assert_eq!(
            split_param(br#""a\";b"; c"#),
            (&br#""a\";b""#[..], Some(&b" c"[..])),
            "an escaped quote closes nothing"
        );
        assert_eq!(
            split_param(br#""a;b"#),
            (&br#""a;b"#[..], None),
            "left open"
        );
        assert_eq!(split_param(b"a"), (&b"a"[..], None));
    }

    #[test]
    fn a_parameter_is_a_name_and_a_value_neither_empty() {
        assert_eq!(
            parameter(b" charset = \"utf-8\" "),
            Some((&b"charset"[..], &b"utf-8"[..]))
        );
        assert_eq!(parameter(b"a=b=c"), Some((&b"a"[..], &b"b=c"[..])));
        assert_eq!(parameter(b""), None);
        assert_eq!(parameter(b"charset"), None);
        assert_eq!(parameter(b"=utf-8"), None);
        assert_eq!(parameter(b"x="), None);
        assert_eq!(parameter(br#"x="open"#), None);
    }

    #[test]
    fn a_token_and_a_token68_are_their_characters() {
        assert!(is_token(b"X-GitHub-Api-Version"));
        assert!(is_token(b"!#$%&'*+-.^_`|~"));
        assert!(!is_token(b""));
        assert!(!is_token(b"a b"));
        assert!(!is_token(b"a:b"));
        assert_eq!(token_len(b"abc def"), 3);

        assert!(is_token68(b"abc+/=="));
        assert!(!is_token68(b"=="));
        assert!(!is_token68(b"a=b"));
        assert!(!is_token68(b"a!"));
    }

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
            let unquoted = unquoted(piece.as_bytes()).map(String::from_utf8_lossy);
            let (before, after) = split_param(piece.as_bytes());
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

    /// What each reader of the grammar answers to one set of inputs, compared with `answers.txt`: the answers they gave
    /// before they shared the grammar, which they keep. `ANSWERS=overwrite` writes the file again, to review in the diff.
    /// The macro's mirror reads a copy of it, `quoll-macros/src/model/answers.txt`, which a change copies too: the job
    /// `mirrors` of CI fails when the two differ.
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
}
