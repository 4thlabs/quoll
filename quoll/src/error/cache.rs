//! The error of a value that `quoll-cache` could not load, as a handler returns it with `?`.

use http::StatusCode;

use super::Error;

/// A cached value that could not be read: the `quoll::Error` its load gave, when it was one, else a 502 that says
/// why, so that a handler writes `self.forecasts.get(city).await?`.
///
/// ```
/// use quoll_cache::Cache;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let note: Cache<String, i64> = Cache::builder()
///     .build(|(), id: i64| async move { Err::<String, _>(quoll::Error::not_found(format!("no note {id}"))) });
/// let error = quoll::Error::from(note.get(7).await.unwrap_err());
///
/// assert_eq!(error.status(), Some(http::StatusCode::NOT_FOUND));
/// # }
/// ```
impl From<quoll_cache::Error> for Error {
    fn from(error: quoll_cache::Error) -> Self {
        match error.downcast_ref::<Error>() {
            Some(error) => error.clone(),
            None => Error::new(StatusCode::BAD_GATEWAY, error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use quoll_cache::Cache;

    use super::*;

    #[tokio::test]
    async fn the_error_of_the_load_goes_up_as_it_was() {
        let note: Cache<String> = Cache::builder().build(|(), _| async {
            Err::<String, _>(Error::not_found("no such note").with_header("x-note", "7"))
        });
        let error = Error::from(note.get().await.unwrap_err());

        assert_eq!(error.status(), Some(StatusCode::NOT_FOUND));
        assert_eq!(error.to_string(), "no such note (404)");
        assert_eq!(
            error.headers().get("x-note").map(|id| id.as_bytes()),
            Some(&b"7"[..])
        );
    }

    #[tokio::test]
    async fn another_error_is_a_502_that_says_why() {
        let note: Cache<String> = Cache::builder().build(|(), _| async {
            Err::<String, _>(std::io::Error::other("the database is down"))
        });
        let error = Error::from(note.get().await.unwrap_err());

        assert_eq!(error.status(), Some(StatusCode::BAD_GATEWAY));
        assert_eq!(error.to_string(), "the database is down (502)");
    }

    #[tokio::test]
    async fn a_panic_is_a_502() {
        let note: Cache<String> = Cache::builder().build(|(), _| async {
            panic!("the load broke");
            #[expect(unreachable_code, reason = "the type of the load's result")]
            Ok::<String, String>(String::new())
        });
        let error = Error::from(note.get().await.unwrap_err());

        assert_eq!(error.status(), Some(StatusCode::BAD_GATEWAY));
    }

    #[test]
    fn a_clone_shares_the_source() {
        let error = Error::internal(std::io::Error::other("disk full"));
        let clone = error.clone();

        assert_eq!(clone.status(), error.status());
        assert_eq!(
            std::error::Error::source(&clone).map(ToString::to_string),
            Some("disk full".to_owned())
        );
    }
}
