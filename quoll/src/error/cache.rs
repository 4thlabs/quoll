//! The error of a value that `quoll-cache` could not load, as a handler returns it with `?`.

use http::StatusCode;

use super::Error;

/// A cached value that could not be read: the `quoll::Error` its load gave, when it was one, with its status and its
/// text, so that a handler writes `self.forecasts.get(city).await?`.
///
/// Any other error, or a panic, is a failure of the server's own, as [`Error::internal`] is, answered 502: the server
/// logs it, with its sources, and never sends it. The caller sees the status alone, as the load's error may hold a
/// URL, a key or a query that is not the caller's to read. quoll-cache kept that error as quoll keeps every error from
/// outside, by the rule of [`Error::internal`]: each URL written in its text or its sources shows without its
/// credentials, its query and its fragment, whatever its type, in every build.
///
/// The error of an api with `#[error(F)]`, a `quoll::Error<F>`, is not a `quoll::Error`: a load that returns one
/// converts it with `.map_err(<quoll::Error>::from)`, so that it keeps its status, its headers and its text, as `?`
/// does outside a cache. The brackets name the `quoll::Error` of problems, which a load's error type does not say.
/// Unconverted, it is a 502 that is logged, and whose text is never sent.
///
/// ```
/// use http::StatusCode;
/// use quoll_cache::Cache;
///
/// /// The error shape of another API, as its contract says with `#[error(Refusal)]`.
/// #[derive(Debug, serde::Deserialize)]
/// struct Refusal {
///     message: String,
/// }
///
/// impl std::fmt::Display for Refusal {
///     fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
///         f.write_str(&self.message)
///     }
/// }
///
/// /// The call of that API's client.
/// async fn readme() -> Result<String, quoll::Error<Refusal>> {
///     Err(quoll::Error::answered(StatusCode::NOT_FOUND, Refusal { message: "no such repo".into() }))
/// }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let repo: Cache<String> =
///     Cache::builder().build(|(), _| async { readme().await.map_err(<quoll::Error>::from) });
/// let error = quoll::Error::from(repo.get().await.unwrap_err());
///
/// assert_eq!(error.status(), Some(StatusCode::NOT_FOUND));
/// # }
/// ```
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
        match innermost(&error).downcast_ref::<Error>() {
            Some(error) => error.clone(),
            // quoll-cache stripped its URLs when it made it.
            None => Error::internal_of(StatusCode::BAD_GATEWAY, Box::new(error)),
        }
    }
}

/// The error of the load that failed first: a load that passes on another cache's error with `?` holds that error.
fn innermost(error: &quoll_cache::Error) -> &quoll_cache::Error {
    let mut error = error;

    while let Some(inner) = error.downcast_ref::<quoll_cache::Error>() {
        error = inner;
    }

    error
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
        assert!(
            log.contains("GET https://sky.example/today failed"),
            "the cause is logged, its URL without its query: {log}"
        );
        assert!(!log.contains("s3cret"), "{log}");
        assert!(
            log.contains("connection refused"),
            "with its sources: {log}"
        );
    }

    /// The URLs of reqwest's errors, stripped from the text of the errors that quoll and quoll-cache keep: in a server
    /// without `client` too.
    mod urls {
        use super::*;

        #[tokio::test]
        async fn a_reqwest_error_is_logged_without_its_query() {
            let url = "http://127.0.0.1:1/today?city=paris&key=s3cret";
            let direct: Cache<String> = Cache::builder()
                .build(move |(), _| async move { reqwest::get(url).await?.text().await });
            let chained: Cache<String> = Cache::builder().build(move |(), _| async move {
                let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new()).build();

                client
                    .get(url)
                    .send()
                    .await?
                    .text()
                    .await
                    .map_err(reqwest_middleware::Error::from)
            });

            for error in [direct.get().await, chained.get().await] {
                let error = Error::from(error.unwrap_err());
                let (log, response) = logged_by(|| error.into_response());

                assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
                assert!(log.contains("http://127.0.0.1:1/today"), "{log}");
                assert!(
                    !log.contains("s3cret") && !log.contains("city=paris"),
                    "{log}"
                );
            }
        }

        /// A page's error that wraps the error of the cache it read, and shows it in its message or not.
        #[derive(Debug)]
        struct Page {
            cause: quoll_cache::Error,
            shows_it: bool,
        }

        impl std::fmt::Display for Page {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self.shows_it {
                    true => write!(f, "the page failed: {}", self.cause),
                    false => f.write_str("the page failed"),
                }
            }
        }

        impl std::error::Error for Page {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.cause)
            }
        }

        #[tokio::test]
        async fn a_reqwest_error_read_through_another_cache_is_logged_without_its_query() {
            let url = "http://127.0.0.1:1/today?city=paris&key=s3cret";
            let forecast: Cache<String> = Cache::builder()
                .build(move |(), _| async move { reqwest::get(url).await?.text().await });
            let pages = Cache::builder().source(&forecast);
            let passed_on: Cache<String> =
                pages.build(|forecast: Cache<String>, _| async move { forecast.get().await });
            let shown: Cache<String> = pages.build(|forecast: Cache<String>, _| async move {
                forecast.get().await.map_err(|cause| Page {
                    cause,
                    shows_it: true,
                })
            });
            let quiet: Cache<String> = pages.build(|forecast: Cache<String>, _| async move {
                forecast.get().await.map_err(|cause| Page {
                    cause,
                    shows_it: false,
                })
            });
            let internal: Cache<String> = pages.build(|forecast: Cache<String>, _| async move {
                forecast.get().await.map_err(Error::internal)
            });

            for (case, cache, status) in [
                ("passed on", passed_on, StatusCode::BAD_GATEWAY),
                ("shown", shown, StatusCode::BAD_GATEWAY),
                ("quiet", quiet, StatusCode::BAD_GATEWAY),
                ("internal", internal, StatusCode::INTERNAL_SERVER_ERROR),
            ] {
                let error = Error::from(cache.get().await.unwrap_err());
                let (log, response) = logged_by(|| error.into_response());

                assert_eq!(response.status(), status, "{case}");
                assert!(
                    log.contains("http://127.0.0.1:1/today"),
                    "{case}, with the cause: {log}"
                );
                assert!(
                    !log.contains("s3cret") && !log.contains("city=paris"),
                    "{case}: {log}"
                );
            }
        }

        /// An app's error that holds a reqwest error as its source.
        #[derive(Debug)]
        struct Fetch(reqwest::Error);

        impl std::fmt::Display for Fetch {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("the forecast failed")
            }
        }

        impl std::error::Error for Fetch {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }

        async fn fetched_anyhow(url: &str) -> anyhow::Result<String> {
            Ok(reqwest::get(url).await?.text().await?)
        }

        #[tokio::test]
        async fn a_reqwest_error_in_anyhow_is_logged_without_its_query() {
            let url = "http://127.0.0.1:1/today?city=paris&key=s3cret";
            let forecast: Cache<String> = Cache::builder().build(move |(), _| fetched_anyhow(url));
            let cached = Error::from(forecast.get().await.unwrap_err());
            let internal = Error::internal(fetched_anyhow(url).await.unwrap_err());

            for (case, error) in [("internal", internal), ("cached", cached)] {
                let (log, _) = logged_by(|| error.into_response());

                assert!(log.contains("http://127.0.0.1:1/today"), "{case}: {log}");
                assert!(!log.contains("s3cret"), "{case}: {log}");
            }
        }

        #[tokio::test]
        async fn an_internal_error_logs_a_reqwest_source_without_its_query() {
            let url = "http://127.0.0.1:1/today?city=paris&key=s3cret";
            let fetched = reqwest::get(url).await.unwrap_err();
            let error = Error::internal(Fetch(fetched));
            let (log, _) = logged_by(|| error.into_response());

            assert!(log.contains("the forecast failed"), "{log}");
            assert!(
                log.contains("http://127.0.0.1:1/today"),
                "its source: {log}"
            );
            assert!(!log.contains("s3cret"), "{log}");
        }

        #[tokio::test]
        async fn an_internal_error_given_by_a_load_logs_a_reqwest_source_without_its_query() {
            let url = "http://127.0.0.1:1/today?city=paris&key=s3cret";
            // The quoll::Error goes up as it was: cloned, its source the one `Error::internal` made.
            let forecast: Cache<String> = Cache::builder().build(move |(), _| async move {
                let fetched = reqwest::get(url).await.map_err(Fetch);

                Ok::<_, Error>(
                    fetched
                        .map_err(Error::internal)?
                        .text()
                        .await
                        .unwrap_or_default(),
                )
            });
            let error = Error::from(forecast.get().await.unwrap_err());
            let (log, response) = logged_by(|| error.into_response());

            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert!(
                log.contains("http://127.0.0.1:1/today"),
                "its source: {log}"
            );
            assert!(!log.contains("s3cret"), "{log}");
        }
    }

    /// The error shape of an api with `#[error(GitHubError)]`.
    #[derive(Debug, serde::Deserialize)]
    struct GitHubError {
        message: String,
    }

    impl std::fmt::Display for GitHubError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.message)
        }
    }

    /// What a client of that api gives for a private repository.
    async fn fetch_repo() -> Result<String, Error<GitHubError>> {
        Err(private_repo())
    }

    /// The error of that api for a private repository.
    fn private_repo() -> Error<GitHubError> {
        let message = "the repository secret-repo is private".to_owned();

        Error::answered(StatusCode::NOT_FOUND, GitHubError { message })
            .with_header("x-github-request-id", "7")
    }

    #[tokio::test]
    async fn an_error_of_another_shape_converted_in_the_load_keeps_its_status() {
        let repo: Cache<String> =
            Cache::builder().build(|(), _| async { fetch_repo().await.map_err(<Error>::from) });
        let error = <Error>::from(repo.get().await.unwrap_err());
        let outside = <Error>::from(private_repo());

        assert_eq!(error.status(), Some(StatusCode::NOT_FOUND));
        assert_eq!(error.to_string(), outside.to_string());
        assert_eq!(
            error
                .headers()
                .get("x-github-request-id")
                .map(|id| id.as_bytes()),
            Some(&b"7"[..])
        );
    }

    #[tokio::test]
    async fn an_error_of_another_shape_left_as_it_is_is_a_502_never_sent() {
        let repo: Cache<String> = Cache::builder().build(|(), _| fetch_repo());
        let error = <Error>::from(repo.get().await.unwrap_err());

        assert_eq!(error.status(), Some(StatusCode::BAD_GATEWAY));

        let (log, response) = logged_by(|| error.into_response());
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();

        assert!(!String::from_utf8_lossy(&body).contains("secret-repo"));
        assert!(log.contains("secret-repo"), "logged: {log}");
    }

    #[tokio::test]
    async fn the_error_of_a_load_passed_on_by_another_cache_keeps_its_status() {
        let note: Cache<String> = Cache::builder()
            .build(|(), _| async { Err::<String, _>(Error::not_found("no such note")) });
        let title: Cache<String> =
            Cache::builder()
                .source(&note)
                .build(|note: Cache<String>, _| async move {
                    let text = note.get().await?;

                    Ok::<_, quoll_cache::Error>(text.to_uppercase())
                });
        let error = <Error>::from(title.get().await.unwrap_err());

        assert_eq!(error.status(), Some(StatusCode::NOT_FOUND));
        assert_eq!(error.to_string(), "no such note (404)");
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
