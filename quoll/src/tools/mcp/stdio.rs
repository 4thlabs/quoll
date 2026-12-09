//! [`Tools::stdio`]: the tools served as MCP on the process's stdin and stdout, for the agent that runs it as a child
//! process, each call made as the one caller the app gives.

use std::future::Future;
use std::io;

use http::request::Parts;
use rmcp::ServiceExt;
use rmcp::service::{QuitReason, ServerInitializeError};
use rmcp::transport::stdio_pipes;

use super::Bridge;
use crate::tools::Tools;

impl Tools {
    /// Serves the exposed tools as MCP on stdin and stdout, until stdin closes: the server of an agent that runs the
    /// app's own command line as a child process, and that alone reaches it, through its pipes.
    ///
    /// Each `tools/call` is made as `caller`, as [`call`](Self::call) makes it: the head of a request that holds the
    /// user's credentials, as an empty request's head with their `Authorization`. The route's own authentication
    /// reads it, and a route it cannot reach answers its 401 or its 403 as an error of the tool, and the server goes
    /// on. Build `caller` for the session: a head kept after its request keeps its deadline, which has passed, and
    /// every call would answer a 503.
    ///
    /// The rest is the same as on [`mcp`](Self::mcp): `initialize` gives the document's `info.description` as its
    /// `instructions`, `tools/list` the same tools with the same hints, a stream tool sends a progress notification
    /// per item and stops at its window, a call the client cancels ends, and an unknown tool is the error `-32602`.
    /// What only HTTP has does not apply: the `Origin` check of [`allowed_origins`](Self::allowed_origins), the 401
    /// that starts a client's sign-in, the metadata of RFC 9728 and the challenge in a result's `_meta`. Out of a
    /// request, a tool that is no stream has no end, as
    /// [the time bound of a call](crate::tools#the-time-bound-of-a-call) says: a client that gives up on a call
    /// cancels it.
    ///
    /// stdout carries the protocol alone while the future runs: nothing else of the process may write there, and its
    /// logs go to stderr, as `tracing_subscriber::fmt().with_writer(std::io::stderr)` writes them.
    ///
    /// ```no_run
    /// use quoll::tools::Tools;
    ///
    /// quoll::api! {
    ///     pub api Api = "/api";
    ///
    ///     pub group Health {
    ///         /// Whether the server answers.
    ///         GET "/health" => check() -> String;
    ///     }
    /// }
    ///
    /// # struct App;
    /// # impl HealthServer for App {
    /// #     async fn check(&self) -> quoll::Result<quoll::Response<String>> {
    /// #         Ok(quoll::Response::new("ok".into()))
    /// #     }
    /// # }
    /// #[tokio::main]
    /// async fn main() -> std::io::Result<()> {
    ///     let tools = Tools::new(Api::openapi(), Api::router(ApiServices { health: App })).all();
    ///     let (caller, ()) = http::Request::new(()).into_parts();
    ///
    ///     tools.stdio(caller).await
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// An [`io::Error`] when the first message on stdin is not `initialize`, when the answer to it cannot be written
    /// to stdout, or when the server's task fails. stdin closed, before `initialize` or after it, ends the future
    /// with `Ok(())`.
    ///
    /// # Panics
    ///
    /// When the future is polled out of a tokio runtime with its IO driver, as `#[tokio::main]` builds one.
    pub fn stdio(self, caller: Parts) -> impl Future<Output = io::Result<()>> + Send {
        let bridge = Bridge::new(self, None, Some(caller));

        async move {
            // On Linux, pipes are read and written without a thread of the blocking pool, which never ends while it
            // waits on stdin; any other stdin falls back to tokio's own.
            let running = match bridge.serve(stdio_pipes()).await {
                Ok(running) => running,
                // The client went away before `initialize`, as it goes after it.
                Err(ServerInitializeError::ConnectionClosed(_)) => return Ok(()),
                Err(error) => return Err(io::Error::other(error)),
            };

            match running.waiting().await {
                Ok(QuitReason::JoinError(error)) | Err(error) => Err(io::Error::other(error)),
                Ok(_) => Ok(()),
            }
        }
    }
}
