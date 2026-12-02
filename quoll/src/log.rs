//! What an app gives its `tracing` subscriber so that its logs hold no secret: [`Scrubbed`], a writer that scrubs each
//! line it is given.
//!
//! quoll logs the errors it keeps as fields, with their sources, as the app returned them. A key that
//! `client::key` adds is not in them: each scheme keeps its own secret out, unless a middleware after `key` wraps the
//! error in a type of its own. Every other secret written in a log, a password in a DSN, a token in another API's URL
//! or text, is the writer's to take out, in quoll's lines and in the app's own:
//!
//! ```
//! tracing_subscriber::fmt()
//!     .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
//!     .init();
//! ```
//!
//! The fmt layer writes each event in one write, its spans' fields included, in text, in JSON and with ANSI colours,
//! and the writer scrubs it whole. It replaces the bytes of each secret with `REDACTED` where they are, and writes every
//! other byte as it is, so that a JSON line still parses and an ANSI line keeps its codes: the userinfo of each URL,
//! the value of each sensitive name, in a query, a fragment, logfmt, JSON or a `Debug`, and each `Bearer` token.
//! [`Scrubbed`] gives the rules and their limits. The app adds its own keys with
//! [`Scrubbed::with_keys`], by value, and [`Scrubbed::to`] makes the writer of each event, which shares them.
//!
//! # What stays the app's
//!
//! As in every framework, what does not go through the writer is the app's:
//!
//! - a secret under a name that is neither in the list nor added with [`Scrubbed::with_keys`];
//! - the cases where part of a secret reaches the log, which [`Scrubbed`]'s docs list with their examples
//!   ([#162](https://github.com/4thlabs/quoll/issues/162) is about fixing them): a single-quoted value inside a JSON string, the
//!   tail of a JSON member after its first `\"` or `\\`, the tail of a quoted value after its first space outside a
//!   JSON member, a key of `with_keys` with a byte that is not a letter, a digit, `_` or `-`, a name with a space
//!   before its `=` or `:`, and an `authorization: Basic`, an `x-api-key` or a cookie that the app does not mark
//!   sensitive;
//! - what is written elsewhere: `eprintln!`, the app's own response bodies, another layer such as an OpenTelemetry or a
//!   Sentry exporter, whose own pipeline redacts. The span of `client::trace` records a failure's messages in
//!   `error.message` and `error.cause_chain` as they came: an exporter sends them past the writer;
//! - a panic, which the default hook writes to stderr. quoll installs no hook. An app routes panics to `tracing`, and
//!   so through the writer, with a hook of its own, or with the crate `tracing-panic`:
//!
//! ```
//! std::panic::set_hook(Box::new(|panic| {
//!     tracing::error!(panic = %panic, "a thread panicked");
//! }));
//! ```

pub use quoll_redact::Scrubbed;
