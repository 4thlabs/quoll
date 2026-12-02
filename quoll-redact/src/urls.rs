//! The URLs of reqwest's errors: stripped in place where the error is the caller's, or in a copy of the messages
//! where it is shared or a source behind `&`.

use std::error::Error as StdError;

use reqwest::Url;

use crate::Shown;

#[cfg(feature = "reqwest-middleware")]
mod middleware;

/// `url` without its credentials, its query and its fragment: `http://localhost:8080/api/notes`.
#[must_use]
pub fn redacted(url: &Url) -> String {
    format!("{}{}", url.origin().ascii_serialization(), url.path())
}

/// Takes the credentials, the query and the fragment out of `url`.
pub fn strip_url(url: &mut Url) {
    // Each fails only on a URL that cannot hold credentials, `mailto:`, which then has none to take out.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
}

/// Strips the URL of `error` in place, when it is a reqwest error, or with `reqwest-middleware` a middleware chain's,
/// whose `anyhow` may hold a reqwest error or another chain's. The error keeps its type, which a caller still asks
/// `is_timeout` or `is_connect`, and its URL still says where the call went.
///
/// A reqwest error among the sources of another error is behind `&`, out of reach: [`shown`] copies it.
pub fn strip_urls(error: &mut (dyn StdError + Send + Sync + 'static)) {
    if let Some(error) = error.downcast_mut::<reqwest::Error>() {
        strip(error.url_mut());
    }

    #[cfg(feature = "reqwest-middleware")]
    middleware::strip(error);
}

/// Strips `url`, if there is one.
fn strip(url: Option<&mut Url>) {
    if let Some(url) = url {
        strip_url(url);
    }
}

/// A copy of the messages of `error` and of its sources, each URL of a reqwest error among them stripped; `None`
/// when they hold no URL to strip, and `error` shows as it is.
#[must_use]
pub fn shown(error: &(dyn StdError + 'static)) -> Option<Shown> {
    let mut urls = Vec::new();

    for level in chain(error) {
        urls_of(level, &mut urls);
    }

    if urls.is_empty() {
        return None;
    }

    longest_first(&mut urls);

    let messages = chain(error)
        .map(|level| stripped(level.to_string(), &urls))
        .collect();

    Shown::chain(messages)
}

/// Puts the longest URLs first, once each: a URL that begins another, replaced first, would leave the rest of the
/// other, its query among it.
fn longest_first(urls: &mut Vec<(String, String)>) {
    urls.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.cmp(b)));
    urls.dedup();
}

/// `message`, each URL of `urls` in it replaced by what it is once stripped.
fn stripped(message: String, urls: &[(String, String)]) -> String {
    urls.iter().fold(message, |message, (url, stripped)| {
        message.replace(url, stripped)
    })
}

/// `error`, then each of its sources.
fn chain<'a>(
    error: &'a (dyn StdError + 'static),
) -> impl Iterator<Item = &'a (dyn StdError + 'static)> {
    std::iter::successors(Some(error), |&level| level.source())
}

/// Adds each URL that the reqwest errors of `error` hold, with what it is once stripped, where the two differ.
fn urls_of(error: &(dyn StdError + 'static), urls: &mut Vec<(String, String)>) {
    if let Some(error) = error.downcast_ref::<reqwest::Error>() {
        add(error.url(), urls);
    }

    #[cfg(feature = "reqwest-middleware")]
    middleware::urls_of(error, urls);
}

/// Adds `url` and what it is once stripped, where the two differ.
fn add(url: Option<&Url>, urls: &mut Vec<(String, String)>) {
    let Some(url) = url else {
        return;
    };
    let mut stripped = url.clone();

    strip_url(&mut stripped);

    if stripped != *url {
        urls.push((url.to_string(), stripped.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use super::*;

    #[test]
    fn a_stripped_url_keeps_its_origin_and_its_path() {
        let mut url =
            Url::parse("http://ana:secret@localhost:8080/api/keyed?token=k-1#top").expect("a url");

        strip_url(&mut url);

        assert_eq!(url.as_str(), "http://localhost:8080/api/keyed");
        assert_eq!(redacted(&url), url.as_str());
    }

    /// The error of a request to `url`, on a port where nothing listens.
    async fn refused(url: &str) -> reqwest::Error {
        reqwest::get(url).await.expect_err("nothing listens there")
    }

    /// An error whose message names two URLs, and whose source is a reqwest error.
    #[derive(Debug)]
    struct Fetched {
        message: String,
        source: reqwest::Error,
    }

    impl fmt::Display for Fetched {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.message)
        }
    }

    impl StdError for Fetched {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            Some(&self.source)
        }
    }

    /// The messages of `shown` and of its sources, as a log writes them.
    fn messages(shown: &Shown) -> Vec<String> {
        chain(shown).map(ToString::to_string).collect()
    }

    #[tokio::test]
    async fn a_reqwest_error_among_the_sources_is_stripped_in_the_copy() {
        let url = "http://127.0.0.1:1/today?key=s3cret";
        let error = Fetched {
            message: "the forecast failed".to_owned(),
            source: refused(url).await,
        };
        let shown = shown(&error).expect("a URL to strip");
        let messages = messages(&shown);

        assert_eq!(messages[0], "the forecast failed");
        assert!(
            messages[1].contains("http://127.0.0.1:1/today"),
            "{messages:?}"
        );
        assert!(!messages.concat().contains("s3cret"), "{messages:?}");
    }

    #[test]
    fn a_url_that_begins_another_leaves_nothing_of_the_others_query() {
        let (short, long) = (
            "http://127.0.0.1:1/today?key=s3cret",
            "http://127.0.0.1:1/today?key=s3cret&city=paris",
        );
        // In the order a chain finds them: the short one first.
        let mut urls = vec![
            (short.to_owned(), "http://127.0.0.1:1/today".to_owned()),
            (long.to_owned(), "http://127.0.0.1:1/today".to_owned()),
            (short.to_owned(), "http://127.0.0.1:1/today".to_owned()),
        ];

        longest_first(&mut urls);

        assert_eq!(urls.len(), 2, "once each");
        assert_eq!(
            stripped(format!("{short} then {long}"), &urls),
            "http://127.0.0.1:1/today then http://127.0.0.1:1/today"
        );
    }

    #[test]
    fn an_error_with_no_url_shows_as_it_is() {
        let error = std::io::Error::other("no config file");

        assert!(shown(&error).is_none());
    }
}
