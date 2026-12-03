quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30s, capacity = 10s)]
        GET "/notes" => list() -> Vec<String>;
    }
}

fn main() {}
