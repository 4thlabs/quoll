use quoll::client;

quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        GET "/notes" => list() -> String;
    }
}

fn main() {
    let url = String::from("http://localhost:8080");
    let _ = client::builder().build::<Api>(url);
}
