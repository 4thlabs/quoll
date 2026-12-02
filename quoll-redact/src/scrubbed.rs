//! The writer that scrubs what is written through it.

use std::borrow::Cow;
use std::io::{self, Write};

use crate::text::scrubbed;

/// A writer that scrubs each write before it passes it on to `W`: each URL written in it loses its credentials, the
/// values of its sensitive query and fragment keys show as `REDACTED`, and each `Bearer` token as `Bearer [redacted]`.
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
///     "GET https://sky.example/today?city=paris&key=REDACTED failed"
/// );
/// # Ok::<(), std::io::Error>(())
/// ```
///
/// The sensitive keys are compared in any case: `access_token`, `api_key`, `api-key`, `apikey`, `auth`,
/// `awsaccesskeyid`, `client_secret`, `id_token`, `key`, `passwd`, `password`, `pwd`, `refresh_token`, `secret`, `sig`,
/// `signature`, `token`, `x-amz-credential`, `x-amz-security-token`, `x-amz-signature`, `x-goog-credential` and
/// `x-goog-signature`. [`with_keys`](Scrubbed::with_keys) adds the app's own. Every other pair of a query stays, so
/// that a log still says what was asked.
///
/// The `Debug` of a `url::Url` writes its parts as fields, with no `://`, and the scan does not read it as a URL: log
/// a URL with its `Display`.
#[derive(Debug, Clone)]
pub struct Scrubbed<W> {
    inner: W,
    keys: &'static [&'static str],
}

impl<W: Write> Scrubbed<W> {
    /// Scrubs what is written to `inner`.
    pub fn new(inner: W) -> Self {
        Self::with_keys(inner, &[])
    }

    /// Scrubs what is written to `inner`, the values of `keys` masked too: the names of the app's own query keys that
    /// hold a secret, compared in any case.
    pub fn with_keys(inner: W, keys: &'static [&'static str]) -> Self {
        Self { inner, keys }
    }

    /// The writer the scrubbed text goes to.
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for Scrubbed<W> {
    /// Scrubs `bytes` and writes them all to the inner writer. It takes every byte, so that `write_all` gives it the
    /// whole of what it writes in one write. A text that is not UTF-8 is read as it is, each byte that is not of a
    /// character replaced.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(bytes);

        match scrubbed(&text, self.keys) {
            Cow::Borrowed(_) => self.inner.write_all(bytes)?,
            Cow::Owned(scrubbed) => self.inner.write_all(scrubbed.as_bytes())?,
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
    const SECRET: [(&str, &str); 11] = [
        (
            "postgres://app:Zx9/k+Q@db:5432/notes",
            "postgres://db:5432/notes",
        ),
        (
            "postgres://app:123/abc@db:5432/notes",
            "postgres://db:5432/notes",
        ),
        ("https://ana:p@ss/w@h.example/p", "https://h.example/p"),
        ("redis://:pa#ss@cache:6379", "redis://cache:6379"),
        ("https://u:12?34@h.example/p", "https://h.example/p"),
        (
            "amqp://guest:gu/est@rabbit:5672/vhost",
            "amqp://rabbit:5672/vhost",
        ),
        (
            "https://x-access-token:ghs_abc/def@github.com/org/repo.git",
            "https://github.com/org/repo.git",
        ),
        (
            "authorization: bearer opaquetoken",
            "authorization: bearer [redacted]",
        ),
        (
            "invalid bearer abcdefghijklmnop",
            "invalid bearer [redacted]",
        ),
        (
            "the server refused bearer QwErTyUiOpAsDfGh",
            "the server refused bearer [redacted]",
        ),
        // A password with a `/` and no port: its end reads as a host and a path, as WHATWG's parser reads it.
        ("https://tok/en@h.example/p", "https://tok/en@h.example/p"),
    ];

    /// Texts that hold no secret, and what the writer makes of them: the same, but for the four whose `@` after a port
    /// reads as a password's end, or whose `Bearer` is followed by a parameter.
    const CLEAN: [(&str, &str); 17] = [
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
            "https://www.google.com/maps/@48.85,2.35,15z",
            "https://www.google.com/maps/@48.85,2.35,15z",
        ),
        ("http://localhost:3000/@ana", "http://ana"),
        (
            "https://gitlab.example:8443/@ana/project",
            "https://ana/project",
        ),
        (
            "ssh://git@github.com:22/org/repo.git",
            "ssh://github.com:22/org/repo.git",
        ),
        ("the bearer of the token", "the bearer of the token"),
        (
            "bearer authentication failed",
            "bearer authentication failed",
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
            "WWW-Authenticate: Bearer [redacted]\"api\", error=\"invalid_token\"",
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
            b"GET https://x.example/p?token=REDACTED&page=2\n"
        );
    }

    #[test]
    fn the_keys_of_the_app_are_masked() {
        let mut writer = Scrubbed::with_keys(Vec::new(), &["session"]);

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
            .write_all(b"\xff\xfe plain")
            .expect("a Vec takes every write");
        assert_eq!(writer.into_inner(), b"\xff\xfe plain");
    }
}
