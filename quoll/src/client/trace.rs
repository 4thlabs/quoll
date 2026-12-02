//! A tracing span around each call, on reqwest-tracing.

use std::error::Error as StdError;

use http::Extensions;
use reqwest::{Request, Response};
use reqwest_middleware::Middleware;
use reqwest_tracing::{
    ERROR_CAUSE_CHAIN, ERROR_MESSAGE, OTEL_STATUS_CODE, ReqwestOtelSpanBackend, TracingMiddleware,
    default_on_request_success, default_span_name, reqwest_otel_span,
};
use tracing::Span;

use super::{Helper, Rank};
use crate::{ErrorKind, Route};

/// Opens a tracing span around each call, named by its operation.
///
/// The span is `HTTP request`, with the fields of OpenTelemetry's conventions, as reqwest-tracing writes them:
/// `otel.name` is the operation id, `notes_get`, which an OpenTelemetry layer names the span by, and `operation_id` and
/// `group` say it too. A request that did not come from the client of a contract is named by its method.
///
/// The span records the status of the answer, or the error of a call that got none, and the
/// [kind](crate::ErrorKind) of a failure in `error.type`, as OpenTelemetry's conventions name it: the code of an
/// error status, `404`, or `connect`, `timeout`... A reqwest error of a status that a middleware fails the call with
/// is `middleware`, with no status code: nothing says which client's answer it was. Added first, it is one span around
/// the whole call, its attempts and its redirects.
///
/// A failure's message and the messages of its sources are recorded as they came, in `error.message` and
/// `error.cause_chain`. They hold no key of a query scheme: [`key`](super::key) takes it back out, unless a middleware
/// after `key` wraps the reqwest error in a type of its own. Any other secret in them, the app's own key in a URL, is
/// taken out of the logs by [`log::Scrubbed`](crate::log::Scrubbed), which the fmt layer writes through. A layer that
/// exports the span, an OpenTelemetry exporter among them, sends the fields past it: what it exports is the app's to
/// redact, in its pipeline.
///
/// ```no_run
/// # use quoll::client;
/// let http = client::builder()
///     .with(client::trace())
///     .build_http()?;
/// # Ok::<(), quoll::Error>(())
/// ```
pub fn trace() -> impl Middleware {
    Helper::new(Rank::Trace, TracingMiddleware::<Operation>::new())
}

/// The field of OpenTelemetry's conventions that says the kind of a call's failure, as
/// [`ErrorKind::as_str`](crate::ErrorKind::as_str) writes it: `connect`, `timeout`...
const ERROR_TYPE: &str = "error.type";

/// The span of a call, named by its operation.
struct Operation;

impl ReqwestOtelSpanBackend for Operation {
    fn on_request_start(request: &Request, extensions: &mut Extensions) -> Span {
        let Some(route) = extensions.get::<Route>() else {
            let name = default_span_name(request, extensions);

            return reqwest_otel_span!(name = name, request, "error.type" = tracing::field::Empty);
        };

        reqwest_otel_span!(
            name = route.operation_id(),
            request,
            operation_id = route.operation_id(),
            group = route.group(),
            "error.type" = tracing::field::Empty,
        )
    }

    fn on_request_end(
        span: &Span,
        outcome: &reqwest_middleware::Result<Response>,
        _: &mut Extensions,
    ) {
        match outcome {
            Ok(response) => {
                default_on_request_success(span, response);

                // OpenTelemetry's conventions: the code of an error status, as a client span counts 4xx and 5xx.
                let status = response.status();

                if status.is_client_error() || status.is_server_error() {
                    span.record(ERROR_TYPE, ErrorKind::Status(status).as_str());
                }
            }
            Err(error) => {
                let (message, chain) = messages(error);

                span.record(OTEL_STATUS_CODE, "ERROR");
                span.record(
                    ERROR_TYPE,
                    crate::__private::client::kind_of(error).as_str(),
                );
                span.record(ERROR_MESSAGE, message.as_str());
                span.record(ERROR_CAUSE_CHAIN, chain.as_str());
            }
        }
    }
}

/// The message of `error`, and the messages of it and of each error it comes from joined with `: `, as they came.
fn messages(error: &reqwest_middleware::Error) -> (String, String) {
    let mut chain = Vec::new();
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);

    while let Some(error) = current {
        chain.push(error.to_string());
        current = error.source();
    }

    let message = chain.first().cloned().unwrap_or_default();

    (message, chain.join(": "))
}
