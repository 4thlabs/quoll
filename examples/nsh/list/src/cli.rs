//! The command line of `list`: a command, and its flags.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

/// The shared list of the nsh example: its server, or its window.
#[derive(Debug, Parser)]
#[command(version)]
pub struct Cli {
    /// What to run.
    #[command(subcommand)]
    pub command: Command,
}

/// What `list` runs.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// The server alone, with no window: the api, and the page when it is given, over the network.
    Serve(Serve),
    /// The app's window, on its server in process, or on the one that `--server` names.
    Window(Window),
}

/// The flags of `list serve`.
#[derive(Debug, Args)]
pub struct Serve {
    /// The address to listen on: `0.0.0.0:8080` in a container.
    #[arg(long, default_value = "127.0.0.1:8080")]
    pub address: String,

    /// The page that `cargo quoll build` makes, `app/dist/List`, served beside the api on one origin.
    #[arg(long)]
    pub page: Option<PathBuf>,

    /// The origins of the pages that call the api from another origin, as nsh's page in `cargo quoll dev`.
    #[arg(long, value_delimiter = ',')]
    pub cors: Vec<String>,
}

/// The flags of `list window`.
#[derive(Debug, Args)]
pub struct Window {
    /// The URL of a server that runs elsewhere, which the window calls, in the place of its own in process.
    #[arg(long, conflicts_with = "mcp_port")]
    pub server: Option<String>,

    /// The port of 127.0.0.1 where the tools of the server in process are served as MCP, at `/mcp`.
    #[arg(long, default_value_t = 8791)]
    pub mcp_port: u16,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;
    use clap::error::ErrorKind;

    use super::*;

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_window_on_another_server_serves_no_tools() {
        let refused = Cli::try_parse_from([
            "list",
            "window",
            "--server",
            "http://127.0.0.1:8080",
            "--mcp-port",
            "9000",
        ])
        .unwrap_err();

        assert_eq!(refused.kind(), ErrorKind::ArgumentConflict);
    }

    #[test]
    fn a_command_is_needed() {
        let refused = Cli::try_parse_from(["list"]).unwrap_err();

        assert_eq!(
            refused.kind(),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn a_window_takes_the_url_of_another_server() {
        let Command::Window(window) =
            Cli::parse_from(["list", "window", "--server", "http://127.0.0.1:8080"]).command
        else {
            panic!("`list window` is the window");
        };

        assert_eq!(window.server.as_deref(), Some("http://127.0.0.1:8080"));
    }

    #[test]
    fn the_flags_have_their_defaults() {
        let Command::Window(window) = Cli::parse_from(["list", "window"]).command else {
            panic!("`list window` is the window");
        };

        assert_eq!(window.server, None);
        assert_eq!(window.mcp_port, 8791);

        let Command::Serve(serve) =
            Cli::parse_from(["list", "serve", "--cors", "http://a.test,http://b.test"]).command
        else {
            panic!("`list serve` is the server");
        };

        assert_eq!(serve.address, "127.0.0.1:8080");
        assert_eq!(serve.page, None);
        assert_eq!(serve.cors, ["http://a.test", "http://b.test"]);
    }
}
