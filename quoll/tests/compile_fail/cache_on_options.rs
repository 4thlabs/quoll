quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30s)]
        OPTIONS "/notes" => options();
    }
}

fn main() {}
