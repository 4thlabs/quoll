//! The app of the nsh example: the shared list, live, and an answer about it that comes as Markdown, piece by piece.
//! One source for the native platforms and the web, on the contract's own client. `nsh run`, `nsh package` and
//! `nsh test` make the runner of each target, and mount [`App`], which `nsh.json` names. The binary `list` opens it in a
//! window, with the client that [`launched_with`] gives it.

mod address;
mod app;
mod screen;

pub use address::launched_with;
pub use app::App;

/// The app's components, for `nsh`, which describes them, and for a TSX entry, which would import them.
#[nsh_core::prelude::native_module("list/native")]
fn native(registry: &mut nsh_core::prelude::Registry) {
    registry.register::<App>();
}
