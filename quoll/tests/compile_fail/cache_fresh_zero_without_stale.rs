quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 0s)]
        GET "/notes" => list() -> Vec<String>;
    }
}

fn main() {}
