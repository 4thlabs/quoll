//! The answer of a tool call, which goes back to the model.

use http::StatusCode;

/// What a tool call answers, which goes back to the model as the result of its call: [`Tools::call`]'s, and over MCP
/// a tool result's content.
///
/// Its text is the body of the route's answer: the JSON of its result, a problem from 400 on, or for a stream the
/// window read. Its [`status`](Self::status) tells the route's answers from the model's own mistakes, which reached no
/// route.
///
/// [`Tools::call`]: super::Tools::call
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    text: String,
    is_error: bool,
    status: Option<StatusCode>,
}

impl Output {
    /// The route's answer, `text`, of `status`, an error from 400 on.
    pub(super) fn answered(status: StatusCode, text: String) -> Self {
        Self {
            text,
            is_error: crate::is_error(status),
            status: Some(status),
        }
    }

    /// The window of a stream, `text`, of the route's `status`, or of none when the window ended before its head.
    pub(super) fn window(status: Option<StatusCode>, text: String) -> Self {
        Self {
            text,
            is_error: false,
            status,
        }
    }

    /// An answer that failed after its head, `text` saying what was read and why: of `status`, the route's, or the
    /// problem's that ends a stream.
    pub(super) fn failed_after(status: StatusCode, text: String) -> Self {
        Self {
            text,
            is_error: true,
            status: Some(status),
        }
    }

    /// A mistake of the model's, which reached no route: `text` says what to write instead.
    pub(super) fn mistake(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
            status: None,
        }
    }

    /// The answer to a call of a tool that does not exist or is not exposed, which says the same of both.
    pub(super) fn unknown_tool(name: &str) -> Self {
        Self::mistake(unknown_tool(name))
    }

    /// The answer to a call whose arguments serde cannot write as JSON, with serde's reason: `error`.
    pub(super) fn not_written(name: &str, error: &serde_json::Error) -> Self {
        Self::mistake(format!(
            "the arguments of the tool `{name}` cannot be written as JSON: {error}"
        ))
    }

    /// The answer to a call whose arguments are not an object.
    pub(super) fn not_an_object(name: &str) -> Self {
        Self::mistake(format!(
            "the arguments of the tool `{name}` are not a JSON object: write them as one, `{{}}` when there are none"
        ))
    }

    /// Whether the call failed: the route answered an error, from 400 on, its stream failed after its 200, or the
    /// model asked for a tool that does not exist or wrote its arguments wrong.
    pub fn is_error(&self) -> bool {
        self.is_error
    }

    /// The text that goes back to the model.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text that goes back to the model, owned.
    pub fn into_text(self) -> String {
        self.text
    }

    /// The status the route answered, which a stream that fails after its 200 replaces with its problem's, or the
    /// 503 of the caller's deadline when it ended the call, the route sent or not: the end's own answer, as [the time
    /// bound of a call](super#the-time-bound-of-a-call) says.
    ///
    /// `None` when no route answered and no deadline ended the call: a stream's window that ended before its head,
    /// which is no error, or a mistake of the model's. That is an unknown tool, arguments that serde cannot write as
    /// JSON, with serde's reason, or that are not an object, a window that is not a number, a text body that is
    /// `null`, a list or an object, or a value the contract's client refuses to write. That is a path argument that
    /// is missing, `null`, empty, `.` or `..`; a header argument with a line break or a blank at either end; a query
    /// value or a form field that nests an object; or a joined value that holds its separator.
    ///
    /// An app tells with it a token that expired, a 401, from a mistake of the model's.
    pub fn status(&self) -> Option<StatusCode> {
        self.status
    }
}

/// What a call of the tool `name` answers when no exposed tool has that name.
pub(super) fn unknown_tool(name: &str) -> String {
    format!("Unknown tool: {name}")
}
