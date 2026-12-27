//! The sending of a request of a contract, and its answer: reqwest's natively; on wasm32, the browser's, wrapped where
//! it enters, so that the futures of the client stay `Send`.
//!
//! What the browser gives is not `Send`: the fetch, and the body of its answer. Each is wrapped in a `SendWrapper`,
//! which panics when it is polled or dropped on another thread than the one that made it. That never happens in a
//! page: without wasm threads, it has one thread, which polls and drops every future it runs.

use std::future::Future;
use std::mem;
use std::time::Duration;

use reqwest_middleware::RequestBuilder;

use crate::client::time;

#[cfg(browser)]
pub(crate) use browser::Answered;

/// The answer of a request: reqwest's.
#[cfg(not(browser))]
pub(crate) type Answered = reqwest::Response;

/// Sends `request` through its chain, as reqwest-middleware's own `send` does, with a deadline of `timeout`, when it
/// has one: from when it leaves to the end of its answer's body, as reqwest's `timeout` gives it.
pub(crate) fn send(
    mut request: RequestBuilder,
    timeout: Option<Duration>,
) -> impl Future<Output = reqwest_middleware::Result<Answered>> + Send {
    let mut extensions = mem::take(request.extensions());
    let (http, built) = request.build_split();
    let sent = async move {
        let mut built = built?;

        if let Some(timeout) = timeout {
            *built.timeout_mut() = Some(time::request_deadline(timeout));
        }

        http.execute_with_extensions(built, &mut extensions).await
    };

    #[cfg(not(browser))]
    return sent;

    #[cfg(browser)]
    return send_wrapper::SendWrapper::new(async move { sent.await.map(Answered::from) });
}

/// The browser's answer, with its body as the chunks it gives.
#[cfg(browser)]
mod browser {
    use std::pin::Pin;

    use bytes::Bytes;
    use futures_core::Stream;
    use futures_util::StreamExt;
    use http::header::{CONTENT_ENCODING, CONTENT_LENGTH};
    use http::{HeaderMap, StatusCode, Version};
    use reqwest::Url;
    use send_wrapper::SendWrapper;

    /// Whether `url` has the origin of the page, the `origin` of its global object, which a window and a worker both
    /// have.
    fn of_the_page(url: &Url) -> bool {
        let origin = js_sys::Reflect::get(&js_sys::global(), &js_sys::JsString::from("origin"))
            .ok()
            .and_then(|origin| origin.as_string());

        origin.is_some_and(|origin| origin == url.origin().ascii_serialization())
    }

    /// The chunks of a body, as the browser reads them.
    type Chunks = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>>>>;

    /// An answer of the browser's: its head, and its body, which holds the fetch, aborted once it is dropped.
    pub(crate) struct Answered {
        status: StatusCode,
        headers: HeaderMap,
        url: Url,
        body: SendWrapper<Chunks>,
    }

    impl From<reqwest::Response> for Answered {
        fn from(response: reqwest::Response) -> Self {
            Self {
                status: response.status(),
                headers: response.headers().clone(),
                url: response.url().clone(),
                body: SendWrapper::new(Box::pin(response.bytes_stream())),
            }
        }
    }

    impl Answered {
        pub(crate) fn status(&self) -> StatusCode {
            self.status
        }

        /// The browser does not say the version: an answer is read as HTTP/1.1's, which has every feature quoll reads.
        pub(crate) fn version(&self) -> Version {
            Version::HTTP_11
        }

        pub(crate) fn headers(&self) -> &HeaderMap {
            &self.headers
        }

        pub(crate) fn url(&self) -> &Url {
            &self.url
        }

        /// The `Content-Length` of the answer, when it is the length of the body the browser gives: an answer of the
        /// page's own origin, with no `Content-Encoding`. The browser decodes a compressed body, whose length is then
        /// not the header's; and an answer of another origin shows its `Content-Length` to the page, but hides its
        /// `Content-Encoding` unless the server exposes it, so that its length is never known to be the body's.
        pub(crate) fn content_length(&self) -> Option<u64> {
            if self.headers.contains_key(CONTENT_ENCODING) || !of_the_page(&self.url) {
                return None;
            }

            self.headers
                .get(CONTENT_LENGTH)?
                .to_str()
                .ok()?
                .parse()
                .ok()
        }

        /// The next chunk of the body, or `None` at its end.
        pub(crate) async fn chunk(&mut self) -> reqwest::Result<Option<Bytes>> {
            self.body.next().await.transpose()
        }

        /// The whole body.
        pub(crate) async fn bytes(mut self) -> reqwest::Result<Bytes> {
            let mut body = Vec::new();

            while let Some(chunk) = self.chunk().await? {
                body.extend_from_slice(&chunk);
            }

            Ok(body.into())
        }
    }
}
