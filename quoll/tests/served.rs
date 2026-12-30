//! What `Api::client` and `client::Builder::build` take, a `quoll::client::Served`: a reference to a URL, a `str`, a
//! `String` or a `Cow<str>`, or to std's pointers to one, each of which calls the api it names.

#![cfg(all(feature = "server", feature = "client"))]

use std::borrow::Cow;
use std::cell::RefCell;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};

use quoll::{Response, Result, client};

use crate::support::bound::bound;

mod support {
    pub(crate) mod bound;
}

quoll::api! {
    api Api = "/api";

    group Hello {
        GET "/hello" => hello() -> String;
    }
}

struct App;

impl HelloServer for App {
    async fn hello(&self) -> Result<Response<String>> {
        Ok(Response::new("hello".to_owned()))
    }
}

/// The URL that [`URL`] gives, set by the test before it reads it.
static SERVED: OnceLock<String> = OnceLock::new();

/// A URL in a `static`, as an application keeps one.
static URL: LazyLock<String> =
    LazyLock::new(|| SERVED.get().expect("the test sets the URL first").clone());

/// Serves the api on a free port: its address.
async fn served() -> SocketAddr {
    let (listener, address) = bound().await;
    let router = Api::router(ApiServices { hello: App });

    tokio::spawn(async move { axum::serve(listener, router).await });

    address
}

/// A client of the api at `url` from each form of a URL. Each is built in its own statement, so that a guard is
/// dropped before the next borrows its lock.
fn clients(address: SocketAddr, url: &str) -> Result<Vec<ApiClient>> {
    let string = url.to_owned();
    let nested: &&str = &url;
    let mut owned = url.to_owned();
    let given: Option<&str> = Some(url);
    let cell = RefCell::new(url.to_owned());
    let mutex = Mutex::new(url.to_owned());
    let lock = RwLock::new(url.to_owned());
    let mut clients = Vec::new();

    clients.push(Api::client(url)?);
    clients.push(Api::client(&string)?);
    clients.push(Api::client(nested)?);
    clients.push(Api::client(&format!("http://{address}"))?);
    clients.push(Api::client(&mut owned)?);
    clients.push(Api::client(&Arc::new(string.clone()))?);
    clients.push(Api::client(&Rc::new(string.clone()))?);
    clients.push(Api::client(&Box::new(string.clone()))?);
    clients.push(Api::client(&Arc::<str>::from(url))?);
    clients.push(Api::client(&Box::<str>::from(url))?);
    clients.push(Api::client(&Cow::Borrowed(url))?);
    clients.push(Api::client(&URL)?);
    clients.push(Api::client(&LazyLock::new(|| string.clone()))?);
    clients.push(Api::client(&cell.borrow())?);
    clients.push(Api::client(&cell.borrow_mut())?);
    clients.push(Api::client(
        &mutex.lock().expect("the lock is not poisoned"),
    )?);
    clients.push(Api::client(
        &lock.read().expect("the lock is not poisoned"),
    )?);
    clients.push(Api::client(
        &lock.write().expect("the lock is not poisoned"),
    )?);
    clients.push(given.map(Api::client).transpose()?.expect("a URL is given"));
    clients.push(client::builder().build::<Api>(url)?);
    clients.push(client::builder().build::<Api>(&string)?);
    clients.push(client::builder().build::<Api>(&Arc::new(string.clone()))?);

    Ok(clients)
}

#[tokio::test]
async fn each_form_of_a_url_calls_the_api() -> Result<()> {
    let address = served().await;
    let url = format!("http://{address}");

    SERVED
        .set(url.clone())
        .expect("only this test sets the URL");

    let clients = clients(address, &url)?;

    assert_eq!(clients.len(), 22);

    for api in clients {
        let said = api.hello().hello().await.expect("the api answers");

        assert_eq!(said, "hello");
    }

    Ok(())
}

#[test]
fn a_url_that_is_not_an_api_is_refused_as_before() {
    let error = Api::client(&String::from("ftp://localhost")).expect_err("ftp is not http");

    assert!(error.to_string().contains("`http` or `https`, not `ftp`"));
}
