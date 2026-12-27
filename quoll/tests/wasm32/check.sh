#!/usr/bin/env bash
# The client of a contract on wasm32-unknown-unknown: it builds with every helper, its futures `Send`, and a route
# `-> TcpTunnel` does not, with quoll's message, once, on the route. CI's job `wasm32` runs it, from any directory.
set -euo pipefail

cd "$(dirname "$0")"

target=wasm32-unknown-unknown
message='error[E0277]: a route `-> TcpTunnel` has no client in a browser'

cargo fmt --check
cargo clippy --target "$target" -- -D warnings

if output=$(cargo check --target "$target" --features tunnel --message-format short --color never 2>&1); then
    echo "a route \`-> TcpTunnel\` built for $target with the client" >&2
    exit 1
fi

errors=$(grep -cE '^src/[^:]+:[0-9]+:[0-9]+: error' <<<"$output" || true)
refused=$(grep -cF "$message" <<<"$output" || true)

if [[ "$errors" != 1 || "$refused" != 1 ]]; then
    echo "$output" >&2
    echo "expected one error, quoll's refusal of \`-> TcpTunnel\`: got $errors errors, $refused of them the refusal" >&2
    exit 1
fi

echo "a route \`-> TcpTunnel\` is refused once on $target"
