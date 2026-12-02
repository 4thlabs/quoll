//! The URLs written in the messages of an error, whatever its type: each one without its credentials, its query and
//! its fragment, and each `Bearer` token replaced. It reaches what no downcast does: an error boxed by anyhow or eyre,
//! a `#[error(transparent)]` wrapper, an `io::Error::other`, or a `String`. Each pass is linear in the text.

use std::borrow::Cow;
use std::error::Error as StdError;

use crate::shown::Shown;

/// A copy of the messages of `error` and of its sources, each URL in them stripped; `None` when none holds a URL to
/// strip, and `error` shows as it is.
pub(crate) fn shown(error: &(dyn StdError + 'static)) -> Option<Shown> {
    let mut changed = false;
    let messages = std::iter::successors(Some(error), |&level| level.source())
        .map(|level| {
            let message = level.to_string();

            match stripped_text(&message) {
                Cow::Borrowed(_) => message,
                Cow::Owned(stripped) => {
                    changed = true;
                    stripped
                }
            }
        })
        .collect();

    if changed {
        Shown::chain(messages)
    } else {
        None
    }
}

/// `text`, each URL in it, `scheme://...`, without its credentials, its query and its fragment, and each
/// `Bearer <token>` as `Bearer [redacted]`. Borrowed when there was nothing to take out.
///
/// What quoll and quoll-cache record of an error from outside, before it is kept as a [`Redacted`](crate::Redacted),
/// goes through it.
#[must_use]
pub fn stripped_text(text: &str) -> Cow<'_, str> {
    match without_urls(text) {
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
/// after a `:` or a `=`, as a header writes it, or when it holds a digit or one of `-._~+/=`, as a token does.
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
        let tokenish = written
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

/// `text`, each URL in it without its credentials, its query and its fragment.
fn without_urls(text: &str) -> Cow<'_, str> {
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
            let stripped = stripped_url(url, after - scheme_start);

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

/// `url` without its credentials, its query and its fragment; `authority` is where its authority begins, after `://`.
///
/// The credentials go up to the last `@` of the URL, and the host comes after it: a password may hold a `/`, a `?` or
/// a `#` that it does not encode, `postgres://app:Zx9/k+Q@db:5432/notes`, so the user and the password always go. An
/// `@` in a path or a query is read the same way, and the URL then loses its host, never a secret.
fn stripped_url(url: &str, authority: usize) -> String {
    let tail = &url[authority..];
    let tail = match tail.rfind('@') {
        Some(at) => &tail[at + 1..],
        None => tail,
    };
    let host_end = tail.find(['/', '?', '#']).unwrap_or(tail.len());
    let host = &tail[..host_end];
    let path = &tail[host_end..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];

    format!("{}{host}{path}", &url[..authority])
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Texts that hold no URL to strip: the messages of real errors, then `://` that is no URL.
    const UNTOUCHED: [&str; 23] = [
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
        "error sending request for url (http://127.0.0.1:1/today)",
        "HTTP status client error (404 Not Found) for url (https://api.example/notes/7)",
        "ratio 3://4",
        "C://Users/ana/notes.txt",
        "file:///etc/hosts",
        "a C++ comment // like this, and a path a//b",
        "(https://en.wikipedia.org/wiki/Rust_(programming_language))",
        "<https://example.com/a>, then \"https://example.com/b\"",
        "time 12:30://not",
        "url://",
        "://alone",
    ];

    /// Texts whose URLs lose their credentials, their query or their fragment, and nothing else.
    const STRIPPED: [(&str, &str); 9] = [
        (
            "HTTP status client error (400 Bad Request) for url (https://api.example/notes?page=abc)",
            "HTTP status client error (400 Bad Request) for url (https://api.example/notes)",
        ),
        (
            "error following redirect for url (https://api.example/old#top)",
            "error following redirect for url (https://api.example/old)",
        ),
        (
            "see https://www.rfc-editor.org/rfc/rfc3986#section-3.4.",
            "see https://www.rfc-editor.org/rfc/rfc3986.",
        ),
        ("s3://bucket/key.json?versionId=3", "s3://bucket/key.json"),
        (
            "git+ssh://git@github.com/4thlabs/quoll.git",
            "git+ssh://github.com/4thlabs/quoll.git",
        ),
        (
            "emoji ☕://x?y and après://é?ç",
            "emoji ☕://x?y and après://é",
        ),
        (
            "mongodb+srv://app:pw1@cluster0.example.net/notes?retryWrites=true",
            "mongodb+srv://cluster0.example.net/notes",
        ),
        (
            "jdbc:postgresql://db/notes?user=app&password=pw2",
            "jdbc:postgresql://db/notes",
        ),
        ("redis://:pw3@cache:6379/0", "redis://cache:6379/0"),
    ];

    #[test]
    fn each_url_loses_its_credentials_its_query_and_its_fragment() {
        let cases = [
            (
                "error sending request for url (http://127.0.0.1:1/today?city=paris&key=s3cret)",
                "error sending request for url (http://127.0.0.1:1/today)",
            ),
            (
                "GET https://ana:pw@sky.example:8443/a/b?k=1#top failed.",
                "GET https://sky.example:8443/a/b failed.",
            ),
            (
                "see <https://x.example/p?key=s3cret>, then",
                "see <https://x.example/p>, then",
            ),
            (
                "\"https://x.example/?key=s3cret\"",
                "\"https://x.example/\"",
            ),
            ("http://[::1]:8080/p?key=s3cret", "http://[::1]:8080/p"),
            ("HTTPS://X.EXAMPLE/P?KEY=S3CRET", "HTTPS://X.EXAMPLE/P"),
            (
                "https://en.wikipedia.org/wiki/Rust_(language)?key=s3cret",
                "https://en.wikipedia.org/wiki/Rust_(language)",
            ),
            (
                "q=a)b: https://x.example/p?q=a)b&key=s3cret",
                "q=a)b: https://x.example/p",
            ),
            (
                "postgres://app:hunter2@db:5432/notes?sslmode=require",
                "postgres://db:5432/notes",
            ),
            (
                "two: http://a/?k=1 and http://b/#f",
                "two: http://a/ and http://b/",
            ),
            ("http://127.0.0.1:1/today", "http://127.0.0.1:1/today"),
            // A single quote, which a URL does not encode in a path or a password, goes on.
            (
                "GET http://api.example/users/o'brien?api_key=K failed",
                "GET http://api.example/users/o'brien failed",
            ),
            ("http://ana:pa'ss@h/ refused", "http://h/ refused"),
            (
                "fetching 'https://x.example/p?key=s3cret' failed",
                "fetching 'https://x.example/p' failed",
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
            // The cost of that rule: an `@` in a path or a query takes the host with it, never leaves a secret.
            (
                "https://medium.example/@ana/post?key=s3cret",
                "https://ana/post",
            ),
            (
                "https://h.example/p?email=ana@x.example",
                "https://x.example",
            ),
        ];

        for (text, expected) in cases {
            assert_eq!(stripped_text(text), expected, "{text}");
        }
    }

    #[test]
    fn a_text_with_no_url_to_strip_is_left_as_it_is() {
        for text in UNTOUCHED {
            assert!(
                matches!(stripped_text(text), Cow::Borrowed(same) if same == text),
                "{text}"
            );
        }
    }

    #[test]
    fn a_url_of_any_scheme_loses_only_its_credentials_its_query_and_its_fragment() {
        for (text, expected) in STRIPPED {
            assert_eq!(stripped_text(text), expected, "{text}");
        }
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
                "GET https://x.example/p with Bearer [redacted]",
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
        ];

        for (text, expected) in cases {
            assert_eq!(stripped_text(text), expected, "{text}");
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
            assert_eq!(stripped_text(text), text);
        }
    }

    #[test]
    fn a_mebibyte_of_text_is_read_in_linear_time() {
        let mebibyte = 1 << 20;
        let shapes = [
            "x".repeat(mebibyte),
            "://".repeat(mebibyte / 3),
            format!("http://h/p?{}", "k".repeat(mebibyte)),
            format!("{}://", "s".repeat(255)).repeat(mebibyte / 258),
            format!("(http://h/p{}", ")".repeat(mebibyte)),
            "a://b?c ".repeat(mebibyte / 8),
            "Bearer ".repeat(mebibyte / 7),
            "Bearer t ".repeat(mebibyte / 9),
            "bearer ".repeat(mebibyte / 7),
            "x: bearer of ".repeat(mebibyte / 13),
            format!("http://{}@", "@".repeat(mebibyte)),
            "a'b://c'@d ".repeat(mebibyte / 11),
        ];

        for shape in shapes {
            let (done, ended) = std::sync::mpsc::channel();
            let start = shape[..16].to_owned();

            // In a thread of its own, so that a pass that reads the text again at each character, which takes hours
            // here, fails the test rather than hang it.
            std::thread::spawn(move || done.send(stripped_text(&shape).len()));
            assert!(
                ended
                    .recv_timeout(Duration::from_secs(10))
                    .is_ok_and(|length| length > 0),
                "a mebibyte beginning {start:?} is still read after 10 s"
            );
        }
    }
}
