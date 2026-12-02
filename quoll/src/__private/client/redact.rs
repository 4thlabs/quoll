//! What the client shows of a URL in its errors and its spans: its origin and its path, without its credentials, its
//! query, where a query scheme sends its key, and its fragment. The rule is quoll-redact's, which quoll-cache follows
//! too.

pub(crate) use quoll_redact::{redacted, shown, strip_urls};
