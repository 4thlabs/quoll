//! The error of a value that `quoll-cache` could not load, as a handler returns it with `?`.

use http::StatusCode;

use super::Error;

/// A cached value that could not be read: the `quoll::Error` its load gave, when it was one, with its status and its
/// text, so that a handler writes `self.forecasts.get(city).await?`.
///
/// Any other error, or a panic, is a failure of the server's own, as [`Error::internal`] is, answered 502: the server
/// logs it, with its sources, and never sends it. The caller sees the status alone, as the load's error may hold a
/// URL, a key or a query that is not the caller's to read.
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
            None => Error::internal_of(StatusCode::BAD_GATEWAY, Box::new(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse;
    use quoll_cache::Cache;

    use super::*;
    use crate::__private::server::logged_by;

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

    /// An error with a cause, as a client's error is.
    #[derive(Debug)]
    struct Unreachable(std::io::Error);

    impl std::fmt::Display for Unreachable {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("GET https://sky.example/today?city=paris&key=s3cret failed")
        }
    }

    impl std::error::Error for Unreachable {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[tokio::test]
    async fn another_error_is_a_502_logged_and_never_sent() {
        let forecast: Cache<String> = Cache::builder().build(|(), _| async {
            Err::<String, _>(Unreachable(std::io::Error::other("connection refused")))
        });
        let error = Error::from(forecast.get().await.unwrap_err());

        assert_eq!(error.status(), Some(StatusCode::BAD_GATEWAY));

        let (log, response) = logged_by(|| error.into_response());
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();

        assert!(
            !String::from_utf8_lossy(&body).contains("s3cret"),
            "the key of the load's URL is not sent"
        );

        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(
            problem,
            serde_json::json!({ "type": "about:blank", "title": "Bad Gateway", "status": 502 })
        );
        assert!(log.contains("key=s3cret"), "the cause is logged: {log}");
        assert!(
            log.contains("connection refused"),
            "with its sources: {log}"
        );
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
