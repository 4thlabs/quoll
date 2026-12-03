//! Values kept in memory: loaded once for every reader, fresh then stale, reloaded by time or by event.
//!
//! A [`Cache<V>`] keeps one value, a [`Cache<V, K>`] a value per key. [`Cache::builder`] gives a [`CacheBuilder`],
//! whose `build(load)` makes a cache from an async closure that loads a value. A [`Policy`] says how long a value is
//! used once it is loaded, [`refresh`](Cache::refresh) reloads it after an event, [`changes`](Cache::changes) follows
//! it, and [`invalidate`](Cache::invalidate) drops it. [`Tags`] invalidate the keys of one service, user or tenant
//! across caches.
//!
//! ```
//! use std::time::Duration;
//!
//! use quoll_cache::{Cache, Policy};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), quoll_cache::Error> {
//! let minute = Cache::builder().expire_after(Policy::fresh(Duration::from_secs(60)));
//! let config: Cache<String> =
//!     minute.build(|(), _| async { Ok::<_, String>("debug = false".to_owned()) });
//! let lengths: Cache<usize, String> =
//!     minute.build(|(), word: String| async move { Ok::<_, String>(word.len()) });
//!
//! assert_eq!(config.get().await?, "debug = false");
//! assert_eq!(lengths.get("quoll".to_owned()).await?, 5);
//! # Ok(())
//! # }
//! ```
//!
//! The loads run in a Tokio runtime: the one of the call that starts a load, or the one its key's worker already runs
//! on. A thread with no runtime enters one with `Handle::enter`. Every duration runs on tokio's clock: a test with
//! `#[tokio::test(start_paused = true)]` moves it with `advance` or `sleep`, and nothing else moves it. A failure that
//! no reader waits for is logged at `WARN`, through `tracing`.
//!
//! [The model](https://github.com/4thlabs/quoll/blob/main/docs/cache.md#the-model) gives the state of a key, one table
//! of what each call and each event does to it, and what always holds. The docs of each item name its rows.
//!
//! [`One`], [`Key`], [`Shape`], [`Join`] and [`NoTags`] appear in the signatures. An app never writes them.

mod builder;
mod cache;
mod changes;
mod error;
mod family;
mod keys;
mod policy;
mod refresh;
mod table;
mod tags;
mod worker;

pub use builder::CacheBuilder;
pub use cache::{Cache, Key, One, Shape};
pub use changes::Changes;
pub use error::Error;
pub use policy::{Expiry, Policy};
pub use refresh::Refresh;
pub use tags::{Join, NoTags, Tagged, Tags};
