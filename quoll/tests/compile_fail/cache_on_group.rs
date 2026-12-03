quoll::api! {
    pub api Api = "/api";

    #[cache(fresh = 30s)]
    pub group Notes {
        GET "/notes" => list() -> Vec<String>;
    }
}

fn main() {}
