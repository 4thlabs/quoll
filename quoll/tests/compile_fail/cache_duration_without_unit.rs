quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30)]
        GET "/notes" => list() -> Vec<String>;
    }
}

fn main() {}
