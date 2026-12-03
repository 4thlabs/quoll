//! The scan of a log line: it masks secret values where they are, and keeps every other byte.
//!
//! A line may be plain text, JSON, Debug, logfmt or ANSI-coloured, and a string of one format may hold a line of
//! another, escaped once or more. The scan never parses any of these formats and never rebuilds a URL. It finds three
//! kinds of secret and replaces their bytes with `REDACTED`:
//!
//! - the userinfo of a URL, between `://` and its `@`;
//! - the value of a sensitive name, after `name=` or `name:`, in a query, a fragment, logfmt, JSON, Debug or a header;
//! - a `Bearer` token.
//!
//! To read the values, the scan first finds the strings of the line, as a stack of open strings. A `"` after `r`
//! backslashes has the level `r.trailing_ones()`: `"` is 0, `\"` is 1, `\\"` is 0, `\\\"` is 2. It closes the open
//! strings above its level and the one at its level, or opens a string. A closing quote followed by a name's byte opens
//! a string inside instead, `"password = "pw""`: no format writes a word right after a closing quote. The escapes of
//! the level the scan is in are skipped, so `\npassword` is a name. The pairs are then read on those strings: a name by
//! its grammar, `ident ( .ident | ::ident | [ident] | [digits] | [] )*`, whose last part decides, and a value quoted
//! up to its own closing quote, or not quoted up to a byte that ends it or by the grammar of its name: RFC 9110's
//! credentials after `authorization`, RFC 6265's cookie-string after `cookie`.
//!
//! A mask covers one of these, and never an ANSI code:
//!
//! - a run with no byte of [`is_quoting`], a quote, a backtick, a backslash or a control byte;
//! - the content of one string, from after its opening quote to the backslashes of its closing one, its escapes and
//!   the strings inside it included: `"ab\"cd"` shows as `"REDACTED"`;
//! - the rest of an auth-param list that is not quoted, up to the end of the string it is in.
//!
//! The replacement holds no such byte. So the delimiters of the line are kept in order, but those inside a masked
//! string: a JSON line still parses, and an ANSI line keeps its codes. Each pass is linear in the line.

use std::borrow::Cow;

/// The names whose values are masked, compared in any case: the credentials an API takes in a URL, the signatures
/// OpenTelemetry's `url.full` masks, and the headers that hold a credential.
pub(crate) const SENSITIVE: &[&str] = &[
    "access_token",
    "api_key",
    "api-key",
    "apikey",
    "auth",
    "authorization",
    "awsaccesskeyid",
    "client_secret",
    "cookie",
    "id_token",
    "key",
    "passwd",
    "proxy-authorization",
    "password",
    "pwd",
    "refresh_token",
    "secret",
    "set-cookie",
    "sig",
    "signature",
    "token",
    "x-amz-credential",
    "x-amz-security-token",
    "x-amz-signature",
    "x-api-key",
    "x-goog-credential",
    "x-goog-signature",
];

/// The names of [`SENSITIVE`] that are also common words for a field that is not secret, `key=user:42` or
/// `auth=basic`. They are masked only in a query or a fragment, after `?`, `&`, `#` or `;`.
const QUERY_ONLY: &[&str] = &["auth", "key", "sig"];

/// The names whose value is RFC 9110's credentials: a known scheme stays, `Basic REDACTED`.
const AUTHORIZATION: &[&str] = &["authorization", "proxy-authorization"];

/// The schemes of IANA's HTTP Authentication Scheme Registry, compared in any case. Only these stay visible before a
/// credential, so that a word that is no scheme, `authorization: permission denied`, is masked with the credential.
const SCHEMES: &[&str] = &[
    "basic",
    "bearer",
    "concealed",
    "digest",
    "dpop",
    "gnap",
    "hoba",
    "mutual",
    "negotiate",
    "oauth",
    "privatetoken",
    "scram-sha-1",
    "scram-sha-256",
    "vapid",
];

/// What a secret shows as, as OpenTelemetry's `url.full` writes it.
const MASKED: &str = "REDACTED";

/// The bytes that make a line's format: a double quote, a backtick, a backslash, a space, and every control byte, ESC
/// and the line's end included. A mask covers one only inside a string it masks whole, as the module's docs say. A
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

/// The bytes of a part of a name.
fn is_name(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

/// The bytes of RFC 6750's `b64token`.
fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
}

/// Whether `byte` is a control byte, which ends every string of the line.
fn is_control(byte: u8) -> bool {
    byte < 0x20 || byte == 0x7f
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

/// The number of `byte` that begin `bytes`.
fn run_of(bytes: &[u8], byte: u8) -> usize {
    bytes.iter().take_while(|&&each| each == byte).count()
}

/// The level of a quote after `run` backslashes: 0 for a quote of the line, 1 for one escaped once (`\"`), 2 for one
/// escaped twice (`\\\"`). An even run escapes nothing: `\\"` is a backslash and a quote of the line.
fn level(run: usize) -> u32 {
    run.trailing_ones()
}

/// A range of a line to replace, and what replaces it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Mask {
    start: usize,
    end: usize,
    with: &'static str,
}

impl Mask {
    /// A range masked as `REDACTED`.
    fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            with: MASKED,
        }
    }
}

/// The masks of `line`, in order.
fn masks(line: &[u8], keys: &[&str]) -> Vec<Mask> {
    let mut masks = Vec::new();

    userinfo(line, &mut masks);
    values(line, keys, &mut masks);
    bearer(line, &mut masks);
    masks.sort_unstable();
    masks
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
    let masks = masks(line, keys);

    if masks.is_empty() {
        return Cow::Borrowed(line);
    }

    let mut out = Vec::with_capacity(line.len());
    let mut done = 0;

    for Mask { start, end, with } in masks {
        if end <= done {
            continue;
        }
        if start >= done {
            out.extend_from_slice(&line[done..start]);
            out.extend_from_slice(with.as_bytes());
        }
        // A mask that overlaps the one before only takes it further.
        done = end;
    }
    out.extend_from_slice(&line[done..]);

    Cow::Owned(out)
}

/// Whether `line` is a JSON object, as tracing's JSON formatter writes one per line: a member of it whose value is no
/// string, `"token":12345`, is kept.
fn is_json(line: &[u8]) -> bool {
    let line = line.trim_ascii();

    line.first() == Some(&b'{') && line.last() == Some(&b'}')
}

/// Each `name=value` or `name: value` whose name is sensitive. The strings of the line are read only when a separator
/// may follow a sensitive name, so that a line with none costs one look at each `=` and `:`.
fn values(line: &[u8], keys: &[&str], masks: &mut Vec<Mask>) {
    if may_hold_a_name(line, keys) {
        scan_values(line, keys, masks);
    }
}

/// Whether a separator of `line` may follow a sensitive name. It reads more names than [`scan_values`]: the word right
/// before each `=` or `:`, past blanks, ANSI codes, quotes and backslashes, the indices of an array and one `]`, read
/// also without the letter of an escape, `\npassword`, or of a `\u` escape, `Apassword`. Its test checks that
/// [`scan_values`] masks nothing where it finds none.
fn may_hold_a_name(bytes: &[u8], keys: &[&str]) -> bool {
    // The last part of each name, then a set of first letters and lengths that turns most words away at once.
    let listed: Vec<&str> = SENSITIVE
        .iter()
        .copied()
        .chain(keys.iter().map(|key| {
            // `filter[token]` ends in `token`, as the grammar reads it.
            let key = key.trim_end_matches(']');

            key.rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .map_or(key, |at| &key[at + 1..])
        }))
        .collect();
    let mut shapes = [0u64; 256];

    for name in &listed {
        if let Some(&byte) = name.as_bytes().first() {
            shapes[usize::from(byte.to_ascii_lowercase())] |= 1 << name.len().min(63);
        }
    }

    let matches = |word: &[u8]| {
        !word.is_empty()
            && shapes[usize::from(word[0].to_ascii_lowercase())] & 1 << word.len().min(63) != 0
            && listed
                .iter()
                .any(|name| name.as_bytes().eq_ignore_ascii_case(word))
    };

    for (separator, _) in bytes
        .iter()
        .enumerate()
        .filter(|(_, byte)| matches!(byte, b'=' | b':'))
    {
        let mut end = separator;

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

        // The indices of an array, `[0]` and `[]`, then one `]`.
        while end > 0 && bytes[end - 1] == b']' {
            let digits = bytes[..end - 1]
                .iter()
                .rev()
                .take_while(|byte| byte.is_ascii_digit())
                .count();

            if end >= digits + 2 && bytes[end - 2 - digits] == b'[' {
                end -= digits + 2;
            } else {
                end -= 1;
                break;
            }
        }

        let mut start = end;

        while start > 0 && is_name(bytes[start - 1]) && ansi_before(bytes, start) == 0 {
            start -= 1;
        }

        let word = &bytes[start..end];
        let escaped = start > 0 && bytes[start - 1] == b'\\';
        let unicode = escaped
            && word.len() > 5
            && word[0] == b'u'
            && word[1..5].iter().all(u8::is_ascii_hexdigit);

        if matches(word)
            || escaped && word.len() > 1 && matches(&word[1..])
            || unicode && matches(&word[5..])
        {
            return true;
        }
    }

    false
}

/// The value grammar of a sensitive name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grammar {
    /// Up to a byte of `ends_value`.
    Plain,
    /// RFC 9110's `credentials`: a scheme, blanks, then a token68 or auth-params.
    Credentials,
    /// RFC 6265's `cookie-string`: pairs joined by `; `.
    Cookies,
}

/// An open string of the line.
#[derive(Debug, Clone, Copy)]
struct Frame {
    /// The level of its quotes.
    level: u32,
    /// Where its content begins.
    content: usize,
    /// The grammar of the sensitive value it is, if it is one: its content is masked when it ends.
    value: Option<Grammar>,
}

/// A name just read, waiting for its separator.
#[derive(Debug, Clone, Copy)]
struct Name {
    start: usize,
    /// The end of the whole name, the indices of an array aside.
    whole: usize,
    /// Its last part, after `.`, `::` or in `[...]`.
    last: (usize, usize),
    /// The level of the `"` around it, for a key in quotes.
    quoted: Option<u32>,
    /// The end of what was read, the indices of an array included.
    end: usize,
}

/// The compound name that begins at `at`, by its grammar: `db.password`, `user[password][0]`,
/// `http::header::authorization`.
fn compound(bytes: &[u8], at: usize) -> Option<Name> {
    let ident = |from: usize| from + bytes[from..].iter().take_while(|&&b| is_name(b)).count();
    let mut end = ident(at);

    if end == at {
        return None;
    }

    let mut name = Name {
        start: at,
        whole: end,
        last: (at, end),
        quoted: None,
        end,
    };

    loop {
        let joiner = if bytes.get(end) == Some(&b'.') {
            1
        } else if bytes[end..].starts_with(b"::") {
            2
        } else {
            0
        };

        if joiner > 0 && bytes.get(end + joiner).copied().is_some_and(is_name) {
            let part = ident(end + joiner);

            name.last = (end + joiner, part);
            name.whole = part;
            end = part;
        } else if bytes.get(end) == Some(&b'[') {
            let part = ident(end + 1);

            if bytes.get(part) != Some(&b']') {
                break;
            }
            // `[0]` and `[]` index an array: no part of the name.
            if part > end + 1 && !bytes[end + 1..part].iter().all(u8::is_ascii_digit) {
                name.last = (end + 1, part);
                name.whole = part + 1;
            }
            end = part + 1;
        } else {
            break;
        }
    }
    name.end = end;

    Some(name)
}

/// The scan of a line's strings, and of the pairs on them.
struct Scan<'a> {
    bytes: &'a [u8],
    keys: &'a [&'a str],
    /// Whether the line is a JSON object.
    json: bool,
    /// The strings open at the scan's place, the innermost last.
    stack: Vec<Frame>,
    /// The frames that are values, by index: their masks end before an ANSI code.
    open_values: Vec<usize>,
    /// The rest of a field masked up to the end of the string it is in: where it begins, and the depth of the stack
    /// below which it ends.
    rest: Option<(usize, usize)>,
    masks: &'a mut Vec<Mask>,
}

impl Scan<'_> {
    /// The level of the content the scan is in: 0 at the top, 1 in a string of the line.
    fn content_level(&self) -> u32 {
        self.stack.last().map_or(0, |frame| frame.level + 1)
    }

    /// Ends `frame` at `close`, the first backslash of its closing quote: a value's content is masked.
    fn finish(&mut self, frame: Frame, close: usize) {
        let Some(grammar) = frame.value else { return };
        let mut start = frame.content;

        if grammar == Grammar::Credentials {
            start += known_scheme(&self.bytes[start..close]);
        }

        // No mask covers an ANSI code: the value ends before the first.
        let end = start
            + self.bytes[start..close]
                .iter()
                .take_while(|&&b| b != 0x1b)
                .count();

        if end > start {
            self.masks.push(Mask::new(start, end));
        }
    }

    /// Ends every string at `at`: a control byte, the line's end.
    fn finish_all(&mut self, at: usize) {
        self.finish_rest(at);
        while let Some(frame) = self.stack.pop() {
            self.finish(frame, at);
        }
        self.open_values.clear();
    }

    /// Ends the masks open at `at`, an ANSI code, which no mask covers.
    fn finish_values(&mut self, at: usize) {
        self.finish_rest(at);
        while let Some(index) = self.open_values.pop() {
            if let Some(&frame) = self.stack.get(index)
                && frame.value.is_some()
            {
                self.finish(frame, at);
                self.stack[index].value = None;
            }
        }
    }

    /// Ends the rest of a field at `at`.
    fn finish_rest(&mut self, at: usize) {
        if let Some((start, _)) = self.rest.take()
            && at > start
        {
            self.masks.push(Mask::new(start, at));
        }
    }

    /// A `"` of level `level` at `at`, after the backslashes from `run`. It closes the strings of a higher level, then
    /// the one of its own level unless a name's byte follows it, or opens a string. Returns whether it opened one, and
    /// the string it closed.
    fn quote(&mut self, run: usize, at: usize, level: u32) -> (bool, Option<Frame>) {
        while let Some(&frame) = self.stack.last()
            && frame.level > level
        {
            self.stack.pop();
            self.finish(frame, run);
        }

        let glued = self.bytes.get(at + 1).copied().is_some_and(is_name);
        let result = match self.stack.last() {
            Some(&frame) if frame.level == level && !glued => {
                self.stack.pop();
                self.finish(frame, run);
                (false, Some(frame))
            }
            _ => {
                self.stack.push(Frame {
                    level,
                    content: at + 1,
                    value: None,
                });
                (true, None)
            }
        };

        // The rest of a field ends with the string it is in.
        if self.rest.is_some_and(|(_, depth)| self.stack.len() < depth) {
            self.finish_rest(run);
        }
        result
    }

    /// Whether a `"` of level `level` at `at` closes the string the scan is in.
    fn closes(&self, level: u32, at: usize) -> bool {
        self.stack.last().is_some_and(|frame| {
            frame.level > level
                || frame.level == level && !self.bytes.get(at + 1).copied().is_some_and(is_name)
        })
    }

    /// The grammar of `name`'s value, before `separator`, when the name is sensitive.
    fn sensitive(&self, name: &Name, separator: u8) -> Option<Grammar> {
        let bytes = self.bytes;
        let whole = &bytes[name.start..name.whole];
        let last = &bytes[name.last.0..name.last.1];
        let listed = |list: &[&str]| {
            list.iter().any(|key| {
                key.as_bytes().eq_ignore_ascii_case(whole)
                    || key.as_bytes().eq_ignore_ascii_case(last)
            })
        };
        let before = name.start.checked_sub(1).map(|at| bytes[at]);
        let in_query = matches!(before, Some(b'?' | b'&' | b'#' | b';'));
        let quoted = matches!(before, Some(b'"' | b'\''));
        let anywhere = listed(SENSITIVE) && !listed(QUERY_ONLY) || listed(self.keys);

        // `key`, `auth` and `sig` are names in a query, or in quotes before an `=`.
        if !anywhere && !(listed(SENSITIVE) && (in_query || quoted && separator == b'=')) {
            return None;
        }

        Some(
            if AUTHORIZATION
                .iter()
                .any(|n| n.as_bytes().eq_ignore_ascii_case(last))
            {
                Grammar::Credentials
            } else if last.eq_ignore_ascii_case(b"cookie") {
                Grammar::Cookies
            } else {
                Grammar::Plain
            },
        )
    }

    /// The value of a sensitive `name` after its separator at `separator`: returns where the scan goes on.
    fn value(&mut self, separator: usize, name: Name, grammar: Grammar) -> usize {
        let bytes = self.bytes;
        let Some(at) = value_start(bytes, separator + 1) else {
            return separator + 1;
        };
        let run = run_of(&bytes[at..], b'\\');

        match bytes.get(at + run) {
            Some(b'"') => {
                let (opened, _) = self.quote(at, at + run, level(run));

                if opened {
                    self.stack
                        .last_mut()
                        .expect("a frame was just pushed")
                        .value = Some(grammar);
                    self.open_values.push(self.stack.len() - 1);
                }
                at + run + 1
            }
            Some(b'\'') => self.single(at + run + 1),
            // A JSON member's value that is no string, `"token":12345`, stays.
            _ if self.json && name.quoted == Some(0) => at,
            _ => {
                let end = match grammar {
                    Grammar::Plain => plain_end(bytes, at),
                    Grammar::Credentials => return self.credentials(at),
                    Grammar::Cookies => cookies_end(bytes, at),
                };

                if end > at {
                    self.masks.push(Mask::new(at, end));
                }
                end
            }
        }
    }

    /// A value in `'` whose content begins at `from`, masked: up to the next `'` not escaped at the scan's level, or
    /// the end of the string around it, a backtick or a control byte. Returns where the scan goes on.
    fn single(&mut self, from: usize) -> usize {
        let bytes = self.bytes;
        let escaped_at = self.content_level();
        let mut at = from;

        while at < bytes.len() {
            let run = run_of(&bytes[at..], b'\\');
            let (end, next) = match bytes.get(at + run) {
                Some(b'\'') if run.checked_shr(escaped_at).unwrap_or(0) & 1 == 0 => {
                    (at, at + run + 1)
                }
                Some(b'"') if self.closes(level(run), at + run) => (at, at),
                Some(&byte) if byte == b'`' || is_control(byte) => (at, at),
                Some(_) => {
                    at += run + 1;
                    continue;
                }
                None => break,
            };

            self.masks.push(Mask::new(from, end));
            return next;
        }
        self.masks.push(Mask::new(from, bytes.len()));
        bytes.len()
    }

    /// RFC 9110's `credentials` at `at`, not quoted: a known scheme stays, any other word is the credential's.
    /// Returns where the scan goes on.
    fn credentials(&mut self, at: usize) -> usize {
        let bytes = self.bytes;
        let scheme = at
            + bytes[at..]
                .iter()
                .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-')
                .count();
        let known = SCHEMES
            .iter()
            .any(|s| s.as_bytes().eq_ignore_ascii_case(&bytes[at..scheme]));
        let blanks = scheme
            + bytes[scheme..]
                .iter()
                .take_while(|&&b| matches!(b, b' ' | b'\t'))
                .count();
        let body = blanks
            + bytes[blanks..]
                .iter()
                .take_while(|&&b| is_token(b) && b != b'=')
                .count();
        let token68 = body + run_of(&bytes[body..], b'=');
        // `name=value` or `name="..."` after the scheme is an auth-param; `abc==` is a token68's padding.
        let param = token68 > body
            && bytes
                .get(token68)
                .copied()
                .is_some_and(|b| is_token(b) || b == b'"' || b == b'\\');

        if scheme == at {
            // No scheme: the plain reading.
            let end = plain_end(bytes, at);

            if end > at {
                self.masks.push(Mask::new(at, end));
            }
            return end;
        }
        if blanks == scheme || body == blanks {
            // A word alone: a credential unless it is a known scheme.
            if !known {
                self.masks.push(Mask::new(at, scheme));
            }
            return scheme;
        }
        if param {
            // Auth-params: the rest of the field, up to the end of the string it is in.
            if self.rest.is_none() {
                self.rest = Some((if known { blanks } else { at }, self.stack.len()));
            }
            return blanks;
        }

        // An unknown scheme is the credential's: one mask over it and its spaces, two around a tab, which no mask
        // covers.
        if known {
            self.masks.push(Mask::new(blanks, token68));
        } else if bytes[scheme..blanks].iter().all(|&b| b == b' ') {
            self.masks.push(Mask::new(at, token68));
        } else {
            self.masks.push(Mask::new(at, scheme));
            self.masks.push(Mask::new(blanks, token68));
        }
        token68
    }
}

/// The length of a known scheme and its blanks at the start of `content`, or 0.
fn known_scheme(content: &[u8]) -> usize {
    let scheme = content
        .iter()
        .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-')
        .count();
    let blanks = content[scheme..]
        .iter()
        .take_while(|&&b| matches!(b, b' ' | b'\t'))
        .count();

    if blanks > 0
        && SCHEMES
            .iter()
            .any(|s| s.as_bytes().eq_ignore_ascii_case(&content[..scheme]))
    {
        scheme + blanks
    } else {
        0
    }
}

/// `at` past the blanks, the ANSI sequences and Debug's `Some(` that begin there, at the value's first byte, its
/// quote's backslashes included; `None` for Debug's `None`, which is no value.
fn value_start(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let next = skip_ansi(bytes, at);
        let next = next
            + bytes[next..]
                .iter()
                .take_while(|&&b| matches!(b, b' ' | b'\t'))
                .count();

        if next == at {
            break;
        }
        at = next;
    }

    if bytes[at..].starts_with(b"Some(") {
        Some(at + 5)
    } else if bytes[at..].starts_with(b"None") && !bytes.get(at + 4).copied().is_some_and(is_name) {
        None
    } else {
        Some(at)
    }
}

/// The end of a value that is not quoted.
fn plain_end(bytes: &[u8], at: usize) -> usize {
    at + bytes[at..].iter().take_while(|&&b| !ends_value(b)).count()
}

/// The end of an RFC 6265 `cookie-string` at `at`, or of a plain value when it is none.
fn cookies_end(bytes: &[u8], at: usize) -> usize {
    let octet = |b: u8| !is_delimiter(b) && !matches!(b, b',' | b';');
    // The end of the last pair, and where the next one may begin.
    let mut end = at;
    let mut next = at;

    loop {
        let name = next + bytes[next..].iter().take_while(|&&b| is_name(b)).count();

        if name == next || bytes.get(name) != Some(&b'=') {
            break;
        }
        end = name + 1 + bytes[name + 1..].iter().take_while(|&&b| octet(b)).count();

        if !(bytes[end..].starts_with(b"; ") && bytes.get(end + 2).copied().is_some_and(is_name)) {
            break;
        }
        next = end + 2;
    }

    if end == at { plain_end(bytes, at) } else { end }
}

/// Each `name=value` or `name: value` whose name is sensitive, read on the strings of the line.
fn scan_values(bytes: &[u8], keys: &[&str], masks: &mut Vec<Mask>) {
    let mut scan = Scan {
        bytes,
        keys,
        json: is_json(bytes),
        stack: Vec::new(),
        open_values: Vec::new(),
        rest: None,
        masks,
    };
    let mut name: Option<Name> = None;
    let mut at = 0;

    while at < bytes.len() {
        let byte = bytes[at];
        let ansi = ansi_at(bytes, at);

        if ansi > 0 {
            // A mask covers no ANSI code: a value open here ends before it.
            scan.finish_values(at);
            at += ansi;
            continue;
        }

        match byte {
            b' ' | b'\t' => at += 1,
            _ if is_control(byte) => {
                scan.finish_all(at);
                name = None;
                at += 1;
            }
            b'\\' | b'"' => {
                let run = run_of(&bytes[at..], b'\\');

                if bytes.get(at + run) == Some(&b'"') {
                    let (_, closed) = scan.quote(at, at + run, level(run));

                    // A string that held a name alone is a quoted name: `"token":`.
                    name = closed
                        .filter(|frame| frame.value.is_none())
                        .and_then(|frame| {
                            compound(bytes, frame.content)
                                .filter(|found| found.end == at)
                                .map(|found| Name {
                                    quoted: Some(frame.level),
                                    ..found
                                })
                        });
                    at += run + 1;
                } else {
                    // An escape of the level the scan is in, `\n` in a JSON string: its letter is no name's.
                    let escaped_at = scan.content_level();
                    let escape = escaped_at > 0
                        && 1usize
                            .checked_shl(escaped_at)
                            .map_or(run, |modulo| run % modulo)
                            != 0;

                    name = None;
                    at += run;
                    if escape && bytes.get(at).is_some_and(u8::is_ascii_alphabetic) {
                        let letter = bytes[at];

                        at += 1;
                        if letter == b'u' {
                            at += bytes[at..]
                                .iter()
                                .take(4)
                                .take_while(|b| b.is_ascii_hexdigit())
                                .count();
                        }
                    }
                }
            }
            b'\'' => {
                // A name in single quotes: `'authorization':`.
                let found =
                    compound(bytes, at + 1).filter(|found| bytes.get(found.end) == Some(&b'\''));

                at = found.map_or(at + 1, |found| found.end + 1);
                name = found;
            }
            b':' if bytes[at..].starts_with(b"::") => {
                name = None;
                at += 2;
            }
            b'=' | b':' => {
                at = match name
                    .take()
                    .and_then(|found| Some((found, scan.sensitive(&found, byte)?)))
                {
                    Some((found, grammar)) => scan.value(at, found, grammar),
                    None => at + 1,
                };
            }
            _ if is_name(byte) => {
                let found = compound(bytes, at).expect("a name's byte begins a name");

                at = found.end;
                name = Some(found);
            }
            _ => {
                // The bytes that make nothing: no name, no quote, no separator, no blank and no control byte.
                name = None;
                at += 1 + bytes[at + 1..]
                    .iter()
                    .take_while(|&&b| {
                        !is_name(b)
                            && !is_control(b)
                            && !matches!(b, b'"' | b'\\' | b'\'' | b'=' | b':' | b' ')
                    })
                    .count();
            }
        }
    }
    scan.finish_all(bytes.len());
}

/// Each `Bearer` token: any after `Bearer` written so; after `bearer` written otherwise, one that holds a digit or a
/// mark of `b64token`, or 16 bytes or more. So `call failed: bearer authentication failed` stays. After an
/// `authorization` name, the token is the value of a sensitive name, which [`values`] masks.
fn bearer(bytes: &[u8], masks: &mut Vec<Mask>) {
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
        let tokenish = length >= 16
            || written
                .iter()
                .any(|&byte| byte.is_ascii_digit() || !byte.is_ascii_alphanumeric());

        if &bytes[start..start + WORD.len()] == b"Bearer" || tokenish {
            masks.push(Mask::new(token, token + length));
        }
        at = token + length;
    }
}

/// The userinfo of each URL, `scheme://userinfo@host`: masked as `REDACTED` or `REDACTED:REDACTED`, as
/// OpenTelemetry's `url.full` writes it, its `@` and the host kept.
///
/// The authority is read as WHATWG's parser and Go's `net/url` read it: it ends at the first `/`, `?` or `#`, and its
/// userinfo at its last `@`. A password with an unencoded `/`, `?` or `#` ends that authority early. That leaves a
/// port that is not digits, and then the userinfo goes up to the last `@` of the URL. Or it leaves a port, or a
/// userinfo, followed by an `@` before the query's first `=`, and then the userinfo goes up to that `@`. A URL ends at a byte of
/// [`is_delimiter`] or an angle bracket.
fn userinfo(bytes: &[u8], masks: &mut Vec<Mask>) {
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

            masks.push(Mask {
                start,
                end,
                with: mask,
            });
            at = end;
        }

        // Each authority holds no `://`, so the scans of the authorities do not overlap.
        at = at.max(authority_end.min(url_end).max(start));
    }
}

#[cfg(test)]
mod random;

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
        // A quote followed by the end of a value opens none: an empty value, or the end of the text the name is in.
        "detail=\"expected password: \" user=ana status=500",
        "detail=\"expected password: \" user=\"ana\" status=500",
        "Foo { detail: \"token=\", x: \"y\" }",
        "Foo { hint: \"password:\", user: \"ana\" }",
        "{\"fields\":{\"message\":\"password: \\\"\",\"next\":\"x\"}}",
        "token=\"\" status=500",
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
                "{\"password\":\"REDACTED\",\"n\":1} password='REDACTED' token=REDACTED,b",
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
            // A quoted value is masked whole, its escapes and its blanks with it.
            ("{\"password\":\"ab\\\"cd\"}", "{\"password\":\"REDACTED\"}"),
            ("{\"password\":\"a\\\\b\"}", "{\"password\":\"REDACTED\"}"),
            (
                "{\"message\":\"{\\\"password\\\":\\\"ab\\\\\\\"cd\\\"}\"}",
                "{\"message\":\"{\\\"password\\\":\\\"REDACTED\\\"}\"}",
            ),
            (
                "password: \"correct horse battery staple\"",
                "password: \"REDACTED\"",
            ),
            (
                "token=\"abc def\" status=500",
                "token=\"REDACTED\" status=500",
            ),
            (
                "Config { password: \"a b, c\", port: 1 }",
                "Config { password: \"REDACTED\", port: 1 }",
            ),
            (
                "Config { password: Some(\"a \\\"b\\\" c\"), port: 1 }",
                "Config { password: Some(\"REDACTED\"), port: 1 }",
            ),
            (
                "{\"message\":\"password='a b'\"}",
                "{\"message\":\"password='REDACTED'\"}",
            ),
            (
                "{\"fields\":{\"message\":\"password: \\\"abc\",\"next\":\"x\"}}",
                "{\"fields\":{\"message\":\"password: \\\"REDACTED\",\"next\":\"x\"}}",
            ),
            // The backslashes of the closing quote are the line's: the value is masked up to them.
            (
                "{\"password\":\"a\\\\\"}",
                "{\"password\":\"REDACTED\\\\\"}",
            ),
            // A quote that closes nothing masks up to the line's end.
            ("token=\"abc status=500", "token=\"REDACTED"),
            // Blanks before the separator, in prose too.
            ("token =abc", "token =REDACTED"),
            ("invalid token : expired", "invalid token : REDACTED"),
            (
                "password = 5 chars min, got 3",
                "password = REDACTED chars min, got 3",
            ),
            // A compound name, whose last part is listed.
            ("db.password=x status=1", "db.password=REDACTED status=1"),
            ("x.token: abc", "x.token: REDACTED"),
            (
                "GET /a?user[password]=hunter2&page=2",
                "GET /a?user[password]=REDACTED&page=2",
            ),
            (
                "GET /a?filter[key]=status&page=2",
                "GET /a?filter[key]=REDACTED&page=2",
            ),
            (
                "GET /a?sort.key=name&page=2",
                "GET /a?sort.key=REDACTED&page=2",
            ),
            // The headers that hold a credential. A known scheme stays visible, and any other word is the credential's.
            (
                "authorization: Basic dXNlcjpwYXNzd29yZA==",
                "authorization: Basic REDACTED",
            ),
            (
                "Proxy-Authorization: SCRAM-SHA-256 c2NyYW0=",
                "Proxy-Authorization: SCRAM-SHA-256 REDACTED",
            ),
            (
                "error: authorization: permission denied",
                "error: authorization: REDACTED",
            ),
            ("authorization: Custom abc", "authorization: REDACTED"),
            (
                concat!(
                    "{\"authorization\": \"Basic dXNlcjpwYXNzd29yZA==\", \"x-api-key\": \"abc123\", ",
                    "\"cookie\": \"a=1; session=xyz\", \"set-cookie\": \"sid=s3; Path=/; HttpOnly\"}",
                ),
                concat!(
                    "{\"authorization\": \"Basic REDACTED\", \"x-api-key\": \"REDACTED\", ",
                    "\"cookie\": \"REDACTED\", \"set-cookie\": \"REDACTED\"}",
                ),
            ),
            (
                "{\"authorization\": \"Digest username=\\\"ana\\\", response=\\\"6629fae4\\\"\"}",
                "{\"authorization\": \"Digest REDACTED\"}",
            ),
            ("x-api-key: abc123", "x-api-key: REDACTED"),
            (
                "set-cookie: sid=s3; Path=/; HttpOnly",
                "set-cookie: REDACTED; Path=/; HttpOnly",
            ),
            // A cookie not quoted is masked whole, and an auth-param list not quoted up to the end of its field.
            ("cookie: a=1; session=xyz", "cookie: REDACTED"),
            ("cookie: a=1; b", "cookie: REDACTED; b"),
            (
                "authorization: Digest username=\"ana\", realm=\"api\", response=\"6629fae49393a05397450978507c4ef1\"",
                "authorization: Digest REDACTED",
            ),
            // A quoted value that begins with a blank.
            ("password: \" hunter2\"", "password: \"REDACTED\""),
            // A tracing target whose last part is listed masks the first word of the message.
            (
                "axum_extra::extract::cookie: set cookie",
                "axum_extra::extract::cookie: REDACTED cookie",
            ),
            // A member's value that begins with a blank is a member's.
            ("{\"password\":\" hunter2\"}", "{\"password\":\"REDACTED\"}"),
            // Documented: an unquoted value ends at a byte of `ends_value`.
            ("password=ab,cd", "password=REDACTED,cd"),
            // A quoted name whose value is no string, outside a JSON member: a value.
            (
                "\"authorization\": bearer opaquetoken",
                "\"authorization\": bearer REDACTED",
            ),
            (
                "'authorization': bearer opaquetoken",
                "'authorization': bearer REDACTED",
            ),
            (
                "\"authorization\"=bearer opaquetoken",
                "\"authorization\"=bearer REDACTED",
            ),
            (
                "{\"message\":\"{\\\"authorization\\\": bearer opaquetoken}\"}",
                "{\"message\":\"{\\\"authorization\\\": bearer REDACTED}\"}",
            ),
            // Any run of blanks after a known scheme.
            (
                "authorization: bearer  token",
                "authorization: bearer  REDACTED",
            ),
            (
                "authorization: Basic\tabc",
                "authorization: Basic\tREDACTED",
            ),
            // A quoted value that begins with a byte that would end an unquoted one.
            ("password=\"#Secret1\"", "password=\"REDACTED\""),
            (
                "Config { password: \"#Secret1\" }",
                "Config { password: \"REDACTED\" }",
            ),
            // An escaped single quote is part of a single-quoted value, and so is a double quote of the string's level.
            ("password='ab\\'cd'", "password='REDACTED'"),
            (
                "{\"message\":\"password='a\\\"b' next\"}",
                "{\"message\":\"password='REDACTED' next\"}",
            ),
            // A value in quotes of the level of a string the name opened.
            (
                "url: \"password = \"pw\"\" status=500",
                "url: \"password = \"REDACTED\"\" status=500",
            ),
            // The indices of an array after a name.
            (
                "GET /a?user[password][0]=x&page=2",
                "GET /a?user[password][0]=REDACTED&page=2",
            ),
            (
                "GET /a?user[password][]=x&page=2",
                "GET /a?user[password][]=REDACTED&page=2",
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

    #[test]
    fn the_keys_an_app_adds_may_be_compound() {
        let keys = ["user.pin", "filter[token]"];

        assert_eq!(
            scrubbed("GET /a?user.pin=1234&filter[token]=abc&page=2", &keys),
            "GET /a?user.pin=REDACTED&filter[token]=REDACTED&page=2"
        );
        assert_eq!(
            scrubbed("pin=1234 user.pin=1234", &keys),
            "pin=1234 user.pin=REDACTED"
        );
        assert_eq!(
            scrubbed("GET /a?a[pin]=1234&page=2", &["a[pin]"]),
            "GET /a?a[pin]=REDACTED&page=2"
        );
    }

    /// The findings of the reviews of #162, all rounds, and the costs of the scan, each with the line the decided
    /// rules ask for.
    const FINDINGS: &[(&str, &str, &str)] = &[
        (
            "r3-1 unknown scheme",
            "authorization: Token 9944b0",
            "authorization: REDACTED",
        ),
        (
            "r3-1 github scheme",
            "authorization: token ghp_16C7e42F292c6912E7710c838347Ae178B4a",
            "authorization: REDACTED",
        ),
        (
            "r3-1 JSON unknown",
            "{\"authorization\":\"Token 9944b0\"}",
            "{\"authorization\":\"REDACTED\"}",
        ),
        (
            "r3-1 prose",
            "error: authorization: permission denied",
            "error: authorization: REDACTED",
        ),
        (
            "r3-1 custom",
            "authorization: Custom abc",
            "authorization: REDACTED",
        ),
        (
            "r3-2 Debug field",
            "Foo { message: \"expected token: \", code: 401 }",
            "Foo { message: \"expected token: \", code: 401 }",
        ),
        (
            "r3-2 Debug fields",
            "Foo { hint: \"bad password:\", user: \"ana\" }",
            "Foo { hint: \"bad password:\", user: \"ana\" }",
        ),
        (
            "r3-2 Debug in fmt",
            "WARN app: refused err=Foo { message: \"expected token: \", code: 401 } status=500",
            "WARN app: refused err=Foo { message: \"expected token: \", code: 401 } status=500",
        ),
        (
            "r3-3 nested JSON L2",
            "{\"message\":\"{\\\"body\\\":\\\"{\\\\\\\"password\\\\\\\":\\\\\\\"a, b\\\\\\\",\\\\\\\"n\\\\\\\":1}\\\"}\"}",
            "{\"message\":\"{\\\"body\\\":\\\"{\\\\\\\"password\\\\\\\":\\\\\\\"REDACTED\\\\\\\",\\\\\\\"n\\\\\\\":1}\\\"}\"}",
        ),
        (
            "r3-3 unquoted name L2",
            "{\"message\":\"{\\\"body\\\":\\\"password: \\\\\\\"a, b\\\\\\\", n: 1\\\"}\"}",
            "{\"message\":\"{\\\"body\\\":\\\"password: \\\\\\\"REDACTED\\\\\\\", n: 1\\\"}\"}",
        ),
        (
            "r3-3 unquoted name L1",
            "{\"message\":\"password: \\\"a, b\\\", n: 1\"}",
            "{\"message\":\"password: \\\"REDACTED\\\", n: 1\"}",
        ),
        (
            "r3-4 path name",
            "http::header::authorization: bearer opaquetoken",
            "http::header::authorization: bearer REDACTED",
        ),
        (
            "r3-4 target (cost)",
            "INFO axum_extra::extract::cookie: set cookie",
            "INFO axum_extra::extract::cookie: REDACTED cookie",
        ),
        (
            "r3-5 INI section",
            "[db]password=abc",
            "[db]password=REDACTED",
        ),
        (
            "r3-5 INI spaced",
            "[db] password = abc",
            "[db] password = REDACTED",
        ),
        (
            "r2 bearer after quoted name",
            "\"authorization\": bearer opaquetoken",
            "\"authorization\": bearer REDACTED",
        ),
        (
            "r2 blanks after scheme",
            "authorization: bearer  token",
            "authorization: bearer  REDACTED",
        ),
        (
            "r2 tab after scheme",
            "authorization: Basic\tabc",
            "authorization: Basic\tREDACTED",
        ),
        (
            "r2 #Secret1",
            "password=\"#Secret1\"",
            "password=\"REDACTED\"",
        ),
        (
            "r2 single escapes",
            "password='ab\\'cd'",
            "password='REDACTED'",
        ),
        (
            "r2 index suffix",
            "GET /a?user[password][0]=x&page=2",
            "GET /a?user[password][0]=REDACTED&page=2",
        ),
        (
            "r2 empty index",
            "GET /a?user[password][]=x&page=2",
            "GET /a?user[password][]=REDACTED&page=2",
        ),
        (
            "doc: blank first",
            "password: \" hunter2\"",
            "password: \"REDACTED\"",
        ),
        (
            "doc: cookie unquoted",
            "cookie: a=1; session=xyz",
            "cookie: REDACTED",
        ),
        (
            "doc: Digest unquoted",
            "authorization: Digest username=\"ana\", response=\"6629fae4\"",
            "authorization: Digest REDACTED",
        ),
        (
            "escape before name",
            "{\"message\":\"line one\\npassword=hunter2\"}",
            "{\"message\":\"line one\\npassword=REDACTED\"}",
        ),
        (
            "unicode escape",
            "{\"message\":\"x\\u0020token=abc\"}",
            "{\"message\":\"x\\u0020token=REDACTED\"}",
        ),
        (
            "pretty Debug in JSON",
            "{\"message\":\"Config {\\n    password: \\\"a b\\\",\\n    port: 1,\\n}\"}",
            "{\"message\":\"Config {\\n    password: \\\"REDACTED\\\",\\n    port: 1,\\n}\"}",
        ),
        (
            "fmt quoted field",
            "WARN app: refused header=\"Authorization: Bearer tok-b3arer\" status=500",
            "WARN app: refused header=\"Authorization: Bearer REDACTED\" status=500",
        ),
        (
            "naive quotes",
            "call failed url: \"password = \"pw-t1\"\" status=500",
            "call failed url: \"password = \"REDACTED\"\" status=500",
        ),
        (
            "prose quote",
            "he said \"hi\"there password=x status=1",
            "he said \"hi\"there password=REDACTED status=1",
        ),
        (
            "multi-line pretty",
            "  password: \"a\n  status: 500",
            "  password: \"REDACTED\n  status: 500",
        ),
        // What reading the strings costs, by construction: the fail-closed masks, and what stays.
        (
            "cost: a stray quote, then a blank, leaks",
            "detail=say \"hi token=\" a b\" status=1",
            "detail=say \"hi token=\" a b\" status=1",
        ),
        (
            "cost: an apostrophe opens a value",
            "password: 'til tomorrow, status=500",
            "password: 'REDACTED",
        ),
        (
            "cost: a tracing target is a name",
            "INFO oauth2::token: refreshed the token",
            "INFO oauth2::token: REDACTED the token",
        ),
        (
            "cost: a quoted word is a name",
            "call failed: expected \"token\": got nothing",
            "call failed: expected \"token\": REDACTED nothing",
        ),
        (
            "cost: a JSON number is kept",
            "{\"token\":12345,\"pin\":\"1\"}",
            "{\"token\":12345,\"pin\":\"1\"}",
        ),
        (
            "cost: an auth-param list masks the rest of its field",
            "authorization: Digest username=\"ana\", response=\"x\" status=500",
            "authorization: Digest REDACTED",
        ),
    ];

    #[test]
    fn each_finding_of_the_reviews_is_read_on_the_strings_of_the_line() {
        for (label, text, expected) in FINDINGS {
            assert_eq!(scan(text), *expected, "{label}: {text:?}");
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
            "token=\"a".repeat(mebibyte / 8),
            "token='a\\".repeat(mebibyte / 9),
            format!("{}=", "a.[".repeat(mebibyte / 3)),
            "a.b[c] = ".repeat(mebibyte / 9),
            format!("{{\"token\":\"{}", "\\\\\"".repeat(mebibyte / 5)),
            "authorization: Basic ".repeat(mebibyte / 21),
            // Aimed at the stack of strings: glued quotes nest, levels climb, ANSI codes and rests repeat.
            "\"a".repeat(mebibyte / 2),
            "\"a\u{1b}[0m".repeat(mebibyte / 6),
            "password=\"a\u{1b}[0m".repeat(mebibyte / 14),
            (0..18)
                .map(|k| "\\".repeat((1 << k) - 1) + "\"x")
                .collect::<String>()
                .repeat(mebibyte / 600_000 + 1),
            "authorization: Digest a=b \u{1b}[0m".repeat(mebibyte / 30),
            "password='\"".repeat(mebibyte / 11),
            "\"token\":".repeat(mebibyte / 8),
            "\"tokentoken\" ".repeat(mebibyte / 13),
            "a::b::".repeat(mebibyte / 6),
            "cookie: a=1; ".repeat(mebibyte / 13),
            "\\n".repeat(mebibyte / 2),
            format!("{{\"m\":\"{}", "\\u0041".repeat(mebibyte / 6)),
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
