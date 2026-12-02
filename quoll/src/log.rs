//! What an app gives its `tracing` subscriber so that its logs hold no secret: [`Scrubbed`], a writer that scrubs each
//! line it is given.
//!
//! quoll logs the errors it keeps as fields, with their sources, as the app returned them. A key that
//! `client::key` adds is not in them: each scheme keeps its own secret out, unless a middleware after `key` wraps the
//! error in a type of its own. Every other secret written in a log, a
//! password in a DSN, a token in another API's URL or text, is the writer's to take out, in quoll's lines and in the
//! app's own:
//!
//! ```
//! tracing_subscriber::fmt()
//!     .with_writer(|| quoll::log::Scrubbed::new(std::io::stdout()))
//!     .init();
//! ```
//!
//! The fmt layer writes each event in one write, its spans' fields included, in text, in JSON and with ANSI colours,
//! and the writer scrubs it whole: each URL loses its credentials, the values of its sensitive query keys show as
//! `REDACTED`, and each `Bearer` token as `Bearer [redacted]`. The app adds its own keys with
//! [`Scrubbed::with_keys`], by value, and [`Scrubbed::to`] makes the writer of each event, which shares them.
//!
//! # What stays the app's
//!
//! As in every framework, what does not go through the writer is the app's:
//!
//! - the `Debug` of a `url::Url` field, which writes its parts with no `://`: log a URL with `%url`, its `Display`;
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
