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

        #[cfg(browser)]
        browser::userinfo_as_basic(&mut built);
        #[cfg(browser)]
        let asked = built.url().clone();

        let answered = http.execute_with_extensions(built, &mut extensions).await;

        #[cfg(not(browser))]
        return answered;

        #[cfg(browser)]
        return answered.map(|answered| Answered::new(answered, &asked));
    };

    #[cfg(not(browser))]
    return sent;

    #[cfg(browser)]
    return send_wrapper::SendWrapper::new(sent);
}

/// The browser's answer, with its body as the chunks it gives.
#[cfg(browser)]
mod browser {
    use std::pin::Pin;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use bytes::Bytes;
    use futures_core::Stream;
    use futures_util::StreamExt;
    use http::HeaderValue;
    use http::header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH};
    use http::{HeaderMap, StatusCode, Version};
    use percent_encoding::percent_decode_str;
    use reqwest::Url;
    use send_wrapper::SendWrapper;

    /// Moves the user and the password of the request's URL into `Authorization: Basic`, as reqwest's native client
    /// does when it builds a request, before every middleware. A browser refuses to fetch a URL that holds them, with
    /// an error whose text is the whole URL, the password and the key of a query scheme in it, which the error's URL
    /// does not hold, so that quoll could not take them back out.
    pub(super) fn userinfo_as_basic(request: &mut reqwest::Request) {
        let url = request.url_mut();
        let user = percent_decode_str(url.username())
            .decode_utf8_lossy()
            .into_owned();
        let password = url.password().map(|password| {
            percent_decode_str(password)
                .decode_utf8_lossy()
                .into_owned()
        });

        if user.is_empty() && password.is_none() {
            return;
        }

        // A URL with a user has a host, so that neither can fail.
        let _ = url.set_username("");
        let _ = url.set_password(None);

        let encoded = STANDARD.encode(format!("{user}:{}", password.unwrap_or_default()));
        let Ok(mut basic) = HeaderValue::try_from(format!("Basic {encoded}")) else {
            return;
        };

        basic.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, basic);
    }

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
        /// Whether the answer is of the URL asked, its query aside: no redirect led to it.
        direct: bool,
        body: SendWrapper<Chunks>,
    }

    impl Answered {
        /// The browser's answer to a request of `asked`, the URL before the chain. Its query is left aside, which a
        /// middleware may add to, as `key` does: a redirect changes the origin or the path.
        pub(super) fn new(response: reqwest::Response, asked: &Url) -> Self {
            let url = response.url().clone();
            let direct = url.origin() == asked.origin() && url.path() == asked.path();

            Self {
                status: response.status(),
                headers: response.headers().clone(),
                url,
                direct,
                body: SendWrapper::new(Box::pin(response.bytes_stream())),
            }
        }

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
        /// page's own origin, that no redirect led to, with no `Content-Encoding`. The browser decodes a compressed
        /// body, whose length is then not the header's; and an answer of another origin, or one that a redirect may
        /// have led through another origin, shows its `Content-Length` to the page, but hides its `Content-Encoding`
        /// unless the server exposes it, so that its length is never known to be the body's.
        pub(crate) fn content_length(&self) -> Option<u64> {
            if !self.direct
                || self.headers.contains_key(CONTENT_ENCODING)
                || !of_the_page(&self.url)
            {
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
