//! What the client shows of a URL in its errors and its spans: its origin and its path, without its credentials, its
//! query, where a query scheme sends its key, and its fragment. The rule is quoll-redact's, which quoll-cache follows
//! too.

use reqwest::Url;

/// `url` without its credentials, its query and its fragment, by the scan of quoll-redact: `http://localhost:8080/api`.
pub(crate) fn redacted(url: &Url) -> String {
    quoll_redact::stripped_text(url.as_str()).into_owned()
}
