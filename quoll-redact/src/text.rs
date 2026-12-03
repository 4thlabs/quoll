//! The scan of a log line: it masks secret values where they are, and keeps every other byte.
//!
//! A line may be plain text, JSON, Debug, logfmt or ANSI-coloured. The scan never parses any of these formats and
//! never rebuilds a URL. It finds three kinds of secret and replaces their bytes with `REDACTED`:
//!
//! - the userinfo of a URL, between `://` and its `@`;
//! - the value of a sensitive key, after `name=` or `name:`, in a query, a fragment, logfmt, JSON or Debug;
//! - a `Bearer` token.
//!
//! A masked range never holds a byte of [`is_delimiter`]: a quote, a backslash, a space, or a control byte, ESC
//! included. The replacement holds none either. So the delimiters of the line, which make its format, are kept in
//! number and in order, whatever the format. A JSON line still parses, and an ANSI line keeps its codes. Each pass is
//! linear in the line.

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

/// The names of [`SENSITIVE`] that are also common words for a field that is not secret, `key=user:42` or
/// `auth=basic`. They are masked only in a query or a fragment, after `?`, `&`, `#` or `;`.
const QUERY_ONLY: &[&str] = &["auth", "key", "sig"];

/// What a secret shows as, as OpenTelemetry's `url.full` writes it.
const MASKED: &str = "REDACTED";

/// The bytes that make a line's format: a double quote, a backtick, a backslash, a space, and every control byte, ESC
/// and the line's end included. No mask covers one, but a space inside a JSON member's value, `"password":"a b"`. A
/// single quote is none: JSON, logfmt and Debug write it as it is, and a URL does not encode it, `/users/o'brien`.
pub(crate) fn is_delimiter(byte: u8) -> bool {
    is_quoting(byte) || byte == b' '
}

/// The delimiters that end a quoted value: a space is a quoted value's own.
pub(crate) fn is_quoting(byte: u8) -> bool {
    byte < 0x20 || byte == 0x7f || matches!(byte, b'"' | b'`' | b'\\')
}

/// The bytes that end a value: the delimiters, and the separators of a query, of logfmt, of JSON and of Debug.
fn ends_value(byte: u8) -> bool {
    is_delimiter(byte)
        || matches!(
            byte,
            b'\'' | b'&' | b'#' | b';' | b',' | b'<' | b'>' | b')' | b']' | b'}' | b'|'
        )
}

/// The bytes of a key's name.
fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// The bytes of RFC 6750's `b64token`.
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
}

/// The length of the ANSI escape sequence, `ESC [ ... final`, that begins at `at`, or 0.
fn ansi_at(bytes: &[u8], at: usize) -> usize {
    if bytes.get(at) != Some(&0x1b) || bytes.get(at + 1) != Some(&b'[') {
        return 0;
    }

    let mut end = at + 2;

    while end < bytes.len() && matches!(bytes[end], b'0'..=b'9' | b';' | b'?') {
        end += 1;
    }

    match bytes.get(end) {
        Some(b'@'..=b'~') => end + 1 - at,
        _ => 0,
    }
}

/// The length of the ANSI escape sequence that ends at `end`, or 0.
fn ansi_before(bytes: &[u8], end: usize) -> usize {
    if end == 0 || !matches!(bytes[end - 1], b'@'..=b'~') {
        return 0;
    }

    let mut start = end - 1;

    while start > 0 && matches!(bytes[start - 1], b'0'..=b'9' | b';' | b'?') {
        start -= 1;
    }

    if start >= 2 && bytes[start - 1] == b'[' && bytes[start - 2] == 0x1b {
        end - (start - 2)
    } else {
        0
    }
}

/// `at` past every ANSI sequence that begins there.
fn skip_ansi(bytes: &[u8], mut at: usize) -> usize {
    loop {
        let length = ansi_at(bytes, at);

        if length == 0 {
            return at;
        }
        at += length;
    }
}

/// `at` past the blanks, the ANSI sequences, and one opening quote, escaped or not, that begin there, and whether it
/// was past a quote; `None` for Debug's `None`.
fn skip_to_value(bytes: &[u8], mut at: usize) -> Option<(usize, Option<(u8, usize)>)> {
    loop {
        let next = skip_ansi(bytes, at);
        let next = next
            + bytes[next..]
                .iter()
                .take_while(|&&byte| matches!(byte, b' ' | b'\t'))
                .count();

        if next == at {
            break;
        }
        at = next;
    }

    // Debug writes an `Option` as `Some("...")`, and an empty one as `None`, which is no value.
    if bytes[at..].starts_with(b"Some(") {
        at += 5;
    } else if bytes[at..].starts_with(b"None") && !bytes.get(at + 4).copied().is_some_and(is_name) {
        return None;
    }

    let backslashes = bytes[at..]
        .iter()
        .take_while(|&&byte| byte == b'\\')
        .count();

    match bytes.get(at + backslashes) {
        Some(&quote @ (b'"' | b'\'')) => Some((at + backslashes + 1, Some((quote, backslashes)))),
        _ => Some((at, None)),
    }
}

/// The text of `line`, its secrets masked: borrowed when it holds none.
#[cfg(test)]
pub(crate) fn scrubbed<'a>(text: &'a str, keys: &[&str]) -> Cow<'a, str> {
    match scrubbed_bytes(text.as_bytes(), keys) {
        Cow::Borrowed(_) => Cow::Borrowed(text),
        // Each mask begins and ends at an ASCII byte, or at the end, and holds ASCII alone: the text stays UTF-8.
        Cow::Owned(bytes) => Cow::Owned(String::from_utf8(bytes).expect("masks keep UTF-8 whole")),
    }
}

/// `line`, the bytes of each secret replaced with `REDACTED`, every other byte as it is: borrowed when it holds none.
pub(crate) fn scrubbed_bytes<'a>(line: &'a [u8], keys: &[&str]) -> Cow<'a, [u8]> {
    let mut masks = Vec::new();

    userinfo(line, &mut masks);
    values(line, keys, is_json(line), &mut masks);
    bearer(line, &mut masks);

    if masks.is_empty() {
        return Cow::Borrowed(line);
    }

    masks.sort_unstable();

    let mut out = Vec::with_capacity(line.len());
    let mut done = 0;

    for (start, end, mask) in masks {
        if end <= done {
            continue;
        }
        if start >= done {
            out.extend_from_slice(&line[done..start]);
            out.extend_from_slice(mask.as_bytes());
        }
        // A mask that overlaps the one before only takes it further.
        done = end;
    }
    out.extend_from_slice(&line[done..]);

    Cow::Owned(out)
}

/// Whether `line` is a JSON object, as tracing's JSON formatter writes one per line: its quotes not escaped are then
/// JSON's own.
fn is_json(line: &[u8]) -> bool {
    let line = line.trim_ascii();

    line.first() == Some(&b'{') && line.last() == Some(&b'}')
}

/// Each `name=value` or `name: value` whose name is sensitive: its value, up to the first byte of [`ends_value`].
///
/// It reads each `=` and `:` of the line, then the name before it, past blanks, a closing quote, escaped or not, and
/// ANSI sequences: `token=`, `password = `, `"token":`, `"token" :`, `\"token\":`, `ESC[3mtoken ESC[0m ESC[2m=`.
fn values(bytes: &[u8], keys: &[&str], json: bool, masks: &mut Vec<(usize, usize, &'static str)>) {
    let longest = SENSITIVE
        .iter()
        .chain(keys)
        .map(|key| key.len())
        .max()
        .unwrap_or(0);
    // The lengths of the sensitive names, by their first letter in lower case: most names are told apart by these
    // two, before the list is read.
    let mut shapes = [0u64; 256];

    for key in SENSITIVE.iter().chain(keys) {
        if let Some(&byte) = key.as_bytes().first() {
            shapes[usize::from(byte.to_ascii_lowercase())] |= 1 << key.len().min(63);
        }
    }

    let mut done = 0;

    for (sep, &separator) in bytes.iter().enumerate() {
        if sep < done || !matches!(separator, b'=' | b':') {
            continue;
        }

        let mut end = sep;
        // The name's closing quote, and the backslashes that escape it.
        let mut name_quote = None;

        // Blanks may sit before the separator, `password = "..."` as TOML writes it, `"token" : "..."`, among the ANSI
        // sequences of a field. Each blank is read back by the one separator after it, so the scan stays linear.
        loop {
            let ansi = ansi_before(bytes, end);

            if ansi > 0 {
                end -= ansi;
            } else if end > 0 && matches!(bytes[end - 1], b' ' | b'\t') {
                end -= 1;
            } else {
                break;
            }
        }
        if end > 0 && matches!(bytes[end - 1], b'"' | b'\'') {
            let quote = bytes[end - 1];

            end -= 1;
            let escaped = end;
            while end > 0 && bytes[end - 1] == b'\\' {
                end -= 1;
            }
            name_quote = Some((quote, escaped - end));
        }
        loop {
            let ansi = ansi_before(bytes, end);

            if ansi == 0 {
                break;
            }
            end -= ansi;
        }

        // The name, read back at most as far as the longest sensitive one, and then whole.
        let mut start = end;

        while start > 0
            && end - start <= longest
            && is_name(bytes[start - 1])
            && ansi_before(bytes, start) == 0
        {
            start -= 1;
        }
        if start == end
            || end - start > longest
            || start > 0 && is_name(bytes[start - 1]) && ansi_before(bytes, start) == 0
        {
            continue;
        }

        let name = &bytes[start..end];

        if shapes[usize::from(name[0].to_ascii_lowercase())] & 1 << name.len().min(63) == 0 {
            continue;
        }
        let in_query = start > 0 && matches!(bytes[start - 1], b'?' | b'&' | b'#' | b';');
        let quoted = start > 0 && matches!(bytes[start - 1], b'"' | b'\'');
        let listed = |list: &[&str]| {
            list.iter()
                .any(|key| key.as_bytes().eq_ignore_ascii_case(name))
        };
        let sensitive_anywhere = listed(SENSITIVE) && !listed(QUERY_ONLY) || listed(keys);

        if !(sensitive_anywhere || listed(SENSITIVE) && (in_query || quoted)) {
            continue;
        }
        // `key=` in a query, and a quoted `"key=..."`, but `"key":` is a field named `key`, which may be no secret.
        if !sensitive_anywhere && !in_query && separator != b'=' {
            continue;
        }

        let Some((value, value_quoted)) = skip_to_value(bytes, sep + 1) else {
            continue;
        };

        // A JSON key's value that is no string, `"token":12345`, `"secret":null`, stays: masking it would break the
        // line.
        if name_quote.is_some() && value_quoted.is_none() {
            continue;
        }

        let member = name_quote == Some((b'"', 0)) && value_quoted == Some((b'"', 0));

        // In a JSON line, a double quote not escaped after `password:` inside a string is the string's end: what
        // follows is JSON's, and stays. A double quote after an even number of backslashes, `\\"`, is not escaped
        // either. A single quote closes no JSON string, so `password='...'` is a value there as anywhere else.
        if json
            && !member
            && value_quoted
                .is_some_and(|(quote, backslashes)| quote == b'"' && backslashes % 2 == 0)
        {
            continue;
        }
        // A JSON member, `"password":"a, b"`, its quotes not escaped: in valid JSON, the next quote not escaped closes
        // the value, so the value goes up to it, its commas and spaces with it. Any other value goes up to the first
        // byte of `ends_value`: a quote after `password: ` may close the string the text is in.
        let value_end = value
            + match value_quoted.filter(|_| member) {
                Some((quote, _)) => bytes[value..]
                    .iter()
                    .take_while(|&&byte| byte != quote && !is_quoting(byte))
                    .count(),
                None => bytes[value..]
                    .iter()
                    .take_while(|&&byte| !ends_value(byte))
                    .count(),
            };

        if value_end > value {
            masks.push((value, value_end, MASKED));
            done = value_end;
        }
    }
}

/// The names of the headers whose value is a credential: a `bearer` after one of them, and its `:` or `=`, is one.
const AUTHORIZATION: &[&str] = &["authorization", "proxy-authorization"];

/// Each `Bearer` token: any after `Bearer` written so; after `bearer` written otherwise, one that comes after an
/// `authorization` name and its `:` or `=`, as a header or a field writes it, or that holds a digit or a mark of
/// `b64token`, or 16 bytes or more. So `call failed: bearer authentication failed` stays.
fn bearer(bytes: &[u8], masks: &mut Vec<(usize, usize, &'static str)>) {
    const WORD: &[u8] = b"bearer";

    let mut at = 0;

    while let Some(found) = bytes.get(at..).and_then(|rest| {
        rest.windows(WORD.len())
            .position(|word| word.eq_ignore_ascii_case(WORD))
    }) {
        let start = at + found;
        let mut token = start + WORD.len();

        at = token;

        if start > 0 && bytes[start - 1].is_ascii_alphanumeric() && ansi_before(bytes, start) == 0 {
            continue;
        }

        let spaces = bytes[token..]
            .iter()
            .take_while(|&&byte| matches!(byte, b' ' | b'\t'))
            .count();

        if spaces == 0 {
            continue;
        }
        token += spaces;

        // RFC 6750's `b64token`: its marks and letters, then its `=` padding, and nothing of a token after it. A
        // `name=value` or a `name="..."` is a field or an auth-param, `realm="api"`, and no token.
        let body = bytes[token..]
            .iter()
            .take_while(|&&byte| is_token(byte) && byte != b'=')
            .count();
        let length = body
            + bytes[token + body..]
                .iter()
                .take_while(|&&byte| byte == b'=')
                .count();
        let after = bytes.get(token + length).copied();
        // `realm="api"`, or `realm=\"api\"` in a quoted string: a quote, escaped or not, that opens a value.
        let quote = token
            + length
            + bytes[token + length..]
                .iter()
                .take_while(|&&byte| byte == b'\\')
                .count();
        let param = length > body
            && (after.is_some_and(is_token)
                || bytes.get(quote) == Some(&b'"')
                    && bytes
                        .get(quote + 1)
                        .copied()
                        .is_some_and(|byte| byte.is_ascii_alphanumeric()));

        if body == 0 || param {
            at = token + length;
            continue;
        }

        let written = &bytes[token..token + length];
        // What comes before the word, past blanks, quotes, backslashes and ANSI sequences: `authorization: Bearer`,
        // `"authorization":"bearer`.
        let mut before = start;

        loop {
            let ansi = ansi_before(bytes, before);

            if ansi > 0 {
                before -= ansi;
            } else if before > 0 && matches!(bytes[before - 1], b' ' | b'\t' | b'"' | b'\'' | b'\\')
            {
                before -= 1;
            } else {
                break;
            }
        }

        let header = before > 0
            && matches!(bytes[before - 1], b':' | b'=')
            && authorization_before(bytes, before - 1);
        let tokenish = length >= 16
            || written
                .iter()
                .any(|&byte| byte.is_ascii_digit() || !byte.is_ascii_alphanumeric());

        if &bytes[start..start + WORD.len()] == b"Bearer" || header || tokenish {
            masks.push((token, token + length, MASKED));
        }
        at = token + length;
    }
}

/// Whether the name that ends at `end`, past blanks, quotes, backslashes and ANSI sequences, is one of
/// [`AUTHORIZATION`]: `authorization: `, `"authorization":`, `\"Authorization\":`, `ESC[3mauthorization ESC[0m=`.
fn authorization_before(bytes: &[u8], mut end: usize) -> bool {
    let longest = AUTHORIZATION
        .iter()
        .map(|name| name.len())
        .max()
        .unwrap_or(0);

    loop {
        let ansi = ansi_before(bytes, end);

        if ansi > 0 {
            end -= ansi;
        } else if end > 0 && matches!(bytes[end - 1], b' ' | b'\t' | b'"' | b'\'' | b'\\') {
            end -= 1;
        } else {
            break;
        }
    }

    // The name, read back at most one byte further than the longest, so that a longer one is told apart.
    let mut start = end;

    while start > 0
        && end - start <= longest
        && is_name(bytes[start - 1])
        && ansi_before(bytes, start) == 0
    {
        start -= 1;
    }

    let name = &bytes[start..end];

    AUTHORIZATION
        .iter()
        .any(|header| header.as_bytes().eq_ignore_ascii_case(name))
}

/// The userinfo of each URL, `scheme://userinfo@host`: masked as `REDACTED` or `REDACTED:REDACTED`, as
/// OpenTelemetry's `url.full` writes it, its `@` and the host kept.
///
/// The authority is read as WHATWG's parser and Go's `net/url` read it: it ends at the first `/`, `?` or `#`, and its
/// userinfo at its last `@`. A password with an unencoded `/`, `?` or `#` ends that authority early. That leaves a
/// port that is not digits, and then the userinfo goes up to the last `@` of the URL. Or it leaves a port, or a
/// userinfo, followed by an `@` before the query's first `=`, and then the userinfo goes up to that `@`. A URL ends at a byte of
/// [`is_delimiter`] or an angle bracket.
fn userinfo(bytes: &[u8], masks: &mut Vec<(usize, usize, &'static str)>) {
    if !bytes.contains(&b'@') {
        return;
    }

    let mut at = 0;
    // The end of the URL the last `://` was in, and the last `@` before each byte, read once per URL.
    let mut url_end = 0;
    let mut last_at: Vec<Option<usize>> = Vec::new();
    let mut url_start = 0;
    // The first `?` at or after the last URL's start, kept while it is after the next one's: each byte is read once.
    let mut query = 0;
    // The first `=` after that `?`: an `@` after it is a value's, `?email=ana@x.example`, and ends no password.
    let mut pairs = 0;

    while let Some(found) = bytes
        .get(at..)
        .and_then(|rest| rest.windows(3).position(|w| w == b"://"))
    {
        let scheme = at + found;
        let start = scheme + 3;

        at = start;

        if scheme == 0
            || !matches!(bytes[scheme - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'+' | b'-' | b'.')
        {
            continue;
        }

        if start >= url_end {
            url_start = start;
            url_end = start
                + bytes[start..]
                    .iter()
                    .take_while(|&&b| !is_delimiter(b) && !matches!(b, b'<' | b'>'))
                    .count();
            last_at = Vec::with_capacity(url_end - start + 1);
            let mut last = None;

            for (offset, &byte) in bytes[start..url_end].iter().enumerate() {
                last_at.push(last);
                if byte == b'@' {
                    last = Some(start + offset);
                }
            }
            last_at.push(last);
        }

        // The last `@` in `start..end`.
        let last_in = |end: usize| last_at[end - url_start].filter(|&found| found >= start);
        let authority_end = start
            + bytes[start..url_end]
                .iter()
                .position(|b| matches!(b, b'/' | b'?' | b'#'))
                .unwrap_or(url_end - start);
        if query < start || query > url_end {
            query = start
                + bytes[start..url_end]
                    .iter()
                    .position(|&b| b == b'?')
                    .unwrap_or(url_end - start);
            pairs = query
                + bytes[query..url_end]
                    .iter()
                    .position(|&b| b == b'=')
                    .unwrap_or(url_end - query);
        }
        let in_authority = last_in(authority_end);
        let host = &bytes[in_authority.map_or(start, |found| found + 1)..authority_end];
        let port = match host.iter().rposition(|&b| b == b']') {
            Some(close) => host[close + 1..].strip_prefix(b":"),
            None => host
                .iter()
                .position(|&b| b == b':')
                .map(|colon| &host[colon + 1..]),
        };
        let end = if port.is_some_and(|port| !port.iter().all(u8::is_ascii_digit)) {
            last_in(url_end)
        } else if port.is_some() || in_authority.is_some() {
            last_in(pairs.max(authority_end)).or(in_authority)
        } else {
            in_authority
        };

        if let Some(end) = end.filter(|&end| end > start) {
            let mask = if bytes[start..end].contains(&b':') {
                "REDACTED:REDACTED"
            } else {
                MASKED
            };

            masks.push((start, end, mask));
            at = end;
        }

        // Each authority holds no `://`, so the scans of the authorities do not overlap.
        at = at.max(authority_end.min(url_end).max(start));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn scan(text: &str) -> Cow<'_, str> {
        scrubbed(text, &[])
    }

    /// Texts with nothing to mask: real errors, URLs with no secret, `@` in paths and queries, `://` that is no URL,
    /// prose with `bearer`, a `bearer` after a name that is no `authorization`, fields named `key` or `auth`.
    const UNTOUCHED: &[&str] = &[
        "Connection refused (os error 111)",
        "error returned from database: relation \"notes\" does not exist",
        "error sending request for url (http://127.0.0.1:1/today?city=paris&page=2)",
        "HTTP status client error (400 Bad Request) for url (https://api.example/notes?page=abc)",
        "see https://www.rfc-editor.org/rfc/rfc3986#section-3.4.",
        "s3://bucket/key.json?versionId=3",
        "ratio 3://4",
        "C://Users/ana/notes.txt",
        "file:///etc/hosts",
        "(https://en.wikipedia.org/wiki/Rust_(programming_language))",
        "a monkey=1 and keys=2: https://x.example/?monkey=1&keys=2&key=",
        "https://mastodon.social/@ana/110312",
        "https://medium.com/@ana/my-post-123",
        "https://www.npmjs.com/package/@types/node",
        "https://unpkg.com/@scope/pkg@1.2.3/dist/x.js",
        "https://api.example/users?email=ana@x.example",
        "http://localhost:8080/users?email=ana@x.example",
        "https://www.google.com/maps/@48.85,2.35,15z",
        "the bearer of the token",
        "bearer authentication failed",
        "call failed: bearer authentication failed",
        "detail=\"bearer token expired\"",
        "{\"detail\":\"bearer abcdefgh\"}",
        "missing bearer token",
        "WWW-Authenticate: Bearer realm=\"api\", error=\"invalid_token\"",
        "must start with bearer status=500 detail=\"x\"",
        "a cached value failed to load key=user:42 auth=basic",
        "{\"key\":\"user:42\",\"auth\":\"basic\"}",
        "url://",
        "://alone",
        "https://cdn.jsdelivr.net/npm/@scope/pkg@1.2.3/x.js",
        "expected a bearer token in the Authorization header",
        "authorization header must start with bearer",
        "bearer token expired",
        // A password with a `/` and no port: its end reads as a host and a path, as WHATWG's parser reads it.
        "https://tok/en@h.example/p",
    ];

    #[test]
    fn a_text_with_nothing_to_mask_is_left_as_it_is() {
        for text in UNTOUCHED {
            assert!(
                matches!(scan(text), Cow::Borrowed(same) if same == *text),
                "{text} -> {}",
                scan(text)
            );
        }
    }

    #[test]
    fn each_secret_is_masked_where_it_is() {
        let cases = [
            (
                "GET https://ana:pw@sky.example:8443/a?k=1#top failed.",
                "GET https://REDACTED:REDACTED@sky.example:8443/a?k=1#top failed.",
            ),
            (
                "http://127.0.0.1:1/today?city=paris&key=s3cret)",
                "http://127.0.0.1:1/today?city=paris&key=REDACTED)",
            ),
            ("?token=abc,status=500", "?token=REDACTED,status=500"),
            (
                "https://app.example/#/callback?access_token=eyJ.a-b_c&state=s1",
                "https://app.example/#/callback?access_token=REDACTED&state=s1",
            ),
            (
                "url: \\\"https://h.example/x?token=abc\\\"",
                "url: \\\"https://h.example/x?token=REDACTED\\\"",
            ),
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
                "redis://:pa?ss@cache:6379/0",
                "redis://REDACTED:REDACTED@cache:6379/0",
            ),
            (
                "ssh://git@github.com:22/org/repo.git",
                "ssh://REDACTED@github.com:22/org/repo.git",
            ),
            (
                "http://ana:pa'ss@h/ refused",
                "http://REDACTED:REDACTED@h/ refused",
            ),
            (
                "{\"authorization\":\"bearer abcdefgh\"}",
                "{\"authorization\":\"bearer REDACTED\"}",
            ),
            (
                "{\"message\":\"{\\\"Proxy-Authorization\\\":\\\"bearer abcdefgh\\\"}\"}",
                "{\"message\":\"{\\\"Proxy-Authorization\\\":\\\"bearer REDACTED\\\"}\"}",
            ),
            (
                "\u{1b}[3mauthorization\u{1b}[0m\u{1b}[2m=\u{1b}[0m\"bearer abcdefgh\"",
                "\u{1b}[3mauthorization\u{1b}[0m\u{1b}[2m=\u{1b}[0m\"bearer REDACTED\"",
            ),
            (
                "authorization: Bearer eyJhbGciOi.c2ln, rejected",
                "authorization: Bearer REDACTED, rejected",
            ),
            (
                "the server refused bearer QwErTyUiOpAsDfGh",
                "the server refused bearer REDACTED",
            ),
            ("token=abc123 status=500", "token=REDACTED status=500"),
            (
                "{\"password\":\"pw1\",\"status\":500}",
                "{\"password\":\"REDACTED\",\"status\":500}",
            ),
            (
                "{\"password\":\"a, b; c\",\"n\":1} password='x y' token=a,b",
                "{\"password\":\"REDACTED\",\"n\":1} password='REDACTED y' token=REDACTED,b",
            ),
            (
                "{\"token\":12345,\"secret\":null}",
                "{\"token\":12345,\"secret\":null}",
            ),
            (
                "Config { password: \"pw1\", port: 1 }",
                "Config { password: \"REDACTED\", port: 1 }",
            ),
            (
                "Url { password: Some(\"pw\"), query: Some(\"key=s3cret&page=2\") }",
                "Url { password: Some(\"REDACTED\"), query: Some(\"key=REDACTED&page=2\") }",
            ),
            (
                "\u{1b}[3mtoken\u{1b}[0m\u{1b}[2m=\u{1b}[0mabc \u{1b}[3mstatus\u{1b}[0m=500",
                "\u{1b}[3mtoken\u{1b}[0m\u{1b}[2m=\u{1b}[0mREDACTED \u{1b}[3mstatus\u{1b}[0m=500",
            ),
            // The cost of the decided fallback: after a port, an `@` in the path reads as a password's end.
            ("http://localhost:3000/@ana", "http://REDACTED:REDACTED@ana"),
            (
                "https://gitlab.example:8443/@ana/project",
                "https://REDACTED:REDACTED@ana/project",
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
        ];

        for (text, expected) in cases {
            assert_eq!(scan(text), expected, "{text}");
        }
    }

    #[test]
    fn the_keys_an_app_adds_are_masked_anywhere() {
        assert_eq!(
            scrubbed(
                "GET https://x.example/p?session=abc&page=2 session=abc",
                &["Session"]
            ),
            "GET https://x.example/p?session=REDACTED&page=2 session=REDACTED"
        );
    }

    /// A random line made of the pieces the scan reads, and of the delimiters of every format.
    fn line(seed: &mut u64) -> String {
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
        ];
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let count = next() % 40;

        (0..count)
            .map(|_| PIECES[(next() % PIECES.len() as u64) as usize])
            .collect()
    }

    fn delimiters(text: &str) -> Vec<u8> {
        text.bytes().filter(|&byte| is_quoting(byte)).collect()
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

    #[test]
    fn a_scrubbed_line_keeps_its_delimiters_its_ansi_codes_and_parses_as_json() {
        let env = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(default)
        };
        let mut seed = env("SCAN_SEED", 0x9e37_79b9_7f4a_7c15);

        for _ in 0..env("SCAN_CASES", 200_000) {
            let text = line(&mut seed);
            let scrubbed = scan(&text);

            assert_eq!(
                delimiters(&scrubbed),
                delimiters(&text),
                "{text:?} -> {scrubbed:?}"
            );
            assert_eq!(ansi(&scrubbed), ansi(&text), "{text:?} -> {scrubbed:?}");

            // As a JSON formatter writes it: the text escaped in a string, twice escaped in a string of a string.
            let json = serde_json::json!({ "message": text, "nested": serde_json::json!({ "url": text }).to_string() });
            let written = json.to_string();
            let scrubbed = scan(&written);

            serde_json::from_str::<serde_json::Value>(&scrubbed)
                .unwrap_or_else(|error| panic!("{error}: {written} -> {scrubbed}"));

            // The text as a key, after a sensitive one: `{"password":"x","<text>":1}`.
            let mut map = serde_json::Map::new();

            map.insert("password".into(), serde_json::Value::String(text.clone()));
            map.insert(text.clone(), serde_json::json!(1));
            map.insert("token".into(), serde_json::json!(text));
            let written = serde_json::Value::Object(map).to_string();
            let scrubbed = scan(&written);

            serde_json::from_str::<serde_json::Value>(&scrubbed)
                .unwrap_or_else(|error| panic!("{error}: {written} -> {scrubbed}"));

            // As tracing's JSON writes fields: a sensitive name, and a value of each type.
            let number = seed % 100_000;
            let json = serde_json::json!({
                "token": number, "password": null, "secret": true, "key": [number], "api_key": { "a": number },
                "access_token": text, "fields": { "message": text, "auth": -1.5 }
            });
            let written = json.to_string();
            let scrubbed = scan(&written);

            serde_json::from_str::<serde_json::Value>(&scrubbed)
                .unwrap_or_else(|error| panic!("{error}: {written} -> {scrubbed}"));
        }
    }

    #[test]
    fn a_mebibyte_of_text_is_read_in_linear_time() {
        let mebibyte = 1 << 20;
        let shapes = [
            "x".repeat(mebibyte),
            "://".repeat(mebibyte / 3),
            "://@".repeat(mebibyte / 4),
            "a://b@".repeat(mebibyte / 6),
            format!("http://h/p?{}", "k".repeat(mebibyte)),
            format!("http://h/p?{}", "key=v&".repeat(mebibyte / 6)),
            format!("http://h:1{}", "://@?".repeat(mebibyte / 5)),
            format!("{}://", "s".repeat(255)).repeat(mebibyte / 258),
            "token=".repeat(mebibyte / 6),
            "token".repeat(mebibyte / 5),
            "\u{1b}[3m".repeat(mebibyte / 4),
            "Bearer ".repeat(mebibyte / 7),
            "bearer ".repeat(mebibyte / 7),
            "\"\\".repeat(mebibyte / 2),
            format!("http://{}@", "@".repeat(mebibyte)),
            format!("http://h:1/{}", "@".repeat(mebibyte)),
        ];

        for shape in shapes {
            let (done, ended) = std::sync::mpsc::channel();
            let start = shape[..16].to_owned();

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
