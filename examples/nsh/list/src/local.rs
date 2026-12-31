//! The server of `list window`, in its process, and its tools as MCP, apart from the window that calls them.

use std::net::SocketAddr;

use quoll::server::{self, InProcess};

use crate::mcp;

/// The server in process and the address of its MCP endpoint, which live as long as the window.
#[derive(Debug)]
pub struct Local {
    /// The server, which the window's client calls with no port. Its handlers run on its own threads, never on nsh's,
    /// and its list is in memory.
    pub server: InProcess,
    /// The address of the MCP endpoint, on 127.0.0.1, whose path is `/mcp`.
    pub mcp: SocketAddr,
}

/// Starts the server in process, and serves its tools as MCP on the port `mcp_port` of 127.0.0.1, 0 for a free one.
/// The tools and the window share the router, and so the list.
///
/// # Errors
///
/// When the server's runtime cannot be made, or the port cannot be listened on, as when another program has it.
pub fn start(mcp_port: u16) -> anyhow::Result<Local> {
    let api = list_server::router(list_server::PAUSE);
    let server = server::builder()
        .with(server::trace())
        .in_process(api.clone())?;
    let mcp = mcp::serve(server.runtime(), mcp_port, api)?;

    Ok(Local { server, mcp })
}
