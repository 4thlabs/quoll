//! The scan of a text: each URL written in it, `scheme://...`, without its credentials, the values of its sensitive
//! query keys masked, and each `Bearer` token replaced. It reads text, whatever wrote it: an error boxed by anyhow or
//! eyre, a `String`, a span's field. Each pass is linear in the text.

use std::borrow::Cow;

/// The keys of a query or a fragment whose values are masked, compared in any case: the credentials an API takes in a
/// URL, and the signatures OpenTelemetry's `url.full` masks.
pub(crate) const SENSITIVE: &[&str] = &[
    "access_token",
    "api_key",
    "api-key",
    "apikey",
    "auth",
    "awsaccesskeyid",
    "client_secret",
    "id_token",
    "key",
    "passwd",
    "password",
    "pwd",
    "refresh_token",
    "secret",
    "sig",
    "signature",
    "token",
    "x-amz-credential",
    "x-amz-security-token",
    "x-amz-signature",
    "x-goog-credential",
    "x-goog-signature",
];

/// What a sensitive key's value shows as, as OpenTelemetry writes it.
const MASKED: &str = "REDACTED";

/// `text`, each URL in it without its credentials and the values of its sensitive keys masked, those of
/// [`SENSITIVE`] and `keys`, and each `Bearer <token>` as `Bearer [redacted]`. Borrowed when there was nothing to take
/// out.
pub(crate) fn scrubbed<'a>(text: &'a str, keys: &[&str]) -> Cow<'a, str> {
    match without_urls(text, keys) {
        Cow::Borrowed(text) => without_bearer(text),
        Cow::Owned(stripped) => Cow::Owned(without_bearer(&stripped).into_owned()),
    }
}

/// What replaces a `Bearer` token.
const REDACTED: &str = "[redacted]";

/// `text`, each token after a `Bearer ` replaced: the token of RFC 6750, `Authorization: Bearer <token>`, as a client
/// error or a log may write it.
///
/// The scheme's name is read in any case, as RFC 9110 has it. Written `Bearer`, any token after it goes. Written
/// otherwise, `bearer` or `BEARER`, the word is also prose, `the bearer of the token`: the token goes when it comes
/// after a `:` or a `=`, as a header writes it, or when it holds a digit or one of `-._~+/=`, or has 16 characters
/// or more, as a token does.
fn without_bearer(text: &str) -> Cow<'_, str> {
    const WORD: &[u8] = b"bearer";

    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut done = 0;
    let mut at = 0;

    while let Some(found) = bytes.get(at..).and_then(|rest| {
        rest.windows(WORD.len())
            .position(|word| word.eq_ignore_ascii_case(WORD))
    }) {
        let start = at + found;
        let mut token = start + WORD.len();

        at = token;

        // A word of its own: `Bearer`, not `UnBearer`.
        if start > 0 && bytes[start - 1].is_ascii_alphanumeric() {
            continue;
        }

        let spaces = blanks(&bytes[token..]);

        if spaces == 0 {
            continue;
        }

        token += spaces;

        let length = bytes[token..]
            .iter()
            .take_while(|&&byte| byte.is_ascii_alphanumeric() || is_token_mark(byte))
            .count();

        if length == 0 {
            continue;
        }

        let written = &bytes[token..token + length];
        let before = &bytes[..start];
        let mark = before.len()
            - before
                .iter()
                .rev()
                .take_while(|&&byte| is_blank(byte))
                .count();
        let header = mark > 0 && matches!(before[mark - 1], b':' | b'=');
        // A word of prose is shorter than a token: RFC 6750's are random, and 16 letters is a short one.
        let tokenish = length >= 16
            || written
                .iter()
                .any(|&byte| byte.is_ascii_digit() || is_token_mark(byte));

        if &bytes[start..start + WORD.len()] != b"Bearer" && !header && !tokenish {
            continue;
        }

        out.push_str(&text[done..token]);
        out.push_str(REDACTED);
        done = token + length;
        at = done;
    }

    if done == 0 {
        return Cow::Borrowed(text);
    }

    out.push_str(&text[done..]);
    Cow::Owned(out)
}

/// The marks of RFC 6750's `b64token`, besides letters and digits.
fn is_token_mark(byte: u8) -> bool {
    matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
}

/// A space or a tab.
fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

/// The spaces and tabs that begin `bytes`.
fn blanks(bytes: &[u8]) -> usize {
    bytes.iter().take_while(|&&byte| is_blank(byte)).count()
}

/// `text`, each URL in it without its credentials, and the values of the sensitive keys of its query and its fragment
/// masked.
fn without_urls<'a>(text: &'a str, keys: &[&str]) -> Cow<'a, str> {
    let mut out = String::new();
    let mut rest = text;
    let mut done = 0;

    while let Some(at) = rest.find("://") {
        let base = text.len() - rest.len();
        let scheme_start = scheme_start(&text[..base + at]);
        let after = base + at + 3;
        let end = url_end(text, after);

        if scheme_start < base + at {
            let url = &text[scheme_start..end];
            let stripped = scrubbed_url(url, after - scheme_start, keys);

            if stripped != url {
                out.push_str(&text[done..scheme_start]);
                out.push_str(&stripped);
                done = end;
            }
        }
        rest = &text[end.max(after)..];
    }

    if done == 0 {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[done..]);
    Cow::Owned(out)
}

/// Where the scheme that ends `before` begins: a letter, then letters, digits, `+`, `-` or `.`; `before.len()` when
/// there is none.
fn scheme_start(before: &str) -> usize {
    let bytes = before.as_bytes();
    let mut start = bytes.len();

    while start > 0
        && matches!(bytes[start - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'+' | b'-' | b'.')
    {
        start -= 1;
    }
    while start < bytes.len() && !bytes[start].is_ascii_alphabetic() {
        start += 1;
    }

    start
}

/// Where the URL that goes on at `from` ends: at a space, a double quote, a backtick or an angle bracket, less a
/// punctuation mark that ends a sentence, a single quote, or a closing bracket with no opening one in the URL, as
/// `(https://...)` writes it. A single quote inside goes on: a URL does not encode it in a path or a password,
/// `/users/o'brien`.
fn url_end(text: &str, from: usize) -> usize {
    let mut end = text[from..]
        .find(|c: char| c.is_whitespace() || matches!(c, '"' | '<' | '>' | '`'))
        .map_or(text.len(), |at| from + at);

    // The brackets of the URL, counted once: each closing one trimmed is one less, so that the trim stays linear.
    let pairs = [('(', ')'), ('[', ']'), ('{', '}')];
    let mut opened = [0usize; 3];
    let mut closed = [0usize; 3];

    for c in text[from..end].chars() {
        for (at, (open, close)) in pairs.iter().enumerate() {
            opened[at] += usize::from(c == *open);
            closed[at] += usize::from(c == *close);
        }
    }

    loop {
        let Some(last) = text[from..end].chars().next_back() else {
            return end;
        };
        let trailing = match last {
            '.' | ',' | ';' | ':' | '!' | '\'' => true,
            _ => match pairs.iter().position(|(_, close)| *close == last) {
                Some(at) if opened[at] < closed[at] => {
                    closed[at] -= 1;
                    true
                }
                _ => false,
            },
        };

        if !trailing {
            return end;
        }
        end -= last.len_utf8();
    }
}

/// `url` without its credentials, the values of the sensitive keys of its query and its fragment masked; `authority`
/// is where its authority begins, after `://`.
///
/// The credentials are read as WHATWG's parser and Go's `net/url` read them: the authority ends at the first `/`, `?`
/// or `#`, and its credentials at its last `@`. A password with an unencoded `/`, `?` or `#` ends that authority early,
/// in the password: what is left reads as a port that is not digits, or as a port or credentials followed by an `@`.
/// Those parsers refuse such a URL; here its credentials go up to the last `@` of the URL, so that the user and the
/// password always go.
fn scrubbed_url(url: &str, authority: usize, keys: &[&str]) -> String {
    let tail = &url[authority..];
    let end = tail.find(['/', '?', '#']).unwrap_or(tail.len());
    let host = tail[..end].rfind('@').map_or(0, |at| at + 1);
    let tail = if broken(&tail[host..end], host > 0, &tail[end..]) {
        &tail[tail.rfind('@').map_or(0, |at| at + 1)..]
    } else {
        &tail[host..]
    };
    let (address, rest) = tail.split_at(tail.find(['?', '#']).unwrap_or(tail.len()));
    let (query, fragment) = match rest.find('#') {
        Some(at) => (&rest[..at], Some(&rest[at + 1..])),
        None => (rest, None),
    };
    let mut out = format!("{}{address}", &url[..authority]);

    if let Some(query) = query.strip_prefix('?') {
        out.push('?');
        out.push_str(&masked(query, keys));
    }

    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(&masked(fragment, keys));
    }

    out
}

/// Whether `host`, an authority without its credentials, ends inside a password: a port that is not digits, or a
/// port or credentials followed by an `@` in `after`, the rest of the URL.
fn broken(host: &str, credentials: bool, after: &str) -> bool {
    let port = match host.rfind(']') {
        Some(close) => host[close + 1..].strip_prefix(':'),
        None => host.split_once(':').map(|(_, port)| port),
    };

    port.is_some_and(|port| !port.bytes().all(|byte| byte.is_ascii_digit()))
        || ((port.is_some() || credentials) && after.contains('@'))
}

/// The pairs of a query or a fragment, `name=value&...`, each value of a sensitive key, of [`SENSITIVE`] or `keys`,
/// shown as `REDACTED`, and every other pair as it is written.
fn masked<'a>(pairs: &'a str, keys: &[&str]) -> Cow<'a, str> {
    let sensitive = |name: &str| {
        SENSITIVE
            .iter()
            .chain(keys)
            .any(|key| key.eq_ignore_ascii_case(name))
    };

    if !pairs.split('&').any(|pair| {
        pair.split_once('=')
            .is_some_and(|(name, value)| !value.is_empty() && sensitive(name))
    }) {
        return Cow::Borrowed(pairs);
    }

    let masked: Vec<Cow<'_, str>> = pairs
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, value)) if !value.is_empty() && sensitive(name) => {
                Cow::Owned(format!("{name}={MASKED}"))
            }
            _ => Cow::Borrowed(pair),
        })
        .collect();

    Cow::Owned(masked.join("&"))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn scan(text: &str) -> Cow<'_, str> {
        scrubbed(text, &[])
    }

    /// Texts that hold nothing to take out: the messages of real errors, URLs with no credentials and no sensitive key,
    /// then `://` that is no URL.
    const UNTOUCHED: [&str; 27] = [
        "Connection refused (os error 111)",
        "expected value at line 1 column 1",
        "error returned from database: relation \"notes\" does not exist",
        "deadline has elapsed",
        "invalid peer certificate: UnknownIssuer",
        "client error (Connect)",
        "tcp connect error",
        "the call `forecasts_today` got no response",
        "pool timed out while waiting for an open connection",
        "error with configuration: invalid port number",
        "the load of a cached value panicked",
        "a stream cut short after its 200: the body ended early",
        "error sending request for url (http://127.0.0.1:1/today?city=paris&page=2)",
        "HTTP status client error (404 Not Found) for url (https://api.example/notes/7)",
        "HTTP status client error (400 Bad Request) for url (https://api.example/notes?page=abc)",
        "see https://www.rfc-editor.org/rfc/rfc3986#section-3.4.",
        "s3://bucket/key.json?versionId=3",
        "ratio 3://4",
        "C://Users/ana/notes.txt",
        "file:///etc/hosts",
        "a C++ comment // like this, and a path a//b",
        "(https://en.wikipedia.org/wiki/Rust_(programming_language))",
        "<https://example.com/a>, then \"https://example.com/b\"",
        "a monkey=1 and keys=2: https://x.example/?monkey=1&keys=2&key=",
        "time 12:30://not",
        "url://",
        "://alone",
    ];

    #[test]
    fn a_text_with_nothing_to_take_out_is_left_as_it_is() {
        for text in UNTOUCHED {
            assert!(
                matches!(scan(text), Cow::Borrowed(same) if same == text),
                "{text}"
            );
        }
    }

    #[test]
    fn each_url_loses_its_credentials_and_the_values_of_its_sensitive_keys() {
        let cases = [
            (
                "error sending request for url (http://127.0.0.1:1/today?city=paris&key=s3cret)",
                "error sending request for url (http://127.0.0.1:1/today?city=paris&key=REDACTED)",
            ),
            (
                "GET https://ana:pw@sky.example:8443/a/b?k=1#top failed.",
                "GET https://sky.example:8443/a/b?k=1#top failed.",
            ),
            (
                "see <https://x.example/p?token=s3cret>, then",
                "see <https://x.example/p?token=REDACTED>, then",
            ),
            (
                "\"https://x.example/?api_key=s3cret\"",
                "\"https://x.example/?api_key=REDACTED\"",
            ),
            (
                "http://[::1]:8080/p?ApiKey=s3cret&Page=2",
                "http://[::1]:8080/p?ApiKey=REDACTED&Page=2",
            ),
            (
                "HTTPS://X.EXAMPLE/P?KEY=S3CRET",
                "HTTPS://X.EXAMPLE/P?KEY=REDACTED",
            ),
            (
                "https://en.wikipedia.org/wiki/Rust_(language)?key=s3cret",
                "https://en.wikipedia.org/wiki/Rust_(language)?key=REDACTED",
            ),
            (
                "postgres://app:hunter2@db:5432/notes?sslmode=require",
                "postgres://db:5432/notes?sslmode=require",
            ),
            (
                "jdbc:postgresql://db/notes?user=app&password=pw2",
                "jdbc:postgresql://db/notes?user=app&password=REDACTED",
            ),
            (
                "mongodb+srv://app:pw1@cluster0.example.net/notes?retryWrites=true",
                "mongodb+srv://cluster0.example.net/notes?retryWrites=true",
            ),
            ("redis://:pw3@cache:6379/0", "redis://cache:6379/0"),
            (
                "git+ssh://git@github.com/4thlabs/quoll.git",
                "git+ssh://github.com/4thlabs/quoll.git",
            ),
            (
                "s3://bucket/k.json?X-Amz-Credential=AKIA&X-Amz-Signature=ab12&versionId=3",
                "s3://bucket/k.json?X-Amz-Credential=REDACTED&X-Amz-Signature=REDACTED&versionId=3",
            ),
            (
                "https://app.example/cb#access_token=s3cret&state=xyz",
                "https://app.example/cb#access_token=REDACTED&state=xyz",
            ),
            (
                "two: http://a/?token=1 and http://u:p@b/#f",
                "two: http://a/?token=REDACTED and http://b/#f",
            ),
            // A single quote, which a URL does not encode in a path or a password, goes on.
            (
                "GET http://api.example/users/o'brien?api_key=K failed",
                "GET http://api.example/users/o'brien?api_key=REDACTED failed",
            ),
            ("http://ana:pa'ss@h/ refused", "http://h/ refused"),
            (
                "fetching 'https://x.example/p?key=s3cret' failed",
                "fetching 'https://x.example/p?key=REDACTED' failed",
            ),
            // A `/`, a `?` or a `#` that a password does not encode: the credentials go up to the last `@`.
            (
                "cannot reach postgres://app:Zx9/k+Q@db:5432/notes",
                "cannot reach postgres://db:5432/notes",
            ),
            (
                "redis://:pa#ss@cache:6379 refused",
                "redis://cache:6379 refused",
            ),
            ("redis://:pa?ss@cache:6379/0", "redis://cache:6379/0"),
            (
                "postgres://app:123/abc@db:5432/notes",
                "postgres://db:5432/notes",
            ),
            ("https://u:12?34@h.example/p", "https://h.example/p"),
            ("https://ana:p@ss/w@h.example/p", "https://h.example/p"),
            // An `@` in a path or a query, after a host with no port, stays.
            (
                "https://medium.example/@ana/post?key=s3cret",
                "https://medium.example/@ana/post?key=REDACTED",
            ),
            (
                "https://h.example/p?email=ana@x.example",
                "https://h.example/p?email=ana@x.example",
            ),
            ("http://[::1]/@ana?key=K", "http://[::1]/@ana?key=REDACTED"),
            // The cost of that rule: after a port, an `@` reads as the end of a password, and takes the host with it.
            ("http://[::1]:8080/@ana?key=K", "http://ana?key=REDACTED"),
            ("http://localhost:8080/@ana", "http://ana"),
            (
                "emoji ☕://x?y and après://u:p@é?ç",
                "emoji ☕://x?y and après://é?ç",
            ),
        ];

        for (text, expected) in cases {
            assert_eq!(scan(text), expected, "{text}");
        }
    }

    #[test]
    fn the_keys_an_app_adds_are_masked_too() {
        let text = "GET https://x.example/p?session_id=abc&page=2&token=t";

        assert_eq!(
            scrubbed(text, &["Session_ID"]),
            "GET https://x.example/p?session_id=REDACTED&page=2&token=REDACTED"
        );
        assert_eq!(
            scan(text),
            "GET https://x.example/p?session_id=abc&page=2&token=REDACTED"
        );
    }

    #[test]
    fn a_bearer_token_is_replaced() {
        let cases = [
            (
                "127.0.0.1:1 refused the token Bearer tok-s3cret",
                "127.0.0.1:1 refused the token Bearer [redacted]",
            ),
            (
                "authorization: Bearer eyJhbGciOi.eyJzdWIi.c2lnbmF0dXJl, rejected",
                "authorization: Bearer [redacted], rejected",
            ),
            (
                "Bearer\ta/b+c= and Bearer  d~e",
                "Bearer\t[redacted] and Bearer  [redacted]",
            ),
            (
                "GET https://x.example/p?key=s3cret with Bearer s3cret",
                "GET https://x.example/p?key=REDACTED with Bearer [redacted]",
            ),
            // The scheme's name in any case, as RFC 9110 reads it.
            (
                "authorization: bearer opaquetoken",
                "authorization: bearer [redacted]",
            ),
            (
                "Authorization=BEARER opaquetoken",
                "Authorization=BEARER [redacted]",
            ),
            (
                "invalid bearer eyJhbGciOi.c2ln",
                "invalid bearer [redacted]",
            ),
            ("rejected: BEARER t0ken", "rejected: BEARER [redacted]"),
            (
                "the bEaReR abc-def was refused",
                "the bEaReR [redacted] was refused",
            ),
            (
                "invalid bearer abcdefghijklmnop",
                "invalid bearer [redacted]",
            ),
        ];

        for (text, expected) in cases {
            assert_eq!(scan(text), expected, "{text}");
        }

        for text in [
            "a Bearer, then nothing",
            "the bearer of the token",
            "The BEARER of the token",
            "bearer authentication failed",
            "bearer: none given",
            "UnBearer s3cret",
            "Bearer",
            "Bearer \"quoted\"",
        ] {
            assert_eq!(scan(text), text);
        }
    }

    #[test]
    fn a_mebibyte_of_text_is_read_in_linear_time() {
        let mebibyte = 1 << 20;
        let shapes = [
            "x".repeat(mebibyte),
            "://".repeat(mebibyte / 3),
            format!("http://h/p?{}", "k".repeat(mebibyte)),
            format!("http://h/p?{}", "key=v&".repeat(mebibyte / 6)),
            format!("{}://", "s".repeat(255)).repeat(mebibyte / 258),
            format!("(http://h/p{}", ")".repeat(mebibyte)),
            "a://b?c ".repeat(mebibyte / 8),
            "Bearer ".repeat(mebibyte / 7),
            "Bearer t ".repeat(mebibyte / 9),
            "bearer ".repeat(mebibyte / 7),
            "x: bearer of ".repeat(mebibyte / 13),
            format!("http://{}@", "@".repeat(mebibyte)),
            format!("http://h:1/{}", "@".repeat(mebibyte)),
            "a'b://c'@d ".repeat(mebibyte / 11),
        ];

        for shape in shapes {
            let (done, ended) = std::sync::mpsc::channel();
            let start = shape[..16].to_owned();

            // In a thread of its own, so that a pass that reads the text again at each character, which takes hours
            // here, fails the test rather than hang it.
            std::thread::spawn(move || done.send(scan(&shape).len()));
            assert!(
                ended
                    .recv_timeout(Duration::from_secs(10))
                    .is_ok_and(|length| length > 0),
                "a mebibyte beginning {start:?} is still read after 10 s"
            );
        }
    }
}
