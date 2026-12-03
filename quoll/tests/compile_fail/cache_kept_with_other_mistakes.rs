quoll::api! {
    pub api Api = "/api";

    #[cache(fresh = 30s)]
    pub group Notes {
        #[cache(fresh = 30)]
        #[error(1)]
        GET "/notes" => list() -> Vec<String>;
        GET "/notes/{id}" => get() -> String;
    }
}

fn main() {}
