use std::ops::Deref;

quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        GET "/notes" => list() -> String;
    }
}

struct Url(String);

impl Deref for Url {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

fn main() {
    let url = Url("http://localhost:8080".to_owned());
    let _ = Api::client(&url);
}
