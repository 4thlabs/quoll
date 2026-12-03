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
//! a string inside instead, as naive quoting writes one, `url: "{"token":"x"}"`, but a value's own closes it,
//! `"pw"x`. The escapes of the level the scan is in are skipped, so `\npassword` is a name.
//!
//! The pairs are then read on those strings. A name is read by its grammar,
//! `ident ( .ident | ::ident | [ident] | [digits] | [] )*`, and its last part decides. A quote right after a sensitive
//! name's separator, or after a letter, `b"pw"`, a raw string's `r#`, `r#"pw"#`, or a `&` there, is read by a bounded
//! rule: it opens the value when no string of its level is open, when the byte after it cannot follow a closing quote,
//! `"!Secret1"`, or when the next quote of its level is followed by a byte that can. Else it closes the string the
//! name is in, `Foo { hint: "bad password:", user: "ana" }`, and in a JSON line a quote of level 0 always does. Then:
//!
//! A value is read in runs, and each run the same way, whatever the name's grammar:
//!
//! - a quoted run is masked up to its own closing quote, and a run in `'` or a backtick up to its closing quote, the
//!   end of the string around it or a control byte; one value is open at a time, and a string inside it is masked
//!   with it;
//! - a run that opens a container, `[`, `{`, `(`, `<`, `Some(` or `Secret {`, is masked whole, up to the bracket
//!   that closes its first. Only brackets of its first's kind count, and none in its strings, in `"`, `'` or a
//!   backtick. No pair is read in it, and one that never closes is masked up to the end of the string it is in;
//! - any other run is plain: it goes up to a byte that ends it, past the ANSI codes in it, and is masked around them.
//!
//! The grammar of the name only says where its runs begin and how far its mask goes. The plain grammar is one run.
//! RFC 9110's credentials, after `authorization`, are a scheme, which stays when it is known, then a run, or
//! auth-params masked to the end of their field. RFC 6265's cookie-string, after `cookie` and `set-cookie`, is masked
//! whole, its plain runs joined on `;` and blanks; a `"`, or a pair's value in `'` or a backtick, masks the rest of its
//! field. Inside a value already masked, only the first run of a value is read, for the strings it opens.
//!
//! A mask covers one of these, and never an ANSI code, at which it ends and goes on after it:
//!
//! - a run with no byte of [`is_quoting`], a quote, a backtick, a backslash or a control byte;
//! - the content of one string, from after its opening quote to the backslashes of its closing one, its escapes and
//!   the strings inside it included: `"ab\"cd"` shows as `"REDACTED"`;
//! - a container, up to its balanced close;
//! - the rest of a field that is not quoted, an auth-param list or a cookie with a quote, or a container that never
//!   closes, up to the end of the string it is in.
//!
//! The replacement holds no such byte, but for a container that is a member of a JSON line, which shows as the string
//! `"REDACTED"`. So the delimiters of the line are kept in order, but those inside a value masked whole: a JSON line
//! still parses, and an ANSI line keeps its codes. Each pass is linear in the line.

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
    // The last part of each name, then a set of first letters and lengths that turns most words away at once. A key
    // is read as bytes, so that no cut falls inside a character of its own: `pässword` ends in `ssword`.
    let listed: Vec<&[u8]> = SENSITIVE
        .iter()
        .map(|name| name.as_bytes())
        .chain(keys.iter().map(|key| {
            // `filter[token]` ends in `token`, `ids[]` in `ids`, as the grammar reads it.
            let mut key = without_indices(key.as_bytes());

            while let Some(inner) = key.strip_suffix(b"]") {
                key = inner;
            }
            key.iter()
                .rposition(|&b| !is_name(b))
                .map_or(key, |at| &key[at + 1..])
        }))
        .collect();
    let mut shapes = [0u64; 256];

    for name in &listed {
        if let Some(&byte) = name.first() {
            shapes[usize::from(byte.to_ascii_lowercase())] |= 1 << name.len().min(63);
        }
    }

    let matches = |word: &[u8]| {
        !word.is_empty()
            && shapes[usize::from(word[0].to_ascii_lowercase())] & 1 << word.len().min(63) != 0
            && listed.iter().any(|name| name.eq_ignore_ascii_case(word))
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

/// `key` without the indices of an array at its end, `ids[]` and `tokens[0]`, as the grammar reads a name. A key is
/// read as bytes: it may hold any character.
fn without_indices(mut key: &[u8]) -> &[u8] {
    while let Some(inner) = key.strip_suffix(b"]") {
        match inner.iter().rposition(|&b| b == b'[') {
            Some(open) if inner[open + 1..].iter().all(u8::is_ascii_digit) => key = &inner[..open],
            _ => break,
        }
    }
    key
}

/// The value grammar of a sensitive name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Grammar {
    /// Up to a byte of `ends_value`.
    Plain,
    /// RFC 9110's `credentials`: a scheme, blanks, then a token68 or auth-params.
    Credentials,
    /// RFC 6265's `cookie-string`: pairs joined by `;`.
    Cookies,
}

/// An open string of the line.
#[derive(Debug, Clone, Copy)]
struct Frame {
    /// The level of its quotes.
    level: u32,
    /// Where its content, or the part of it still to mask, begins.
    content: usize,
    /// Whether it is a sensitive value, whose content is masked when it ends.
    value: bool,
}

/// A value masked whole, up to the end of the string it is in: the rest of a field, or a container, which ends first
/// at its balanced close.
#[derive(Debug, Clone, Copy)]
struct Rest {
    /// Where its part still to mask begins.
    start: usize,
    /// The depth of the stack it is at: it ends with the string it is in, below.
    depth: usize,
    /// For a container: its opening and closing brackets, and how many of them are open.
    brackets: Option<(u8, u8, usize)>,
    /// What it shows as.
    with: &'static str,
}

impl Rest {
    /// The rest of a field from `start`, at the depth `depth`.
    fn field(start: usize, depth: usize) -> Self {
        Self {
            start,
            depth,
            brackets: None,
            with: MASKED,
        }
    }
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

/// Whether the bytes at `at` may follow a closing quote of level `own`: a blank, a separator of a format, the end of a
/// string around it, a control byte or the line's end. A word or a sign may not: `"pw"`, `"!Secret1"` open.
fn follows_a_close(bytes: &[u8], at: usize, own: u32) -> bool {
    let run = run_of(&bytes[at..], b'\\');

    match bytes.get(at + run) {
        None => true,
        Some(b'"') => level(run) < own,
        Some(_) if run > 0 => true,
        Some(&byte) => {
            is_control(byte)
                || matches!(
                    byte,
                    b' ' | b'\t'
                        | b','
                        | b';'
                        | b':'
                        | b')'
                        | b']'
                        | b'}'
                        | b'>'
                        | b'&'
                        | b'|'
                        | b'='
                        | b'.'
                        | b'!'
                        | b'?'
                )
        }
    }
}

/// Whether a container begins at `at`: a bracket, `[`, `{`, `(` or `<`, or a Debug wrapper, a type's name and its
/// bracket, `Some(` or `Secret {`. Returns where its content begins, and its brackets.
fn container(bytes: &[u8], at: usize) -> Option<(usize, u8, u8)> {
    let closing = |open: u8| match open {
        b'[' => b']',
        b'{' => b'}',
        b'(' => b')',
        _ => b'>',
    };

    if let Some(&open @ (b'[' | b'{' | b'(' | b'<')) = bytes.get(at) {
        return Some((at + 1, open, closing(open)));
    }
    if !bytes.get(at).is_some_and(u8::is_ascii_uppercase) {
        return None;
    }

    let name = at
        + bytes[at..]
            .iter()
            .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_')
            .count();

    if bytes.get(name) == Some(&b'(') {
        Some((name + 1, b'(', b')'))
    } else if bytes[name..].starts_with(b" {") {
        Some((name + 2, b'{', b'}'))
    } else {
        None
    }
}

/// The length of a prefix glued to a quote at `at`: a letter, `b"pw"`, or a raw string's `r` and its `#`, `r#"pw"#`.
/// 0 when there is none.
fn prefix(bytes: &[u8], at: usize) -> usize {
    if !bytes.get(at).is_some_and(u8::is_ascii_alphabetic) {
        return 0;
    }

    let hashes = if bytes[at] == b'r' {
        run_of(&bytes[at + 1..], b'#')
    } else {
        0
    };
    let quote = at + 1 + hashes;

    if bytes.get(quote + run_of(&bytes[quote..], b'\\')) == Some(&b'"') {
        1 + hashes
    } else {
        0
    }
}

/// The scan of a line's strings, and of the pairs on them.
struct Scan<'a> {
    bytes: &'a [u8],
    keys: &'a [&'a str],
    /// Whether the line is a JSON object: its quotes of level 0 are the format's own.
    json: bool,
    /// The strings open at the scan's place, the innermost last.
    stack: Vec<Frame>,
    /// The index of the string open as a value. One at a time: a value inside it is masked with it.
    open_value: Option<usize>,
    /// The value masked whole that the scan is in: the rest of a field, a container.
    rest: Option<Rest>,
    masks: &'a mut Vec<Mask>,
}

impl Scan<'_> {
    /// The level of the content the scan is in: 0 at the top, 1 in a string of the line.
    fn content_level(&self) -> u32 {
        self.stack.last().map_or(0, |frame| frame.level + 1)
    }

    /// Whether a value is being masked: a string, the rest of a field, a container.
    fn masking(&self) -> bool {
        self.open_value.is_some() || self.rest.is_some()
    }

    /// Whether the scan is in a container, outside the strings in it: where its brackets count.
    fn in_container(&self) -> bool {
        self.rest
            .is_some_and(|rest| rest.brackets.is_some() && rest.depth == self.stack.len())
    }

    /// Masks `start..end`, when it holds a byte.
    fn mask(&mut self, start: usize, end: usize) {
        if end > start {
            self.masks.push(Mask::new(start, end));
        }
    }

    /// Ends `frame` at `close`, the first backslash of its closing quote: a value's content is masked.
    fn finish(&mut self, frame: Frame, close: usize) {
        if frame.value {
            self.open_value = None;
            self.mask(frame.content, close);
        }
    }

    /// Ends every string at `at`: a control byte, the line's end.
    fn finish_all(&mut self, at: usize) {
        self.finish_rest(at);
        while let Some(frame) = self.stack.pop() {
            self.finish(frame, at);
        }
    }

    /// An ANSI code from `at` to `end`: the masks open go on past it, which no mask covers.
    fn split(&mut self, at: usize, end: usize) {
        if let Some(index) = self.open_value {
            let start = self.stack[index].content;

            self.mask(start, at);
            self.stack[index].content = end;
        }
        if let Some(rest) = self.rest.as_mut() {
            let start = rest.start;

            rest.start = end;
            if at > start {
                self.masks.push(Mask {
                    start,
                    end: at,
                    with: rest.with,
                });
            }
        }
    }

    /// Ends the value masked whole at `at`.
    fn finish_rest(&mut self, at: usize) {
        if let Some(Rest { start, with, .. }) = self.rest.take()
            && at > start
        {
            self.masks.push(Mask {
                start,
                end: at,
                with,
            });
        }
    }

    /// Ends the strings above `level` at `close`, the first backslash of a quote.
    fn close_above(&mut self, level: u32, close: usize) {
        while let Some(&frame) = self.stack.last()
            && frame.level > level
        {
            self.stack.pop();
            self.finish(frame, close);
        }
    }

    /// Opens a string of level `level` whose content begins at `content`: a value when `value` says so. Inside a value
    /// masked, it is masked with that value.
    fn open(&mut self, level: u32, content: usize, value: bool) {
        let value = value && !self.masking();

        self.stack.push(Frame {
            level,
            content,
            value,
        });
        if value {
            self.open_value = Some(self.stack.len() - 1);
        }
    }

    /// A `"` of level `level` at `at`, after the backslashes from `run`: it closes the strings above its level and the
    /// one of its level, or opens a string. Returns the string it closed.
    fn quote(&mut self, run: usize, at: usize, level: u32) -> Option<Frame> {
        self.close_above(level, run);

        // No format writes a word right after a closing quote: such a quote opens a string inside, as naive quoting
        // writes one, `url: "{"token":"x"}"`. A value's own closing quote closes it, `"pw"x`.
        let glued = self.bytes.get(at + 1).copied().is_some_and(is_name);
        let closed = match self.stack.last() {
            Some(&frame) if frame.level == level && (!glued || frame.value) => {
                self.stack.pop();
                self.finish(frame, run);
                Some(frame)
            }
            _ => {
                self.open(level, at + 1, false);
                None
            }
        };

        // A value masked whole ends with the string it is in.
        if self.rest.is_some_and(|rest| self.stack.len() < rest.depth) {
            self.finish_rest(run);
        }
        closed
    }

    /// Whether a `"` of level `own` at `at`, right after a sensitive name's separator, opens the value. It does when
    /// the role of the quote is a fact: no string of its level is open, or it is a quote of a JSON line's own. Else it
    /// may close the string the name is in, `Foo { hint: "bad password:", user: "ana" }`, or open the value after an
    /// odd quote, `he said "hi password="!Secret1" ok`: it opens when the byte after it cannot follow a closing quote,
    /// or when the next quote of its level or lower, which would close the value, is followed by one that can.
    fn opens_value(&self, at: usize, own: u32) -> bool {
        let bytes = self.bytes;

        // The string the quote meets once it has closed those above its level.
        match self.stack.iter().rev().find(|frame| frame.level <= own) {
            None => return true,
            Some(frame) if frame.level < own => return true,
            // A quote of level 0 in a JSON line is the format's own: it closes the string.
            Some(_) if self.json && own == 0 => return false,
            Some(_) => {}
        }

        if !follows_a_close(bytes, at + 1, own) {
            return true;
        }

        let mut next = at + 1;

        while next < bytes.len() {
            let ansi = ansi_at(bytes, next);

            if ansi > 0 {
                next += ansi;
                continue;
            }

            let run = run_of(&bytes[next..], b'\\');

            match bytes.get(next + run) {
                // The value's closer is a quote of its own level; a lower one closes the string around it.
                Some(b'"') if level(run) <= own => {
                    return level(run) == own && follows_a_close(bytes, next + run + 1, own);
                }
                Some(&byte) if is_control(byte) => return false,
                Some(_) => next += run + 1,
                None => return false,
            }
        }
        false
    }

    /// The grammar of `name`'s value, before `separator`, when the name is sensitive. A key of the app also matches a
    /// name that ends with it after a `.`, a `::` or a `[`: `user.pin` matches `a.user.pin`.
    fn sensitive(&self, name: &Name, separator: u8) -> Option<Grammar> {
        let bytes = self.bytes;
        let whole = &bytes[name.start..name.whole];
        let last = &bytes[name.last.0..name.last.1];
        let matches =
            |key: &[u8]| key.eq_ignore_ascii_case(whole) || key.eq_ignore_ascii_case(last);
        let ends_with = |key: &[u8]| {
            whole.len() > key.len()
                && whole[whole.len() - key.len()..].eq_ignore_ascii_case(key)
                && matches!(whole[whole.len() - key.len() - 1], b'.' | b':' | b'[')
        };
        let listed = |list: &[&str]| list.iter().any(|key| matches(key.as_bytes()));
        let before = name.start.checked_sub(1).map(|at| bytes[at]);
        let in_query = matches!(before, Some(b'?' | b'&' | b'#' | b';'));
        let quoted = matches!(before, Some(b'"' | b'\''));
        let anywhere = listed(SENSITIVE) && !listed(QUERY_ONLY)
            || self.keys.iter().any(|key| {
                let key = without_indices(key.as_bytes());

                matches(key) || ends_with(key)
            });

        if !anywhere && !(listed(SENSITIVE) && (in_query || quoted && separator == b'=')) {
            return None;
        }

        Some(
            if AUTHORIZATION
                .iter()
                .any(|n| n.as_bytes().eq_ignore_ascii_case(last))
            {
                Grammar::Credentials
            } else if last.eq_ignore_ascii_case(b"cookie")
                || last.eq_ignore_ascii_case(b"set-cookie")
            {
                Grammar::Cookies
            } else {
                Grammar::Plain
            },
        )
    }

    /// `at` past the blanks, the ANSI codes and a reference's `&` that begin there; `None` for Debug's `None`, which is
    /// no value.
    fn value_start(&mut self, mut at: usize) -> Option<usize> {
        let bytes = self.bytes;

        loop {
            let ansi = ansi_at(bytes, at);

            if ansi > 0 {
                self.split(at, at + ansi);
                at += ansi;
            } else if matches!(bytes.get(at), Some(b' ' | b'\t'))
                || bytes.get(at) == Some(&b'&')
                    && matches!(
                        bytes.get(at + 1),
                        Some(b'"' | b'\\' | b'\'' | b'`' | b'[' | b'{' | b'(' | b'<')
                    )
            {
                at += 1;
            } else {
                break;
            }
        }

        (!(bytes[at..].starts_with(b"None") && !bytes.get(at + 4).copied().is_some_and(is_name)))
            .then_some(at)
    }

    /// The value of a sensitive `name` after its separator at `separator`: returns where the scan goes on. Its grammar
    /// says where its runs begin and how far its mask goes; [`Scan::run`] reads each run, the same for every grammar.
    fn value(&mut self, separator: usize, name: Name, grammar: Grammar) -> usize {
        let Some(at) = self.value_start(separator + 1) else {
            return separator + 1;
        };
        // A member of a JSON line: its value that is no string, `"token":12345`, stays, and a container shows as a
        // string, so that the line still parses.
        let literals = self.json && name.quoted == Some(0);

        // Inside a value masked whole, which masks this one: its first run opens its strings, and the scan reads on.
        if self.masking() {
            return match self.run(at, grammar, literals) {
                Run::Plain(_) => at,
                Run::Read(next) => next,
            };
        }

        match grammar {
            Grammar::Plain => self.one_run(at, grammar, literals),
            Grammar::Credentials => self.credentials(at, literals),
            Grammar::Cookies => self.cookies(at, literals),
        }
    }

    /// One run of a value at `at`, read the same way for every grammar: a container, masked whole; a quoted string,
    /// opened as the value; a value in `'` or a backtick, masked; else plain bytes, up to a byte of `ends_value` past
    /// the ANSI codes in them, whose end is returned for the grammar to mask, and to take further.
    fn run(&mut self, at: usize, grammar: Grammar, literals: bool) -> Run {
        let bytes = self.bytes;

        if let Some((inside, open, close)) = container(bytes, at) {
            if self.masking() {
                return Run::Read(at);
            }
            self.rest = Some(Rest {
                start: at,
                depth: self.stack.len(),
                brackets: Some((open, close, 1)),
                with: if literals { "\"REDACTED\"" } else { MASKED },
            });
            return Run::Read(inside);
        }

        let opening = at + prefix(bytes, at);
        let backslashes = run_of(&bytes[opening..], b'\\');
        let quote = opening + backslashes;

        match bytes.get(quote) {
            Some(b'"') if self.opens_value(quote, level(backslashes)) => {
                let level = level(backslashes);

                // The quotes and backslashes before it close the strings above its level.
                self.close_above(level, opening);
                let content = quote + 1;
                let content = content
                    + if grammar == Grammar::Credentials {
                        known_scheme(&bytes[content..])
                    } else {
                        0
                    };

                self.open(level, content, true);
                Run::Read(quote + 1)
            }
            Some(&mark @ (b'\'' | b'`')) => Run::Read(self.atom(quote + 1, mark)),
            // A JSON member's value that is no string, `"token":12345`, stays.
            _ if literals => Run::Read(at),
            // Plain bytes, and a letter before a quote that opens no value with them, `"token=a"`. A quote that
            // closes the string the name is in is an empty run: no value, the scan reads it.
            _ => Run::Plain(plain_end(bytes, at)),
        }
    }

    /// A value that is one run at `at`, masked: returns where the scan goes on.
    fn one_run(&mut self, at: usize, grammar: Grammar, literals: bool) -> usize {
        match self.run(at, grammar, literals) {
            Run::Plain(end) => {
                self.cover(at, end);
                end
            }
            Run::Read(next) => next,
        }
    }

    /// Masks `start..end`, a value's bytes outside its strings, around the ANSI codes and tabs in it, which no mask
    /// covers. Nothing inside a value masked whole, which covers them.
    fn cover(&mut self, mut start: usize, end: usize) {
        if self.masking() {
            return;
        }

        let mut at = start;

        while at < end {
            let ansi = ansi_at(self.bytes, at);

            if ansi > 0 || self.bytes[at] == b'\t' {
                self.mask(start, at);
                at += ansi.max(1);
                start = at;
            } else {
                at += 1;
            }
        }
        self.mask(start, end);
    }

    /// A value in `'` or a backtick whose content begins at `from`, masked: up to the next one, a `'` not escaped at
    /// the scan's level, or the end of the string around it, a control byte or the line's end; around its ANSI codes.
    fn atom(&mut self, mut from: usize, quote: u8) -> usize {
        let bytes = self.bytes;
        let escaped_at = self.content_level();
        let top = self.stack.last().map(|frame| frame.level);
        let mut at = from;

        while at < bytes.len() {
            let ansi = ansi_at(bytes, at);

            if ansi > 0 {
                self.mask(from, at);
                self.split(at, at + ansi);
                at += ansi;
                from = at;
                continue;
            }

            let run = run_of(&bytes[at..], b'\\');

            match bytes.get(at + run) {
                Some(&b)
                    if b == quote
                        && (quote == b'`' || run.checked_shr(escaped_at).unwrap_or(0) & 1 == 0) =>
                {
                    self.mask(from, at);
                    return at + run + 1;
                }
                Some(b'"')
                    if top.is_some_and(|top| {
                        level(run) < top
                            || level(run) == top
                                && !bytes.get(at + run + 1).copied().is_some_and(is_name)
                    }) =>
                {
                    break;
                }
                Some(&b) if is_control(b) => break,
                Some(b'`') => break,
                Some(_) => at += run + 1,
                None => {
                    at += run;
                    break;
                }
            }
        }
        self.mask(from, at);
        at
    }

    /// RFC 9110's `credentials` at `at`: a scheme, blanks, then a token68 or auth-params. The credential after the
    /// scheme is a run; a known scheme stays, an unknown one is masked with it; auth-params are masked to the end of
    /// the field. A value with no scheme, a JWT or `Bearer%20secret`, is one run.
    fn credentials(&mut self, at: usize, literals: bool) -> usize {
        let bytes = self.bytes;
        let word = at
            + bytes[at..]
                .iter()
                .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'-')
                .count();
        let next = gap(bytes, word);

        if word == at || next == word {
            return self.one_run(at, Grammar::Credentials, literals);
        }

        let known = SCHEMES
            .iter()
            .any(|s| s.as_bytes().eq_ignore_ascii_case(&bytes[at..word]));

        match self.run(next, Grammar::Credentials, literals) {
            // Nothing after the word: a known scheme stays, another word is the value.
            Run::Plain(end) if end == next => {
                if !known {
                    self.cover(at, word);
                }
                next
            }
            // Auth-params: the rest of the field, which the scan reads on, so that it splits at the ANSI codes.
            Run::Plain(end) if auth_params(bytes, next, end) => {
                self.rest = Some(Rest::field(if known { next } else { at }, self.stack.len()));
                if known { next } else { word }
            }
            Run::Plain(end) => {
                self.cover(if known { next } else { at }, end);
                end
            }
            Run::Read(after) => {
                if !known {
                    self.cover(at, word);
                }
                after
            }
        }
    }

    /// RFC 6265's `cookie-string` at `at`: masked whole, its plain runs joined by `;` and blanks. A run that is not
    /// plain, a `"` anywhere or a quote that opens a pair's value, `b='x'`, takes the mask to the end of the field.
    fn cookies(&mut self, at: usize, literals: bool) -> usize {
        let bytes = self.bytes;
        let mut start = at;
        let mut end = match self.run(at, Grammar::Cookies, literals) {
            Run::Plain(end) => end,
            Run::Read(next) => return next,
        };

        loop {
            // Where the pair's value begins, after its `=` and a gap.
            let value = bytes[start..end]
                .iter()
                .position(|&b| b == b'=')
                .map(|equals| gap(bytes, start + equals + 1));

            if matches!(bytes.get(end), Some(b'"' | b'\\'))
                || value == Some(end) && matches!(bytes.get(end), Some(b'\'' | b'`'))
            {
                // The rest of the field, which the scan reads on from the value's start, so that it splits at the
                // ANSI codes.
                self.rest = Some(Rest::field(at, self.stack.len()));
                return at;
            }
            if bytes.get(end) != Some(&b';') {
                break;
            }

            let next = gap(bytes, end + 1);
            let run = plain_end(bytes, next);

            if run == next {
                break;
            }
            start = next;
            end = run;
        }
        self.cover(at, end);
        end
    }

    /// A bracket, `byte`, at `at`: in a container, outside its strings, one of its own opens or closes. The
    /// container ends past the bracket that closes its first.
    fn bracket(&mut self, byte: u8, at: usize) {
        if !self.in_container() {
            return;
        }

        let Some(Rest {
            brackets: Some((open, close, ref mut count)),
            ..
        }) = self.rest
        else {
            return;
        };

        if byte == open {
            *count += 1;
        } else if byte == close {
            *count -= 1;
            if *count == 0 {
                self.finish_rest(at + 1);
            }
        }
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

/// What [`Scan::run`] read.
enum Run {
    /// Plain bytes up to this end, for the grammar to mask.
    Plain(usize),
    /// A value read and masked, or opened: the scan goes on here.
    Read(usize),
}

/// The end of a plain run at `at`: up to a byte of `ends_value`, past the ANSI codes in it.
fn plain_end(bytes: &[u8], mut at: usize) -> usize {
    loop {
        at += bytes[at..].iter().take_while(|&&b| !ends_value(b)).count();

        match ansi_at(bytes, at) {
            0 => return at,
            ansi => at += ansi,
        }
    }
}

/// `at` past the blanks and ANSI codes that begin there: the gap between two runs of a value.
fn gap(bytes: &[u8], mut at: usize) -> usize {
    loop {
        let ansi = ansi_at(bytes, at);

        if ansi > 0 {
            at += ansi;
        } else if matches!(bytes.get(at), Some(b' ' | b'\t')) {
            at += 1;
        } else {
            return at;
        }
    }
}

/// Whether the plain run `start..end` is an auth-param, `name=value` or `name="`: `abc==` is a token68's padding.
fn auth_params(bytes: &[u8], start: usize, end: usize) -> bool {
    bytes[start..end]
        .iter()
        .position(|&b| b == b'=')
        .is_some_and(|equals| {
            let padded = start + equals + run_of(&bytes[start + equals..], b'=');

            equals > 0 && (padded < end || matches!(bytes.get(padded), Some(b'"' | b'\\')))
        })
}

/// Each `name=value` or `name: value` whose name is sensitive, read on the strings of the line.
fn scan_values(bytes: &[u8], keys: &[&str], masks: &mut Vec<Mask>) {
    let mut scan = Scan {
        bytes,
        keys,
        json: is_json(bytes),
        stack: Vec::new(),
        open_value: None,
        rest: None,
        masks,
    };
    let mut name: Option<Name> = None;
    let mut at = 0;

    while at < bytes.len() {
        let byte = bytes[at];

        if byte == 0x1b {
            let ansi = ansi_at(bytes, at);

            if ansi > 0 {
                scan.split(at, at + ansi);
                at += ansi;
                continue;
            }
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
                    let closed = scan.quote(at, at + run, level(run));

                    // A string that held a name alone is a quoted name: `"token":`.
                    name = closed.filter(|frame| !frame.value).and_then(|frame| {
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
            // A string in a container, `['a]']`: its brackets do not count.
            b'\'' | b'`' if scan.in_container() => {
                name = None;
                at = scan.atom(at + 1, byte);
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
                // No pair is read in a value masked whole.
                at = match name
                    .take()
                    .filter(|_| scan.rest.is_none())
                    .and_then(|found| Some((found, scan.sensitive(&found, byte)?)))
                {
                    Some((found, grammar)) => scan.value(at, found, grammar),
                    None => at + 1,
                };
            }
            b'[' | b'{' | b'(' | b'<' | b']' | b'}' | b')' | b'>' => {
                scan.bracket(byte, at);
                name = None;
                at += 1;
            }
            _ if is_name(byte) => {
                let found = compound(bytes, at).expect("a name's byte begins a name");

                at = found.end;
                name = Some(found);
            }
            _ => {
                // The bytes that make nothing: no name, no quote, no separator, no bracket, no blank, no control byte.
                name = None;
                at += 1 + bytes[at + 1..]
                    .iter()
                    .take_while(|&&b| {
                        !is_name(b)
                            && !is_control(b)
                            && !matches!(
                                b,
                                b'"' | b'\\'
                                    | b'\''
                                    | b'`'
                                    | b'='
                                    | b':'
                                    | b' '
                                    | b'['
                                    | b'{'
                                    | b'('
                                    | b'<'
                                    | b']'
                                    | b'}'
                                    | b')'
                                    | b'>'
                            )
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
                "Url { password: REDACTED, query: Some(\"key=REDACTED&page=2\") }",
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
                "Config { password: REDACTED, port: 1 }",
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
                "set-cookie: REDACTED",
            ),
            // A cookie not quoted is masked whole, and an auth-param list not quoted up to the end of its field.
            ("cookie: a=1; session=xyz", "cookie: REDACTED"),
            ("cookie: a=1; b", "cookie: REDACTED"),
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
            ), // The rows of the study of round 6 that the run reader keeps as they were.
            (
                "password=abc\u{1b}[0m status=1",
                "password=REDACTED\u{1b}[0m status=1",
            ),
            ("cookie: a=\"x y\"; b=secret", "cookie: REDACTED"),
            ("cookie: \"a=1; b=2\"", "cookie: \"REDACTED\""),
            ("cookie: 'a=1; b=2'", "cookie: 'REDACTED'"),
            (
                "authorization: Bearer abc123 done",
                "authorization: Bearer REDACTED done",
            ),
            (
                "authorization: \"Bearer abc123\"",
                "authorization: \"Bearer REDACTED\"",
            ),
            (
                "authorization: Custom\tabc123",
                "authorization: REDACTED\tREDACTED",
            ),
            (
                "authorization: Digest username=\"ana\", response=\"66\" status=500",
                "authorization: Digest REDACTED",
            ),
            ("cookie: a=1; b=2; c=3 next", "cookie: REDACTED next"),
            ("cookie: a=1;\tb=2", "cookie: REDACTED\tREDACTED"),
            (
                "cookie: theme=dark,status=500",
                "cookie: REDACTED,status=500",
            ),
            (
                "authorization: eyJhbGciOi.eyJzdWIi.sig",
                "authorization: REDACTED",
            ),
            ("password: b\"pw\"", "password: b\"REDACTED\""),
            (
                "{\"authorization\": Sensitive, \"host\": \"h\"}",
                "{\"authorization\": Sensitive, \"host\": \"h\"}",
            ),
            (
                "msg='cookie: a=1; b=2' next=1",
                "msg='cookie: REDACTED' next=1",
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
        // The indices of an array after a key, as after a name.
        assert_eq!(
            scrubbed("GET /a?ids[]=1&ids[]=2&page=3", &["ids[]"]),
            "GET /a?ids[]=REDACTED&ids[]=REDACTED&page=3"
        );
        assert_eq!(
            scrubbed("GET /a?tokens[0]=x&page=3", &["tokens[0]"]),
            "GET /a?tokens[0]=REDACTED&page=3"
        );
        // A name that ends with a compound key after a part's boundary.
        assert_eq!(
            scrubbed("a.user.pin=1 x::user.pin=2 auser.pin=3", &keys),
            "a.user.pin=REDACTED x::user.pin=REDACTED auser.pin=3"
        );
        // A key's own joiners are matched as they are written: `user.pin` is not `user::pin` nor `user[pin]`.
        assert_eq!(
            scrubbed("user::pin=1234 user[pin]=1234", &keys),
            "user::pin=1234 user[pin]=1234"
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
            "cost: a stray quote, then a blank, opens a value",
            "detail=say \"hi token=\" a b\" status=1",
            "detail=say \"hi token=\"REDACTED\" status=1",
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
        // Round 4 of the review of A (e467138).
        (
            "r4-2 odd quote, sign first",
            "he said \"hi password=\"!Secret1\" ok",
            "he said \"hi password=\"REDACTED\" ok",
        ),
        (
            "r4-2 inch mark",
            "it's 5\" long, password=\"$ecret\" ok",
            "it's 5\" long, password=\"REDACTED\" ok",
        ),
        (
            "r4-2 in a JSON message",
            "{\"fields\":{\"message\":\"he said \\\"hi password=\\\"!Secret1\\\" ok\"},\"target\":\"app\"}",
            "{\"fields\":{\"message\":\"he said \\\"hi password=\\\"REDACTED\\\" ok\"},\"target\":\"app\"}",
        ),
        (
            "r4-2 inch mark in JSON",
            "{\"fields\":{\"message\":\"it's 5\\\" long, password=\\\"$ecret\\\" ok\"}}",
            "{\"fields\":{\"message\":\"it's 5\\\" long, password=\\\"REDACTED\\\" ok\"}}",
        ),
        (
            "r4-3 JWT, no scheme",
            "authorization=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln status=500",
            "authorization=REDACTED status=500",
        ),
        (
            "r4-3 encoded blank",
            "GET /a?authorization=Bearer%20secret&page=2",
            "GET /a?authorization=REDACTED&page=2",
        ),
        (
            "r4-3 dotted cookie",
            "cookie: theme=dark; next-auth.session-token=eyJsecret",
            "cookie: REDACTED",
        ),
        (
            "r4-3 cookie no space",
            "cookie: a=1;session=xyz status=500",
            "cookie: REDACTED status=500",
        ),
        (
            "r4-3 cookie quoted value",
            "cookie: a=\"x\"; session=xyz",
            "cookie: REDACTED",
        ),
        (
            "r4-pre ANSI in value",
            "password=\"ab\u{1b}[31mcd\" ok",
            "password=\"REDACTED\u{1b}[31mREDACTED\" ok",
        ),
        (
            "r4-pre JSON array",
            "{\"password\":[\"p1\",\"p2\"],\"n\":1}",
            "{\"password\":\"REDACTED\",\"n\":1}",
        ),
        (
            "r4-pre JSON object",
            "{\"api_key\":{\"a\":\"x\",\"b\":2},\"n\":1}",
            "{\"api_key\":\"REDACTED\",\"n\":1}",
        ),
        (
            "r4-pre Debug wrapper",
            "Config { password: Secret { inner: \"x\" }, port: 1 }",
            "Config { password: REDACTED, port: 1 }",
        ),
        (
            "r4-pre Debug bytes",
            "Config { key_bytes: 1, secret: [12, 34], port: 1 }",
            "Config { key_bytes: 1, secret: REDACTED, port: 1 }",
        ),
        (
            "r4-pre Some unquoted",
            "Config { token: Some(abc), port: 1 }",
            "Config { token: REDACTED, port: 1 }",
        ),
        (
            "r4-pre backtick",
            "login with password=`hunter2` ok",
            "login with password=`REDACTED` ok",
        ),
        (
            "cost: a blank after the quote, then a later blank string",
            "Foo { a: \"token: \", b: 1, c: \" d\" }",
            "Foo { a: \"token: \"REDACTED\" d\" }",
        ),
        (
            "cost: an empty string later",
            "Foo { message: \"expected token: \", hint: \"\" }",
            "Foo { message: \"expected token: \", hint: \"\" }",
        ),
        // Round 5 of the review of A2 (9fa9dc1): a sensitive container is masked whole, up to its balanced close.
        (
            "r5-1 a sensitive member in a wrapper",
            "Config { password: Wrapper { token: \"a\", inner: \"pw1\" }, port: 1 }",
            "Config { password: REDACTED, port: 1 }",
        ),
        (
            "r5-1 a name in a wrapper",
            "password: Secret { inner: \"x\", n: 1 }",
            "password: REDACTED",
        ),
        (
            "r5-1 a tuple",
            "Config { password: (\"pw2\", 7), port: 1 }",
            "Config { password: REDACTED, port: 1 }",
        ),
        (
            "r5-1 a sensitive container in a container",
            "secret: Foo { password: Some([1, 2]), pin: \"pw3\" } ok",
            "secret: REDACTED ok",
        ),
        (
            "r5-2 a word before =",
            "Config { token: Some(dGVzdA==), port: 1 }",
            "Config { token: REDACTED, port: 1 }",
        ),
        (
            "r5-2 a word before = in a list",
            "password: [YWJj=, def] ok",
            "password: REDACTED ok",
        ),
        (
            "r5-2 a word before :",
            "password: [ana:hunter2] ok",
            "password: REDACTED ok",
        ),
        (
            "r5-3 symbols",
            "password: [$$$$] ok",
            "password: REDACTED ok",
        ),
        (
            "r5-3 a sign first",
            "password: [!x9] ok",
            "password: REDACTED ok",
        ),
        (
            "r5-4 a single-quoted member",
            "password: ['pw23'] ok",
            "password: REDACTED ok",
        ),
        (
            "r5-4 single and double quotes",
            "password: [\"pw24\", 'pw25'] ok",
            "password: REDACTED ok",
        ),
        (
            "r5-4 a backtick member",
            "password: [`pw26`] ok",
            "password: REDACTED ok",
        ),
        (
            "r5 a bracket in a string",
            "password: [\"a]pw27\", ']', 'pw28'] ok",
            "password: REDACTED ok",
        ),
        (
            "r5 another bracket in it",
            "password: [a :) pw29] ok",
            "password: REDACTED ok",
        ),
        (
            "r5 unbalanced, to the end of the line",
            "password: [pw30, status=500",
            "password: REDACTED",
        ),
        (
            "r5 unbalanced, to the end of its string",
            "detail=\"password: [pw31\" status=1",
            "detail=\"password: REDACTED\" status=1",
        ),
        (
            "r5 a container in a JSON string",
            "{\"m\":\"{\\\"password\\\":[\\\"pw32\\\"]}\",\"n\":1}",
            "{\"m\":\"{\\\"password\\\":REDACTED}\",\"n\":1}",
        ),
        (
            "r5 an ANSI code in a container",
            "password: [a\u{1b}[0mpw33] ok",
            "password: REDACTED\u{1b}[0mREDACTED ok",
        ),
        (
            "r5 Some(None)",
            "token: Some(None), n: 1",
            "token: REDACTED, n: 1",
        ),
        ("r5 None stays", "token: None, n: 1", "token: None, n: 1"),
        (
            "cost: an apostrophe in a container opens a string",
            "password: [it's] status=500",
            "password: REDACTED",
        ),
        (
            "cost: a quote followed by a word closes a value",
            "password: \"a\"b c\" status=500",
            "password: \"REDACTED\"b c\" status=500",
        ),
        // Round 5: a quote glued to a value, and the prefixes of a quote.
        (
            "r5 a closing quote glued to a word",
            "password: \"pw34\"x status=500",
            "password: \"REDACTED\"x status=500",
        ),
        (
            "r5-pre a raw string",
            "password: r#\"pw36\"# ok",
            "password: r#\"REDACTED\"# ok",
        ),
        (
            "r5-pre a byte string",
            "password: b\"pw37\" ok",
            "password: b\"REDACTED\" ok",
        ),
        (
            "r5-pre a reference",
            "password: &\"pw38\" ok",
            "password: &\"REDACTED\" ok",
        ),
        (
            "r5-pre angle brackets",
            "password: <pw42> ok",
            "password: REDACTED ok",
        ),
        (
            "r5-pre a byte string in a JSON string",
            "{\"m\":\"password: b\\\"pw39\\\" ok\"}",
            "{\"m\":\"password: b\\\"REDACTED\\\" ok\"}",
        ), // Round 6 of the review of 9b0acdb: each grammar reads its runs as the plain grammar does, ANSI codes and
        // quotes included.
        (
            "r6-1 ANSI around a credential",
            "authorization: Basic \u{1b}[1mdXNlcjpwYXNz\u{1b}[0m",
            "authorization: Basic \u{1b}[1mREDACTED\u{1b}[0m",
        ),
        (
            "r6-1 ANSI after a cookie's `;`",
            "cookie: a=b;\u{1b}[0m c=secret",
            "cookie: REDACTED\u{1b}[0mREDACTED",
        ),
        (
            "r6-1 ANSI around a token",
            "authorization: Bearer \u{1b}[1mabc123\u{1b}[0m done",
            "authorization: Bearer \u{1b}[1mREDACTED\u{1b}[0m done",
        ),
        (
            "r6-1 ANSI around the scheme",
            "authorization: \u{1b}[1mBearer\u{1b}[0m abc123",
            "authorization: \u{1b}[1mBearer\u{1b}[0m REDACTED",
        ),
        (
            "r6-1 ANSI after an unknown scheme",
            "authorization: Custom \u{1b}[1mabc123\u{1b}[0m",
            "authorization: REDACTED\u{1b}[1mREDACTED\u{1b}[0m",
        ),
        (
            "r6-1 ANSI around auth-params",
            "authorization: Digest \u{1b}[1musername=\"ana\", response=\"66\"\u{1b}[0m",
            "authorization: Digest \u{1b}[1mREDACTED\u{1b}[0m",
        ),
        (
            "r6-1 ANSI around the first pair",
            "cookie: \u{1b}[1ma=1\u{1b}[0m; b=2",
            "cookie: \u{1b}[1mREDACTED\u{1b}[0mREDACTED",
        ),
        (
            "r6-1 ANSI in a pair",
            "cookie: a=1; b=\u{1b}[1msecret\u{1b}[0m; c=3",
            "cookie: REDACTED\u{1b}[1mREDACTED\u{1b}[0mREDACTED",
        ),
        (
            "r6-1 ANSI in a set-cookie",
            "set-cookie: sid=\u{1b}[1ms3\u{1b}[0m; Path=/",
            "set-cookie: REDACTED\u{1b}[1mREDACTED\u{1b}[0mREDACTED",
        ),
        (
            "r6-1 ANSI in a plain value",
            "password=ab\u{1b}[1mcd\u{1b}[0m status=1",
            "password=REDACTED\u{1b}[1mREDACTED\u{1b}[0m status=1",
        ),
        (
            "r6-2 a quoted token after a scheme",
            "authorization: Bearer \"abc123\"",
            "authorization: Bearer \"REDACTED\"",
        ),
        (
            "r6-2 a single-quoted credential",
            "authorization: Basic 'dXNlcjpw'",
            "authorization: Basic 'REDACTED'",
        ),
        (
            "r6-2 a token in backticks",
            "authorization: Bearer `abc123`",
            "authorization: Bearer `REDACTED`",
        ),
        (
            "r6-2 a quoted token in a JSON string",
            "{\"msg\":\"authorization: Bearer \\\"abc123\\\"\"}",
            "{\"msg\":\"authorization: Bearer \\\"REDACTED\\\"\"}",
        ),
        (
            "r6-2 a quoted token in ANSI codes",
            "authorization: Bearer \u{1b}[1m\"abc123\"\u{1b}[0m",
            "authorization: Bearer \u{1b}[1m\"REDACTED\"\u{1b}[0m",
        ),
        (
            "r6-2 a container after a scheme",
            "authorization: Bearer [1, 2]",
            "authorization: Bearer REDACTED",
        ),
        (
            "r6 minor: a one-letter value before a closing quote",
            "detail=\"token=a\" x=1",
            "detail=\"token=REDACTED\" x=1",
        ),
        (
            "r6 minor: a one-letter value in a JSON string",
            "{\"msg\":\"password: a\",\"n\":1}",
            "{\"msg\":\"password: REDACTED\",\"n\":1}",
        ),
        (
            "r6 decided: a cookie pair in single quotes masks the rest of its field",
            "cookie: a=1; b='x y'; c=3",
            "cookie: REDACTED",
        ),
        (
            "r6 decided: set-cookie with a quoted value",
            "set-cookie: sid=\"s3\"; Path=/",
            "set-cookie: REDACTED",
        ),
        (
            "cost: a value over several lines, as `{:#?}` writes it, ends at the line's end",
            "Config {\n    password: Secret {\n        inner: \"x\",\n    },\n}",
            "Config {\n    password: REDACTED\n        inner: \"x\",\n    },\n}",
        ),
        (
            "cost: a user that is a sensitive name masks the host",
            "GET https://token:abc@h/p",
            "GET https://REDACTED:REDACTED",
        ),
        (
            "cost: a query-only name after an escaped `&` stays",
            "{\"url\":\"/x?a=1\\u0026key=abc\"}",
            "{\"url\":\"/x?a=1\\u0026key=abc\"}",
        ),
        (
            "cost: the `Sensitive` of a `HeaderMap` outside a JSON line is masked",
            "headers={\"authorization\": Sensitive, \"host\": \"h\"} n=1",
            "headers={\"authorization\": REDACTED, \"host\": \"h\"} n=1",
        ),
    ];

    #[test]
    fn each_finding_of_the_reviews_is_read_on_the_strings_of_the_line() {
        for (label, text, expected) in FINDINGS {
            assert_eq!(scan(text), *expected, "{label}: {text:?}");
        }
    }

    /// Each grammar, times each kind of run, in ANSI codes or not, at the top, in a logfmt string and in a `Debug`
    /// string: no byte of the secret shows, and no ANSI code is lost.
    #[test]
    fn each_grammar_reads_each_kind_of_run() {
        const SECRET: &str = "S1aq7S1z";

        let runs = [
            SECRET.to_owned(),
            "S1aq\u{1b}[1m7S1z".to_owned(),
            format!("\"{SECRET}\""),
            format!("'{SECRET}'"),
            format!("`{SECRET}`"),
            format!("[{SECRET}, 2]"),
            format!("Some(\"{SECRET}\")"),
        ];
        let grammars = [
            "password: {}",
            "password={}",
            "authorization: Bearer {}",
            "authorization: \u{1b}[1mBearer\u{1b}[0m {}",
            "authorization: Custom {}",
            "cookie: {}",
            "cookie: a=1; b={}",
            "cookie: a=1;\u{1b}[0m b={}",
            "set-cookie: sid={}; Path=/",
        ];
        let codes = |text: &str| text.matches("\u{1b}[").count();
        let mut bad = Vec::new();
        let mut total = 0;

        for grammar in grammars {
            for run in &runs {
                for ansi in [false, true] {
                    let run = if ansi {
                        format!("\u{1b}[1m{run}\u{1b}[0m")
                    } else {
                        run.clone()
                    };
                    let line = grammar.replace("{}", &run);
                    let escaped = line.replace('"', "\\\"");

                    for line in [
                        format!("{line} status=1"),
                        format!("msg=\"{escaped}\" status=1"),
                        format!("Foo {{ h: \"{escaped}\", n: 1 }}"),
                    ] {
                        let out = scrubbed(&line, &[]);

                        total += 1;
                        if ["S1a", "S1z", "q7"].iter().any(|part| out.contains(part))
                            || codes(&out) != codes(&line)
                        {
                            bad.push(format!("{line:?} -> {out:?}"));
                        }
                    }
                }
            }
        }
        assert_eq!(total, 378);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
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
            // Round 4: quotes right after a name, each opening a value inside the last, at each level.
            "password=\"".repeat(mebibyte / 10),
            "password=\\\"".repeat(mebibyte / 12),
            format!("{{\"m\":\"{}", "password=\\\"".repeat(mebibyte / 12)),
            (0..12)
                .map(|k| format!("password={}\"", "\\".repeat((1 << k) - 1)))
                .collect::<String>()
                .repeat(mebibyte / 4200 + 1),
            // The lookahead of a quote whose role is unclear, repeated, and nested over the levels.
            format!("\"x {}", "token: \" ".repeat(mebibyte / 9)),
            format!("\"x {}", "token: \", ".repeat(mebibyte / 10)),
            (0..12)
                .map(|k| {
                    let escape = "\\".repeat((1 << k) - 1);

                    format!("{escape}\"x token: {escape}\" ")
                })
                .collect::<String>()
                .repeat(mebibyte / 8400 + 1),
            // Containers, cookies, and ANSI codes inside a backtick value.
            "password: [".repeat(mebibyte / 11),
            "secret: Secret { ".repeat(mebibyte / 17),
            "cookie: a=1;".repeat(mebibyte / 12),
            "password=`a\u{1b}[0m".repeat(mebibyte / 14),
            // Round 5: containers masked whole, the strings in them, and the prefixes of a quote.
            "password: ['a".repeat(mebibyte / 13),
            "password: <".repeat(mebibyte / 11),
            "password: r#\"".repeat(mebibyte / 13),
            format!("password: [{}", "Some(".repeat(mebibyte / 5)),
            format!("password: [{}", "\"a]".repeat(mebibyte / 3)),
            // Round 6: the runs of each grammar, around ANSI codes and quotes.
            "authorization: Basic \u{1b}[1m".repeat(mebibyte / 25),
            "authorization: Bearer \"".repeat(mebibyte / 23),
            "authorization: Bearer '".repeat(mebibyte / 23),
            "authorization: Custom \u{1b}[1ma=".repeat(mebibyte / 29),
            "authorization: Digest \u{1b}[1ma=\"b".repeat(mebibyte / 30),
            "cookie: a=b;\u{1b}[0m ".repeat(mebibyte / 17),
            "cookie: a=\u{1b}[0m1; b=\"".repeat(mebibyte / 21),
            "password=a\u{1b}[0m".repeat(mebibyte / 14),
            "password: \"x authorization: Bearer \u{1b}[0m".repeat(mebibyte / 40),
            "token=a\"".repeat(mebibyte / 8),
            "authorization: Bearer [".repeat(mebibyte / 23),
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

    // The checks of the scan on random lines, on a fixed seed that `SCAN_SEED` changes, `SCAN_CASES` lines each.
    //
    // - The generator's oracle: records whose secrets the generator knows, written in seven formats, nested in strings
    //   up to three deep, with lists, objects and wrappers of secrets. The line expected is the same record written
    //   with its secrets masked: the oracle never asks the scan.
    // - The properties: on lines of random pieces, the delimiters of the scrubbed line are a subsequence of the line's,
    //   its ANSI codes are kept, and a JSON line still parses.
    // - The prefilter: where it finds no name, the full scan masks nothing.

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
        /// Secrets in a container under a sensitive name, masked whole.
        Secrets(Vec<String>, Container),
        /// A container once masked: `REDACTED`, or `"REDACTED"` as a member of a JSON line.
        Hidden,
        /// A record written in a format of its own, as the text of a string.
        Text(Box<Record>, Format),
    }

    /// How a container of secrets is written.
    #[derive(Debug, Clone, Copy)]
    enum Container {
        /// `["a", "b"]`.
        List,
        /// `Some("a")`, or `{"a":"a"}` in JSON.
        Some,
        /// `Secret { inner: "a" }`, or `{"inner":"a","n":"b"}` in JSON.
        Wrapper,
        /// `("a", 7)`, or `["a",7]` in JSON.
        Tuple,
        /// Words not quoted, with signs, `[a, $b=]`, `Some(a)`, or a list of strings in JSON.
        Bare,
        /// A wrapper whose members hold a sensitive name, a container and a char,
        /// `Secret { token: Some("a"), n: ["b"], c: ']' }`, or `{"token":{"a":"a"},"n":["b"]}` in JSON.
        Nested,
    }

    const CONTAINERS: [Container; 6] = [
        Container::List,
        Container::Some,
        Container::Wrapper,
        Container::Tuple,
        Container::Bare,
        Container::Nested,
    ];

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
        /// An `authorization` or a `cookie` header.
        Header,
        /// Prose with an odd quote before its fields, `he said "hi password="..." ok`, and backtick values.
        Prose,
    }

    const FORMATS: [Format; 7] = [
        Format::Logfmt,
        Format::Debug,
        Format::Json,
        Format::Headers,
        Format::Query,
        Format::Header,
        Format::Prose,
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

    /// A secret that begins with `S<id>a` and ends with `S<id>z`, so that any part of it that shows is found. A bare
    /// one holds only what a query or logfmt writes unquoted.
    fn secret(rng: &mut Rng, id: usize, bare: bool) -> String {
        const QUOTED: &[&str] = &[
            "a", "Z", "7", " ", ",", ";", "#", "&", "'", "\"", "\\", ":", "=", "/", ".", "{", "}",
            "(", ")", "[", "]", "é", "\t", "\n", "x y", "-", "_",
        ];
        const BARE: &[&str] = &["a", "Z", "7", "-", "_", ".", "~", "+", "/", "q"];

        let parts = if bare { BARE } else { QUOTED };
        let body: String = (0..rng.below(12)).map(|_| rng.pick(parts)).collect();

        format!("S{id}a{body}S{id}z")
    }

    /// A secret as prose writes it in quotes, with no escape: it may begin with a sign or a blank.
    fn raw_secret(rng: &mut Rng, id: usize) -> String {
        const RAW: &[&str] = &[
            "a", "Z", "7", " ", ",", ";", "#", "&", "'", ":", "=", "/", ".", "{", "}", "(", ")",
            "!", "$", "é", "x y", "-", "_",
        ];

        let first = rng.pick(&["", "!", "$", " ", "#"]);
        let body: String = (0..rng.below(12)).map(|_| rng.pick(RAW)).collect();

        format!("{first}S{id}a{body}S{id}z")
    }

    /// A secret of letters and signs that Debug writes as it is, in a container: `S1a$:=!S1z`.
    fn signs_secret(rng: &mut Rng, id: usize) -> String {
        const SIGNS: &[&str] = &["a", "Z", "7", "$", "!", ":", "=", "@", "%", "-", ".", "+"];

        let body: String = (0..rng.below(8)).map(|_| rng.pick(SIGNS)).collect();

        format!("S{id}a{body}S{id}z")
    }

    fn record(rng: &mut Rng, ids: &mut usize, depth: usize, format: Format) -> Record {
        let mut fields = Vec::new();

        for _ in 0..1 + rng.below(4) {
            *ids += 1;
            let id = *ids;

            if format == Format::Header && rng.chance(30) {
                // A cookie-string, with a dotted name, and `;` with a blank or not.
                let join = rng.pick(&["; ", ";"]);
                let body = rng.pick(&["", ".eyJ", "-_~"]);

                fields.push((
                    "cookie".to_owned(),
                    Value::Secret(
                        format!(
                            "theme=dark{join}next-auth.session-token=S{id}a{body}S{id}z{join}x=1"
                        ),
                        MASKED.to_owned(),
                    ),
                ));
                break;
            }
            if format == Format::Header && rng.chance(25) {
                // A credential with no scheme: a JWT.
                fields.push((
                    "authorization".to_owned(),
                    Value::Secret(
                        format!("S{id}aeyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnS{id}z"),
                        MASKED.to_owned(),
                    ),
                ));
                break;
            }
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

            let value = match rng.below(11) {
                10 if !matches!(format, Format::Query | Format::Prose) => {
                    let name = rng.pick(SENSITIVE_NAMES);
                    let container = CONTAINERS[rng.below(CONTAINERS.len())];
                    let items = (0..1 + rng.below(3))
                        .map(|k| {
                            if matches!(container, Container::Bare) {
                                signs_secret(rng, id * 10 + k)
                            } else {
                                secret(rng, id * 10 + k, false)
                            }
                        })
                        .collect();

                    *ids = (*ids).max(id * 10 + 3);
                    fields.push((name.to_owned(), Value::Secrets(items, container)));
                    continue;
                }
                0..=3 => {
                    let names = if format == Format::Query {
                        QUERY_NAMES
                    } else {
                        SENSITIVE_NAMES
                    };
                    let name = rng.pick(names);
                    let text = if format == Format::Prose {
                        raw_secret(rng, id)
                    } else {
                        let bare =
                            format == Format::Query || format == Format::Logfmt && rng.chance(50);

                        secret(rng, id, bare)
                    };

                    fields.push((name.to_owned(), Value::Secret(text, MASKED.to_owned())));
                    continue;
                }
                4 if depth < 3 && !matches!(format, Format::Query | Format::Prose) => {
                    let inner = [
                        Format::Logfmt,
                        Format::Debug,
                        Format::Json,
                        Format::Headers,
                        Format::Header,
                        Format::Prose,
                    ][rng.below(6)];

                    Value::Text(Box::new(record(rng, ids, depth + 1, inner)), inner)
                }
                5 if format != Format::Prose => Value::Number(rng.next() % 100_000),
                _ if matches!(format, Format::Query | Format::Prose) || !rng.chance(50) => {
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
                    Value::Secrets(..) => Value::Hidden,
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

    /// A container of `items` as `format` writes it.
    fn rendered(items: &[String], container: Container, format: Format) -> String {
        let in_json = matches!(format, Format::Json | Format::Headers);
        let quote = |text: &String| {
            if in_json {
                json(text)
            } else {
                format!("{text:?}")
            }
        };
        let first = &items[0];
        let last = &items[items.len() - 1];
        let list = |items: &[String], quoted: bool| {
            let items: Vec<String> = items
                .iter()
                .map(|item| if quoted { quote(item) } else { item.clone() })
                .collect();

            format!("[{}]", items.join(if in_json { "," } else { ", " }))
        };

        match (container, in_json) {
            (Container::List, _) => list(items, true),
            (Container::Bare, false) if items.len() > 1 => list(items, false),
            (Container::Bare, false) => format!("Some({first})"),
            (Container::Bare, true) => list(items, true),
            (Container::Some, true) => format!("{{\"a\":{}}}", quote(first)),
            (Container::Some, false) => format!("Some({})", quote(first)),
            (Container::Wrapper, true) => {
                format!("{{\"inner\":{},\"n\":{}}}", quote(first), quote(last))
            }
            (Container::Wrapper, false) => format!("Secret {{ inner: {} }}", quote(first)),
            (Container::Tuple, true) => format!("[{},7]", quote(first)),
            (Container::Tuple, false) => format!("({}, 7)", quote(first)),
            (Container::Nested, true) => format!(
                "{{\"token\":{{\"a\":{}}},\"n\":[{}]}}",
                quote(first),
                quote(last)
            ),
            (Container::Nested, false) => format!(
                "Secret {{ token: Some({}), n: [{}], c: ']' }}",
                quote(first),
                quote(last)
            ),
        }
    }

    /// `record` as `format` writes it: `top` when the text is the line itself, and not a string in it.
    fn render(record: &Record, format: Format, top: bool) -> String {
        let field = |(name, value): &(String, Value)| -> String {
            let (text, quoting) = match value {
                Value::Secrets(..) | Value::Hidden => {
                    let inner = match value {
                        Value::Secrets(items, container) => rendered(items, *container, format),
                        // A member of a JSON line shows as a string, so that the line still parses.
                        _ if top && matches!(format, Format::Json | Format::Headers) => {
                            format!("\"{MASKED}\"")
                        }
                        _ => MASKED.to_owned(),
                    };

                    return match format {
                        Format::Json => format!("{}:{inner}", json(name)),
                        Format::Headers => format!("{name:?}: {inner}"),
                        Format::Logfmt => format!("{name}={inner}"),
                        _ => format!("{name}: {inner}"),
                    };
                }
                Value::Number(number) => {
                    return match format {
                        Format::Logfmt | Format::Query | Format::Prose => {
                            format!("{name}={number}")
                        }
                        Format::Debug => format!("{name}: {number}"),
                        Format::Json => format!("{}:{number}", json(name)),
                        Format::Headers | Format::Header => format!("{}: {number}", json(name)),
                    };
                }
                Value::Secret(text, _) | Value::Plain(text) => (text.clone(), text.clone()),
                Value::Shown(shown, secret) => (shown.clone(), secret.clone()),
                Value::Text(inner, inner_format) => {
                    let text = render(inner, *inner_format, false);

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
                // A backtick after a name of even length, a raw quote after the others.
                Format::Prose if name.len() % 2 == 0 => format!("{name}=`{text}`"),
                Format::Prose => format!("{name}=\"{text}\""),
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
            Format::Prose => {
                let opener = ["he said \"hi", "it's 5\" long,", "say"][record.fields.len() % 3];

                format!("{opener} {} ok", fields.join(" "))
            }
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
        let wrapped = format == Format::Json || rng.chance(50);
        let (raw, expected) = (
            render(&record, format, !wrapped),
            render(&masked(&record), format, !wrapped),
        );

        if wrapped {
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
            "`",
            "Secret { ",
            "None",
            "<",
            ">",
            "r#",
            "b",
            "&",
            "':'",
        ];

        (0..rng.below(40)).map(|_| rng.pick(PIECES)).collect()
    }

    fn delimiters(text: &str) -> Vec<u8> {
        text.bytes().filter(|&byte| is_quoting(byte)).collect()
    }

    /// The delimiters of `text` scrubbed, as its masks write it, but the quotes of the `"REDACTED"` that stands for a
    /// container of a JSON line, which are the mask's: each such mask is checked to begin at a bracket of a JSON line.
    fn kept_delimiters(text: &str) -> Vec<u8> {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut kept = Vec::new();
        let mut done = 0;

        for Mask { start, end, with } in masks(bytes, &[]) {
            if end <= done {
                continue;
            }
            if start >= done {
                out.extend_from_slice(&bytes[done..start]);
                kept.extend_from_slice(&bytes[done..start]);
                out.extend_from_slice(with.as_bytes());
                if with == MASKED || with == "REDACTED:REDACTED" {
                    kept.extend_from_slice(with.as_bytes());
                } else {
                    assert!(
                        with == "\"REDACTED\""
                            && is_json(bytes)
                            && matches!(bytes[start], b'[' | b'{'),
                        "{text:?}: {with:?} at {start}"
                    );
                    kept.extend_from_slice(MASKED.as_bytes());
                }
            }
            done = end;
        }
        out.extend_from_slice(&bytes[done..]);
        kept.extend_from_slice(&bytes[done..]);
        assert_eq!(out, scrubbed(text, &[]).as_bytes(), "{text:?}");

        kept.into_iter().filter(|&byte| is_quoting(byte)).collect()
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
                subsequence(&kept_delimiters(&text), &delimiters(&text)),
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

    /// A key of the app made of the pieces of a name and of characters outside ASCII.
    fn wide_key(rng: &mut Rng) -> String {
        const PARTS: &[&str] = &[
            "ä", "é", "ß", "☕", "日本", "𝄞", "pin", "p", "token", "[", "]", "[0]", ".", "::", "_",
            "-",
        ];

        (0..1 + rng.below(5)).map(|_| rng.pick(PARTS)).collect()
    }

    #[test]
    fn a_write_never_panics_on_a_line_or_a_key_outside_ascii() {
        let mut rng = Rng::seeded(0x5851_f42d_4c95_7f2d);

        for _ in 0..cases() / 10 {
            let keys: Vec<String> = (0..1 + rng.below(3)).map(|_| wide_key(&mut rng)).collect();
            // The keys written as names, among the pieces of the scan and characters outside ASCII.
            let line: String = (0..rng.below(12))
                .map(|_| match rng.below(4) {
                    0 => format!(
                        "{}={} ",
                        rng.pick(&keys.iter().map(String::as_str).collect::<Vec<_>>()),
                        wide_key(&mut rng)
                    ),
                    1 => wide_key(&mut rng),
                    _ => pieces(&mut rng),
                })
                .collect();
            let written = std::panic::catch_unwind(|| {
                let mut writer = crate::Scrubbed::with_keys(Vec::new(), keys.clone());

                std::io::Write::write_all(&mut writer, line.as_bytes())
                    .expect("a Vec takes every write");
                writer.into_inner()
            });

            match written {
                Ok(bytes) => assert!(
                    String::from_utf8(bytes).is_ok(),
                    "{line:?} with {keys:?}: not UTF-8"
                ),
                Err(_) => panic!("{line:?} with {keys:?}: the write panicked"),
            }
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
}
