//! The one binary of the nsh example, `list`, and what its commands run: `list serve`, the server alone, with no
//! window, which serves the api and the page over the network; `list window`, the app's window on its server in
//! process, whose tools an agent of this machine calls as MCP; and `list window --server URL`, the window on a server
//! that runs elsewhere.
//!
//! `nsh run`, `nsh package` and `nsh test` make their own runner of the app, `list-app`, and never run this binary.

mod cli;
mod local;
mod mcp;
mod serve;
mod window;

pub use cli::{Cli, Command, Serve, Window};
pub use local::{Local, start};
pub use serve::serve;
pub use window::{APP_ID, TITLE, window};
