quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30s)]
        GET "/notes/changes" => changes() -> Events<String>;
    }
}

fn main() {}
