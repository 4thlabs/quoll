//! What the client shows of a URL in its debug forms: its origin and its path, without its credentials, its query,
//! where a query scheme sends its key, and its fragment.

use reqwest::Url;

/// `url` without its credentials, its query and its fragment: `http://localhost:8080/api/notes`.
pub(crate) fn redacted(url: &Url) -> String {
    format!("{}{}", url.origin().ascii_serialization(), url.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_redacted_url_keeps_its_origin_and_its_path() {
        let url =
            Url::parse("http://ana:secret@localhost:8080/api/keyed?token=k-1#top").expect("a url");

        assert_eq!(redacted(&url), "http://localhost:8080/api/keyed");
    }
}
