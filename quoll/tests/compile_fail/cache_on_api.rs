quoll::api! {
    #[cache(fresh = 30s)]
    pub api Api = "/api";

    pub group Notes {
        GET "/notes" => list() -> Vec<String>;
    }
}

fn main() {}
