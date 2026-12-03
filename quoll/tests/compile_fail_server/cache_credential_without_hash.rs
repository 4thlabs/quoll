use http::request::Parts;
use quoll::openapi::SecurityScheme;
use quoll::{Authenticate, Response, Result, Scheme, ServerScheme};

/// A request signed with a key the server knows.
pub struct Hmac;

/// What a signed request carries: it compares, and does not hash.
#[derive(Clone, PartialEq, Eq)]
pub struct Signed {
    key_id: String,
}

impl Scheme for Hmac {
    const NAME: &'static str = "Hmac";
}

impl ServerScheme for Hmac {
    type Credential = Signed;

    fn read(request: &Parts) -> Result<Option<Signed>> {
        Ok(request.headers.get("X-Signature").map(|_| Signed { key_id: "k".into() }))
    }

    fn openapi() -> SecurityScheme {
        SecurityScheme::header("X-Signature")
    }
}

quoll::api! {
    #[client(none)]
    pub api Api = "/api";

    #[auth(Hmac)]
    pub group Notes {
        #[cache(fresh = 30s)]
        GET "/notes" => list() -> Vec<String>;
    }
}

struct App;

impl Authenticate<Hmac> for App {
    type Caller = String;

    async fn authenticate(&self, signed: Signed) -> Result<String> {
        Ok(signed.key_id)
    }
}

impl NotesServer for App {
    async fn list(&self, caller: &String) -> Result<Response<Vec<String>>> {
        Ok(Response::new(vec![caller.clone()]))
    }
}

fn main() {
    let _ = Api::router(ApiServices { notes: App });
}
