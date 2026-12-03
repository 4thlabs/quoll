quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30s)]
        POST "/notes" => create(title: String);
    }
}

fn main() {}
