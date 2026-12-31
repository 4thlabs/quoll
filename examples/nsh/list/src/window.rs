//! `list window`: the app's window, on its server in process or on another.

use std::process::ExitCode;

use anyhow::bail;
use list_api::Api;

use crate::{Window, local};

/// The title of the window, the `name` of `app/nsh.json`, as `nsh run` names the window.
pub const TITLE: &str = "List";

/// The id of the app, the `id` of `app/nsh.json`, which Linux and Windows give the window.
pub const APP_ID: &str = "dev.quoll.examples.list";

/// What `list window` says in a binary built without the window.
const NO_WINDOW: &str =
    "built without the feature `window`: cargo run -p list --features window -- window";

/// Opens the window, until it is closed: `None` in a binary built without the feature `window`.
#[cfg(feature = "window")]
const OPEN: Option<fn() -> ExitCode> = Some(open);
#[cfg(not(feature = "window"))]
const OPEN: Option<fn() -> ExitCode> = None;

#[cfg(all(feature = "window", target_os = "linux"))]
use nsh_platform_linux as platform;
#[cfg(all(feature = "window", target_os = "macos"))]
use nsh_platform_macos as platform;
#[cfg(all(feature = "window", target_os = "windows"))]
use nsh_platform_windows as platform;

/// Opens the app's window, on the server that `--server` names, or on its server in process, whose tools it serves as
/// MCP, and runs until the window is closed.
///
/// # Errors
///
/// When the binary is built without the feature `window`, before anything starts; when `--server` is no URL; or when
/// the server in process or its MCP endpoint cannot start.
pub fn window(args: Window) -> anyhow::Result<ExitCode> {
    let Some(open) = OPEN else {
        bail!(NO_WINDOW);
    };

    // The client is made before the window opens: a URL that is not one fails here.
    let (api, local) = match args.server {
        Some(url) => (Api::client(&url)?, None),
        None => {
            let local = local::start(args.mcp_port)?;

            tracing::info!("the tools of the list as MCP at http://{}/mcp", local.mcp);
            (Api::client(&local.server)?, Some(local))
        }
    };

    list_app::launched_with(api).map_err(anyhow::Error::msg)?;

    let code = open();

    // The server in process lives until the window is closed: its drop then cuts what still runs.
    drop(local);
    Ok(code)
}

#[cfg(feature = "window")]
fn open() -> ExitCode {
    use std::process::Termination;

    platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<list_app::App>()),
        platform::AppOptions {
            title: TITLE.to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: APP_ID.to_owned(),
            size: (480, 640),
            ..Default::default()
        },
    )
    .report()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;

    use super::*;
    use crate::{Cli, Command};

    #[test]
    fn the_window_is_named_as_in_nsh_json() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../app/nsh.json");
        let manifest = std::fs::read_to_string(&path).expect("the app has its nsh.json");
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest).expect("nsh.json is JSON");

        assert_eq!(manifest["name"], TITLE);
        assert_eq!(manifest["id"], APP_ID);
    }

    #[cfg(not(feature = "window"))]
    #[test]
    fn a_binary_without_the_window_says_how_to_build_it() {
        let Command::Window(args) = Cli::parse_from(["list", "window"]).command else {
            panic!("`list window` is the window");
        };
        let error = window(args).unwrap_err();

        assert_eq!(error.to_string(), NO_WINDOW);
    }
}
