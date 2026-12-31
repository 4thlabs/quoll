//! The server of the nsh example, its list in memory: the routes of the api, which the binary `list` serves.

mod answers;
mod app;
mod items;
mod list;

pub use app::{PAUSE, router};

use app::App;
use list::List;
