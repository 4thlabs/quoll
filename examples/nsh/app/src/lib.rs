//! The app of the nsh example: the shared list, live, and an answer about it that comes as Markdown, piece by piece.
//! One source for the native platforms and the web, on the contract's own client. `nsh run` makes the runner of each
//! target, and mounts [`App`], which `nsh.json` names.

mod address;
mod app;
// Until the nsh version whose web runtime gives getrandom its bytes.
#[cfg(target_arch = "wasm32")]
mod random;
mod screen;

pub use app::App;

/// The app's components, for `nsh`, which describes them, and for a TSX entry, which would import them.
#[nsh_core::prelude::native_module("list/native")]
fn native(registry: &mut nsh_core::prelude::Registry) {
    registry.register::<App>();
}
