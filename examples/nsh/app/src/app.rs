use nsh_base::theme;
use nsh_core::element::desktop::window as app_window;
use nsh_core::prelude::*;

use crate::address::connect;
use crate::screen::screen;

/// The app's root: the screen once the client is made, or why it cannot be.
#[component]
pub fn App() -> impl IntoElement {
    let api = resource(|| Some(()), |(), _| connect());

    let content = move || {
        view()
            .flex_1()
            .bg(move || theme().background)
            .text_color(move || theme().foreground)
            .child(view().flex_1().p_safe_area().child(dynamic(move || {
                match (api.get(), api.error()) {
                    // What the screen makes, its tasks among them, is the region's, and ends with it.
                    (Some(api), _) => untracked(move || screen(api.clone())).into_element(),
                    (None, Some(error)) => text(error).p_6().into_element(),
                    (None, None) => text("Connecting…")
                        .p_6()
                        .text_color(move || theme().muted_foreground)
                        .into_element(),
                }
            })))
    };

    // One declaration everywhere: off the desktops, `window()` shows its content in the app's one surface.
    app_window().id("main").content(content)
}
