//! The head of a request or of an answer, read on raw TCP.

use tokio::io::{AsyncRead, AsyncReadExt};

/// Reads the head of a request or of an answer on `stream`, up to and with its blank line: its bytes, or `None` when
/// the stream ends or fails first.
///
/// It reads one byte at a time, so that what follows the head, a body or the next request, stays unread.
pub(crate) async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0; 1];

    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte).await {
            Ok(1) => head.push(byte[0]),
            _ => return None,
        }
    }

    Some(head)
}
