//! The error of a step of [`Tools`](super::Tools) given what the document does not hold, which an app sees at start-up.

use std::collections::BTreeSet;
use std::error::Error as StdError;
use std::fmt;

/// A step of [`Tools`](super::Tools) given what the document or the router does not take: a name of
/// [`only`](super::Tools::only) or [`without`](super::Tools::without) that matches nothing, a header of
/// [`from_request`](super::Tools::from_request) that no route takes or that a scheme reads, or, with the feature
/// `mcp`, a path, a scheme or a caller the endpoint cannot serve.
///
/// Its message says what to write instead:
///
/// ```
/// use quoll::tools::{ErrorKind, Tools};
///
/// quoll::api! {
///     pub api Api = "/api";
///
///     pub group Auth {
///         POST "/token" => token() -> String;
///     }
/// }
///
/// # struct App;
/// # impl AuthServer for App {
/// #     async fn token(&self) -> quoll::Result<quoll::Response<String>> { Ok(quoll::Response::new("".into())) }
/// # }
/// let api = Api::router(ApiServices { auth: App });
/// let error = Tools::new(Api::openapi(), api).all().without(["auth_tokn"]).unwrap_err();
///
/// assert_eq!(error.kind(), ErrorKind::UnknownTool);
/// assert_eq!(
///     error.to_string(),
///     "no operation or group of the document is named `auth_tokn` (did you mean `auth_token`?)"
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

/// What an [`Error`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// A name of [`only`](super::Tools::only) or [`without`](super::Tools::without) that is no operation and no
    /// group of the document, or a route of bytes named by [`only`](super::Tools::only), which is never a tool.
    UnknownTool,
    /// A name of [`from_request`](super::Tools::from_request) that is no header parameter of a route of the document,
    /// or a header that a scheme of a route reads, whose credential a call takes from its caller already.
    InvalidHeader,
    /// A path of the MCP endpoint that the router cannot serve, or that has a parameter.
    InvalidPath,
    /// Tools of an MCP endpoint that a caller was given, by [`with_caller`](super::Tools::with_caller) or
    /// [`for_request`](super::Tools::for_request): the endpoint serves many callers, each with their own credential.
    HasCaller,
    /// An `openid` scheme of an exposed route whose URL is not a discovery document's, from which no issuer is read.
    NoIssuer,
}

impl Error {
    pub(super) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// What the error is about.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for Error {}

/// The error of the names `unknown`, which match nothing, each with the closest name of `known`, and of the routes of
/// bytes `binary` names, each with its reason.
pub(super) fn unknown_names(
    unknown: &[String],
    binary: &[(String, &str)],
    known: &BTreeSet<&str>,
) -> Error {
    let mut parts = Vec::new();

    if !unknown.is_empty() {
        parts.push(format!(
            "no operation or group of the document is named {}",
            with_closest(unknown, known)
        ));
    }

    parts.extend(
        binary
            .iter()
            .map(|(name, reason)| format!("`{name}` {reason}")),
    );

    Error::new(ErrorKind::UnknownTool, parts.join("; "))
}

/// The error of the headers `unknown`, which no route takes, each with the closest header of `known`, and of the
/// headers `credentials` names, each with a route whose scheme reads it.
pub(super) fn invalid_headers(
    unknown: &[String],
    credentials: &[(String, String)],
    known: &BTreeSet<&str>,
) -> Error {
    let mut parts = Vec::new();

    if !unknown.is_empty() {
        parts.push(format!(
            "no route of the document takes a header named {}",
            with_closest(unknown, known)
        ));
    }

    parts.extend(credentials.iter().map(|(name, tool)| {
        format!(
            "`{name}` is read by a scheme of `{tool}`, whose credential a call takes from its caller already"
        )
    }));

    Error::new(ErrorKind::InvalidHeader, parts.join("; "))
}

/// The names `unknown`, each with the closest name of `known` when there is one.
fn with_closest(unknown: &[String], known: &BTreeSet<&str>) -> String {
    let names: Vec<String> = unknown
        .iter()
        .map(|name| match closest(name, known) {
            Some(close) => format!("`{name}` (did you mean `{close}`?)"),
            None => format!("`{name}`"),
        })
        .collect();

    names.join(", ")
}

/// The name of `known` closest to `name`, when it is close enough to be a typo of it: a third of its letters wrong
/// at most, case aside.
fn closest<'a>(name: &str, known: &BTreeSet<&'a str>) -> Option<&'a str> {
    let name = name.to_ascii_lowercase();
    let most = (name.chars().count() / 3).max(1);

    known
        .iter()
        .map(|candidate| (distance(&name, &candidate.to_ascii_lowercase()), *candidate))
        .filter(|(distance, _)| *distance <= most)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

/// The Levenshtein distance of `a` and `b`, in characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();

    for (i, left) in a.chars().enumerate() {
        let mut diagonal = row[0];

        row[0] = i + 1;

        for (j, right) in b.iter().enumerate() {
            let above = row[j + 1];

            row[j + 1] = (above + 1)
                .min(row[j] + 1)
                .min(diagonal + usize::from(left != *right));
            diagonal = above;
        }
    }

    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_distance_counts_the_edits() {
        assert_eq!(distance("auth_tokn", "auth_token"), 1);
        assert_eq!(distance("admn", "admin"), 1);
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("kitten", "sitting"), 3);
    }

    #[test]
    fn every_bad_name_is_named_with_its_closest() {
        let known = BTreeSet::from(["auth_token", "Admin", "notes_get"]);
        let error = unknown_names(
            &["auth_tokn".into(), "Admn".into(), "zzz".into()],
            &[("files_get".into(), "returns bytes, which is never a tool")],
            &known,
        );

        assert_eq!(error.kind(), ErrorKind::UnknownTool);
        assert_eq!(
            error.to_string(),
            "no operation or group of the document is named `auth_tokn` (did you mean `auth_token`?), `Admn` (did you \
             mean `Admin`?), `zzz`; `files_get` returns bytes, which is never a tool"
        );
    }
}
