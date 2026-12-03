quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(stale = 5min)]
        GET "/notes" => list() -> Vec<String>;
    }
}

fn main() {}
