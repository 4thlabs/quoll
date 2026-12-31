quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        GET "/notes" => list() -> String;
    }
}

fn main() {
    let _ = Api::client(8080);
}
