use quoll::tools::Tools;
use quoll::{Authenticate, Basic, Bearer, Response, Result};

quoll::api! {
    #[client(none)]
    pub api Api = "/api";

    #[auth(Bearer)]
    pub group Notes {
        GET "/notes" => list() -> Vec<String>;
    }
}

struct User;

struct App;

impl Authenticate<Bearer> for App {
    type Caller = User;

    async fn authenticate(&self, _token: String) -> Result<User> {
        Ok(User)
    }
}

impl NotesServer for App {
    async fn list(&self, _user: &User) -> Result<Response<Vec<String>>> {
        Ok(Response::new(Vec::new()))
    }
}

fn main() {
    let tools = Tools::new(Api::openapi(), Api::router(ApiServices { notes: App }));
    let _ = tools.with_caller::<App, Basic>(User);
}
