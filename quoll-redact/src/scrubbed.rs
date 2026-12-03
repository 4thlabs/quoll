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
/// `authorization`, `awsaccesskeyid`, `client_secret`, `cookie`, `id_token`, `key`, `passwd`, `password`,
/// `proxy-authorization`, `pwd`, `refresh_token`, `secret`, `set-cookie`, `sig`, `signature`, `token`,
/// `x-amz-credential`, `x-amz-security-token`, `x-amz-signature`, `x-api-key`, `x-goog-credential` and
/// `x-goog-signature`. `key`, `auth` and `sig`, which also name fields that are no secret, `key=user:42`, are masked
/// only in a query or a fragment. A member of a JSON line whose value is not a string, `"token":12345`, is kept.
///
/// A name is read over letters, digits and `_ - . [ ]`, with blanks before its `=` or `:`, and not after `::`, which
/// writes a path. It is sensitive when it is listed, or when its last part after a `.` or a `[` is, the indices of an
/// array aside: `db.password=REDACTED`, `?user[password][0]=REDACTED`, `password = "REDACTED"`. [`with_keys`](Scrubbed::with_keys) adds the app's own, from its config as well, kept once
/// and shared by each writer [`to`](Scrubbed::to) makes:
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
/// After an `authorization` or a `proxy-authorization` name, a scheme of IANA's registry stays with its blanks, such as
/// `Basic`, `Bearer`, `Digest` or `Negotiate`, and the credential after it is masked: `authorization: Basic REDACTED`. Any
/// other word is the credential: `authorization: permission denied` shows as `authorization: REDACTED denied`.
///
/// `Bearer`, written so, masks the word after it, but a `name=value`: `Bearer token expired` shows as
/// `Bearer REDACTED expired`. A `bearer` written in another case is a token after an `authorization` name, or when it
/// looks like one: a digit, a sign of RFC 6750's `b64token`, or 16 characters or more. So `bearer token expired` and
/// `realm="api"` stay.
///
/// A value in quotes is masked whole, up to its closing quote, its blanks and its escapes with it:
/// `password: "REDACTED"`, `{"password":"REDACTED"}` for `{"password":"ab\"cd"}`, and `password='REDACTED'` for
/// `password='ab\'cd'`. A quote followed by a blank, or that closes the string the name is in, opens no value:
/// `detail="expected password: " user=ana` and `Foo { hint: "password:", user: "ana" }` stay. Any other value ends at a quote, a backslash, a
/// space, a control byte, or one of `' & # ; , < > ) ] } |`, so that the scan never eats what follows it.
///
/// So the scan masks some text that is no secret: prose with a blank before its `:`, `invalid token : expired` as
/// `invalid token : REDACTED`, a field whose last part is listed, `?filter[key]=REDACTED`, and the attributes of a
/// quoted `set-cookie`.
///
/// # Limits
///
/// In these cases, part of a secret reaches the log:
///
/// - A value that is not quoted shows its part after a byte that ends it: `password=ab,cd` as `password=REDACTED,cd`.
/// - A cookie that is not quoted shows its pairs after the first: `cookie: a=1; session=xyz` as
///   `cookie: REDACTED; session=xyz`.
/// - A `Digest` header that is not quoted shows its parameters after its first word:
///   `authorization: Digest username="ana", response="…"` as `authorization: Digest REDACTED"ana", response="…"`.
/// - A quoted value outside a JSON member that begins with a blank is not masked: `password: " hunter2"` stays.
///
/// The app keeps the headers it logs out of these cases when it marks them sensitive, so that their `Debug` shows
/// `Sensitive`.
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
    /// secret, compared in any case. A key may be compound, over letters, digits and `_ - . [ ]`: `user.pin` or
    /// `filter[token]`.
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
