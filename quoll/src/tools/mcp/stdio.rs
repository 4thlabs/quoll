//! [`Tools::stdio`]: the tools served as MCP on the process's stdin and stdout, for the agent that runs it as a child
//! process.
//!
//! Two threads, one that reads stdin and one that writes stdout, are each joined to rmcp by a pipe in memory. Neither
//! a read of stdin nor a write of stdout can be cancelled: on the runtime's blocking pool, where tokio runs them, one
//! that never ends would hold the runtime's shutdown, and the exit of the process.

use std::future::Future;
use std::io::{self, ErrorKind, Read, Write};
use std::thread;

use rmcp::ServiceExt;
use rmcp::service::{QuitReason, ServerInitializeError};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::runtime::Handle;
use tokio::sync::oneshot::{self, error::TryRecvError};

use super::Bridge;
use crate::tools::Tools;

/// The most bytes a thread moves at once, and the most the pipe of stdin holds.
const CHUNK: usize = 64 * 1024;

impl Tools {
    /// Serves the exposed tools as MCP on stdin and stdout, until stdin closes: the server of an agent that runs the
    /// app's own command line as a child process, which alone reaches it.
    ///
    /// - Each `tools/call` is made for the caller these tools were given, as [`call`](Self::call) makes it: by
    ///   [`with_caller`](Self::with_caller), by [`for_request`](Self::for_request), or no one. A 401 or a 403 of the
    ///   route is an error of the tool, and the server goes on.
    /// - A caller given holds for the life of the process. `with_caller` runs no `authenticate`, so that a
    ///   revoked token does not stop a running process.
    /// - The instructions, the tool list and its hints, the progress of a stream and its window, and cancellation are
    ///   those of [`mcp`](Self::mcp). What only HTTP has does not apply: [`allowed_origins`](Self::allowed_origins),
    ///   the sign-in, the limit of a request and the layers of the server, so that a call has no deadline but the one
    ///   `for_request` gives. rmcp reads a message of 16 MiB at most.
    /// - stdin and stdout are the server's until the process ends, and the logs go to stderr: once the future is
    ///   dropped, the server may still write answers, and take one read of stdin.
    ///
    /// The future ends with `Ok(())` once stdin is closed, before `initialize` or after it: a call still running gets
    /// 5 s, and every answer is written first, however long the client takes to read them: an answer waits in memory
    /// until stdout takes it. It ends so too when the client is gone: a read of stdin finds it reset, or an answer
    /// finds stdout closed. Once it has ended, or is dropped, as in a `select!` with Ctrl-C, the process can exit at
    /// once.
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
    ///
    ///     tools.stdio().await
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// An [`io::Error`] when a thread cannot be started, when the client's first message is an answer, when stdin
    /// cannot be read or stdout written, or when the server's task fails. A client gone is no error: a reset of
    /// stdin, or a broken pipe or a reset of stdout.
    ///
    /// # Panics
    ///
    /// When the future is polled out of a tokio runtime.
    pub fn stdio(self) -> impl Future<Output = io::Result<()>> + Send {
        serve(Bridge::new(&self, None), io::stdin(), io::stdout())
    }
}

/// Serves `bridge` on `stdin` and `stdout`, as [`Tools::stdio`] says.
async fn serve(
    bridge: Bridge,
    stdin: impl Read + Send + 'static,
    stdout: impl Write + Send + 'static,
) -> io::Result<()> {
    let (output, written) = writer(stdout)?;
    let (input, mut read) = reader(stdin)?;

    let served = async { Ok(session(bridge, input, output).await) };
    let written = async { written.await.map_err(io::Error::other)? };

    // A write that fails ends both, as the session does not see it. The writer ends otherwise once the session has
    // dropped `output` and every answer is written.
    let ended = match tokio::try_join!(served, written) {
        Ok((ended, ())) => ended,
        Err(error) if is_client_gone(&error) => return Ok(()),
        Err(error) => return Err(error),
    };

    // A read that fails, or a thread that panics, ends the session as a stdin closed does.
    match read.try_recv() {
        Ok(read) => read?,
        Err(error @ TryRecvError::Closed) => return Err(io::Error::other(error)),
        // It still reads: it has nothing to say.
        Err(TryRecvError::Empty) => {}
    }

    ended
}

/// Whether `error`, of a write of stdout, says that the client has closed its end: a Unix socket, as Node gives its
/// children, gives a write that waits a reset when the client has not read all, where a pipe is broken. Of a read of
/// stdin, only the reset says so, and [`reader`] reads it: any other failed read is an error.
fn is_client_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
    )
}

/// The session of the client that writes `input` and reads `output`, until `input` ends.
async fn session(bridge: Bridge, input: DuplexStream, output: DuplexStream) -> io::Result<()> {
    let running = match bridge.serve((input, output)).await {
        Ok(running) => running,
        // `input` ended before `initialize`, as it ends after it.
        Err(ServerInitializeError::ConnectionClosed(_)) => return Ok(()),
        Err(error) => return Err(io::Error::other(error)),
    };

    match running.waiting().await {
        Ok(QuitReason::JoinError(error)) | Err(error) => Err(io::Error::other(error)),
        Ok(_) => Ok(()),
    }
}

/// What a thread tells when it ends.
type Ended = oneshot::Receiver<io::Result<()>>;

/// What `stdin` gives, read on a thread until its end, a reset included, or until the pipe is dropped, after one
/// more read.
fn reader(mut stdin: impl Read + Send + 'static) -> io::Result<(DuplexStream, Ended)> {
    on_thread("quoll-mcp-stdin", CHUNK, move |runtime, pipe| {
        let mut chunk = vec![0; CHUNK];

        loop {
            let read = match stdin.read(&mut chunk) {
                Ok(0) => return Ok(()),
                Ok(read) => read,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                // The client is gone, as when it closes a Unix socket that is stdout too, with answers unread.
                Err(error) if error.kind() == ErrorKind::ConnectionReset => return Ok(()),
                Err(error) => return Err(error),
            };

            if runtime.block_on(pipe.write_all(&chunk[..read])).is_err() {
                // The session has ended.
                return Ok(());
            }
        }
    })
}

/// What goes to `stdout`, written on a thread until the pipe is dropped and all it holds is written.
///
/// The pipe has no bound. A write of rmcp's that waits for room, as while the agent reads nothing, is cut once stdin
/// has been closed for 5 s, with no error: its answer would be lost. Without the pipe, each answer would wait in
/// memory all the same, in a task of rmcp's.
fn writer(mut stdout: impl Write + Send + 'static) -> io::Result<(DuplexStream, Ended)> {
    on_thread("quoll-mcp-stdout", usize::MAX, move |runtime, pipe| {
        let mut chunk = vec![0; CHUNK];

        loop {
            let read = runtime.block_on(pipe.read(&mut chunk))?;

            if read == 0 {
                return Ok(());
            }

            stdout.write_all(&chunk[..read])?;
            stdout.flush()?;
        }
    })
}

/// Runs `work` on a thread of its own, named `name`, with one end of a pipe that holds `most` bytes: the other end,
/// and how `work` ends. The runtime's shutdown does not wait for it.
fn on_thread(
    name: &str,
    most: usize,
    work: impl FnOnce(&Handle, &mut DuplexStream) -> io::Result<()> + Send + 'static,
) -> io::Result<(DuplexStream, Ended)> {
    let runtime = Handle::current();
    let (pipe, mut threads) = tokio::io::duplex(most);
    let (tell, ended) = oneshot::channel();

    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            // Told before the thread's end of the pipe is dropped, on which the session ends.
            let _ = tell.send(work(&runtime, &mut threads));
        })?;

    Ok((pipe, ended))
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, PipeReader, PipeWriter};
    #[cfg(unix)]
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex, mpsc as blocking};
    use std::time::Duration;

    use futures_util::{StreamExt, stream};
    use http::Request;
    use http::header::AUTHORIZATION;
    use rmcp::model::{
        CallToolRequestParams, CallToolResult, NumberOrString, ProgressNotificationParam,
        ProgressToken, RequestMetaObject,
    };
    use rmcp::service::{NotificationContext, RunningService, ServiceError};
    use rmcp::transport::StreamableHttpClientTransport;
    use rmcp::{ClientHandler, RoleClient};
    use serde_json::{Value, json};
    use tokio::runtime::Runtime;
    use tokio::sync::mpsc;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::{Authenticate, Bearer, Error, Events, Response, Result, Scoped};

    /// The longest a test waits for what the server does at once.
    const PATIENCE: Duration = Duration::from_secs(10);

    crate::api! {
        /// Notes, kept per user.
        #[client(none)]
        pub api Api = "/api";

        pub scheme Login = openid "https://accounts.example.com/.well-known/openid-configuration";

        #[auth(Bearer)]
        pub group Notes {
            /// A note of the caller, by its id.
            GET "/notes/{id}" => get(id: i64) -> String;
            /// Removes every note.
            #[auth(Bearer, scopes("admin"))]
            DELETE "/notes" => clear();
            /// The caller's name.
            #[auth(Login)]
            GET "/me" => me() -> String;
        }

        pub group Feeds {
            /// Whether the server answers.
            GET "/health" => check() -> String;
            /// Notes as they come, without end.
            GET "/feed" => feed() -> Events<String>;
            /// Never answers.
            GET "/hang" => hang() -> String;
            /// Answers after 4 s.
            GET "/late" => late() -> String;
            /// Answers more than a pipe holds.
            GET "/long" => long() -> String;
            /// Panics.
            GET "/panics" => panics() -> String;
        }
    }

    /// What the app says happens in it.
    #[derive(Debug, PartialEq, Eq)]
    enum Said {
        Authenticated,
        Hanging,
        HangDropped,
    }

    type Says = mpsc::UnboundedSender<Said>;

    #[derive(Clone)]
    struct App(Says);

    /// A user, by their name, who holds no scope.
    struct User(String);

    impl Scoped for User {
        fn has_scope(&self, _scope: &str) -> bool {
            false
        }
    }

    impl App {
        /// The user of `token`, which is their name and `-token`.
        fn user(&self, token: &str) -> Result<User> {
            let _ = self.0.send(Said::Authenticated);

            token
                .strip_suffix("-token")
                .map(|name| User(name.to_owned()))
                .ok_or_else(|| Error::unauthorized("unknown token"))
        }
    }

    impl Authenticate<Bearer> for App {
        type Caller = User;

        async fn authenticate(&self, token: String) -> Result<User> {
            self.user(&token)
        }
    }

    impl Authenticate<Login> for App {
        type Caller = User;

        async fn authenticate(&self, token: String) -> Result<User> {
            self.user(&token)
        }
    }

    impl NotesServer for App {
        async fn get(&self, user: &User, id: i64) -> Result<Response<String>> {
            Ok(Response::new(format!("note {id} of {}", user.0)))
        }

        async fn clear(&self, _user: &User) -> Result<Response<()>> {
            Ok(Response::new(()))
        }

        async fn me(&self, user: &User) -> Result<Response<String>> {
            Ok(Response::new(user.0.clone()))
        }
    }

    /// Says that the call which holds it is dropped.
    struct Hanging(Says);

    impl Drop for Hanging {
        fn drop(&mut self) {
            let _ = self.0.send(Said::HangDropped);
        }
    }

    impl FeedsServer for App {
        async fn check(&self) -> Result<Response<String>> {
            Ok(Response::new("ok".into()))
        }

        async fn feed(&self) -> Result<Response<Events<String>>> {
            let notes = stream::iter(1..).map(|id: i64| format!("note {id}"));

            Ok(Response::new(Events::new(notes)))
        }

        async fn hang(&self) -> Result<Response<String>> {
            let _hanging = Hanging(self.0.clone());
            let _ = self.0.send(Said::Hanging);

            std::future::pending().await
        }

        async fn late(&self) -> Result<Response<String>> {
            tokio::time::sleep(Duration::from_secs(4)).await;
            Ok(Response::new("late".into()))
        }

        async fn long(&self) -> Result<Response<String>> {
            Ok(Response::new("long ".repeat(20_000)))
        }

        async fn panics(&self) -> Result<Response<String>> {
            panic!("the secret of the handler")
        }
    }

    /// The tools of the api, given no caller, and what its app says.
    fn tools() -> (Tools, mpsc::UnboundedReceiver<Said>) {
        let (says, said) = mpsc::unbounded_channel();
        let app = App(says);
        let router = Api::router(ApiServices {
            notes: app.clone(),
            feeds: app,
        });

        (Tools::new(Api::openapi(), router).all(), said)
    }

    /// The server of the tools, given no caller.
    fn bridge() -> Bridge {
        Bridge::new(&tools().0, None)
    }

    /// What `future` gives, within [`PATIENCE`].
    async fn soon<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(PATIENCE, future)
            .await
            .expect("it happens at once")
    }

    /// Runs `work` on a thread, within [`PATIENCE`]: of the real time, where [`soon`] reads a clock that may be paused.
    fn within_patience(work: impl FnOnce() + Send + 'static) {
        let (tell, done) = blocking::channel();

        thread::spawn(move || {
            work();
            let _ = tell.send(());
        });
        done.recv_timeout(PATIENCE).expect("it ends at once");
    }

    /// A client of MCP that keeps the progress notifications it gets.
    #[derive(Clone)]
    struct Watcher(mpsc::UnboundedSender<ProgressNotificationParam>);

    impl ClientHandler for Watcher {
        async fn on_progress(
            &self,
            params: ProgressNotificationParam,
            _context: NotificationContext<RoleClient>,
        ) {
            let _ = self.0.send(params);
        }
    }

    /// A server on pipes, and rmcp's client of it.
    struct Served {
        client: RunningService<RoleClient, Watcher>,
        progress: mpsc::UnboundedReceiver<ProgressNotificationParam>,
        server: JoinHandle<io::Result<()>>,
    }

    impl Served {
        async fn of(tools: &Tools) -> Self {
            let (stdin, to_stdin) = io::pipe().unwrap();
            let (from_stdout, stdout) = io::pipe().unwrap();
            let server = tokio::spawn(serve(Bridge::new(tools, None), stdin, stdout));
            let (input, _) = reader(from_stdout).unwrap();
            let (output, _) = writer(to_stdin).unwrap();
            let (progress, received) = mpsc::unbounded_channel();
            let client = soon(Watcher(progress).serve((input, output)))
                .await
                .expect("the client connects");

            Self {
                client,
                progress: received,
                server,
            }
        }

        /// Calls the tool `name` with `arguments`.
        async fn call(
            &self,
            name: &'static str,
            arguments: Value,
        ) -> std::result::Result<CallToolResult, ServiceError> {
            let arguments = arguments.as_object().cloned().unwrap_or_default();
            let call = CallToolRequestParams::new(name).with_arguments(arguments);

            soon(self.client.call_tool(call)).await
        }

        /// Closes stdin, as the client ends: how the server ends.
        async fn close(self) -> io::Result<()> {
            soon(self.client.cancel()).await.expect("the client ends");
            soon(self.server).await.expect("the server ends")
        }
    }

    /// The text of `result`'s one content block.
    fn text(result: &CallToolResult) -> String {
        let value = serde_json::to_value(&result.content).unwrap();

        value[0]["text"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn initialize_gives_the_instructions_and_the_list_the_tools_of_the_endpoint() {
        let (tools, _said) = tools();
        let served = Served::of(&tools).await;
        let url = crate::test::spawn(tools.mcp("/mcp").expect("the endpoint is served")).await;
        let transport = StreamableHttpClientTransport::from_uri(format!("{url}/mcp"));
        let http = ().serve(transport).await.expect("the client connects");

        let info = served.client.peer_info().expect("the server's info");

        assert_eq!(info.instructions.as_deref(), Some("Notes, kept per user."));

        let listed = served.client.list_all_tools().await.unwrap();

        assert_eq!(listed.len(), 9);
        assert_eq!(
            serde_json::to_value(&listed).unwrap(),
            serde_json::to_value(http.list_all_tools().await.unwrap()).unwrap()
        );
        served.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_call_is_made_for_the_caller_given_which_authenticates_nothing() {
        let (tools, mut said) = tools();
        let anas = tools.with_caller::<App, Bearer>(User("ana".into()));
        let served = Served::of(&anas).await;

        let result = served.call("notes_get", json!({ "id": 3 })).await.unwrap();

        assert_eq!(result.is_error, Some(false));
        assert_eq!(text(&result), r#""note 3 of ana""#);
        assert!(said.try_recv().is_err(), "`authenticate` does not run");

        // The scopes of the route are still checked.
        let result = served.call("notes_clear", json!({})).await.unwrap();

        assert_eq!(result.is_error, Some(true));
        assert_eq!(
            serde_json::from_str::<Value>(&text(&result)).unwrap()["status"],
            403
        );
        served.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_call_is_made_for_the_request_given_which_the_route_authenticates() {
        let (tools, mut said) = tools();
        let (mut request, ()) = Request::new(()).into_parts();

        request
            .headers
            .insert(AUTHORIZATION, "Bearer ana-token".parse().unwrap());

        let served = Served::of(&tools.for_request(&request)).await;
        let result = served.call("notes_get", json!({ "id": 3 })).await.unwrap();

        assert_eq!(text(&result), r#""note 3 of ana""#);
        assert_eq!(said.try_recv(), Ok(Said::Authenticated));
        served.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_call_made_for_no_one_gets_the_routes_401_and_the_server_goes_on() {
        let (tools, _said) = tools();
        let served = Served::of(&tools).await;

        // `notes_me` takes an openid scheme, whose 401 over HTTP carries a challenge.
        for (name, arguments) in [("notes_get", json!({ "id": 3 })), ("notes_me", json!({}))] {
            let result = served.call(name, arguments).await.unwrap();

            assert_eq!(result.is_error, Some(true), "{name}");
            assert_eq!(
                serde_json::from_str::<Value>(&text(&result)).unwrap()["status"],
                401,
                "{name}"
            );
            assert!(result.meta.is_none(), "{name}");
        }

        let result = served.call("feeds_check", json!({})).await.unwrap();

        assert_eq!(text(&result), r#""ok""#);
        served.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_route_that_panics_answers_an_error_and_the_server_goes_on() {
        let (tools, _said) = tools();
        let served = Served::of(&tools).await;
        let result = served.call("feeds_panics", json!({})).await.unwrap();

        assert_eq!(result.is_error, Some(true));
        assert_eq!(
            serde_json::from_str::<Value>(&text(&result)).unwrap()["status"],
            500
        );
        assert!(!text(&result).contains("secret"), "{}", text(&result));

        let result = served.call("feeds_check", json!({})).await.unwrap();

        assert_eq!(text(&result), r#""ok""#);
        served.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_stream_sends_its_progress_and_stops_at_its_window() {
        let (tools, _said) = tools();
        let mut served = Served::of(&tools).await;
        let arguments = json!({ "max_items": 3 });
        let mut meta = RequestMetaObject::default();

        meta.set_progress_token(ProgressToken(NumberOrString::Number(7)));

        let mut call = CallToolRequestParams::new("feeds_feed")
            .with_arguments(arguments.as_object().unwrap().clone());

        call.meta = Some(meta);

        let result = soon(served.client.call_tool(call)).await.unwrap();

        assert_eq!(
            serde_json::from_str::<Value>(&text(&result)).unwrap(),
            json!({ "items": ["note 1", "note 2", "note 3"], "ended": false })
        );

        let mut seen = Vec::new();

        for _ in 0..3 {
            let progress = soon(served.progress.recv()).await.expect("one per item");

            seen.push((progress.progress, progress.total));
        }

        // rmcp's client handles each notification in a task of its own, so that they come in any order.
        seen.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(seen, [(1.0, Some(3.0)), (2.0, Some(3.0)), (3.0, Some(3.0))]);
        served.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_cancelled_call_is_dropped_with_stdin_still_open() {
        let (tools, mut said) = tools();
        let served = Served::of(&tools).await;

        {
            // rmcp's client cancels a call whose future is dropped.
            let call = served.call("feeds_hang", json!({}));

            tokio::select! {
                result = call => panic!("a call that never ends gave {result:?}"),
                said = said.recv() => assert_eq!(said, Some(Said::Hanging)),
            }
        }

        assert_eq!(soon(said.recv()).await, Some(Said::HangDropped));

        let result = served.call("feeds_check", json!({})).await.unwrap();

        assert_eq!(text(&result), r#""ok""#);
        served.close().await.unwrap();
    }

    #[tokio::test]
    async fn an_unknown_tool_is_invalid_params() {
        let (tools, _said) = tools();
        let served = Served::of(&tools).await;
        let Err(ServiceError::McpError(error)) = served.call("nope", json!({})).await else {
            panic!("an unknown tool is a protocol error");
        };

        assert_eq!(error.code.0, -32602);
        assert_eq!(error.message, "Unknown tool: nope");
        served.close().await.unwrap();
    }

    /// The lines of JSON-RPC that `messages` are.
    fn lines(messages: impl IntoIterator<Item = Value>) -> impl Read + Send + 'static {
        let lines: String = messages
            .into_iter()
            .map(|message| format!("{message}\n"))
            .collect();

        Cursor::new(lines.into_bytes())
    }

    fn initialize() -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" },
            },
        })
    }

    fn tools_call(id: i64, name: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": {} },
        })
    }

    /// A stdin that stays open: one with nothing to read, and what keeps it so.
    fn open() -> (PipeReader, PipeWriter) {
        io::pipe().unwrap()
    }

    /// A stdin whose read fails, as the kind it holds.
    struct Unreadable(ErrorKind);

    impl Read for Unreadable {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(self.0.into())
        }
    }

    /// A stdin whose read panics.
    struct Panicking;

    impl Read for Panicking {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            panic!("a read that panics")
        }
    }

    /// A stdout that fails, as `kind`, to write an answer that holds `answer`.
    struct Unwritable {
        answer: &'static str,
        kind: ErrorKind,
    }

    impl Write for Unwritable {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match String::from_utf8_lossy(buf).contains(self.answer) {
                true => Err(self.kind.into()),
                false => Ok(buf.len()),
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A stdout that keeps what is written to it, and takes nothing until its gate, the sender, is dropped.
    struct Gated {
        gate: blocking::Receiver<()>,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl Gated {
        /// The stdout, its gate and what it keeps.
        fn new() -> (Self, blocking::Sender<()>, Arc<Mutex<Vec<u8>>>) {
            let (close, gate) = blocking::channel();
            let written = Arc::default();
            let stdout = Self {
                gate,
                written: Arc::clone(&written),
            };

            (stdout, close, written)
        }
    }

    impl Write for Gated {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.gate.recv();

            self.written.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_stdin_closed_before_initialize_ends_the_server() {
        soon(serve(bridge(), io::empty(), io::sink()))
            .await
            .unwrap();
    }

    /// The calls still running when stdin closes get rmcp's 5 s, and every answer is written then, however long stdout
    /// takes none.
    #[test]
    fn every_answer_is_written_before_the_server_ends() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();

        within_patience(move || runtime.block_on(every_answer_is_written()));
    }

    async fn every_answer_is_written() {
        let (tools, mut said) = tools();
        let calls = (1..=50).map(|id| tools_call(id, "feeds_long"));
        let running = [tools_call(51, "feeds_late"), tools_call(52, "feeds_hang")];
        let stdin = lines([initialize()].into_iter().chain(calls).chain(running));
        let (stdout, gate, written) = Gated::new();
        let start = tokio::time::Instant::now();
        let server = tokio::spawn(serve(Bridge::new(&tools, None), stdin, stdout));

        // The clock moves when nothing else does: by the 4 s of `late`, whenever stdin closes in them, and by the 5 s.
        assert_eq!(said.recv().await, Some(Said::Hanging));
        assert_eq!(said.recv().await, Some(Said::HangDropped));

        let elapsed = start.elapsed().as_secs();

        assert!((5..10).contains(&elapsed), "{elapsed} s");
        tokio::time::resume();
        assert!(!server.is_finished());
        drop(gate);
        soon(server).await.unwrap().unwrap();

        let written = String::from_utf8(written.lock().unwrap().clone()).unwrap();
        let mut answered: Vec<i64> = written
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a whole message"))
            .map(|answer| answer["id"].as_i64().expect("an answer"))
            .collect();

        answered.sort_unstable();
        assert_eq!(answered, (0..=51).collect::<Vec<i64>>());
    }

    #[tokio::test]
    async fn a_stdin_that_cannot_be_read_is_the_error_but_for_a_client_gone() {
        for (kind, error) in [
            (
                ErrorKind::PermissionDenied,
                Some(ErrorKind::PermissionDenied),
            ),
            // stdin alone is reset: stdout takes the answer.
            (ErrorKind::ConnectionReset, None),
        ] {
            let served = soon(serve(bridge(), Unreadable(kind), io::sink())).await;

            assert_eq!(served.err().map(|error| error.kind()), error);

            // After `initialize` too, whose answer is written.
            let (stdout, gate, written) = Gated::new();
            let stdin = lines([initialize()]).chain(Unreadable(kind));

            drop(gate);

            let served = soon(serve(bridge(), stdin, stdout)).await;

            assert_eq!(served.err().map(|error| error.kind()), error);
            assert!(!written.lock().unwrap().is_empty());
        }
    }

    /// A read finds the client gone: it closes with the rest of an answer unread, and no other is to be written.
    #[cfg(unix)]
    #[test]
    fn a_client_gone_from_the_one_socket_of_both_streams_ends_the_server() {
        let runtime = Runtime::new().unwrap();
        let (mut client, stdin) = UnixStream::pair().unwrap();
        let stdout = stdin.try_clone().unwrap();
        let server = runtime.spawn(serve(bridge(), stdin, stdout));

        client.set_read_timeout(Some(PATIENCE)).unwrap();
        writeln!(client, "{}", initialize()).unwrap();
        client.read_exact(&mut [0]).expect("an answer");
        drop(client);

        runtime.block_on(soon(server)).unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_thread_that_panics_is_the_error() {
        soon(serve(bridge(), Panicking, io::sink()))
            .await
            .unwrap_err();
    }

    #[tokio::test]
    async fn a_stdout_that_cannot_be_written_is_the_error_but_for_a_client_gone() {
        // The answer to `initialize`, then the answer to a call.
        for answer in [r#""id":0"#, r#""id":1"#] {
            for (kind, error) in [
                (ErrorKind::StorageFull, Some(ErrorKind::StorageFull)),
                (ErrorKind::BrokenPipe, None),
                // A Unix socket, as Node gives its children.
                (ErrorKind::ConnectionReset, None),
            ] {
                let (rest, _open) = open();
                let stdin = lines([initialize(), tools_call(1, "feeds_check")]).chain(rest);
                let stdout = Unwritable { answer, kind };
                let served = soon(serve(bridge(), stdin, stdout)).await;

                assert_eq!(served.err().map(|error| error.kind()), error);
            }
        }
    }

    #[tokio::test]
    async fn a_first_message_that_is_an_answer_is_the_error() {
        let (rest, _open) = open();
        let stdin = lines([json!({ "jsonrpc": "2.0", "id": 1, "result": {} })]).chain(rest);

        let error = soon(serve(bridge(), stdin, io::sink())).await.unwrap_err();

        assert_eq!(error.kind(), ErrorKind::Other);
    }

    /// A stdin or a stdout that says when it is used, then holds its thread for as long as the test.
    struct Stuck(blocking::Sender<()>);

    impl Stuck {
        fn hold(&self) -> ! {
            let _ = self.0.send(());

            loop {
                thread::park();
            }
        }
    }

    impl Read for Stuck {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            self.hold()
        }
    }

    impl Write for Stuck {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            self.hold()
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Serves `stdin` and `stdout`, drops the server once `stuck` says that one of them holds its thread, then waits
    /// for the runtime's shutdown.
    fn dropped(
        runtime: Runtime,
        stuck: &blocking::Receiver<()>,
        stdin: impl Read + Send + 'static,
        stdout: impl Write + Send + 'static,
    ) {
        let server = runtime.spawn(serve(bridge(), stdin, stdout));

        stuck.recv_timeout(PATIENCE).expect("a thread is held");
        assert!(!server.is_finished());
        server.abort();

        within_patience(move || drop(runtime));
    }

    #[test]
    fn a_server_dropped_with_stdin_open_lets_its_runtime_shut_down() {
        let (says, stuck) = blocking::channel();

        dropped(Runtime::new().unwrap(), &stuck, Stuck(says), io::sink());
    }

    #[test]
    fn a_server_dropped_with_stdout_full_lets_its_runtime_shut_down() {
        let (says, stuck) = blocking::channel();
        let (rest, _open) = open();
        let stdin = lines([initialize()]).chain(rest);

        dropped(Runtime::new().unwrap(), &stuck, stdin, Stuck(says));
    }
}
