//! The URLs of an error that is shared, as the error of a cached load is: stripped from a copy of its messages.

use std::error::Error as StdError;
use std::fmt;

use reqwest::Url;

use super::strip;

/// [`stripped_copy`] of the error of a cached load, `error`. It shows the error of the load that failed, `load`, its
/// message and its sources, but hides its type, which holds the reqwest error when there is one.
pub(crate) fn stripped_load_error(
    error: &quoll_cache::Error,
    load: &quoll_cache::Error,
) -> Option<Box<dyn StdError + Send + Sync>> {
    let hidden = load
        .downcast_ref::<reqwest::Error>()
        .map(|hidden| hidden as &(dyn StdError + 'static))
        .or_else(|| {
            load.downcast_ref::<reqwest_middleware::Error>()
                .map(|hidden| hidden as &(dyn StdError + 'static))
        });

    stripped_copy(error, hidden)
}

/// A copy of the messages of `error` and of its sources, each URL of a reqwest error among them without its
/// credentials, its query and its fragment; `None` when they hold no such URL, and `error` serves as it is.
///
/// It is for an error that is shared, which cannot be changed in place as [`strip_urls`](super::strip_urls) does: the
/// error of a cached load, which each of its readers holds. `hidden` is the error that `error` stands for, when `error`
/// shows that error's message and its sources but hides its type: a reqwest error there is found too. The copy keeps
/// the text of each message alone, not its type.
fn stripped_copy(
    error: &(dyn StdError + 'static),
    hidden: Option<&(dyn StdError + 'static)>,
) -> Option<Box<dyn StdError + Send + Sync>> {
    let mut urls = Vec::new();

    for level in hidden.into_iter().chain(chain(error)) {
        urls_of(level, &mut urls);
    }

    if urls.is_empty() {
        return None;
    }

    // The longest first: a URL that begins another would leave the rest of the other, its query among it.
    urls.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.cmp(b)));
    urls.dedup();

    let messages: Vec<String> = chain(error)
        .map(|level| {
            urls.iter()
                .fold(level.to_string(), |message, (url, stripped)| {
                    message.replace(url, stripped)
                })
        })
        .collect();
    let copy = messages.into_iter().rev().fold(None, |source, message| {
        Some(Box::new(Copied { message, source }))
    })?;

    Some(copy)
}

/// `error`, then each of its sources.
fn chain<'a>(
    error: &'a (dyn StdError + 'static),
) -> impl Iterator<Item = &'a (dyn StdError + 'static)> {
    std::iter::successors(Some(error), |&level| level.source())
}

/// Adds each URL that the reqwest errors of `error` hold, with what it is once stripped, where the two differ.
fn urls_of(error: &(dyn StdError + 'static), urls: &mut Vec<(String, String)>) {
    let mut add = |url: Option<&Url>| {
        let Some(url) = url else {
            return;
        };
        let mut stripped = url.clone();

        strip(Some(&mut stripped));

        if stripped != *url {
            urls.push((url.to_string(), stripped.to_string()));
        }
    };

    if let Some(error) = error.downcast_ref::<reqwest::Error>() {
        add(error.url());
    } else if let Some(error) = error.downcast_ref::<reqwest_middleware::Error>() {
        match error {
            reqwest_middleware::Error::Reqwest(error) => add(error.url()),
            reqwest_middleware::Error::Middleware(error) => {
                for level in error.chain() {
                    urls_of(level, urls);
                }
            }
        }
    }
}

/// The messages of an error and of its sources, copied: the source of each is the next.
#[derive(Debug)]
struct Copied {
    message: String,
    source: Option<Box<Copied>>,
}

impl fmt::Display for Copied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl StdError for Copied {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The error of a request to `url`, on a port where nothing listens.
    async fn refused(url: &str) -> reqwest::Error {
        reqwest::get(url).await.expect_err("nothing listens there")
    }

    /// An error whose message names two URLs, the second of which is its source's.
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

    #[tokio::test]
    async fn a_url_that_begins_another_leaves_nothing_of_the_others_query() {
        let short = "http://127.0.0.1:1/today?key=s3cret";
        let long = "http://127.0.0.1:1/today?key=s3cret&city=paris";
        let error = Fetched {
            message: format!("{short} then {long}"),
            source: refused(long).await,
        };
        let hidden = refused(short).await;
        let copy = stripped_copy(&error, Some(&hidden)).expect("its URLs hold a query");
        let message = copy.to_string();

        assert_eq!(
            message,
            "http://127.0.0.1:1/today then http://127.0.0.1:1/today"
        );
        assert!(!message.contains("city=paris"));
    }
}
