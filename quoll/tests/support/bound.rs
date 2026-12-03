//! A listener on a free port, for a test that serves on it.

use std::net::SocketAddr;

use tokio::net::TcpListener;

/// A listener on a free port of 127.0.0.1, and its address.
pub(crate) async fn bound() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port of 127.0.0.1 is free");
    let address = listener
        .local_addr()
        .expect("a bound listener has an address");

    (listener, address)
}
