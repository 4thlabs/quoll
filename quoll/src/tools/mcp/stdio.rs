//! [`Tools::stdio`]: the tools served as MCP on the process's stdin and stdout, for the agent that runs it as a child
//! process, each call made as the one caller the app gives.

use std::future::Future;
use std::io::{self, Read};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::thread;

use http::request::Parts;
use rmcp::ServiceExt;
use rmcp::service::{QuitReason, ServerInitializeError};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;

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
    /// An [`io::Error`] when the thread that reads stdin cannot be started, when the session cannot start, as when
    /// the client's first message is an answer rather than a request or the answer to `initialize` cannot be written
    /// to stdout, or when the server's task fails. stdin closed, before `initialize` or after it, ends the future
    /// with `Ok(())`. Once the future has ended or is dropped, as in a `select!` with Ctrl-C, the process exits at
    /// once, stdin still open: stdin is read on a thread of its own, which the runtime does not wait for.
    ///
    /// # Panics
    ///
    /// When the future is polled out of a tokio runtime.
    pub fn stdio(self, caller: Parts) -> impl Future<Output = io::Result<()>> + Send {
        let bridge = Bridge::new(self, None, Some(caller));

        async move {
            let running = match bridge.serve((Stdin::read()?, tokio::io::stdout())).await {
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

/// stdin, read on a thread of its own. A read of stdin cannot be cancelled: tokio's own `Stdin`, read on the runtime's
/// blocking pool, holds the runtime's shutdown until stdin closes, and so the exit of an app whose server has ended.
/// The thread holds nothing the runtime waits for, and ends at stdin's end, or at the next read once this is dropped.
struct Stdin {
    chunks: mpsc::Receiver<io::Result<Vec<u8>>>,
    /// The chunk being read, and how much of it was read.
    chunk: Vec<u8>,
    read: usize,
}

impl Stdin {
    /// The most a read of the thread takes at once.
    const CHUNK: usize = 8 * 1024;

    /// stdin, read from now on by its thread.
    fn read() -> io::Result<Self> {
        let (sender, chunks) = mpsc::channel(1);

        thread::Builder::new()
            .name("quoll-mcp-stdin".to_owned())
            .spawn(move || {
                let mut stdin = io::stdin();

                loop {
                    let mut chunk = vec![0; Self::CHUNK];
                    let read = match stdin.read(&mut chunk) {
                        Ok(0) => return,
                        Ok(read) => read,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(error) => {
                            let _ = sender.blocking_send(Err(error));
                            return;
                        }
                    };

                    chunk.truncate(read);

                    if sender.blocking_send(Ok(chunk)).is_err() {
                        return;
                    }
                }
            })?;

        Ok(Self {
            chunks,
            chunk: Vec::new(),
            read: 0,
        })
    }
}

impl AsyncRead for Stdin {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read == self.chunk.len() {
            // `None`, the thread gone at stdin's end, is the end of the stream: nothing put in `buf`.
            match ready!(self.chunks.poll_recv(cx)) {
                Some(Ok(chunk)) => {
                    self.chunk = chunk;
                    self.read = 0;
                }
                Some(Err(error)) => return Poll::Ready(Err(error)),
                None => return Poll::Ready(Ok(())),
            }
        }

        let this = &mut *self;
        let rest = &this.chunk[this.read..];
        let taken = rest.len().min(buf.remaining());

        buf.put_slice(&rest[..taken]);
        this.read += taken;
        Poll::Ready(Ok(()))
    }
}
