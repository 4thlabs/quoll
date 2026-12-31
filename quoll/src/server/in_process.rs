//! A server in the process, [`InProcess`]: the contract's client calls its router in the place of the network, with no
//! port, on a tokio runtime of its own or on one given.

mod call;

use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use reqwest_middleware::Middleware;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{mpsc, oneshot, watch};

use super::Builder;

/// The URL a client of a server in the process writes its requests to. It is never looked up: the server's middleware
/// answers them before the network, and refuses any other origin.
pub(crate) const ADDRESS: &str = "http://in-process.invalid";

/// The name of the threads of a server's own runtime.
const THREADS: &str = "quoll-in-process";

impl Builder {
    /// Serves `router` in the process, with the layers and the page of the builder, on a tokio runtime of its own,
    /// whose threads are named `quoll-in-process`: the contract's client calls it as `Api::client(&server)`, or
    /// `client::builder().build::<Api>(&server)`, in the place of its URL, and no port is open.
    ///
    /// Each call runs on the server's threads, never on the caller's: the handler, and the stream of its answer,
    /// whose chunks wait for the caller, 16 at most. A call given up, its future dropped, stops its handler, and an
    /// answer dropped stops its stream, as a connection closed does. A handler or a stream that panics is an error of
    /// the call, never a clean end.
    ///
    /// A deadline of the client, [`client::timeout`](crate::client::timeout) or
    /// [`Call::timeout`](crate::Call::timeout), bounds the call as over the network: the head, and the body of a route
    /// whose result is not a stream, fail with an error of [`ErrorKind::Timeout`](crate::ErrorKind::Timeout) once it
    /// has passed.
    ///
    /// A client of the server follows its redirects as reqwest does over the network, ten at most: with no
    /// [`client::redirects`](crate::client::redirects) given, its chain gets `redirects(10)`, and a `redirects(n)`
    /// given is kept. The server answers the requests of its own URL alone: a request to another origin, as a
    /// redirect to another site, is an error of the call, and its router never sees it.
    ///
    /// What only a connection gives does not come in process. A route `-> TcpTunnel` asks for an upgrade: its call
    /// fails before the router sees it, with an error whose source says that a tunnel needs a connection. The other
    /// settings of reqwest's own client, as its proxy and its TLS, are not applied, whereas every middleware is.
    ///
    /// [`page`](Self::page) serves its files, but its directory is not checked for an `index.html`, as
    /// [`serve_on`](Self::serve_on) checks it. [`shutdown`](Self::shutdown), [`send_timeout`](Self::send_timeout),
    /// Ctrl-C and `SIGTERM` do not apply: the server stops when the application calls [`InProcess::stop`], with the
    /// [`grace`](Self::grace) of the builder.
    ///
    /// A task of the application's beside the server, as the MCP server of its tools, is spawned on
    /// [`InProcess::runtime`], once the server is made.
    ///
    /// ```
    /// use quoll::server;
    /// # quoll::api! { pub api Api = "/api"; pub group Notes { GET "/notes" => list() -> Vec<String>; } }
    /// # struct App;
    /// # impl NotesServer for App {
    /// #     async fn list(&self) -> quoll::Result<quoll::Response<Vec<String>>> {
    /// #         Ok(quoll::Response::new(vec!["Milk".into()]))
    /// #     }
    /// # }
    /// # fn api_router() -> axum::Router { Api::router(ApiServices { notes: App }) }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let server = server::builder()
    ///     .with(server::request_id())
    ///     .in_process(api_router())?;
    /// let api = Api::client(&server)?;
    ///
    /// assert_eq!(api.notes().list().await?, ["Milk"]);
    ///
    /// server.stop().await;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// When the runtime cannot be made, as when the system gives no thread.
    pub fn in_process(self, router: Router) -> io::Result<InProcess> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .thread_name(THREADS)
            .enable_all()
            .build()?;
        let handle = runtime.handle().clone();

        Ok(InProcess::new(self, router, handle, Some(runtime)))
    }

    /// Serves `router` in the process, as [`in_process`](Self::in_process) does, on `runtime`, a runtime of the
    /// application's: [`in_process`](Self::in_process) stands to it as [`serve`](Self::serve) to
    /// [`serve_on`](Self::serve_on). The runtime needs its time driver, as tokio's `enable_all` turns on.
    ///
    /// The stop, and the drop of the server, cut the server's own work alone, the calls and their streams: the
    /// runtime is left running, with every task of the application's.
    ///
    /// ```
    /// use quoll::server;
    /// use tokio::runtime::Handle;
    /// # quoll::api! { pub api Api = "/api"; pub group Notes { GET "/notes" => list() -> Vec<String>; } }
    /// # struct App;
    /// # impl NotesServer for App {
    /// #     async fn list(&self) -> quoll::Result<quoll::Response<Vec<String>>> {
    /// #         Ok(quoll::Response::new(vec!["Milk".into()]))
    /// #     }
    /// # }
    /// # fn api_router() -> axum::Router { Api::router(ApiServices { notes: App }) }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> quoll::Result<()> {
    /// let server = server::builder().in_process_on(Handle::current(), api_router());
    /// let api = Api::client(&server)?;
    ///
    /// assert_eq!(api.notes().list().await?, ["Milk"]);
    ///
    /// server.stop().await;
    /// # Ok(())
    /// # }
    /// ```
    pub fn in_process_on(self, runtime: Handle, router: Router) -> InProcess {
        InProcess::new(self, router, runtime, None)
    }
}

/// A server in the process, which [`Builder::in_process`] and [`Builder::in_process_on`] make, and the contract's
/// client calls as `Api::client(&server)`, in the place of a URL.
///
/// It lives as long as its last holder: the server itself, a client of it or one of their clones, or the body of an
/// answer, so that a stream outlives its client. [`stop`](Self::stop) stops it with its grace. The drop of its last
/// holder with no stop cuts every call and every stream at once, with no grace, and ends its own runtime without
/// waiting, so that it may be dropped anywhere, on a thread of a tokio runtime too.
///
/// A client of the server held by a task on its [`runtime`](Self::runtime), or by the state of its router, keeps it
/// running until [`stop`](Self::stop): the task holds the server, which holds the runtime that runs the task, so that
/// with no stop its own runtime never ends.
///
/// ```
/// use std::time::Duration;
///
/// use quoll::{client, server};
/// # quoll::api! { pub api Api = "/api"; pub group Notes { GET "/notes" => list() -> Vec<String>; } }
/// # struct App;
/// # impl NotesServer for App {
/// #     async fn list(&self) -> quoll::Result<quoll::Response<Vec<String>>> {
/// #         Ok(quoll::Response::new(vec!["Milk".into()]))
/// #     }
/// # }
/// # fn api_router() -> axum::Router { Api::router(ApiServices { notes: App }) }
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let server = server::builder()
///     .grace(Duration::from_secs(2))
///     .in_process(api_router())?;
/// let api = client::builder()
///     .with(client::trace())
///     .build::<Api>(&server)?;
///
/// assert_eq!(api.notes().list().await?, ["Milk"]);
///
/// server.stop().await;
/// # Ok(())
/// # }
/// ```
pub struct InProcess {
    shared: Arc<Shared>,
    /// Closed once every call and every stream has ended: the stop waits for it.
    ended: mpsc::Receiver<()>,
}

/// What a server, its clients and the bodies of its answers share.
struct Shared {
    /// The router with the layers and the page around it.
    router: Router,
    runtime: Handle,
    /// The runtime of the server's own, `None` for a runtime given, and once it has ended.
    own: Mutex<Option<Runtime>>,
    /// Cloned by each call and each stream as long as it runs, and taken by the stop: no call begins after it.
    running: Mutex<Option<mpsc::Sender<()>>>,
    /// `true` once the server is told to stop, which ends the `Events` in flight.
    stopping: watch::Sender<bool>,
    /// `true` once the server cuts what still runs: past the grace, or at its drop.
    cut: watch::Sender<bool>,
    grace: Duration,
}

impl InProcess {
    fn new(builder: Builder, router: Router, runtime: Handle, own: Option<Runtime>) -> Self {
        let (stopping, told) = watch::channel(false);
        let (router, grace) = builder.in_process_parts(router, told);
        let (running, ended) = mpsc::channel(1);

        let shared = Shared {
            router,
            runtime,
            own: Mutex::new(own),
            running: Mutex::new(Some(running)),
            stopping,
            cut: watch::Sender::new(false),
            grace,
        };

        Self {
            shared: Arc::new(shared),
            ended,
        }
    }

    /// The runtime the handlers run on, its own or the one given, where the application spawns its tasks beside the
    /// server, as the MCP server of its tools. Its own runtime ends with the stop.
    ///
    /// A task on it that holds a client of the same server keeps the server running until [`stop`](Self::stop), and
    /// with no stop its own runtime never ends: the task holds the server, which holds the runtime that runs the task.
    ///
    /// The calls of a client need no runtime. Do not enter this one to await them, nor `block_on` it: a wait of the
    /// client's that is timed on it, as a deadline or a retry, panics once the stop has ended it.
    ///
    /// ```
    /// use quoll::server;
    /// # quoll::api! { pub api Api = "/api"; pub group Notes { GET "/notes" => list() -> Vec<String>; } }
    /// # struct App;
    /// # impl NotesServer for App {
    /// #     async fn list(&self) -> quoll::Result<quoll::Response<Vec<String>>> {
    /// #         Ok(quoll::Response::new(vec!["Milk".into()]))
    /// #     }
    /// # }
    /// # fn api_router() -> axum::Router { Api::router(ApiServices { notes: App }) }
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let server = server::builder().in_process(api_router())?;
    ///
    /// // A task of the application's, on the server's threads.
    /// let job = server.runtime().spawn(async { "done" });
    ///
    /// assert_eq!(server.runtime().block_on(job)?, "done");
    /// # Ok(())
    /// # }
    /// ```
    pub fn runtime(&self) -> &Handle {
        &self.shared.runtime
    }

    /// Stops the server, as [`Builder::serve_on`] does once it is told to: a call that begins from now on fails, and
    /// the `Events` in flight end, after the event each is sending. The calls and the streams that still run are
    /// waited for, up to the [`grace`](Builder::grace) of the builder, then cut, which is logged at `WARN`. Its own
    /// runtime then ends, without waiting, and a runtime given is left running.
    ///
    /// The grace is timed on the server's runtime: the stop may be awaited on any executor. A stop whose future is
    /// dropped once it has begun, as by a timeout or a `select!`, still cuts what runs at the end of the grace.
    ///
    /// Await it outside the server's own runtime: a task of [`runtime`](Self::runtime) that awaits it is cut with that
    /// runtime, so that what it does after the stop may not run. A runtime given has no such limit.
    ///
    /// A call after the stop fails with an error of [`ErrorKind::Middleware`](crate::ErrorKind::Middleware), which
    /// [`client::retry`](crate::client::retry) does not try again, whose source says that the server is stopped.
    ///
    /// ```
    /// use quoll::{ErrorKind, server};
    /// # quoll::api! { pub api Api = "/api"; pub group Notes { GET "/notes" => list() -> Vec<String>; } }
    /// # struct App;
    /// # impl NotesServer for App {
    /// #     async fn list(&self) -> quoll::Result<quoll::Response<Vec<String>>> {
    /// #         Ok(quoll::Response::new(vec!["Milk".into()]))
    /// #     }
    /// # }
    /// # fn api_router() -> axum::Router { Api::router(ApiServices { notes: App }) }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> std::io::Result<()> {
    /// let server = server::builder().in_process(api_router())?;
    /// let api = Api::client(&server).expect("the server is where the api is served");
    ///
    /// server.stop().await;
    ///
    /// let error = api.notes().list().await.unwrap_err();
    ///
    /// assert_eq!(error.kind(), ErrorKind::Middleware);
    /// # Ok(())
    /// # }
    /// ```
    pub async fn stop(self) {
        let Self { shared, mut ended } = self;

        drop(shared.running().take());
        shared.stopping.send_replace(true);

        let grace = shared.grace;
        let (done, cut) = oneshot::channel();
        let server = Arc::clone(&shared);

        // The task cuts, not the stop, so that a stop given up still cuts. Its own runtime may end on one of its own
        // threads: `shutdown_background` neither blocks nor joins one.
        shared.runtime.spawn(async move {
            if tokio::time::timeout(grace, ended.recv()).await.is_err() {
                tracing::warn!(
                    ?grace,
                    "the grace ran out with calls of the server in the process still running: they are cut"
                );
            }

            server.cut();

            let _ = done.send(());
        });

        // A runtime given that ends first drops the task: what still runs is cut with it.
        if cut.await.is_err() {
            shared.cut();
        }
    }

    /// The middleware that calls the server, the last of a client's chain.
    pub(crate) fn calls(&self) -> Arc<dyn Middleware> {
        Arc::new(call::Calls::new(Arc::clone(&self.shared)))
    }
}

impl Shared {
    /// The sender each call and each stream clones, `None` once the server is stopped.
    fn running(&self) -> MutexGuard<'_, Option<mpsc::Sender<()>>> {
        // An `Option` of a sender is whole even when a holder panicked.
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Cuts what still runs, and ends the server's own runtime without waiting, which never panics, whatever the
    /// thread.
    fn cut(&self) {
        self.cut.send_replace(true);

        let own = self
            .own
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();

        if let Some(runtime) = own {
            runtime.shutdown_background();
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.cut();
    }
}

/// Shows its runtime and its grace, and whether it is stopped.
impl fmt::Debug for InProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shared = &self.shared;
        let runtime = if shared
            .own
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
        {
            "its own"
        } else {
            "given"
        };

        f.debug_struct("InProcess")
            .field("runtime", &runtime)
            .field("grace", &shared.grace)
            .field("stopped", &shared.running().is_none())
            .finish()
    }
}
