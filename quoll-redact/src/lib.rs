//! A writer that scrubs the logs written through it: it masks the userinfo of each URL, the value of each sensitive
//! name and each `Bearer` token as `REDACTED`, in place, and keeps every other byte. quoll re-exports it as
//! `quoll::log::Scrubbed`, which its guides give the `tracing` subscriber of an app.
//!
//! The rule reads the text of each line, whatever wrote it: quoll's logs, the app's own, a span's fields, in text or in
//! JSON. It has no dependency. What is written elsewhere, by another layer, `eprintln!` or a panic with the default
//! hook, is not written through it.
//!
//! The crate serves quoll, which depends on it: its API follows quoll's, with no promise of its own. Users name it
//! through quoll.

mod scrubbed;
mod text;

pub use scrubbed::Scrubbed;
