# The guides of quoll

**A modern, type-safe REST toolkit for Rust: from a client for any API to the server behind your frontend.**

Each guide says how to use one part of quoll, with examples to copy. The API documentation says what each item does:
`cargo doc -p quoll --all-features --open` opens it. [The spec](spec.md) says why the design is what it is.
[Caching](cache.md) is the spec of `quoll-cache`, the values a server keeps. [Its benchmarks](cache-benchmarks.md)
compare it with moka, quick_cache and mini-moka.

In reading order:

| Guide                                        | What it covers                                                                           |
| -------------------------------------------- | ---------------------------------------------------------------------------------------- |
| [Getting started](guides/getting-started.md) | quoll from git, a first contract, its server and its client, and running them            |
| [The contract](guides/contract.md)           | methods and paths, parameters, bodies, results, streams, groups, a tunnel, mistakes      |
| [The server](guides/server.md)               | services, the builder and its layers, serving, the page, shutdown, a server in process   |
| [The client](guides/client.md)               | the builder and its middleware, credentials, retries, streams, a Unix socket, a browser  |
| [Authentication](guides/authentication.md)   | schemes, alternatives, optional credentials, scopes, cookies and their origin            |
| [Errors](guides/errors.md)                   | `quoll::Error`, the problems a server answers, what a client sees                        |
| [Testing](guides/testing.md)                 | a server and its client in a test, fakes, the OpenAPI snapshot                           |
| [Another API](guides/another-api.md)         | a contract of an API quoll did not write: headers, errors, forms, two answers, pages     |
| [OpenAPI](guides/openapi.md)                 | `Api::openapi()`, what the document holds, schema names, contracts that are only called  |
| [TypeScript](guides/typescript.md)           | `cargo quoll gen`, `build` and `dev`, a generator, orval's mutator, streams, Next.js, CI |
| [Agents](guides/agents.md)                   | routes as tools: an LLM API's list and calls, MCP over HTTP or stdio, sign-in, origins   |
| [An app in nsh](guides/nsh.md)               | an app in Rust, native and web, on the contract's client: its streams, dev and release   |

The Rust blocks of the guides are compiled and run as the doctests of the crate `quoll-guides`, in `guides/`:

```bash
cargo test -p quoll-guides
```

The Rust and TOML blocks of the nsh guide are excerpts of the nsh example, which its test `app/tests/guide.rs`
checks: `cargo test -p list-app --test guide` in `examples/nsh`.

The TypeScript and TOML blocks of the TypeScript guide are excerpts of the notes example. A test of the example's
page checks them, once `cargo quoll gen` has written its TypeScript:

```bash
cd examples/notes
npm ci --prefix web
cargo quoll gen
npm test --prefix web
```
