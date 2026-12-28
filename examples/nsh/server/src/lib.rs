//! The server of the nsh example, its list in memory.

mod answers;
mod app;
mod items;
mod list;

pub use app::router;

use app::App;
use list::List;
