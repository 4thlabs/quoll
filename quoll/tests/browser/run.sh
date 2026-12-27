#!/usr/bin/env bash
# quoll's client in a real browser: builds the page for wasm32, writes its JavaScript with `wasm-bindgen`, then runs the
# test that serves it and opens it in the browser `CHROME` names. CI's job `wasm32` runs it, and so can anyone, from any
# directory, with the `wasm-bindgen` of the version the page pins on the `PATH`.
set -euo pipefail

cd "$(dirname "$0")"

: "${CHROME:?CHROME names the browser, as google-chrome or chrome-headless-shell}"

target=wasm32-unknown-unknown
pinned=$(sed -n 's/^wasm-bindgen = "=\(.*\)"$/\1/p' page/Cargo.toml)
installed=$(wasm-bindgen --version | cut -d' ' -f2)

if [[ "$installed" != "$pinned" ]]; then
    echo "the page pins wasm-bindgen $pinned, and \`wasm-bindgen\` is $installed" >&2
    exit 1
fi

cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --package page --target "$target" --locked -- -D warnings
cargo build --package page --target "$target" --locked

# The build directory may be elsewhere than `target/`: cargo says where it wrote the page.
wasm=$(cargo build --package page --target "$target" --locked --message-format json --color never |
    sed -n 's/.*"filenames":\["\([^"]*page\.wasm\)"\].*/\1/p' | tail -n 1)

wasm-bindgen --target web --no-typescript --out-dir page/pkg "$wasm"
cargo test --package server --locked -- --nocapture
