//! A contract of every kind of route a tool calls, and its service, for the tests of `quoll::tools`: each route
//! answers what it read, so that a test sees where each argument went.

use std::time::Duration;

use futures_util::stream;
use http::StatusCode;
use http::header::LOCATION;
use quoll::server::RequestId;
use quoll::{
    Authenticate, Bearer, Bytes, Created, Error, Events, Form, JsonLines, Response, Result, Text,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Book {
    pub id: i64,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewBook {
    pub title: String,
}

/// A query struct whose field `id` shares the name of a path parameter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Filter {
    /// Books of this id, which the path's `id` does not say.
    pub id: Option<i64>,
    pub tag: Option<String>,
}

/// A query struct that refuses a key it does not name, as a credential sent to a route that takes none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Strict {
    pub a: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Account {
    pub user: String,
    pub password: String,
}

/// What a route read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Seen {
    pub id: Option<i64>,
    pub filter: Option<Filter>,
    pub body: Option<String>,
    pub text: Option<String>,
    pub page: Option<u32>,
    pub tags: Vec<String>,
    pub ids: Vec<u32>,
    pub user: Option<String>,
}

quoll::api! {
    /// The books of a library.
    pub api Api = "/api";

    pub scheme Key = header "X-Api-Key";
    pub scheme Session = cookie "session";
    pub scheme Token = query "token";
    pub scheme Login = openid "https://accounts.example.com/.well-known/openid-configuration";

    #[auth(Bearer)]
    pub group Books {
        /// A book, by its id.
        ///
        /// The whole record, as it was last written.
        GET    "/books/{id}" => get(id: i64) -> Book;
        POST   "/books"      => add(book: NewBook) -> Created<Book>;
        PUT    "/books/{id}" => replace(id: i64, book: NewBook) -> Book;
        DELETE "/books/{id}" => remove(id: i64);
    }

    pub group Arguments {
        GET  "/shelves/{id}/books" => shelf(id: i64, query filter: Filter) -> Seen;
        POST "/notes?body={body}"  => note(body: Option<String>, text: Text) -> Seen;
        GET  "/headers"            => headers(header("X-Page") page: u32) -> Seen;
        GET  "/tagged?tags={tags}&ids={ids}"
            => tagged(#[join(",")] tags: Vec<String>, ids: Vec<u32>) -> Seen;
        POST "/token"              => token(account: Form<Account>) -> String;
        PATCH "/tidy"              => tidy(order: Option<NewBook>) -> Seen;
        GET  "/strict"             => strict(query strict: Strict) -> String;
        GET  "/peek"               => peek(header("X-Api-Key") key: Option<String>) -> String;
        GET  "/articles?filter[name]={name}&page[size]={size}"
            => articles(name: Option<String>, size: Option<u32>) -> Seen;
    }

    pub group Covers {
        PUT "/covers/{id}" => upload(id: i64, cover: Bytes);
        GET "/covers/{id}" => cover(id: i64) -> Bytes;
    }

    pub group Feeds {
        GET "/feed?count={count}"  => feed(count: u32) -> Events<Book>;
        GET "/lines?count={count}" => lines(count: u32) -> JsonLines<Book>;
        GET "/held"                => held() -> Events<Book>;
        GET "/failing"             => failing() -> Events<Book>;
        GET "/cut"                 => cut() -> JsonLines<Book>;
        GET "/stuck"               => stuck() -> Events<Book>;
        #[auth(Bearer)]
        GET "/private"             => private() -> Events<Book>;
    }

    pub group Schemes {
        #[auth(Key)]
        GET  "/key"         => key() -> String;
        #[auth(Session)]
        POST "/session"     => session(text: Text) -> String;
        #[auth(Token)]
        GET  "/by-token"    => by_token() -> String;
        #[auth(Login, scopes("books.read"))]
        GET  "/me"          => me() -> String;
        #[auth(Login, optional)]
        GET  "/maybe"       => maybe() -> String;
        #[auth(Login | Session | Token)]
        GET  "/either"      => either() -> String;
        GET  "/slow"        => slow() -> String;
        GET  "/request-id"  => request_id() -> String;
        GET  "/upstream"    => upstream() -> String;
    }
}

/// The service.
#[derive(Debug, Clone)]
pub struct App;

/// The user a credential stands for: `ana` for `secret`, `reader` with the scope `books.read` for `scoped`.
#[derive(Debug, Clone)]
pub struct User {
    name: String,
    scopes: Vec<String>,
}

fn known(credential: &str) -> Result<User> {
    match credential {
        "secret" | "late" => Ok(User {
            name: "ana".into(),
            scopes: Vec::new(),
        }),
        "scoped" => Ok(User {
            name: "reader".into(),
            scopes: vec!["books.read".into()],
        }),
        _ => Err(Error::unauthorized("unknown credential")),
    }
}

impl quoll::Scoped for User {
    fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|own| own == scope)
    }
}

impl Authenticate<Bearer> for App {
    type Caller = User;

    /// `slow` is refused after 50 ms, as by a provider that takes its time, and `late` is `ana` after 50 ms.
    async fn authenticate(&self, token: String) -> Result<User> {
        if token == "slow" || token == "late" {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        known(&token)
    }
}

impl Authenticate<Key> for App {
    type Caller = User;

    async fn authenticate(&self, key: String) -> Result<User> {
        known(&key)
    }
}

impl Authenticate<Session> for App {
    type Caller = User;

    async fn authenticate(&self, session: String) -> Result<User> {
        known(&session)
    }
}

impl Authenticate<Token> for App {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        known(&token)
    }
}

impl Authenticate<Login> for App {
    type Caller = User;

    async fn authenticate(&self, token: String) -> Result<User> {
        known(&token)
    }
}

pub(crate) fn book(id: i64) -> Book {
    Book {
        id,
        title: format!("book {id}"),
    }
}

impl BooksServer for App {
    async fn get(&self, _user: &User, id: i64) -> Result<Response<Book>> {
        match id {
            1..=9 => Ok(Response::new(book(id))),
            _ => Err(Error::not_found("no such book")),
        }
    }

    async fn add(&self, _user: &User, book: NewBook) -> Result<Response<Book>> {
        let book = Book {
            id: 10,
            title: book.title,
        };

        Ok(Response::new(book).header(LOCATION, "/api/books/10"))
    }

    async fn replace(&self, _user: &User, id: i64, book: NewBook) -> Result<Response<Book>> {
        Ok(Response::new(Book {
            id,
            title: book.title,
        }))
    }

    async fn remove(&self, _user: &User, _id: i64) -> Result<Response<()>> {
        Ok(Response::new(()))
    }
}

impl ArgumentsServer for App {
    async fn shelf(&self, id: i64, filter: Filter) -> Result<Response<Seen>> {
        Ok(Response::new(Seen {
            id: Some(id),
            filter: Some(filter),
            ..Seen::default()
        }))
    }

    async fn note(&self, body: Option<String>, text: Text) -> Result<Response<Seen>> {
        Ok(Response::new(Seen {
            body,
            text: Some(text.0),
            ..Seen::default()
        }))
    }

    async fn headers(&self, page: u32) -> Result<Response<Seen>> {
        Ok(Response::new(Seen {
            page: Some(page),
            ..Seen::default()
        }))
    }

    async fn tagged(&self, tags: Vec<String>, ids: Vec<u32>) -> Result<Response<Seen>> {
        Ok(Response::new(Seen {
            tags,
            ids,
            ..Seen::default()
        }))
    }

    async fn tidy(&self, order: Option<NewBook>) -> Result<Response<Seen>> {
        Ok(Response::new(Seen {
            body: Some(order.map_or_else(|| "none".to_owned(), |order| order.title)),
            ..Seen::default()
        }))
    }

    async fn strict(&self, strict: Strict) -> Result<Response<String>> {
        Ok(Response::new(strict.a.unwrap_or_else(|| "none".to_owned())))
    }

    async fn peek(&self, key: Option<String>) -> Result<Response<String>> {
        Ok(Response::new(key.unwrap_or_else(|| "none".to_owned())))
    }

    async fn articles(&self, name: Option<String>, size: Option<u32>) -> Result<Response<Seen>> {
        Ok(Response::new(Seen {
            body: name,
            page: size,
            ..Seen::default()
        }))
    }

    async fn token(&self, account: Form<Account>) -> Result<Response<String>> {
        match (account.user.as_str(), account.password.as_str()) {
            ("ana", "pw") => Ok(Response::new("secret".into())),
            _ => Err(Error::unauthorized("wrong user or password")),
        }
    }
}

impl CoversServer for App {
    async fn upload(&self, _id: i64, _cover: Bytes) -> Result<Response<()>> {
        Ok(Response::new(()))
    }

    async fn cover(&self, _id: i64) -> Result<Response<Bytes>> {
        Ok(Response::new(Bytes::new(vec![1, 2, 3])))
    }
}

impl FeedsServer for App {
    async fn feed(&self, count: u32) -> Result<Response<Events<Book>>> {
        Ok(Response::new(Events::new(stream::iter(
            (1..=i64::from(count)).map(book),
        ))))
    }

    async fn lines(&self, count: u32) -> Result<Response<JsonLines<Book>>> {
        Ok(Response::new(JsonLines::new(stream::iter(
            (1..=i64::from(count)).map(book),
        ))))
    }

    async fn held(&self) -> Result<Response<Events<Book>>> {
        use futures_util::StreamExt;

        let books = stream::iter([book(1), book(2)]).chain(stream::pending());

        Ok(Response::new(Events::new(books)))
    }

    async fn failing(&self) -> Result<Response<Events<Book>>> {
        let books = [Ok(book(1)), Err(Error::not_found("the shelf is gone"))];

        Ok(Response::new(Events::try_new(stream::iter(books))))
    }

    async fn private(&self, _user: &User) -> Result<Response<Events<Book>>> {
        use futures_util::StreamExt;

        let books = stream::iter([book(1)]).chain(stream::pending());

        Ok(Response::new(Events::new(books)))
    }

    async fn cut(&self) -> Result<Response<JsonLines<Book>>> {
        let books = [Ok(book(1)), Err(Error::internal("the store went away"))];

        Ok(Response::new(JsonLines::try_new(stream::iter(books))))
    }

    /// A route whose head never comes.
    async fn stuck(&self) -> Result<Response<Events<Book>>> {
        std::future::pending().await
    }
}

impl SchemesServer for App {
    async fn key(&self, user: &User) -> Result<Response<String>> {
        Ok(Response::new(user.name.clone()))
    }

    async fn session(&self, user: &User, text: Text) -> Result<Response<String>> {
        Ok(Response::new(format!("{}: {}", user.name, text.0)))
    }

    async fn by_token(&self, user: &User) -> Result<Response<String>> {
        Ok(Response::new(user.name.clone()))
    }

    async fn me(&self, user: &User) -> Result<Response<String>> {
        Ok(Response::new(user.name.clone()))
    }

    async fn maybe(&self, user: Option<&User>) -> Result<Response<String>> {
        Ok(Response::new(user.map_or_else(
            || "nobody".to_owned(),
            |user| user.name.clone(),
        )))
    }

    async fn either(&self, user: &User) -> Result<Response<String>> {
        Ok(Response::new(user.name.clone()))
    }

    async fn slow(&self) -> Result<Response<String>> {
        tokio::time::sleep(Duration::from_secs(2)).await;
        Ok(Response::new("late".into()))
    }

    async fn upstream(&self) -> Result<Response<String>> {
        Err(Error::new(StatusCode::BAD_GATEWAY, "the upstream is down"))
    }

    async fn request_id(&self) -> Result<Response<String>> {
        let id = RequestId::current().map_or_else(|| "none".to_owned(), |id| id.to_string());

        Ok(Response::new(id))
    }
}

/// The api's router.
pub(crate) fn router() -> axum::Router {
    Api::router(ApiServices {
        books: App,
        arguments: App,
        covers: App,
        feeds: App,
        schemes: App,
    })
}
