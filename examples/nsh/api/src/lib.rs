//! The contract of the nsh example, which the server implements and the app calls: a list that everyone shares, and
//! an answer about it that comes piece by piece, as an agent's does.

use quoll::{Created, Events};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

quoll::api! {
    /// A shared list, with no users.
    pub api Api = "/api";

    pub group Items {
        /// The items, in the order they were added.
        GET "/items"              => list() -> Vec<Item>;
        /// Adds an item, not done, and gives it with its id.
        POST "/items"             => add(item: NewItem) -> Created<Item>;
        /// Turns an item done when it is not, or not done when it is, and gives it. Two toggles are two turns, in the
        /// order the server takes them: the item is back as it was.
        POST "/items/{id}/toggle" => toggle(id: u64) -> Item;
        /// The changes of the list that come after the call.
        GET "/items/events"       => events() -> Events<Change>;
    }

    pub group Answers {
        /// A summary of the list in Markdown, a few words in each event: the end of the stream ends the text.
        GET "/answer" => answer() -> Events<String>;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    pub id: u64,
    pub text: String,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewItem {
    /// Not blank.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Added(Item),
    Ticked { id: u64, done: bool },
}
