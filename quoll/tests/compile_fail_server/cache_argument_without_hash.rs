use quoll::{Response, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A tag that compares, and does not hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Tag(pub String);

quoll::api! {
    pub api Api = "/api";

    pub group Notes {
        #[cache(fresh = 30s)]
        GET "/notes/{tag}" => list(tag: Tag) -> Vec<String>;
    }
}

struct App;

impl NotesServer for App {
    async fn list(&self, tag: Tag) -> Result<Response<Vec<String>>> {
        Ok(Response::new(vec![tag.0]))
    }
}

fn main() {
    let _ = Api::router(ApiServices { notes: App });
}
