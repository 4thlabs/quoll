# Caching

> [!NOTE]
> **Validated** by the maintainer on 2026-12-02.

**`quoll-cache`** keeps values on the server: any async call of the app, kept in a `Cache` field of its state. A value
is loaded once, read by many, and kept by time, by event, or by both. It is a crate of its own, in this repository,
with no dependency on `quoll`:

```toml
[dependencies]
quoll-cache = { git = "https://github.com/4thlabs/quoll", tag = "v0.12.0" }
```

## The API

```rust,ignore
// quoll-cache. V: Clone; K: Clone + Eq + Hash; S: Clone; each Send + Sync + 'static.
pub struct Cache<V, K = One>;                          // Cache<V>: one value; Cache<V, K>: a value per key

impl Cache<()> {
    pub fn builder() -> CacheBuilder<(), Policy, NoTags>;
}

impl<S, X, G> CacheBuilder<S, X, G> {                  // each method gives a new builder, and leaves this one
    pub fn source<T: Clone>(&self, source: &T) -> CacheBuilder<T, X, G>;
    pub fn expire_after<Y>(&self, expiry: Y) -> CacheBuilder<S, Y, G>;   // a Policy, or an Expiry
    pub fn max_capacity(&self, keys: usize) -> Self;
    pub fn tags<T>(&self, tags: &Tags<T>) -> CacheBuilder<S, X, Tags<T>>;
    pub fn build<V, K>(&self, load: impl Fn(S, K) -> impl Future<Output = Result<V, E>>) -> Cache<V, K>;
}

impl<V> Cache<V> {                                     // one value
    pub async fn get(&self) -> Result<V, Error>;
    pub fn refresh(&self) -> Refresh<V>;               // await it for the value loaded after the call
    pub fn refresh_after(&self, window: Duration);
    pub fn changes(&self) -> Changes<V>;               // V: PartialEq
    pub fn invalidate(&self);
}

impl<V, K: Key> Cache<V, K> {                          // a value per key
    pub async fn get(&self, key: K) -> Result<V, Error>;
    pub fn refresh(&self, key: K) -> Refresh<V>;
    pub fn refresh_after(&self, key: K, window: Duration);
    pub fn changes(&self, key: K) -> Changes<V>;
    pub fn invalidate(&self, key: &K);
    pub fn invalidate_entries_if(&self, predicate: impl Fn(&K) -> bool);
    pub fn invalidate_all(&self);
}

pub struct Policy;                                     // Copy; each constructor is a const fn
impl Policy {
    pub const fn fresh(fresh: Duration) -> Self;
    pub const fn stale(self, stale: Duration) -> Self;
    pub const fn warm(self) -> Self;
    pub const fn retry(self, first: Duration) -> Self;  // the first wait after a failed load, 2 s by default
}
pub trait Expiry<V, K = One> { fn policy(&self, key: &K, value: &V) -> Policy; }   // Policy implements it

pub struct Tags<T>;                                    // invalidate(&tag), invalidate_where(predicate)
pub trait Tagged<T> { fn tag(&self) -> &T; }           // for T, and for (T, A)
pub struct Refresh<V>;                                 // IntoFuture<Output = Result<V, Error>>
pub struct Changes<V>;                                 // async fn next(&mut self) -> Option<Result<V, Error>>
pub struct Error;                                      // Clone; downcast_ref::<E>(), is_panic()
```

`One`, `Key`, `Shape`, `Join` and `NoTags` appear in the signatures. An app never writes them.

## A cache

- `Cache::builder()` gives a builder. `build(load)` makes a cache from it.
- A builder makes as many caches as asked. Each method gives a new builder and leaves the old one as it is, so the
  settings shared by several caches are written once.
- `Cache<V>` keeps one value. `Cache<V, K>` keeps a value per key.
- The load is an async closure. It is given the source and the key, and gives `Result<V, E>`. `E` is any error type,
  or a `String`.
- A single value's load ignores its key: `|source, _|`.
- `source(&client)` gives each load its own clone of `client`. Without it, the source is `()`.
- Nothing loads when the cache is built. The first read loads the value and waits for it.
- A read gives a clone of the value. A value that is costly to clone may be an `Arc`.
- A clone of a `Cache` is a handle on the same values.

```rust
use std::time::Duration;

use quoll_cache::{Cache, Policy};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), quoll_cache::Error> {
    let minute = Cache::builder().expire_after(Policy::fresh(Duration::from_secs(60)));
    let config: Cache<String> =
        minute.build(|(), _| async { Ok::<_, String>("debug = false".to_owned()) });
    let lengths: Cache<usize, String> =
        minute.build(|(), word: String| async move { Ok::<_, String>(word.len()) });

    assert_eq!(config.get().await?, "debug = false");
    assert_eq!(lengths.get("quoll".to_owned()).await?, 5);
    Ok(())
}
```

## The policy

A `Policy` says how long a value is used once it is loaded.

- **`fresh(d)`**: for `d` after its load ends, a read gets the value as it is.
- **`.stale(s)`**: for `s` after that, a read still gets it at once, and starts a reload in the background, unless
  the last load failed less than its wait ago (see [Errors and panics](#errors-and-panics)). Past both, the value is
  expired: a read waits for a new load. `stale` is zero by default. `Duration::MAX` keeps the value for ever.
- **`.warm()`**: the value is reloaded with no reader at 9/10 of `fresh` after each load ends, from its first load on.
  The last tenth of `fresh` is the reload's budget: a reload that ends within it leaves no reader waiting, with or
  without a `stale`. A value fresh for a minute, whose load takes a second, starts its reload 54 s after each load
  ends, and no read waits. A reload never starts sooner than 100 ms after the load before it ends, after a success
  as after a failure, so that a tiny `fresh` does not reload in a loop: 10 times a second at most. A value fresh for
  less than about 112 ms is then expired for a while before its reload, and a read in that time waits for a load.
  A value that is not warm is reloaded so too while a `Changes` follows it (see [Changes](#changes)).
- **`.retry(first)`**: after a failed load, the next load with no reader waits `first`, doubled at each failure in a
  row, up to `fresh`, or `first` when `fresh` is shorter. A warm reload also waits 100 ms at least. 2 s by default (see
  [Errors and panics](#errors-and-panics)).
  Changed on 2026-12-02: the wait stopped at `fresh` even below `first`, which made a `fresh` of zero load at every
  read and cut a `first` above `fresh`.
- A `fresh` of zero keeps nothing: only the readers that come during a load share it. A value usable for no time,
  `fresh` of zero and no `stale`, is not kept, and replaces the value kept before it. While a `Changes` follows its
  key, it is kept for its followers until the last one is dropped, and a read still waits for a load (see
  [Changes](#changes)). With a `stale`, it
  is kept for its `stale`.
- `warm()` on a `fresh` of zero changes nothing: such a value has no time to be reloaded ahead in.
  `Policy::fresh(Duration::ZERO).warm()` is `Policy::fresh(Duration::ZERO)`, from a `const`, from config or from an
  `Expiry`. Changed on 2026-12-02: it panicked, and did not compile in a `const`.
- A wait of 100 years or more never ends: a `fresh` whose warm reload would come that late, a `refresh_after` window
  or a wait after a failure. tokio's timer cannot hold a deadline near the end of its clock, and a century is past
  any wait an app means.

`expire_after` takes one `Policy` for every value of the cache. A builder without it keeps its values until they are
invalidated or evicted.

```rust
use std::time::Duration;

use quoll_cache::Policy;

const MINUTE: Duration = Duration::from_secs(60);

/// A time to live.
const TTL: Policy = Policy::fresh(MINUTE);
/// Stale-while-revalidate.
const SWR: Policy = Policy::fresh(MINUTE).stale(Duration::from_secs(600));
/// Refresh-ahead.
const AHEAD: Policy = Policy::fresh(MINUTE).warm();
/// An informer: loaded at the start, reloaded at each event, and every 9 minutes as the net for a lost event.
const INFORMER: Policy = Policy::fresh(Duration::from_secs(600)).stale(Duration::MAX).warm();
/// Coalescing alone.
const COALESCE: Policy = Policy::fresh(Duration::ZERO);
/// Stale-while-revalidate on a source slow to come back: tried again 10 s after a failure, 20 s, 40 s, then a minute.
const PATIENT: Policy = Policy::fresh(MINUTE)
    .stale(Duration::from_secs(600))
    .retry(Duration::from_secs(10));

fn main() {
    let _ = (TTL, SWR, AHEAD, INFORMER, COALESCE, PATIENT);
}
```

### A policy per value

`expire_after` also takes an `Expiry`, which gives each value its policy from its key and the value itself. A
`Policy` is an `Expiry` that gives itself. The cache asks the `Expiry` each time a value is loaded, and that policy
holds for that value. A duration that the app's config gives per key goes there.

```rust
use std::collections::HashMap;
use std::time::Duration;

use quoll_cache::{Cache, Expiry, Policy};

/// The minutes each city's temperature is fresh for, from the app's config.
struct Minutes(HashMap<String, u64>);

impl Expiry<u32, String> for Minutes {
    fn policy(&self, city: &String, _: &u32) -> Policy {
        let minutes = self.0.get(city).copied().unwrap_or(10);

        Policy::fresh(Duration::from_secs(60 * minutes))
    }
}

fn main() {
    let minutes = Minutes(HashMap::from([("paris".to_owned(), 1)]));
    let temperatures: Cache<u32, String> = Cache::builder()
        .expire_after(minutes)
        .build(|(), _city| async { Ok::<_, String>(21) });
    let _ = temperatures;
}
```

## Reads

- `get` gives the value: at once while it is fresh or stale, else once a load ends.
- A value has at most one load running. The readers that come during it wait for it, and share what it gives.
- A load runs in a task of its own. A reader that leaves stops nothing: the load ends, and what it loads is kept.

### Runtimes

- A key's work runs on the Tokio runtime of the call that gives it, or on the one its worker already runs on. In an
  app with one runtime, every load runs on it. The cache keeps no runtime of its own.
- From a thread with no runtime, enter one with `handle.enter()`, or the load waits in the cache for the key's next
  call from a runtime.
- There, a `get` that must start a load returns an `Error` that is not a panic: "a cached value must load within a
  Tokio runtime, and none runs here". A `get` that joins a running load gets its value. Changed on 2026-12-02: it
  panicked, as `tokio::spawn` does.
- There, `refresh`, `refresh_after` and the invalidations never panic. Their load waits for the key's next call. A key
  evicted meanwhile ends it, with an `Error` that is not a panic.
- The runtime needs its timers: `enable_time` or `enable_all` on its builder, which `#[tokio::main]` and
  `#[tokio::test]` turn on. On a runtime without them, the worker of a warm key or of a window panics in tokio as it
  goes to sleep, and the read itself still returns. tokio gives no way to check it beforehand.
- On a `current_thread` runtime, a load runs only while that runtime is driven, inside its `block_on`. A reader on
  another runtime waits for it. The cache cannot detect it, as tokio cannot.
- A runtime that stops ends the load running on it and the refresh queued after it. Their readers get an `Error`
  that is not a panic: "the load of a cached value was dropped before it ended". The value kept stays, and the window
  and the warm reloads go on from the key's next call.
- A `Changes`' `next()` is a call of its key. A `Changes` made on a thread with no runtime, or left on a runtime that
  stopped, starts the key's warm reloads at its next `next()`, on the runtime that polls it.

```rust
use quoll_cache::Cache;

fn main() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let config: Cache<String> =
        Cache::builder().build(|(), _| async { Ok::<_, String>("debug = false".to_owned()) });
    let handle = runtime.handle().clone();
    let off = config.clone();

    // A thread with no runtime of its own enters one: the refresh loads on it.
    let refreshed = std::thread::spawn(move || {
        let _entered = handle.enter();

        off.refresh()
    })
    .join()
    .unwrap();

    assert_eq!(runtime.block_on(async { refreshed.await }).unwrap(), "debug = false");
}
```

## Events

- **`refresh()`** says "this changed". A load starts now, or once the running one ends, as that one may have read
  before the change. Readers get the kept value meanwhile.
- **Awaited**, the `Refresh` gives the value of a load that started after the call, or that load's error. Dropped,
  the load runs all the same.
- The refreshes that come while a load runs share one load after it: a burst of events is one more load.
- `refresh` of a key that is not kept loads it.
- **`refresh_after(window)`** starts a load once `window` has passed. The `refresh_after` calls that come meanwhile
  join it, so the events of a burst give one load. A `refresh` is not delayed by a window. A key invalidated during
  the window is not loaded.

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use quoll_cache::{Cache, Policy};

/// The client of a daemon, cheap to clone.
#[derive(Clone, Default)]
struct Daemon {
    running: Arc<AtomicU32>,
}

impl Daemon {
    async fn containers(&self) -> Result<u32, std::io::Error> {
        Ok(self.running.load(Ordering::SeqCst))
    }
}

const CONTAINERS: Policy = Policy::fresh(Duration::from_secs(60))
    .stale(Duration::from_secs(120))
    .warm();

/// How long the events of one burst gather before one reload.
const BURST: Duration = Duration::from_millis(250);

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), quoll_cache::Error> {
    let daemon = Daemon::default();
    let containers: Cache<u32> = Cache::builder()
        .source(&daemon)
        .expire_after(CONTAINERS)
        .build(|daemon, _| async move { daemon.containers().await });

    // Loaded at the start, and warm from then on.
    containers.refresh().await?;

    // An event of the daemon: one reload once its burst is over.
    containers.refresh_after(BURST);

    // After a command of the server's: the value loaded since.
    daemon.running.store(3, Ordering::SeqCst);
    assert_eq!(containers.refresh().await?, 3);
    Ok(())
}
```

## Changes

- `changes()` follows a value. Its `next()` gives `Ok` with a value, or `Err` with the error of a load.
- The first `next()` gives the state as it is: the value kept, or the error of the last load when it failed after it.
  A key with no value kept tells nothing until a load keeps one.
- Then `next()` gives each value a load keeps that differs from the one before it, by `PartialEq`, the first failure
  of a row of failures, and the first success after it, even when its value is equal. The source down for 2 h gives
  one `Err`, whatever the number of failed loads, and one `Ok` when it is back.
- A failed load with no value kept tells nothing: its readers get its error.
- It gives the latest state. A value or a failure that came and went while nothing waited is not seen: a failure
  that ended before the next `next()` tells nothing.
- A value past `fresh + stale` is still the value kept: a follower is told it first, then its reload.
- `next()` gives `None` once the value is gone: the cache dropped, or the value invalidated or evicted. A followed key
  is evicted as any other key is, and its followers end.
- Each follower compares, in its own task, the value it is told with the one it gave last, by `PartialEq`: one
  comparison per follower and per change, out of every lock. `PartialEq` is needed for `changes()` alone, and one
  that panics counts as a change.
- A value usable for no time, `fresh` of zero and no `stale`, is kept while a `Changes` follows its key, for its
  followers: they are told it, and a read still waits for a load. It goes with the last of them.
- A followed value is warm. While a `Changes` of a key lives, the key is reloaded as a warm value is, at 9/10 of
  `fresh` after each load ends, and after a failure as `retry` says. Its followers share each load. Once the last one
  is dropped, the key goes back to its policy at once, and a value that is not warm is no longer reloaded with no
  reader. A warm value loads as it does with no follower. A `fresh` of zero is never reloaded so. Changed on
  2026-12-02: a follower reloaded nothing, and `next()` gave `Option<V>`, with no state first and no failure.

```rust
use quoll_cache::Cache;

fn follow(containers: &Cache<Vec<String>>) {
    let mut changes = containers.changes();

    tokio::spawn(async move {
        while let Some(change) = changes.next().await {
            match change {
                Ok(names) => println!("the containers: {names:?}"),
                Err(error) => println!("the containers failed to load: {error}"),
            }
        }
    });
}

fn main() {
    let _ = follow;
}
```

## Invalidation

- `invalidate()`, or `invalidate(&key)`, drops a value and its warm reloads. The next read waits for a new load.
- A load running at an invalidation still answers its readers, and keeps nothing.
- A refresh queued after that load still loads, as the first load of the key once invalidated, and its value is kept.
  It starts once the running load ends, on the same runtime, even when the invalidation comes from a thread with no
  runtime: a key has one load at a time, across an invalidation too.
- `invalidate_entries_if(predicate)` invalidates each key for which `predicate` is true. `invalidate_all()`
  invalidates every key.

### Tags

- `Tags<T>` invalidate keys across caches: the keys of a service, a user or a tenant.
- `builder.tags(&tags)` makes each cache of the builder join them. The key of such a cache is its tag `T` alone, or
  a pair of its tag and the call's own arguments.
- `tags.invalidate(&tag)` invalidates the keys of `tag` in every cache that joined. `tags.invalidate_where(predicate)`
  does so for each tag the predicate holds.

```rust
use std::time::Duration;

use quoll_cache::{Cache, Policy, Tags};

/// A service the app calls.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Service(&'static str);

fn main() {
    let tags = Tags::new();
    let calls = Cache::builder()
        .expire_after(Policy::fresh(Duration::from_secs(60)))
        .tags(&tags);
    let status: Cache<String, Service> = calls.build(|(), service: Service| async move {
        Ok::<_, String>(format!("{} is up", service.0))
    });
    let pages: Cache<String, (Service, u32)> =
        calls.build(|(), (service, page): (Service, u32)| async move {
            Ok::<_, String>(format!("page {page} of {}", service.0))
        });

    // Both caches forget Forgejo's keys.
    tags.invalidate(&Service("forgejo"));
    let _ = (status, pages);
}
```

## Errors and panics

- A load that fails gives its error to the readers that wait for it, as a `quoll_cache::Error`. Every reader of that
  load gets a clone of it.
- The `Error` shows as the loader's error, keeps its `source()`, and gives it back by `downcast_ref::<E>()`.
- Nothing is kept of a failed load. A read with no usable value loads again, and gets the error of its own load.
- A reload that fails leaves the value it would have replaced, while that value is stale.
- After a failed load, a load with no reader waits: 2 s, doubled at each failure in a row, up to `fresh`, or 2 s when
  `fresh` is shorter. A stale read meanwhile gets the stale value and starts nothing. A warm reload starts at the end
  of the wait, and never sooner than 100 ms after the failed load, as after a success. Against a source that fails at
  once, a value read a thousand times a second is loaded 5 times in the first minute, then once per `fresh`. Fresh for
  no time and stale for an hour, it is loaded 30 times a minute.
- A read with no usable value, a `refresh`, awaited or not, and the end of a `refresh_after` window load at once,
  whatever the wait. A success ends the wait, and so does an invalidation or an eviction. `changes()` tells the
  first failure of a row, and the first success after it (see [Changes](#changes)).
- `Policy::retry(first)` sets the first wait. A `first` above `fresh` is kept. `Duration::ZERO` tries again at the
  next read, and a warm reload still waits 9/10 of `fresh`, and 100 ms at least, so that it never loops on a source
  that fails.
- A failure that no reader waits for is logged at `WARN`, through `tracing`, with its sources: a stale reload, a warm
  one, or a refresh nobody awaits. The field `retry_in` gives when the cache loads the value again on its own: its
  warm reload, the end of a `refresh_after` window, or a refresh asked while the load ran, which loads at once
  (`retry_in=0ns`). A read with no usable value or a `refresh` may load it sooner. A value that is neither warm nor
  followed is loaded again only by a read, and the field is left out: a stale read once the wait is over, any read
  once the value is expired. Changed on 2026-12-02: the field gave the earliest stale read that could reload, which
  no load followed when nothing read the value.
- The error each reader gets is the load's error, as the load returned it: its text, its sources and its `Debug`.
  `downcast_ref` gives it back by its type.
- A secret written in it, a password in a DSN, a token in a URL's query, is kept out of the logs by the writer of the
  app's subscriber. With quoll, that writer is `quoll::log::Scrubbed`, which the server guide sets up: the userinfo
  of each URL and the value of each sensitive name show as `REDACTED`
  ([Logs](guides/server.md#logs)). A key that quoll's `client::key` adds to a call's query is not in the error,
  unless a middleware after `key` wraps the error in a type of its own.
- A load, or an `Expiry`, that panics gives each reader that waits for it an `Error` whose `is_panic()` is true. The
  kept value stays, and the next read loads again.
- A key's `Clone` runs only for its load: a panic in it is the load's, an `Error` whose `is_panic()` is true.
- A key's `Hash` or `Eq` that panics reaches the call that runs it, and leaves the cache as it was. The cache hashes
  a key once per call, and keeps its hash: its worker, an eviction and a table that grows never run them.
- A key's `Eq` must not call the cache that holds it. It runs under the cache's lock, which such a call takes again:
  std's `Mutex` may then deadlock or panic.
- A panic in the `PartialEq` of a value, in the `Drop` of a key or of a value the cache replaces, invalidates or
  evicts, including when its last handle is dropped, or in the `Display` of an error the cache logs, is caught and
  logged at `WARN`. The key goes on loading, and the call that invalidated or evicted it returns.
- The payload of each panic the cache catches is dropped, its `Drop` caught too. When that `Drop` panics, the second
  payload is leaked, never dropped, so that nothing panics out of the catch. Only such a payload leaks.
- Two panics at once abort the process, as everywhere in Rust: a value's `Clone` that panics in a read, then its
  `Drop` as the read unwinds.
- In a quoll handler, `?` turns an `Error` into a `quoll::Error`. The one the load gave, when it was one, keeps its
  status, its headers and its text.
- Any other error, or a panic, is answered 502 with the status alone, as an internal error is:
  `{"type":"about:blank","title":"Bad Gateway","status":502}`. The server logs it with its sources, through
  `tracing`, which the app's writer scrubs. Its text never reaches the response, as it may hold a URL with its
  key.
- The error of an api with `#[error(F)]`, a `quoll::Error<F>`, is converted in the load with
  `.map_err(<quoll::Error>::from)`, so that it keeps its status, its headers and its text. Unconverted, it is a 502 that
  is logged, and whose text is never sent.

```rust
use quoll_cache::Cache;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let config: Cache<String> = Cache::builder()
        .build(|(), _| async { Err::<String, _>(std::io::Error::other("no config file")) });
    let error = config.get().await.unwrap_err();

    assert_eq!(error.to_string(), "no config file");
    assert!(error.downcast_ref::<std::io::Error>().is_some());
    assert!(!error.is_panic());
}
```

## Capacity

- A cache holds 10 000 keys at most. `max_capacity(n)` sets another bound.
- `max_capacity(0)` keeps no value for its reads: only the readers that come during a load share it, as with a
  `fresh` of zero. Its followers are told each value all the same, as a value usable for no time is kept for them
  (see [Changes](#changes)), until another key comes: that key evicts the followed one, and its followers end with
  `None`. The `refresh_after` window of a key ends when another key comes too, as that key evicts it. Each `build`
  of such a cache logs it at `WARN`: "max_capacity(0): this cache keeps nothing". Changed on 2026-12-02: it
  panicked.
- A new key past the bound evicts the key least recently read, with its value and its warm reloads.
- `changes(key)` and `refresh_after(key, window)` on a key with no entry yet make one, which counts toward the bound
  as a read key does. Many such keys that are never read evict the values that are. An entry that `changes(key)`
  made goes when its last `Changes` is dropped, if nothing else holds it.
- The bound counts keys, not bytes.
- A key costs no task while it has nothing to do. A warm key, a followed one, or one that waits for its window, costs
  one task, which sleeps. Once its last follower is dropped, a key that is neither warm nor waiting costs none.

## Tests

- Durations run on tokio's clock. A test with `#[tokio::test(start_paused = true)]` moves it with `advance` or
  `sleep`, and nothing else moves it.
- Each test builds its own caches, so nothing is shared between tests.

```rust,test_harness
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use quoll_cache::{Cache, Policy};
use tokio::time::advance;

#[tokio::test(start_paused = true)]
async fn a_stale_value_is_read_at_once_while_it_reloads() {
    let loads = Arc::new(AtomicU32::new(0));
    let value: Cache<u32> = Cache::builder()
        .source(&loads)
        .expire_after(Policy::fresh(Duration::from_secs(10)).stale(Duration::from_secs(60)))
        .build(|loads, _| async move { Ok::<_, String>(loads.fetch_add(1, Ordering::SeqCst)) });

    assert_eq!(value.get().await.unwrap(), 0);
    advance(Duration::from_secs(20)).await;
    assert_eq!(value.get().await.unwrap(), 0, "stale: read at once");
}
```

## In a quoll app

A service holds its state in its fields: a cache is one more field. Its load is given the app's client, as the
source. A test builds its own app, so its own caches.

```rust
use std::time::Duration;

use quoll::{Response, Result};
use quoll_cache::{Cache, Policy};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Forecast {
    pub city: String,
    pub celsius: i32,
}

quoll::api! {
    #[client(none)]
    pub api Weather = "/api";

    pub group Forecasts {
        GET "/forecast/{city}" => forecast(city: String) -> Forecast;
    }
}

/// The client of the weather service the app calls.
#[derive(Clone)]
pub struct Sky;

impl Sky {
    async fn today(&self, city: &str) -> Result<Forecast> {
        Ok(Forecast {
            city: city.to_owned(),
            celsius: 21,
        })
    }
}

pub struct App {
    forecasts: Cache<Forecast, String>,
}

impl App {
    pub fn new(sky: Sky) -> Self {
        let ten_minutes = Policy::fresh(Duration::from_secs(600)).stale(Duration::from_secs(3600));

        Self {
            forecasts: Cache::builder()
                .source(&sky)
                .expire_after(ten_minutes)
                .build(|sky, city: String| async move { sky.today(&city).await }),
        }
    }
}

impl ForecastsServer for App {
    async fn forecast(&self, city: String) -> Result<Response<Forecast>> {
        Ok(Response::new(self.forecasts.get(city).await?))
    }
}

fn main() {
    let _ = App::new(Sky);
}
```

## What quoll changes

- The feature `server` depends on `quoll-cache`.
- `client` does not depend on `quoll-cache`.
- `quoll::Error` is `Clone`, its sources in an `Arc`, as the readers of one load share its error.
- `From<quoll_cache::Error> for quoll::Error`: the error the load gave, when it was a `quoll::Error`. Any other is a
  502 of the server's own, logged with its sources, and answered with its status alone. Its source is the cache's
  error, as the load gave it.
