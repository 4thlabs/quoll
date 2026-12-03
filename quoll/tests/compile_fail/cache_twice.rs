quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30s)]
        #[cache(fresh = 1min)]
        GET "/notes" => list() -> Vec<String>;
    }
}

fn main() {}
