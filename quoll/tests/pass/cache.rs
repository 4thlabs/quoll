use quoll::{Bytes, Created, Text};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub id: i64,
}

quoll::api! {
    pub api Api = "/api";

    /// Answers kept by their credential, of one scheme or another, and their arguments.
    #[auth(Bearer | Basic)]
    pub group Notes {
        #[cache(fresh = 30s, stale = 5min, capacity = 1000)]
        GET "/notes/{id}" => get(id: i64) -> Note;
        #[cache(fresh = 500ms)]
        GET "/notes?contains={contains}&tag={tags}" => list(contains: Option<String>, tags: Vec<String>, header("X-Tenant") tenant: String) -> Vec<Note>;
        #[cache(fresh = 1h)]
        GET "/notes/{id}/text" => text(id: i64) -> Text;
        #[cache(fresh = 1d)]
        #[auth(Bearer, optional)]
        GET "/notes/{id}/raw" => raw(id: &str) -> Bytes;
        POST "/notes" => create(note: Note) -> Created<Note>;
        DELETE "/notes/{id}" => delete(id: i64);
    }

    /// Answers shared by every caller.
    pub group Open {
        #[cache(fresh = 10s)]
        GET "/count" => count() -> u32;
        /// Stale at once: each read gets the answer kept, and reloads it.
        #[cache(fresh = 0s, stale = 1min)]
        GET "/total" => total() -> u32;
    }
}

fn main() {
    let _api = Api;
}
