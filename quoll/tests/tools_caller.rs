//! Whom a tool call is made for: no one, the caller that `Tools::with_caller` gives the routes of one service and one
//! scheme, with no request and no credential, or the request that `Tools::for_request` gives.

#![cfg(feature = "server")]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::stream;
use http::StatusCode;
use http::request::Parts;
use quoll::openapi::SecurityScheme;
use quoll::server::{self, RequestId};
use quoll::tools::Tools;
use quoll::{
    Authenticate, Bearer, Error, JsonLines, Response, Result, Scheme, Scoped, ServerScheme,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Barrier, mpsc};

/// An app's own scheme, a name in `X-Stamp`.
pub struct Stamp;

impl Scheme for Stamp {
    const NAME: &'static str = "Stamp";
}

impl ServerScheme for Stamp {
    type Credential = String;

    fn read(request: &Parts) -> Result<Option<String>> {
        Ok(request
            .headers
            .get("x-stamp")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned))
    }

    fn openapi() -> SecurityScheme {
        SecurityScheme::header("X-Stamp")
    }
}

/// A query struct that takes keys beside its fields, the key of a scheme among them.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Loose {
    /// A label.
    pub label: Option<String>,
    /// Any other key.
    #[serde(flatten)]
    pub extra: BTreeMap<String, String>,
}

quoll::api! {
    #[client(none)]
    pub api Lab = "/lab";

    pub scheme Key = header "X-Api-Key";
    pub scheme Session = cookie "session";
    pub scheme Token = query "token";

    /// Served by a `Shelf`, whose callers are users.
    #[auth(Bearer)]
    pub group Notes {
        #[auth(none)]
        GET "/open" => open() -> String;
        GET "/mine" => mine() -> String;
        #[auth(Bearer, optional)]
        GET "/greeting" => greeting() -> String;
        #[auth(Bearer, scopes("admin"))]
        GET "/admin" => admin() -> String;
        #[auth(Bearer | Session)]
        GET "/either" => either() -> String;
        #[auth(Session)]
        POST "/saved" => save() -> String;
        #[auth(Stamp)]
        GET "/stamped" => stamped() -> String;
        #[auth(Token)]
        GET "/loose" => loose(query filter: Loose) -> String;
        /// The user and the request the route is called for.
        GET "/whose" => whose() -> String;
        /// The tool `notes_whose`, called by the handler for its own caller.
        GET "/copied" => copied() -> String;
        /// The same, three times at once, in tasks that outlive the handler.
        POST "/chat" => chat() -> JsonLines<String>;
    }

    /// Served by a `Pantry`, whose callers are users: each answer says which run of a handler gave it.
    #[auth(Bearer)]
    pub group Kept {
        #[cache(fresh = 10min)]
        GET "/kept" => mine() -> String;
        #[auth(Bearer, optional)]
        #[cache(fresh = 10min)]
        GET "/kept/greeting" => greeting() -> String;
        #[auth(Bearer | Key, scopes("admin"))]
        #[cache(fresh = 10min)]
        GET "/kept/either" => either() -> String;
        #[auth(none)]
        #[cache(fresh = 10min)]
        GET "/kept/open" => open() -> String;
        POST "/kept" => write();
    }

    /// Served by a `Desk`, whose callers are operators.
    #[auth(Key)]
    pub group Ops {
        GET "/ops" => status() -> String;
        #[auth(Bearer)]
        GET "/ops/token" => token() -> String;
    }

    /// Served by a `Front`, whose callers say nothing.
    #[auth(Bearer)]
    pub group Door {
        GET "/door" => open() -> String;
    }

    /// Served by a `Back`, whose callers say nothing either.
    #[auth(Bearer)]
    pub group Gate {
        GET "/gate" => open() -> String;
    }
}

/// A user, which is not `Clone`: `root` holds every scope.
#[derive(Debug)]
struct User {
    name: String,
}

impl User {
    fn named(name: &str) -> Self {
        Self { name: name.into() }
    }

    /// The user of `ana-token`, `ana`.
    fn of(token: &str) -> Result<Self> {
        token
            .strip_suffix("-token")
            .map(Self::named)
            .ok_or_else(|| Error::unauthorized("unknown credential"))
    }
}

impl Scoped for User {
    fn has_scope(&self, _scope: &str) -> bool {
        self.name == "root"
    }
}

/// How often the services authenticate a credential, and how often the handlers of `Kept` run.
#[derive(Debug, Clone, Default)]
struct Counts {
    authenticated: Arc<AtomicU32>,
    runs: Arc<AtomicU32>,
}

impl Counts {
    /// The user of `token`, counted as authenticated.
    fn user(&self, token: &str) -> Result<User> {
        self.authenticated.fetch_add(1, Ordering::SeqCst);
        User::of(token)
    }

    fn authenticated(&self) -> u32 {
        self.authenticated.load(Ordering::SeqCst)
    }
}

/// The service of `Notes`, generic over its state, which calls its own routes as tools.
struct Shelf<S> {
    title: S,
    counts: Counts,
    /// The tools of the router that serves it, set once it is made.
    tools: Arc<OnceLock<Tools>>,
    /// Where the tasks of two chats wait for each other.
    meeting: Arc<Barrier>,
}

/// The service of `Notes` that the tests serve.
type Notebook = Shelf<&'static str>;

impl<S: AsRef<str> + Send + Sync + 'static> Shelf<S> {
    /// The tools of the router that serves it, for `user`.
    fn tools_of(&self, user: &User) -> Tools {
        self.tools
            .get()
            .expect("the tools are set")
            .with_caller::<Self, Bearer>(User::named(&user.name))
    }

    /// What the shelf holds of `user`.
    fn notes(&self, user: &User) -> Result<Response<String>> {
        Ok(Response::new(format!(
            "{} of {}",
            self.title.as_ref(),
            user.name
        )))
    }
}

impl<S: AsRef<str> + Send + Sync + 'static> Authenticate<Bearer> for Shelf<S> {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        self.counts.user(&token)
    }
}

impl<S: AsRef<str> + Send + Sync + 'static> Authenticate<Session> for Shelf<S> {
    type Caller = User;

    async fn authenticate(&self, session: String) -> Result<User> {
        self.counts.user(&session)
    }
}

impl<S: AsRef<str> + Send + Sync + 'static> Authenticate<Stamp> for Shelf<S> {
    type Caller = User;

    async fn authenticate(&self, stamp: String) -> Result<User> {
        self.counts.user(&stamp)
    }
}

impl<S: AsRef<str> + Send + Sync + 'static> Authenticate<Token> for Shelf<S> {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        self.counts.user(&token)
    }
}

impl<S: AsRef<str> + Send + Sync + 'static> NotesServer for Shelf<S> {
    async fn open(&self) -> Result<Response<String>> {
        Ok(Response::new("for everyone".into()))
    }

    async fn mine(&self, user: &User) -> Result<Response<String>> {
        self.notes(user)
    }

    async fn greeting(&self, user: Option<&User>) -> Result<Response<String>> {
        Ok(Response::new(
            user.map_or("no one".into(), |user| user.name.clone()),
        ))
    }

    async fn admin(&self, user: &User) -> Result<Response<String>> {
        self.notes(user)
    }

    async fn either(&self, user: &User) -> Result<Response<String>> {
        self.notes(user)
    }

    async fn save(&self, user: &User) -> Result<Response<String>> {
        self.notes(user)
    }

    async fn stamped(&self, user: &User) -> Result<Response<String>> {
        self.notes(user)
    }

    async fn loose(&self, user: &User, _filter: Loose) -> Result<Response<String>> {
        self.notes(user)
    }

    async fn whose(&self, user: &User) -> Result<Response<String>> {
        let request = RequestId::current().map_or("no request".into(), |id| id.to_string());

        Ok(Response::new(format!("{} in {request}", user.name)))
    }

    async fn copied(&self, user: &User) -> Result<Response<String>> {
        let output = self.tools_of(user).call("notes_whose", json!({})).await;

        Ok(Response::new(output.into_text()))
    }

    async fn chat(&self, user: &User) -> Result<Response<JsonLines<String>>> {
        let tools = self.tools_of(user);
        let (sent, answers) = mpsc::unbounded_channel();

        for _ in 0..3 {
            let call = tools.call("notes_whose", json!({}));
            let (sent, meeting) = (sent.clone(), Arc::clone(&self.meeting));

            tokio::spawn(async move {
                meeting.wait().await;
                sent.send(call.await.into_text())
            });
        }

        Ok(Response::new(JsonLines::new(stream::unfold(
            answers,
            async |mut answers| Some((answers.recv().await?, answers)),
        ))))
    }
}

/// The service of `Kept`.
struct Pantry(Counts);

impl Pantry {
    /// The answer of a run of a handler for `name`.
    fn run(&self, name: &str) -> Result<Response<String>> {
        let run = self.0.runs.fetch_add(1, Ordering::SeqCst) + 1;

        Ok(Response::new(format!("{name}, run {run}")))
    }
}

impl Authenticate<Bearer> for Pantry {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        self.0.user(&token)
    }
}

impl Authenticate<Key> for Pantry {
    type Caller = User;

    async fn authenticate(&self, key: String) -> Result<User> {
        self.0.user(&key)
    }
}

impl KeptServer for Pantry {
    async fn mine(&self, user: &User) -> Result<Response<String>> {
        self.run(&user.name)
    }

    async fn greeting(&self, user: Option<&User>) -> Result<Response<String>> {
        self.run(user.map_or("no one", |user| &user.name))
    }

    async fn either(&self, user: &User) -> Result<Response<String>> {
        self.run(&user.name)
    }

    async fn open(&self) -> Result<Response<String>> {
        self.run("everyone")
    }

    async fn write(&self, _user: &User) -> Result<Response<()>> {
        Ok(Response::new(()))
    }
}

/// A caller that is not a user.
#[derive(Debug)]
struct Operator {
    shift: u32,
}

/// The service of `Ops`.
struct Desk;

impl Authenticate<Key> for Desk {
    type Caller = Operator;

    async fn authenticate(&self, key: String) -> Result<Operator> {
        let shift = key
            .parse()
            .map_err(|_| Error::unauthorized("unknown key"))?;

        Ok(Operator { shift })
    }
}

impl Authenticate<Bearer> for Desk {
    type Caller = Operator;

    async fn authenticate(&self, _token: String) -> Result<Operator> {
        Err(Error::unauthorized("no token is an operator's"))
    }
}

impl OpsServer for Desk {
    async fn status(&self, operator: &Operator) -> Result<Response<String>> {
        Ok(Response::new(format!("shift {}", operator.shift)))
    }

    async fn token(&self, operator: &Operator) -> Result<Response<String>> {
        Ok(Response::new(format!("shift {}", operator.shift)))
    }
}

/// A token that opens `Front` and `Back`, and says nothing more.
fn opens(token: &str) -> Result<()> {
    match token {
        "open" => Ok(()),
        _ => Err(Error::unauthorized("unknown token")),
    }
}

/// The service of `Door`.
struct Front;

impl Authenticate<Bearer> for Front {
    type Caller = ();

    async fn authenticate(&self, token: String) -> Result<()> {
        opens(&token)
    }
}

impl DoorServer for Front {
    async fn open(&self, (): &()) -> Result<Response<String>> {
        Ok(Response::new("the door".into()))
    }
}

/// The service of `Gate`.
struct Back;

impl Authenticate<Bearer> for Back {
    type Caller = ();

    async fn authenticate(&self, token: String) -> Result<()> {
        opens(&token)
    }
}

impl GateServer for Back {
    async fn open(&self, (): &()) -> Result<Response<String>> {
        Ok(Response::new("the gate".into()))
    }
}

/// The router of the api, its tools, all exposed, and the counts of its services.
fn lab() -> (axum::Router, Tools, Counts) {
    let counts = Counts::default();
    let own = Arc::new(OnceLock::new());
    let api = Lab::router(LabServices {
        notes: Shelf {
            title: "notes",
            counts: counts.clone(),
            tools: Arc::clone(&own),
            meeting: Arc::new(Barrier::new(6)),
        },
        kept: Pantry(counts.clone()),
        ops: Desk,
        door: Front,
        gate: Back,
    });
    let tools = Tools::new(Lab::openapi(), api.clone()).all();

    own.set(tools.clone()).expect("the tools are set once");
    (api, tools, counts)
}

/// The head of a request with `headers`.
fn request(headers: &[(&'static str, &'static str)]) -> Parts {
    let (mut request, ()) = http::Request::new(()).into_parts();

    for (name, value) in headers {
        request
            .headers
            .insert(*name, http::HeaderValue::from_static(value));
    }

    request
}

/// The status and the text of a call of `name`, with no arguments: the text of an answer that is one, without its
/// quotes, and no text for an error.
async fn call(tools: &Tools, name: &str) -> (u16, String) {
    let output = tools.call(name, json!({})).await;
    let status = output.status().map_or(0, |status| status.as_u16());
    let text = match output.is_error() {
        true => String::new(),
        false => output.text().trim_matches('"').to_owned(),
    };

    (status, text)
}

/// What [`call`] gives for an answer of `text`.
fn answered(text: &str) -> (u16, String) {
    (200, text.to_owned())
}

/// What [`call`] gives for an error of `status`.
fn refused(status: StatusCode) -> (u16, String) {
    (status.as_u16(), String::new())
}

#[tokio::test]
async fn a_call_given_nothing_is_no_ones() {
    let (_, tools, counts) = lab();

    assert_eq!(call(&tools, "notes_open").await, answered("for everyone"));
    assert_eq!(call(&tools, "notes_greeting").await, answered("no one"));
    assert_eq!(
        call(&tools, "notes_mine").await,
        refused(StatusCode::UNAUTHORIZED)
    );
    assert_eq!(counts.authenticated(), 0);
}

#[tokio::test]
async fn a_handler_receives_the_caller_given_and_no_credential_is_read() {
    let (_, tools, counts) = lab();
    let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));

    // Once, for any number of calls.
    assert_eq!(call(&anas, "notes_mine").await, answered("notes of ana"));
    assert_eq!(call(&anas, "notes_greeting").await, answered("ana"));

    // A token of another user's, or one that is not well formed, is not read either.
    for token in ["Bearer bob-token", "Bearer nope", "Bearer"] {
        let anas = anas.for_request(&request(&[("authorization", token)]));

        assert_eq!(call(&anas, "notes_mine").await, answered("notes of ana"));
    }

    assert_eq!(counts.authenticated(), 0);

    // The tools it was given on are no one's still.
    assert_eq!(
        call(&tools, "notes_mine").await,
        refused(StatusCode::UNAUTHORIZED)
    );
}

#[tokio::test]
async fn the_last_caller_given_to_a_service_is_its_caller() {
    let (_, tools, _) = lab();
    let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));
    let bobs = anas.with_caller::<Notebook, Bearer>(User::named("bob"));

    assert_eq!(call(&bobs, "notes_mine").await, answered("notes of bob"));
    assert_eq!(call(&anas, "notes_mine").await, answered("notes of ana"));
}

#[tokio::test]
async fn a_caller_is_of_any_type_and_any_scheme() {
    let (_, tools, _) = lab();

    let operators = tools.with_caller::<Desk, Key>(Operator { shift: 3 });

    assert_eq!(call(&operators, "ops_status").await, answered("shift 3"));

    let open = tools.with_caller::<Front, Bearer>(());

    assert_eq!(call(&open, "door_open").await, answered("the door"));

    let stamped = tools.with_caller::<Notebook, Stamp>(User::named("ana"));

    assert_eq!(
        call(&stamped, "notes_stamped").await,
        answered("notes of ana")
    );
}

#[tokio::test]
async fn a_handler_gives_its_own_caller_to_a_service_generic_over_its_state() {
    let (_, tools, counts) = lab();
    let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));
    let output = anas.call("notes_copied", json!({})).await;

    assert!(
        output.text().contains("ana in no request"),
        "{}",
        output.text()
    );
    assert_eq!(counts.authenticated(), 0);
}

#[tokio::test]
async fn a_caller_opens_the_routes_of_its_service_and_its_scheme_alone() {
    let (_, tools, _) = lab();
    let unauthorized = refused(StatusCode::UNAUTHORIZED);

    // Two services of one scheme, whose callers are of two types.
    let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));

    assert_eq!(call(&anas, "ops_token").await, unauthorized);
    assert_eq!(call(&anas, "notes_stamped").await, unauthorized);

    let both = anas.with_caller::<Desk, Bearer>(Operator { shift: 3 });

    assert_eq!(call(&both, "ops_token").await, answered("shift 3"));
    assert_eq!(call(&both, "ops_status").await, unauthorized);
    assert_eq!(call(&both, "notes_mine").await, answered("notes of ana"));

    // Two services of one scheme, whose callers are of one type.
    assert_eq!(call(&both, "kept_mine").await, unauthorized);

    let front = tools.with_caller::<Front, Bearer>(());

    assert_eq!(call(&front, "gate_open").await, unauthorized);

    let front = front.with_caller::<Back, Bearer>(());

    assert_eq!(call(&front, "gate_open").await, answered("the gate"));
    assert_eq!(call(&front, "door_open").await, answered("the door"));
}

#[tokio::test]
async fn an_alternative_takes_the_first_scheme_given_a_caller() {
    let (_, tools, counts) = lab();
    let sessions = tools.with_caller::<Notebook, Session>(User::named("ana"));

    assert_eq!(
        call(&sessions, "notes_either").await,
        answered("notes of ana")
    );

    // Before the credential of the scheme that comes first.
    let tokens = sessions.for_request(&request(&[("authorization", "Bearer bob-token")]));

    assert_eq!(
        call(&tokens, "notes_either").await,
        answered("notes of ana")
    );
    assert_eq!(counts.authenticated(), 0);

    let both = sessions.with_caller::<Notebook, Bearer>(User::named("eve"));

    assert_eq!(call(&both, "notes_either").await, answered("notes of eve"));
}

#[tokio::test]
async fn the_scopes_of_a_caller_given_are_checked() {
    let (_, tools, _) = lab();
    let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));
    let roots = tools.with_caller::<Notebook, Bearer>(User::named("root"));

    assert_eq!(
        call(&anas, "notes_admin").await,
        refused(StatusCode::FORBIDDEN)
    );
    assert_eq!(call(&roots, "notes_admin").await, answered("notes of root"));

    let anas = tools.with_caller::<Pantry, Key>(User::named("ana"));

    assert_eq!(
        call(&anas, "kept_either").await,
        refused(StatusCode::FORBIDDEN)
    );
}

#[tokio::test]
async fn the_origin_of_a_cookie_is_not_checked_for_a_caller_given() {
    let (_, tools, _) = lab();
    let elsewhere = tools.for_request(&request(&[
        ("cookie", "session=bob-token"),
        ("sec-fetch-site", "cross-site"),
    ]));

    assert_eq!(
        call(&elsewhere, "notes_save").await,
        refused(StatusCode::FORBIDDEN)
    );

    let anas = elsewhere.with_caller::<Notebook, Session>(User::named("ana"));

    assert_eq!(call(&anas, "notes_save").await, answered("notes of ana"));
}

#[tokio::test]
async fn a_cached_route_is_run_for_each_caller_given() {
    let (_, tools, _) = lab();
    let anas = tools.with_caller::<Pantry, Bearer>(User::named("ana"));
    let bobs = tools.with_caller::<Pantry, Bearer>(User::named("bob"));

    assert_eq!(call(&anas, "kept_mine").await, answered("ana, run 1"));
    assert_eq!(call(&bobs, "kept_mine").await, answered("bob, run 2"));
    assert_eq!(call(&anas, "kept_mine").await, answered("ana, run 3"));

    let roots = tools.with_caller::<Pantry, Key>(User::named("root"));
    let eves = roots.with_caller::<Pantry, Bearer>(User::named("eve"));

    assert_eq!(call(&roots, "kept_either").await, answered("root, run 4"));
    assert_eq!(
        call(&eves, "kept_either").await,
        refused(StatusCode::FORBIDDEN)
    );
}

#[tokio::test]
async fn a_caller_given_neither_reads_nor_fills_the_answers_kept() {
    let (_, tools, _) = lab();
    let bobs = tools.for_request(&request(&[("authorization", "Bearer bob-token")]));
    let anas = bobs.with_caller::<Pantry, Bearer>(User::named("ana"));

    for (name, credential) in [("kept_mine", "bob"), ("kept_greeting", "bob")] {
        let kept = call(&bobs, name).await;

        assert!(kept.1.starts_with(credential), "{kept:?}");
        assert!(call(&anas, name).await.1.starts_with("ana"), "{name}");
        assert_eq!(call(&bobs, name).await, kept, "{name}");
    }

    // The answer of a call with no credential, whose key a caller given would share.
    let kept = call(&tools, "kept_greeting").await;
    let anas = tools.with_caller::<Pantry, Bearer>(User::named("ana"));

    assert!(kept.1.starts_with("no one"), "{kept:?}");
    assert!(call(&anas, "kept_greeting").await.1.starts_with("ana"));
    assert_eq!(call(&tools, "kept_greeting").await, kept);
}

#[tokio::test]
async fn a_call_whose_route_is_given_no_caller_uses_the_cache() {
    let (_, tools, _) = lab();
    let anas = tools.with_caller::<Pantry, Bearer>(User::named("ana"));

    // A public route, then a write, which forgets its group's answers.
    assert_eq!(call(&anas, "kept_open").await, answered("everyone, run 1"));
    assert_eq!(call(&anas, "kept_open").await, answered("everyone, run 1"));
    assert_eq!(call(&anas, "kept_write").await.0, 204);
    assert_eq!(call(&anas, "kept_open").await, answered("everyone, run 2"));

    // A protected one, its caller given to another service.
    let bobs = tools
        .with_caller::<Notebook, Bearer>(User::named("ana"))
        .for_request(&request(&[("authorization", "Bearer bob-token")]));

    assert_eq!(call(&bobs, "kept_mine").await, answered("bob, run 3"));
    assert_eq!(call(&bobs, "kept_mine").await, answered("bob, run 3"));
}

#[tokio::test]
async fn a_caller_and_a_request_are_given_in_either_order() {
    let (_, tools, _) = lab();
    let chat = axum::Router::new().route(
        "/chat",
        axum::routing::get(move |head: Parts| async move {
            let ana = || User::named("ana");
            let mut answers = Vec::new();

            for tools in [
                tools
                    .with_caller::<Notebook, Bearer>(ana())
                    .for_request(&head),
                tools
                    .for_request(&head)
                    .with_caller::<Notebook, Bearer>(ana()),
            ] {
                answers.push([
                    call(&tools, "notes_whose").await,
                    call(&tools, "ops_status").await,
                ]);
            }

            axum::Json(answers)
        }),
    );
    let served = server::builder()
        .with(server::request_id())
        .into_router(chat);
    let url = quoll::test::spawn(served).await;
    let answers: Vec<[(u16, String); 2]> = reqwest::Client::new()
        .get(format!("{url}/chat"))
        .bearer_auth("bob-token")
        .header("x-api-key", "7")
        .header("x-request-id", "the-chat")
        .send()
        .await
        .expect("the server answers")
        .json()
        .await
        .expect("the answers");
    // Ana's notes, whose caller is given, and the operator of the request's own key.
    let expected = [answered("ana in the-chat"), answered("shift 7")];

    assert_eq!(answers, [expected.clone(), expected]);
}

/// Ana's tools, their caller given in the handler of the request `id`, and the head of that request.
async fn given_in(id: &'static str, tools: &Tools) -> (Tools, Parts) {
    let kept = Arc::new(Mutex::new(None));
    let chat = {
        let (kept, tools) = (Arc::clone(&kept), tools.clone());

        axum::Router::new().route(
            "/chat",
            axum::routing::get(async move |head: Parts| {
                let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));

                *kept.lock().expect("no test panics with the lock") = Some((anas, head));
            }),
        )
    };
    let served = server::builder()
        .with(server::request_id())
        .into_router(chat);
    let url = quoll::test::spawn(served).await;

    reqwest::Client::new()
        .get(format!("{url}/chat"))
        .header("x-request-id", id)
        .send()
        .await
        .expect("the server answers");

    let given = kept.lock().expect("no test panics with the lock").take();

    given.expect("the handler ran")
}

#[tokio::test]
async fn a_call_has_the_id_of_its_request_or_of_the_handler_that_gave_its_caller() {
    let (_, tools, _) = lab();
    let (anas, _) = given_in("a", &tools).await;
    let (_, second) = given_in("b", &tools).await;
    let bare = request(&[]);

    let cases = [
        ("a caller alone", anas.clone(), "a"),
        // The request's own id first, in either order.
        ("a caller, then b", anas.for_request(&second), "b"),
        (
            "b, then a caller",
            given_in("a", &tools.for_request(&second)).await.0,
            "b",
        ),
        (
            "b, then a caller out of a handler",
            tools
                .for_request(&second)
                .with_caller::<Notebook, Bearer>(User::named("ana")),
            "b",
        ),
        // A request with no id, in either order.
        ("a caller, then no id", anas.for_request(&bare), "a"),
        (
            "no id, then a caller",
            given_in("a", &tools.for_request(&bare)).await.0,
            "a",
        ),
        // A second caller, out of a handler or in another one.
        (
            "two callers, one out of a handler",
            anas.with_caller::<Notebook, Bearer>(User::named("ana")),
            "a",
        ),
        (
            "two callers, each in a handler",
            given_in("c", &anas).await.0,
            "c",
        ),
    ];

    for (case, tools, id) in cases {
        assert_eq!(
            call(&tools, "notes_whose").await,
            answered(&format!("ana in {id}")),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_request_that_a_tool_call_made_keeps_the_caller_given_to_it() {
    let (_, inner, counts) = lab();
    let bobs = inner.with_caller::<Notebook, Bearer>(User::named("bob"));
    // A route of the api as another router serves it: it calls tools for the request of the tool call it is.
    let outer = |inner: Tools| {
        let router = axum::Router::new().route(
            "/lab/open",
            axum::routing::get(async move |head: Parts| {
                let (status, text) = call(&inner.for_request(&head), "notes_mine").await;

                if status == 200 {
                    text
                } else {
                    format!("refused, {status}")
                }
            }),
        );

        Tools::new(Lab::openapi(), router).all()
    };

    let anas = outer(inner.clone()).with_caller::<Notebook, Bearer>(User::named("ana"));

    assert_eq!(call(&anas, "notes_open").await, answered("notes of ana"));

    // The caller given to the inner tools themselves comes first.
    let anas = outer(bobs).with_caller::<Notebook, Bearer>(User::named("ana"));

    assert_eq!(call(&anas, "notes_open").await, answered("notes of bob"));

    // With none given to the tool call, the request has none.
    assert_eq!(
        call(&outer(inner), "notes_open").await,
        answered("refused, 401")
    );
    assert_eq!(counts.authenticated(), 0);
}

#[tokio::test]
async fn two_chats_at_once_keep_their_users_and_their_requests() {
    let (api, _, _) = lab();
    // The deadline of each request has passed before its handler runs, and its calls come after its answer.
    let served = server::builder()
        .with(server::request_id())
        .with(server::timeout(Duration::ZERO))
        .into_router(api);
    let url = quoll::test::spawn(served).await;
    // A chat that is refused leaves the other waiting for its tasks: each is bounded, so that the test fails.
    let chat = async |user: &str| {
        let answer = reqwest::Client::new()
            .post(format!("{url}/lab/chat"))
            .bearer_auth(format!("{user}-token"))
            .header("x-request-id", format!("chat-of-{user}"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .unwrap_or_else(|error| panic!("the chat of {user} has no answer: {error}"));

        assert_eq!(answer.status(), StatusCode::OK, "the chat of {user}");
        answer
            .text()
            .await
            .unwrap_or_else(|error| panic!("the chat of {user} does not end: {error}"))
    };

    let (ana, bob) = tokio::join!(chat("ana"), chat("bob"));

    for (user, lines) in [("ana", ana), ("bob", bob)] {
        let answers: Vec<String> = lines
            .lines()
            .map(|line| serde_json::from_str(line).expect("an answer"))
            .collect();
        let own = format!("\"{user} in chat-of-{user}\"");

        assert_eq!(answers, [own.clone(), own.clone(), own]);
    }
}

#[tokio::test]
async fn neither_the_model_nor_the_network_gives_a_caller() {
    let (api, tools, counts) = lab();
    let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));

    // A key that the scheme of the route would read, which the model writes in a map of any key.
    let written = json!({ "filter": { "label": "a", "token": "bob-token" } });
    let output = anas.call("notes_loose", written).await;

    assert_eq!(output.status(), Some(StatusCode::UNAUTHORIZED));
    assert_eq!(counts.authenticated(), 0);

    // The router those tools call, over HTTP.
    let url = quoll::test::spawn(api).await;
    let answer = reqwest::get(format!("{url}/lab/mine"))
        .await
        .expect("the server answers");

    assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
}

#[cfg(feature = "mcp")]
#[test]
fn the_mcp_endpoint_refuses_tools_given_a_caller() {
    use quoll::tools::ErrorKind;

    let (_, tools, _) = lab();
    let anas = tools.with_caller::<Notebook, Bearer>(User::named("ana"));
    let requests = tools.for_request(&request(&[]));

    for given in [anas, requests] {
        let error = given.mcp("/mcp").unwrap_err();

        assert_eq!(error.kind(), ErrorKind::HasCaller);
        assert!(error.to_string().contains("given a caller"), "{error}");
    }

    // The tools they were given on have none.
    assert!(tools.mcp("/mcp").is_ok());
}
