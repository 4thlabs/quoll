//! A contract with a route of each kind of result and of each scheme, whose client is built with every helper of
//! quoll, for wasm32: what a page calls. Each future the client returns is checked `Send`.

use std::future::IntoFuture;
use std::time::Duration;

use quoll::client::{self, TokenSource};
use quoll::{ByteStream, Bytes, Call, Created, Events, Form, JsonLines, Text};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub id: i64,
    pub title: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Login {
    pub user: String,
    pub password: String,
}

quoll::api! {
    #[server(none)]
    pub api Api = "/api";

    pub scheme Key = header "X-Api-Key";
    pub scheme Session = cookie "session";
    pub scheme Token = query "token";

    #[auth(Bearer)]
    pub group Notes {
        GET "/notes" => list() -> Vec<Note>;
        GET "/notes/{id}" => get(id: i64) -> Option<Note>;
        POST "/notes" => create(note: Note) -> Created<Note>;
        DELETE "/notes/{id}" => remove(id: i64);
        GET "/notes/{id}/text" => text(id: i64) -> Text;
        GET "/notes/{id}/file" => file(id: i64) -> Bytes;
        GET "/notes/events" => events() -> Events<Note>;
        GET "/notes/export" => export() -> JsonLines<Note>;
        GET "/notes/logs" => logs() -> ByteStream;
    }

    #[auth(Basic | Key | Session | Token)]
    pub group Admin {
        POST "/login" => login(login: Form<Login>) -> String;
    }
}

/// A token that never expires.
struct Fixed;

impl TokenSource for Fixed {
    async fn token(&self) -> quoll::Result<String> {
        Ok("t-1".to_owned())
    }

    async fn refresh(&self, refused: &str) -> quoll::Result<String> {
        Ok(refused.to_owned())
    }
}

/// The client of the contract with every helper.
///
/// # Errors
///
/// When the client cannot be built.
pub fn api(url: &str) -> quoll::Result<ApiClient> {
    client::builder()
        .with(client::bearer_from(Fixed))
        .with(client::basic("ana", "secret"))
        .with(client::key::<Key>("k-1"))
        .with(client::key::<Session>("s-1"))
        .with(client::key::<Token>("q-1"))
        .with(client::on_request(
            |_: &mut reqwest::Request, _: &quoll::Route| {},
        ))
        .with(client::redirects(5))
        .with(client::retry(3))
        .with(client::request_id())
        .with(client::timeout(Duration::from_secs(10)))
        .with(client::user_agent("quoll-wasm32"))
        .with(client::trace())
        .build::<Api>(url)
}

fn is_send<T: Send>(_: T) {}

/// Each call, its answer and the streams of its result are `Send`, as natively.
pub fn sent(api: &ApiClient) {
    let notes = api.notes();
    let admin = api.admin();
    let login = Login {
        user: "ana".to_owned(),
        password: "secret".to_owned(),
    };

    is_send(notes.list().into_future());
    is_send(notes.list().response());
    is_send(notes.get(1).timeout(Duration::from_secs(1)).into_future());
    is_send(
        notes
            .create(Note {
                id: 1,
                title: "Milk".to_owned(),
            })
            .into_future(),
    );
    is_send(notes.remove(1).into_future());
    is_send(notes.text(1).into_future());
    is_send(notes.file(1).into_future());
    is_send(notes.events().into_future());
    is_send(notes.export().into_future());
    is_send(notes.logs().into_future());
    is_send(admin.login(Form(login)).into_future());

    let api = api.clone();

    is_send(client::follow(async move || api.notes().events().await));
}

/// The streams of a result are `Send`.
pub fn streams(events: Events<Note>, lines: JsonLines<Note>, chunks: ByteStream) {
    is_send(events);
    is_send(lines);
    is_send(chunks);
}

#[cfg(feature = "tunnel")]
pub mod tunnel {
    //! A contract with a route `-> TcpTunnel`, which a browser cannot open.

    use quoll::TcpTunnel;

    quoll::api! {
        #[server(none)]
        pub api Docker = "/v1.47";

        pub group Exec {
            POST "/exec/{id}/start" => start(id: &str) -> TcpTunnel;
        }
    }
}
