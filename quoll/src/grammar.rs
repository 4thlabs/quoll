//! RFC 9110's grammar of header fields, as quoll reads and writes them: tokens, token68s, quoted strings, the
//! parameters of a media type, and the hop-by-hop headers. Each check is a `const fn`, which a fixed header's check
//! calls at compile time too.
//!
//! The grammar alone is here. Each reader keeps its own rules on top of it: whether it skips an empty parameter, as
//! `content_type::is` does, or refuses it, as `headers::keeps_media_type` does, which bytes a quoted string may hold,
//! and which spaces it trims. The macro checks a fixed header before any code is compiled, with a mirror of
//! [`unquoted`] and [`split_param`] in `quoll-macros/src/model/headers.rs`, and of [`is_token`] and [`HOP_BY_HOP`] in
//! `quoll-macros/src/model.rs`.

#[cfg(test)]
mod answers;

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
    use super::*;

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
}
