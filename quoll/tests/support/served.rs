//! A router served by a `server::Builder` that a test stops, for the tests of how a server ends.

use std::io;
use std::net::SocketAddr;

use quoll::server;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::bound::bound;

/// Serves `router` with `builder` on a free port of 127.0.0.1, on a task: its address, the sender that stops it, and
/// the task, which ends with what `serve_on` returned. The sender dropped is a stop too.
pub(crate) async fn served(
    builder: server::Builder,
    router: axum::Router,
) -> (SocketAddr, oneshot::Sender<()>, JoinHandle<io::Result<()>>) {
    let (listener, address) = bound().await;
    let (stop, stopped) = oneshot::channel::<()>();
    let builder = builder.shutdown(async move {
        let _ = stopped.await;
    });

    (
        address,
        stop,
        tokio::spawn(builder.serve_on(listener, router)),
    )
}
