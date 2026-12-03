quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30s)]
        HEAD "/notes" => check();
    }
}

fn main() {}
