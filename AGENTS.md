# AGENTS.md

Guidance for AI coding agents working in this repository.

**Before writing or reviewing code, read [`docs/CODING_RULES.md`](docs/CODING_RULES.md)**: the Rust rules every change
follows. **The design is in [`docs/spec.md`](docs/spec.md)**: read it first. It is the source of truth for what the
crate does. **The work to do, and its order, is in the GitHub project
[Quoll](https://github.com/users/4thlabs/projects/2)**: one issue per piece of work, grouped by milestone.

**A modern, type-safe REST toolkit for Rust: from a client for any API to the server behind your frontend.** One
contract gives you an axum server, a reqwest client and an OpenAPI 3.1 document. `cargo quoll` integrates it with your
frontend and keeps both in sync as you work. Any OpenAPI generator works: the notes example uses orval,
which writes TanStack Query hooks. There is no UI. The crate is `quoll`, with the contract at its root.

The maintainer writes in French. Code, comments, docs and commit messages are in English.

## Status

The milestones of the spec are done:

- the contract, the server and the client;
- the OpenAPI document;
- `cargo quoll gen`, `build` and `dev`;
- the notes page and the guides.

The client also builds and runs in a browser, on `wasm32-unknown-unknown`, with the same API.

quoll is used from git, at the tag of a version: `quoll = { git = "https://github.com/4thlabs/quoll", tag = "v0.19.0" }`.
The versions are in [`CHANGELOG.md`](CHANGELOG.md), with the rule they follow.
What comes next is in the milestone [Later](https://github.com/4thlabs/quoll/milestone/5), one issue per piece of work.
The spec is **Validated** by the maintainer. It changes only by their decision, made in the pull request that updates
it: that pull request edits the spec's sections, and adds no dated entry under "Decided by the maintainer".

## Build and test

At the root, in the library's workspace:

```bash
cargo build --workspace
cargo test --workspace --all-features
cargo fmt --all                                                    # before every commit
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo doc --workspace --no-deps --all-features                     # the docs, with their links checked
cargo expand -p <crate> --test <test>                              # what the macro writes (cargo install cargo-expand)
TRYBUILD=overwrite cargo test -p quoll --test compile_fail         # to accept a new or changed error message
cargo test -p quoll-guides                                         # the Rust blocks of the guides and the README
cargo install --path quoll-cli                                     # `cargo quoll`
```

Each example is its own workspace, with its own `Cargo.lock`. Build and test it from its directory, `examples/notes`,
`examples/docker` or `examples/nsh`, with the same `cargo fmt`, `clippy`, `test` and `doc` as at the root, but without
`--all-features`. In `examples/notes`:

```bash
SNAPSHOT=overwrite cargo test -p notes-api --test openapi          # to accept a changed OpenAPI document of the example
npm ci --prefix web                                                # the page's dependencies, on Node 22
cargo quoll build                                                  # the notes document, orval, then the page's build
npm test --prefix web                                              # the page's tests, once orval has written its hooks
cargo quoll dev                                                    # the notes server, orval and Vite, until Ctrl-C
```

In `examples/nsh`, `cargo test` runs the app on nsh's headless engine, with no other tool. Its page needs nsh's CLI,
from the release of the version that `app/Cargo.toml` names, and the web tools of
[the nsh guide](docs/guides/nsh.md#the-web-tools): the wasm32 target, a clang with its `llvm-ar`, and the pinned
`wasm-bindgen` CLI. In development the app runs with `nsh run`, never `nsh package`, which is the release's:

```bash
cargo quoll dev                                                    # `list serve` and `nsh run`, until Ctrl-C
cargo quoll build                                                  # `nsh package` of the page, into app/dist/List
cargo run -p list -- serve --page app/dist/List                    # the server alone, the page beside the api
cargo run -p list --features window -- window                      # the window on its server in process, with GTK 4
CHROME=google-chrome cargo test -p list-server --test browser -- --ignored  # the page in a browser
```

The client on wasm32 has two checks of its own, which CI's job `wasm32` runs. `quoll/tests/wasm32/check.sh` builds a
contract's client for the target. `quoll/tests/browser/run.sh` runs the client in a browser: it needs the
`wasm-bindgen` CLI of the version that `page/Cargo.toml` pins with `=`, on the `PATH`, and `CHROME`, a Chrome or a
headless Chromium:

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked         # the version the page pins
CHROME=google-chrome quoll/tests/browser/run.sh                   # or the path of chrome-headless-shell
```

## Layout

- `quoll/`: the crate users depend on. Its features `server` (axum), `client` (reqwest), `mcp` (`server` and rmcp)
  and `in-process` (`client` and `server`) are each off by default. `quoll::tools`, with `server`, gives the routes
  to agents as tools, and serving them as MCP, over HTTP or stdio, needs `mcp`: its spec is the section "Tools for
  agents" of `docs/spec.md`.
- `quoll-macros/`: the proc macro behind `quoll::api!`. `quoll` re-exports it, and users never name it.
- `quoll-cache/`: values kept in memory, `Cache` and its builder, with no dependency on `quoll`. Users depend on it
  from git, at the same tag as `quoll`. `quoll`'s feature `server` depends on it, for `From<quoll_cache::Error>`. Its
  spec is `docs/cache.md`, whose Rust blocks the guides' crate runs. Its section "The model" gives a key's state, one
  table of rows and what always holds, and `tests/model.rs` checks the cache against a reference model of it, on
  random sequences: a change of behaviour is a row of the table and an arm of that model, and each test names its row.
- `quoll-redact/`: `Scrubbed`, an `io::Write` wrapper that scrubs each write. It masks URL userinfo, the values of
  sensitive names and `Bearer` tokens as `REDACTED` in place, and keeps every other byte. `quoll` re-exports it as
  `quoll::log::Scrubbed`, which the guides and the examples give their `tracing` subscriber. It has no feature and no
  dependency, and users never name it: its API follows quoll's. The scan reads the strings of a line first, as a
  stack of quote levels, then the pairs on them. A mask covers a run with no byte of `is_quoting`, the content of one
  string from after its opening quote to its closing quote's backslashes, a container up to its balanced close, or
  the rest of an unquoted field up to the end of its string, and never an ANSI code: a new rule of the scan keeps
  that. Its tests hold the scan's corpus, false positives and the findings of the reviews included, and three checks
  on random lines. The generator's oracle writes
  records in seven formats, nested up to three deep, and the line it expects with their secrets masked. The property
  test checks that the delimiters of a scrubbed line are a subsequence of the line's, that its ANSI codes are kept and
  that JSON still parses. The prefilter's test checks that the full scan masks nothing where the prefilter finds no
  name.

  Secrets are kept out at their source and at the logger, never in the error types. An error that quoll or
  quoll-cache keeps is the error given. A helper that adds a secret takes it back out on the way up, as
  `client::key` does with its query pairs, or marks it sensitive, as its headers are. A new log point of quoll
  records an error as a field, never the `Debug` of a foreign value such as a `url::Url`. quoll's
  `tests/scrubbed_logs.rs` runs the family of secrets through every log and every reader,
  `tests/log_family.rs` every format of a line times every place of a secret, and `tests/key_taken_back.rs` every
  observer above `key`: a new row or a new column goes there.
- `quoll-cli/`: the binary `cargo-quoll`, which runs `cargo quoll gen`, `build` and `dev`. A workspace configures it in
  its `[workspace.metadata.quoll]`, like the notes example does. It does not depend on `quoll`: it runs the contract's
  binary. Its tests run it on a small workspace under `tests/fixture/`, copied for each test. The fixture's server and
  its `web.dev` listen on ports.
- `examples/`: each example is its own workspace, like an application. It depends on `quoll` by path, has its own
  lints and its own `Cargo.lock`, and is excluded from the root workspace.
- `examples/notes/`: the spec's complete example. It is split into the contract, its server, its command line and its
  page, and the config of `cargo quoll` is in its `Cargo.toml`. `web/` is the page: Vite, React and the TanStack Query
  hooks. orval writes the hooks from `openapi.json`, which `cargo quoll gen` writes there; both are gitignored. The
  page's npm dependencies are pinned, with a `package-lock.json`, on Node 22. In `examples/notes`, `cargo quoll dev`
  runs the server, orval and Vite. In `web/`, `npm test` runs the vitest tests, once `cargo quoll gen` has written
  the TypeScript.
- `examples/docker/`: a contract of the Docker Engine API, which the example only calls, and a command line that uses
  it. Its test against a real daemon is skipped when no daemon answers, except in CI.
- `examples/nsh/`: an app in Rust on nsh, native and web from one source, on the contract's own client. Its four
  crates are the contract, its server, `app/`, with its `nsh.json`, and `list/`, and its guide is
  `docs/guides/nsh.md`. The app and the server are libraries. `list` is the one binary, its command line in clap:
  `list serve`, the server alone, and `list window`, the app's window on a server in process, whose tools it serves as
  MCP on 127.0.0.1, or on the server that `--server` names. The window is behind the feature `window`, off by default,
  which needs GTK 4 on Linux: the binary builds with no GTK, and its tests run there. The app takes the binary's client
  through `launched_with`, a static, which nsh's own runners never set. The config of `cargo quoll` has no `api`: its
  server is `list serve`, by `args`, `web.dev` is `nsh run` and `web.build` is `nsh package`. nsh writes its builds
  into `app/target`, `app/.nsh` and `app/dist`, which are gitignored. The app's tests run it headless as a page of the
  server, on port 0, and `list/tests/window.rs` runs it on the server in process. `server/tests/browser.rs`, ignored
  by default, runs the packaged page in `CHROME`. The guide's Rust and TOML blocks are excerpts, which
  `app/tests/guide.rs` checks.
- `quoll/tests/wasm32/`: a contract whose client is built for `wasm32-unknown-unknown`, with every helper, and its
  futures checked `Send`. It is a workspace of its own, excluded from the root's, whose `Cargo.lock` is gitignored.
  `check.sh` builds it, then builds it with the feature `tunnel`, a route `-> TcpTunnel`, which must fail once, with
  quoll's message.
- `quoll/tests/browser/`: the client in a real browser. It is a workspace of its own, excluded from the root's, with
  its own `Cargo.lock`, committed. Its three crates are `contract`; `page`, a cdylib built for wasm32 whose checks
  call two servers and post their outcomes; and `server`, whose test `tests/browser.rs` serves the page and the
  contract, starts a second server of another origin, and opens the page in `CHROME`. `run.sh` lints it, builds the
  page, runs `wasm-bindgen`, whose output `page/pkg/` is gitignored, then runs the test. A new check of the page is a
  function of `page/src/lib.rs` and a name in the test's list.
- `benches/cache/`: the benchmarks of `quoll-cache` against moka, quick_cache and mini-moka, through each one's public
  API, with divan. It is a workspace of its own, with its own `Cargo.lock`, excluded from the root's: no job of CI
  builds it. It is run by hand, and `docs/cache-benchmarks.md` holds the command, the machine and the numbers.
- `docs/`: `spec.md`, `cache.md`, the spec of `quoll-cache`, the coding rules, and the user guides, indexed by
  `docs/README.md`.

  `docs/guides/` is also the crate `quoll-guides`. Its doctests compile and run the Rust blocks of each guide, of
  `docs/cache.md` and of the README:

  - a block that needs a network is `rust,no_run`;
  - a block of tests is `rust,test_harness`;
  - a block that shows a mistake is `rust,compile_fail`.

  Its dev-dependency on `notes-api` is a path into the notes example's workspace, which cargo builds from the root.
  Its module `listed` is a contract whose api lists a group of a private module: `cargo doc` checks the docs that
  the macro writes for it, so `quoll` is a dependency of the crate, with both features.

  GitHub shows the lines that rustdoc hides, so the README's short blocks get their hidden lines from `build.rs`. A
  block after `<!-- doctest NAME: WORD... -->` begins, hidden, with each file of `preludes/` and each earlier block
  that the comment names. Its doctests run on a copy in `OUT_DIR` that keeps the README's line numbers, and each one
  is named by the line of its comment.

  A guide says how to use quoll and links to the rustdoc for the details of each item. The why stays in the spec.

  The TypeScript and TOML blocks of the TypeScript guide are excerpts of the notes example. Each one is under the name
  of its file, and the page's `src/guide/excerpts.test.ts` checks them. The code that the page does not use is in
  `src/guide/`. The blocks of other apps, in the sections Next.js and Another generator, are checked by hand.

What the macro generates is never written to disk: `cargo expand` shows it. The TypeScript that orval writes is
generated in the example, and gitignored.

## Repository

Hosted on GitHub: [`4thlabs/quoll`](https://github.com/4thlabs/quoll), MIT.

- Every change goes through a pull request: `main` is protected, with no direct push.
- CI (`.github/workflows/ci.yml`) runs on every pull request and every push to `main`. Warnings are errors, in rustc
  and in rustdoc. It runs:

  - `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` and
    `cargo doc --workspace --no-deps`. The last three run once per feature combination of `quoll`: none, `server`,
    `client`, `mcp` and all four, with `in-process`, and build and test `quoll-cache` and `quoll-redact` each time.
    Two more rows run `quoll-redact` and `quoll-cache` alone, outside the unification of features. They leave the
    guides out, with `--exclude quoll-guides`. The guides turn on `quoll`'s features, and cargo would unify them into
    the whole build. So a local `cargo test --workspace` builds `quoll` with all four features.
  - The same three for the guides, with `--package quoll-guides`.
  - The same three for `quoll-cli`, with `--package quoll-cli`, which does not depend on `quoll`. Its clippy and
    tests also run on macOS and Windows, in the job `cli`, where `cargo quoll dev` stops its children in other ways.
  - The job `msrv`, which runs `cargo test` on the `rust-version` of the root's `Cargo.toml`, once per feature
    combination, and for the guides and `quoll-cli`. Warnings are not errors there, and trybuild writes that rustc's
    messages rather than compare them: the latest stable checks both.
  - The job `examples`, which runs the four in each example's directory. It uses the features that the example's
    crates choose, and `--locked`, so that it builds with the committed `Cargo.lock`. The Docker example's tests set
    `DOCKER_CLI_TEST_DAEMON=required`, so that its test fails when the runner's daemon does not answer.
  - The job `wasm32`, which runs clippy and `cargo doc` of `quoll` with `client` for `wasm32-unknown-unknown`, then
    `quoll/tests/wasm32/check.sh`, then installs the pinned `wasm-bindgen` CLI and runs `quoll/tests/browser/run.sh`
    in the runner's Chrome.
  - The job `web`, which builds `cargo-quoll` at the root and runs `cargo quoll build` in `examples/notes`. That
    writes the notes document, runs orval and bundles the page. Then the job runs the page's `npm test`. A change of
    the contract that breaks the page breaks the pull request.
  - The job `nsh`, which installs nsh's CLI from its release, checked against the digest that the workflow pins, and
    the web tools. It builds `cargo-quoll` at the root, runs clippy of the app for wasm32, installs GTK 4 and runs
    clippy of `list` with the feature `window`, then `cargo quoll build` in `examples/nsh`. Then it runs the browser
    test of the packaged page in the runner's Chrome. Its `NSH_VERSION` and `NSH_SHA256` change with the nsh
    dependencies of `examples/nsh/app/Cargo.toml` and `examples/nsh/list/Cargo.toml`.
  - The job `mirrors`, which checks that `quoll-macros/src/model/answers.txt` is a copy of quoll's
    `src/grammar/answers.txt`. The macro's mirror of quoll's grammar is tested on it, and each crate builds its tests
    from its own files: a change of one is copied to the other.

  The snapshot test of the notes contract checks the document itself: `tests/openapi.rs` in `notes-api`.
- The `ci` job gathers all the others and is the one check that `main` requires: a new job goes in its `needs`. Before
  the merge, the branch must be up to date with `main`, and every review thread resolved.
- A pull request is merged with a rebase, and its branch deleted. Its description closes its issue with `Closes #N`.
- There is no Codex review workflow in this repository.

## Versions

- A pull request that changes what users see adds its entry under `## [Unreleased]` in [`CHANGELOG.md`](CHANGELOG.md).
  An entry is short, two lines at most: what a user gets, the names they write, and the issue. Its cases, limits and
  messages are in the guides and the spec, not in the entry.
- `rust-version` is raised only in a minor version, with the dependency or the feature of Rust that needs it.
- The pull request of a release:
  - moves the entries of `[Unreleased]` under the new version and its date, and updates the links at the bottom;
  - sets `version` in the root's `Cargo.toml`, then runs `cargo update --workspace` at the root and
    `cargo update -p quoll -p quoll-macros -p quoll-redact` in each example and in `quoll/tests/browser`, with
    `-p quoll-cache` in the notes and nsh examples and in `quoll/tests/browser`, whose `Cargo.lock` holds it through
    the feature `server`, and `cargo update -p quoll-cache` in `benches/cache`;
  - raises every tag written in the docs, the README and the examples' comments, those of `quoll-cache` included.
    This command finds them all:

    ```bash
    git grep -nE 'tag = "v|--tag v'
    ```

  Its merge is tagged `v` and the version, and its release notes are the version's entries of the changelog, with the
  install line.

## Related projects

- [quoll-http](https://github.com/4thlabs/quoll-http), archived (local checkout `../quoll-http`): the C++ framework
  this started from. Its `quoll::rest` is a source of ideas, not of code to port.
