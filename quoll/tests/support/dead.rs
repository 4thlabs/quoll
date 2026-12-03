//! A URL where nothing answers, for the tests of a call that fails before any answer.

use tokio::net::TcpListener;

/// A URL where nothing answers: a port kept bound, whose every connection is closed at once, with no response. A port
/// freed instead could be taken by another test, which would answer.
pub(crate) async fn dead_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port of 127.0.0.1 is free");
    let address = listener
        .local_addr()
        .expect("a bound listener has an address");

    tokio::spawn(async move {
        while let Ok((connection, _)) = listener.accept().await {
            drop(connection);
        }
    });

    format!("http://{address}")
}
