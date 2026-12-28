//! The cfg `browser`, on the targets where reqwest sends its requests through the browser's `fetch`: reqwest's own
//! condition, `all(target_arch = "wasm32", any(target_os = "unknown", target_os = "none"))`, written once.

use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(browser)");

    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if arch == "wasm32" && matches!(os.as_str(), "unknown" | "none") {
        println!("cargo::rustc-cfg=browser");
    }
}
