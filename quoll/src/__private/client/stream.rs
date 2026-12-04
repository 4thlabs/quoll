//! The results a client reads as a stream: the body of an answer split into its items as its chunks come, server-sent
//! events or JSON Lines, each read as the JSON of an item; or the chunks themselves, as they come.

use futures_util::{StreamExt, stream};
use serde::de::DeserializeOwned;

use http::{HeaderMap, StatusCode, Version};

use super::{Shape, no_answer, read_problem, unread_body};
use crate::__private::framing::{Framing, Piece, TooLong};
use crate::__private::known::Items;
use crate::{Error, ErrorKind, Response, Route};

/// The items of `response`'s body, split by `framing` and read as the JSON of a `T`, as its chunks come: a chunk is
/// read only when the stream is asked for an item that the chunks so far do not hold.
///
/// An item that does not read as a `T` is an error of [`ErrorKind::Decode`], and the stream goes on, as it does after
/// an `event: problem` whose data is not a problem. A problem, an item longer than
/// [`ITEM_LIMIT`](crate::__private::framing::ITEM_LIMIT), and a body that cannot be read, are an error of another
/// kind, and the stream ends after it, dropping the answer and what it had of an item. Dropping the stream drops the answer too, which closes its connection.
pub(crate) fn items<T, F>(
    response: reqwest::Response,
    route: &'static Route,
    framing: F,
) -> Items<T>
where
    T: DeserializeOwned + Send + 'static,
    F: Framing,
{
    // A 204 or a 205 says there is no body: a 205's that a server sends anyway is dropped with the answer.
    let state = (!crate::no_content(response.status())).then_some((Some(response), framing));

    let items = stream::unfold(state, move |state| async move {
        let (mut response, mut framing) = state?;

        loop {
            let read = |piece, json: &[u8]| match piece {
                Piece::Item => Ok(serde_json::from_slice::<T>(json)
                    .map_err(|error| no_answer(route, NOT_AN_ITEM, ErrorKind::Decode, error))),
                Piece::Problem => problem(route, json),
            };

            match framing.next_item(read) {
                Some(Ok(Ok(item))) => return Some((item, Some((response, framing)))),
                Some(Ok(Err(problem))) => return Some((Err(problem), None)),
                Some(Err(TooLong)) => {
                    let error = no_answer(
                        route,
                        "got an item longer than the client reads",
                        ErrorKind::Body,
                        "an event or a line holds more than 1 MiB",
                    );

                    return Some((Err(error), None));
                }
                None => {}
            }

            match response.as_mut()?.chunk().await {
                Ok(Some(chunk)) => framing.push(&chunk),
                Ok(None) => {
                    response = None;
                    framing.finish();
                }
                Err(error) => {
                    let error =
                        unread_body(route, "got an answer whose body cannot be read", error);

                    return Some((Err(error), None));
                }
            }
        }
    });

    // Asked again once it has ended, the stream says so again rather than panic.
    Items::new(items.fuse())
}

/// The chunks of `response`'s body, each as the connection gave it, read only when the stream is asked for one.
///
/// A body that cannot be read is an error, and the stream ends after it, dropping the answer. Dropping the stream
/// drops the answer too, which closes its connection.
pub(crate) fn chunks(response: reqwest::Response, route: &'static Route) -> Items<Vec<u8>> {
    // A 204 or a 205 says there is no body: a 205's that a server sends anyway is dropped with the answer.
    let response = (!crate::no_content(response.status())).then_some(response);
    let chunks = stream::unfold(response, move |response| async move {
        let mut response = response?;

        loop {
            match response.chunk().await {
                // hyper may hand over an empty chunk, which says nothing to the caller.
                Ok(Some(chunk)) if chunk.is_empty() => {}
                Ok(Some(chunk)) => return Some((Ok(Vec::from(chunk)), Some(response))),
                Ok(None) => return None,
                Err(error) => {
                    let error =
                        unread_body(route, "got an answer whose body cannot be read", error);

                    return Some((Err(error), None));
                }
            }
        }
    });

    // Asked again once it has ended, the stream says so again rather than panic.
    Items::new(chunks.fuse())
}

/// What the error of an item that does not read as the route's says.
const NOT_AN_ITEM: &str = "got an item that does not read as its type";

/// The error an `event: problem` stands for, whose data is `json`: the problem's status, 500 when it names none that
/// is an error, and the problem, as an error answer gives them, with no headers, which the event has none of; and
/// `Ok` of an error of [`ErrorKind::Decode`], an item that does not read, after which the stream goes on, when its
/// data is not a problem.
fn problem<T>(route: &Route, json: &[u8]) -> Result<crate::Result<T>, Error> {
    let Some(problem) = read_problem(json) else {
        return Ok(Err(no_answer(
            route,
            "got an `event: problem` that is not a problem",
            ErrorKind::Decode,
            "its data is not a JSON object",
        )));
    };
    let status = problem
        .status()
        .filter(|status| status.is_client_error() || status.is_server_error())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);

    let message = problem.message();
    let answer = Response::from_parts(status, Version::HTTP_11, HeaderMap::new(), problem);

    Err(Error::upstream(
        status,
        Some(answer),
        Some(json.to_vec()),
        message,
    ))
}
