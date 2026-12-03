//! The writer that scrubs what is written through it.

use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::Arc;

use crate::text::scrubbed_bytes;

/// A writer that scrubs each write before it passes it on to `W`. The bytes of each secret are replaced with
/// `REDACTED` where they are, and every other byte is written as it is, so that a JSON line still parses and an ANSI
/// line keeps its codes:
///
/// - the userinfo of each URL, of any scheme: `https://REDACTED:REDACTED@h.example/p`;
/// - the value of each sensitive name, in a query, a fragment, a hash route, logfmt, a JSON member or a `Debug`:
///   `?token=REDACTED&page=2`, `"password":"REDACTED"`, `password: Some("REDACTED")`;
/// - each `Bearer` token: `Bearer REDACTED`.
///
/// `tracing_subscriber`'s fmt layer writes each event in one write, which the writer scrubs whole, and makes a writer
/// for each event: `.with_writer(|| Scrubbed::new(std::io::stdout()))`.
///
/// ```
/// use std::io::Write;
///
/// use quoll_redact::Scrubbed;
///
/// let mut log = Scrubbed::new(Vec::new());
///
/// log.write_all(b"GET https://ana:pw@sky.example/today?city=paris&key=s3cret failed")?;
///
/// assert_eq!(
///     String::from_utf8_lossy(&log.into_inner()),
///     "GET https://REDACTED:REDACTED@sky.example/today?city=paris&key=REDACTED failed"
/// );
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// The sensitive keys are compared in any case: `access_token`, `api_key`, `api-key`, `apikey`, `auth`,
/// `awsaccesskeyid`, `client_secret`, `id_token`, `key`, `passwd`, `password`, `pwd`, `refresh_token`, `secret`, `sig`,
/// `signature`, `token`, `x-amz-credential`, `x-amz-security-token`, `x-amz-signature`, `x-goog-credential` and
/// `x-goog-signature`. `key`, `auth` and `sig`, which also name fields that are no secret, `key=user:42`, are masked
/// only in a query or a fragment. A JSON value that is not a string, `"token":12345`, is kept.
/// [`with_keys`](Scrubbed::with_keys) adds the app's own, from its config as well, kept once and
/// shared by each writer [`to`](Scrubbed::to) makes:
///
/// ```
/// # use std::io::Write;
/// # use quoll_redact::Scrubbed;
/// let keys = Scrubbed::with_keys(std::io::sink(), ["session_id".to_owned()]);
/// // For each event, a writer that shares the keys: `.with_writer(move || keys.to(std::io::stdout()))`.
/// let mut log = keys.to(Vec::new());
///
/// log.write_all(b"https://x.example/p?session_id=abc&page=2")?;
/// assert_eq!(log.into_inner(), b"https://x.example/p?session_id=REDACTED&page=2");
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// Every other pair of a query stays, so that a log still says what was asked.
///
/// `Bearer`, written so, masks the word after it, but a `name=value`: `Bearer token expired` shows as
/// `Bearer REDACTED expired`. A `bearer` written in another case is a token after an `authorization` name,
/// `"authorization":"bearer …"`, or when it looks like one: a digit, a sign of RFC 6750's `b64token`, or 16
/// characters or more. So `bearer token expired` and `realm="api"` stay.
///
/// A value ends at a quote, a backslash, a space, a control byte, or one of `' & # ; , < > ) ] } |`, so that the
/// scan never eats what follows it. So a secret that holds one of those bytes shows the part after it:
/// `password=ab,cd` as `REDACTED,cd`.
///
/// # Limits
///
/// In these cases, part of a secret reaches the log. [#162](https://github.com/4thlabs/quoll/issues/162) is about fixing them.
///
/// - A JSON member's value is masked only up to its first escaped byte, `\"` or `\\`, and the rest is logged:
///   `{"password":"ab\"cd"}` shows as `{"password":"REDACTED\"cd"}`.
/// - A quoted value outside a JSON member is masked only up to its first space:
///   `password: "correct horse battery staple"` shows as `password: "REDACTED horse battery staple"`.
/// - A name is read over letters, digits, `_` and `-` alone: see [`with_keys`](Scrubbed::with_keys).
/// - Among the credentials of a header, only a `Bearer` token is masked: `authorization: Basic dXNlcjpwYXNzd29yZA==`,
///   `x-api-key: abc123` and cookies stay, unless the app marks the header sensitive, so that its `Debug` shows
///   `Sensitive`.
///
/// # Panics
///
/// A write panics in std's `write_all` when the inner writer reports more bytes written than it was given, which
/// breaks the contract of [`Write::write`].
#[derive(Debug, Clone)]
pub struct Scrubbed<W> {
    inner: W,
    /// The app's own keys, shared by the writers made from one another; `None` for the default keys alone, so that a
    /// writer made for each event allocates nothing.
    keys: Option<Arc<[String]>>,
}

impl<W: Write> Scrubbed<W> {
    /// Scrubs what is written to `inner`.
    pub fn new(inner: W) -> Self {
        Self { inner, keys: None }
    }

    /// Scrubs what is written to `inner`, the values of `keys` masked too: the names of the app's own keys that hold a
    /// secret, compared in any case.
    ///
    /// The scan reads a name over letters, digits, `_` and `-` alone. A key with any other byte, such as `user.pin` or
    /// `filter[token]`, has no effect ([#162](https://github.com/4thlabs/quoll/issues/162)).
    pub fn with_keys(inner: W, keys: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let keys: Arc<[String]> = keys.into_iter().map(Into::into).collect();

        Self {
            inner,
            keys: Some(keys),
        }
    }

    /// A writer to `inner` that masks the same keys, which it shares: the one a subscriber makes for each event.
    pub fn to<V: Write>(&self, inner: V) -> Scrubbed<V> {
        Scrubbed {
            inner,
            keys: self.keys.clone(),
        }
    }

    /// The writer the scrubbed text goes to.
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for Scrubbed<W> {
    /// Scrubs `bytes` and writes them all to the inner writer. It takes every byte, so that `write_all` gives it the
    /// whole of what it writes in one write. Bytes that are not UTF-8 are written as they are.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let keys: Vec<&str> = self
            .keys
            .iter()
            .flat_map(|keys| keys.iter())
            .map(String::as_str)
            .collect();

        match scrubbed_bytes(bytes, &keys) {
            Cow::Borrowed(_) => self.inner.write_all(bytes)?,
            Cow::Owned(scrubbed) => self.inner.write_all(&scrubbed)?,
        }

        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(text: &str) -> String {
        let mut writer = Scrubbed::new(Vec::new());

        writer
            .write_all(text.as_bytes())
            .expect("a Vec takes every write");
        String::from_utf8(writer.into_inner()).expect("the text was UTF-8")
    }

    /// Texts that hold a secret, and what the writer makes of them.
    const SECRET: [(&str, &str); 16] = [
        (
            "postgres://app:Zx9/k+Q@db:5432/notes",
            "postgres://REDACTED:REDACTED@db:5432/notes",
        ),
        (
            "postgres://app:123/abc@db:5432/notes",
            "postgres://REDACTED:REDACTED@db:5432/notes",
        ),
        (
            "https://ana:p@ss/w@h.example/p",
            "https://REDACTED:REDACTED@h.example/p",
        ),
        (
            "redis://:pa#ss@cache:6379",
            "redis://REDACTED:REDACTED@cache:6379",
        ),
        (
            "https://u:12?34@h.example/p",
            "https://REDACTED:REDACTED@h.example/p",
        ),
        (
            "amqp://guest:gu/est@rabbit:5672/vhost",
            "amqp://REDACTED:REDACTED@rabbit:5672/vhost",
        ),
        (
            "https://x-access-token:ghs_abc/def@github.com/org/repo.git",
            "https://REDACTED:REDACTED@github.com/org/repo.git",
        ),
        (
            "authorization: bearer opaquetoken",
            "authorization: bearer REDACTED",
        ),
        ("invalid bearer abcdefghijklmnop", "invalid bearer REDACTED"),
        (
            "the server refused bearer QwErTyUiOpAsDfGh",
            "the server refused bearer REDACTED",
        ),
        // A single quote closes no JSON string: the value it opens is masked in a JSON line too.
        (
            "{\"message\":\"login with password='hunter2'\"}",
            "{\"message\":\"login with password='REDACTED'\"}",
        ),
        (
            "{\"dsn\":\"token: 'abc'\"}",
            "{\"dsn\":\"token: 'REDACTED'\"}",
        ),
        // Blanks between a name and its `=` or `:`, as TOML and config dumps write them.
        ("password = \"hunter2\"", "password = \"REDACTED\""),
        ("{\"token\" : \"abc\"}", "{\"token\" : \"REDACTED\"}"),
        (
            "\u{1b}[3mtoken\u{1b}[0m \t= abc status=500",
            "\u{1b}[3mtoken\u{1b}[0m \t= REDACTED status=500",
        ),
        // A password with a `/` and no port: its end reads as a host and a path, as WHATWG's parser reads it.
        ("https://tok/en@h.example/p", "https://tok/en@h.example/p"),
    ];

    /// Texts that hold no secret, and what the writer makes of them: the same, but for the three whose `@` after a
    /// port reads as a password's end, or which is a user.
    const CLEAN: [(&str, &str); 19] = [
        (
            "https://mastodon.social/@ana/110312",
            "https://mastodon.social/@ana/110312",
        ),
        (
            "https://medium.com/@ana/my-post-123",
            "https://medium.com/@ana/my-post-123",
        ),
        (
            "https://www.npmjs.com/package/@types/node",
            "https://www.npmjs.com/package/@types/node",
        ),
        (
            "https://unpkg.com/@scope/pkg@1.2.3/dist/x.js",
            "https://unpkg.com/@scope/pkg@1.2.3/dist/x.js",
        ),
        (
            "https://cdn.jsdelivr.net/npm/@scope/pkg@1.2.3/x.js",
            "https://cdn.jsdelivr.net/npm/@scope/pkg@1.2.3/x.js",
        ),
        (
            "https://api.example/users?email=ana@x.example",
            "https://api.example/users?email=ana@x.example",
        ),
        (
            "http://localhost:8080/users?email=ana@x.example",
            "http://localhost:8080/users?email=ana@x.example",
        ),
        (
            "https://www.google.com/maps/@48.85,2.35,15z",
            "https://www.google.com/maps/@48.85,2.35,15z",
        ),
        // The cost of the decided fallback: after a port, an `@` in the path reads as a password's end.
        ("http://localhost:3000/@ana", "http://REDACTED:REDACTED@ana"),
        (
            "https://gitlab.example:8443/@ana/project",
            "https://REDACTED:REDACTED@ana/project",
        ),
        // A user, masked as one.
        (
            "ssh://git@github.com:22/org/repo.git",
            "ssh://REDACTED@github.com:22/org/repo.git",
        ),
        ("the bearer of the token", "the bearer of the token"),
        (
            "bearer authentication failed",
            "bearer authentication failed",
        ),
        (
            "call failed: bearer authentication failed",
            "call failed: bearer authentication failed",
        ),
        ("missing bearer token", "missing bearer token"),
        (
            "expected a bearer token in the Authorization header",
            "expected a bearer token in the Authorization header",
        ),
        (
            "authorization header must start with bearer",
            "authorization header must start with bearer",
        ),
        ("bearer token expired", "bearer token expired"),
        (
            "WWW-Authenticate: Bearer realm=\"api\", error=\"invalid_token\"",
            "WWW-Authenticate: Bearer realm=\"api\", error=\"invalid_token\"",
        ),
    ];

    #[test]
    fn a_text_with_a_secret_is_written_without_it() {
        for (text, expected) in SECRET {
            assert_eq!(written(text), expected, "{text}");
        }
    }

    #[test]
    fn a_text_with_no_secret_is_written_as_it_is_but_for_the_known_cases() {
        for (text, expected) in CLEAN {
            assert_eq!(written(text), expected, "{text}");
        }
    }

    #[test]
    fn a_write_is_taken_whole() {
        let mut writer = Scrubbed::new(Vec::new());
        let line = b"GET https://ana:pw@x.example/p?token=t&page=2\n";

        assert_eq!(
            writer.write(line).expect("a Vec takes every write"),
            line.len()
        );
        assert_eq!(
            writer.into_inner(),
            b"GET https://REDACTED:REDACTED@x.example/p?token=REDACTED&page=2\n"
        );
    }

    #[test]
    fn the_keys_of_the_app_are_masked() {
        // Read from a config at run time: owned, with no leak.
        let configured = vec![String::from("session")];
        let keys = Scrubbed::with_keys(Vec::new(), configured);
        let mut writer = keys.to(Vec::new());

        writer
            .write_all(b"https://x.example/p?session=s&page=2")
            .expect("a Vec takes every write");
        assert_eq!(
            writer.into_inner(),
            b"https://x.example/p?session=REDACTED&page=2"
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_are_written_as_they_are() {
        let mut writer = Scrubbed::new(Vec::new());

        writer
            .write_all(b"\xff\xfe plain https://ana:pw@h.example/p \xfe")
            .expect("a Vec takes every write");
        assert_eq!(
            writer.into_inner(),
            b"\xff\xfe plain https://REDACTED:REDACTED@h.example/p \xfe"
        );
    }
}
