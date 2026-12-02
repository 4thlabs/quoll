//! The errors of a reqwest-middleware chain, which keeps a middleware's own error in `anyhow`, reached by its type.

use std::error::Error as StdError;

use super::add;

/// Strips the URL of `error` in place, when it is a middleware chain's.
pub(super) fn strip(error: &mut (dyn StdError + Send + Sync + 'static)) {
    if let Some(error) = error.downcast_mut::<reqwest_middleware::Error>() {
        strip_chain(error);
    }
}

fn strip_chain(error: &mut reqwest_middleware::Error) {
    let error = match error {
        reqwest_middleware::Error::Reqwest(error) => return super::strip(error.url_mut()),
        reqwest_middleware::Error::Middleware(error) => error,
    };

    if let Some(error) = error.downcast_mut::<reqwest::Error>() {
        super::strip(error.url_mut());
    } else if let Some(error) = error.downcast_mut::<reqwest_middleware::Error>() {
        strip_chain(error);
    }
}

/// Adds each URL that `error` holds, when it is a middleware chain's, with what it is once stripped.
pub(super) fn urls_of(error: &(dyn StdError + 'static), urls: &mut Vec<(String, String)>) {
    let Some(error) = error.downcast_ref::<reqwest_middleware::Error>() else {
        return;
    };

    match error {
        reqwest_middleware::Error::Reqwest(error) => add(error.url(), urls),
        reqwest_middleware::Error::Middleware(error) => {
            for level in error.chain() {
                super::urls_of(level, urls);
            }
        }
    }
}
