# Caching

> [!NOTE]
> **Validated** by the maintainer on 2026-12-05.

**`quoll-cache`** keeps values on the server: any async call of the app, kept in a `Cache` field of its state. A value
is loaded once, read by many, and kept by time, by event, or by both. It is a crate of its own, in this repository,
with no dependency on `quoll`:

```toml
[dependencies]
quoll-cache = { git = "https://github.com/4thlabs/quoll", tag = "v0.16.0" }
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
    pub async fn get_with<F, E>(&self, load: F) -> Result<V, Error>
    where
        F: Future<Output = Result<V, E>> + Send + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>>;
    pub fn refresh(&self) -> Refresh<V>;               // await it for the value loaded after the call
    pub fn refresh_after(&self, window: Duration);
    pub fn changes(&self) -> Changes<V>;               // V: PartialEq
    pub fn invalidate(&self);
}

impl<V, K: Key> Cache<V, K> {                          // a value per key
    pub async fn get(&self, key: K) -> Result<V, Error>;
    pub async fn get_with<F, E>(&self, key: K, load: F) -> Result<V, Error>
    where
        F: Future<Output = Result<V, E>> + Send + 'static,
        E: Into<Box<dyn std::error::Error + Send + Sync>>;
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
pub trait Expiry<V, K = One> { fn policy(&self, key: &K, value: Option<&V>) -> Policy; }   // Policy implements it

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

## The model

A cache is a set of keys. A key's state is in five parts, and one table says what each call and each event does to
them. The sections after this one give examples of that table, and name its rows. quoll-cache's test
`tests/model.rs` checks the cache against this model after each step of random sequences of calls and events.

### A key's state

| Part | What it holds |
| --- | --- |
| **Value** | none, or the value **kept**: the value, when its load ended, and its policy. With no value, the policy of no value of its last load, when that load failed and was not an orphan (Warm). The key may be **failing**, with a value or none: its last load failed. It then holds that load's error, and the **wait** before a load with no reader. |
| **Load** | **idle**, **running**, or **asked**. An asked load starts as soon as the key is idle. Each running or asked load has its readers, and its **own load** when a `get_with` asked it: the `load` that read gave. An **orphan** is the load of a value that was invalidated while it ran. It still counts as the key's load. |
| **Window** | none, or the end of a `refresh_after` window. |
| **Followers** | the `Changes` alive, each with what it gave last. |
| **Worker** | none, or the one task that runs the key's loads, on the runtime of the call that started it. |

A key with nothing in any part is **absent**: the cache holds no entry for it.

### Defined once

- **Age**: the time since the value's load ended. The value is **fresh** while its age is under `fresh`. It is
  **stale** while its age is under `fresh + stale`, and **expired** after that. With a `fresh` of zero and no
  `stale`, the value is expired at once. With `Duration::MAX`, it never expires. Without `expire_after`, the policy
  is `fresh(Duration::MAX)`.
- **Usable**: fresh or stale. A reader gets a usable value at once.
- **Kept**: a load that succeeds keeps its value, and the value before it goes. A value expired at once is kept as any
  expired value is, until the key is evicted. A cache of capacity zero keeps the values of the followed keys alone:
  its other loads answer their readers alone.
- **Wait**: the key's own, in every state. The first failure in a row waits `retry`. Each failure after it doubles
  the wait, up to `fresh` or 10 minutes, whichever is shorter, and never under `retry`. The policy is the value's, or
  with no value the one that the `Expiry` gives for `None`, asked after each failed load. Only a success ends the
  wait: an invalidation keeps it, and a key that goes absent forgets it. The 10 minutes cap the waits of failures
  alone, not a value's reloads.
- **Warm**: a follower or a warm policy is a standing demand for the key's value. A key is warm when it has a
  follower, or when the policy in its Value is `warm()`: the policy of the value kept, or with no value the policy of
  no value in its Value. A `fresh` of zero is never warm. A followed key with no value is warm too, and so
  is a followed value fresh for no time while it is failing. The policy in the Value goes with the value: an
  invalidation or an eviction ends the demand of a key nobody follows.
- **Reload time**: a warm value reloads when its last load ended, plus a delay. That delay is 9/10 of `fresh`, or the
  wait when the value is failing. It is never under 100 ms. A warm key with no value reloads at once when none of its
  loads has ended, and else at the end of its wait after its last load, never under 100 ms. When the last load ended
  is the key's, an orphan's end included: an invalidation keeps it, so that a load with no reader always starts
  100 ms or more after it.
- **Due**: when the key's work starts with no reader. An asked load is due now. Otherwise the key is due at the end of
  its window or at its reload time, whichever comes first. With neither, it has no due time. The worker of a
  followed, failing key also wakes as its value expires, to tell its followers (row 22), during a load too: that
  starts no load.
- **Never**: a time 100 years away or more is no time at all. Such a window, reload or wait never comes.
- **Evictable**: the key has no running load, no orphan, no asked load whose worker exists, and no follower.
- **Shard**: a cache has one shard per 64 keys of its capacity, 16 at most and one at least. The key's hash picks its
  shard. Each shard holds a part of the capacity: the parts differ by one key at most, and add up to it.
- **A call of the key**: every method of the cache that names the key, and each `next()` of its `Changes`. A call
  made from a runtime gives the key a worker there, when the key is due and has none. A call made off a runtime
  leaves the work in the key until its next call.

### What each call and each event does

| # | Call or event | From | The key becomes | Who is told | What loads |
| --- | --- | --- | --- | --- | --- |
| 1 | `get` | fresh | as it was | the reader: the value | nothing |
| 2 | `get` | stale | as it was | the reader: the value | an asked load, if none runs and the value is not failing or its wait is over; for a `get_with`, with its own load, if no load was asked before |
| 3 | `get` | no usable value, a load running | the reader joins that load | the reader, when it ends | nothing more; a `get_with`'s own load is dropped unpolled |
| 4 | `get` | no usable value, idle, on a runtime or with a worker | a load asked, with the reader | the reader, when it ends | the asked load; for a `get_with`, with its own load, if no load was asked before |
| 5 | `get` | no usable value, idle, off a runtime, no worker | as it was, with no entry made | the reader: an `Error`, "no runtime" | nothing; a `get_with`'s own load is dropped unpolled |
| 6 | `refresh` | any | a load asked, with the awaiter | the awaiter, when that load ends | one load, once the running one ends |
| 7 | `refresh_after(w)` | any, `w` under 100 years | the window ends at its current end, or at `now + w` if there is none | nobody | one load, at the window's end |
| 8 | `refresh_after(w)` | `w` of 100 years or more | as it was, with no entry made | nobody | nothing |
| 9 | `changes` | any, absent included | one more follower; a key made evicts nothing | its first `next()`: the value served (rule F), else the error if the key is failing, else nothing yet | while followed, warm reloads (see Warm): with no value, a load at its reload time, at once when none of its loads has ended |
| 10 | `next()` | any | as it was: a call of the key | the follower: the next state it did not give, as the state changes or as a failing key's value expires (rule F) | nothing more |
| 11 | a `Changes` dropped | the last follower | no followers, the key read last, with no value in a cache of capacity zero, and absent if nothing is left; then row 19; while the follower's thread unwinds, neither the value goes nor row 19 runs, and a key with no worker keeps its entry, empty or with its value in a cache of capacity zero, until row 19 picks it | nobody | the reloads its following made stop |
| 12 | `invalidate`, a tag, a predicate | any | no value, no policy of no value (Warm) and no window; the failure, the wait and when the last load ended stay, as the key's; the asked load, the worker and the followers stay, with the running load as an orphan; absent if none of them is left | the followers: no value, which tells them nothing unless the key is failing, then its error at once (rule F); the readers of the orphan: its outcome | once the orphan ends, the asked load, else the reload of a followed key (Reload time) |
| 13 | the last `Cache` dropped | any | absent | the followers: `None`; the readers of an asked load: an `Error`, "dropped" | the running loads end, for their readers |
| 14 | the key is due | a worker, idle | the load runs: the asked one, else the window's, else the warm reload; a window that has ended joins the asked load | nobody | that load: the asked load's own load if it has one, else the cache's, given the key as the entry stores it |
| 15 | a load ends with a value | its key's load | the value kept (see Kept), not failing, its last load ended now; then row 19 | its readers: the value; the followers: rule F | what is due next |
| 16 | a load fails or panics | its key's load, a value kept | failing, with its error and the next wait; its last load ended now; then row 19 | its readers: the error; with no reader, a `WARN` whose `retry_in` is the time until due, unless a `get_with` gave the load; the followers: rule F | what is due next |
| 17 | a load fails or panics | its key's load, no value | failing, with its error and the next wait, from the policy that the `Expiry` gives for `None`, which the Value keeps (Warm); its last load ended now; then row 19 | its readers: the error; with no reader, the same `WARN`, unless a `get_with` gave the load; the followers: rule F | what is due next |
| 18 | a load ends | an orphan | nothing kept, and the key's history written as by any load: its last load ended now; a success ends the failure and the wait; a failure makes the key failing, with its error and the next wait, from the policy that the `Expiry` gives for `None`, which the Value never keeps: an orphan writes the key's history, never its demand (Warm); then row 19 | its readers: its outcome; with no reader, a failure's `WARN`, as in row 17; the followers: rule F | the asked load, else what is due next |
| 19 | a new key, the end of a load, or a key's last follower dropped, past its shard's part of the capacity | the oldest evictable key of that shard, but the key just made; an entry that row 11 left as its thread unwound is one | absent | the readers of its asked load: an `Error`, "dropped" | nothing |
| 20 | the worker's runtime stops | a worker | no worker, and no load running or asked; the value, the window and the followers stay, and with any of them the failure, the wait, when the last load ended and the policy of no value; absent if none of them is left; then row 19 | the readers of those loads: an `Error`, "dropped" | the key's next call, or a follower waiting in `next()`, starts a worker |
| 21 | the key is not due, and no followed, failing key's value is left to expire | a worker, idle | no worker, and absent if nothing is left | nobody | nothing |
| 22 | the value of a followed, failing key expires | a worker, idle or running a load, whenever its followers came | as it was | the followers: the error (rule F) | nothing; a load that runs then goes on |

**Rule F** says what a follower is told: what a read gets. The **value served** is the value kept, unless the key is
failing and the value is expired: a read then gets the failure. A follower that waits in `next()` is told the state as
soon as it changes, or as a failing key's value expires (row 22), and only the latest state:

- if a value is served, the follower gets `Ok` with it when it gave nothing yet, gave a failure, or gave another value
  that differs by `PartialEq`; a failure while a value is served tells nothing;
- otherwise, if the key is failing and the follower did not give a failure since its last value, it gets `Err` with
  the error;
- once its cache is dropped, it gets `None`, even if it never read the state before. A followed key is never absent:
  an invalidation keeps its followers (row 12), and no eviction takes it (row 19).

### What always holds

1. **One load per key.** A key runs one load at a time, its orphan included.
2. **A reader gets an answer.** A reader waits for one load, the running one or the asked one. It gets that load's
   outcome, or an `Error`, "dropped", when the load ends before it starts. A reader waits longer only for a load that
   stalls, or for one asked with no runtime to run it.
3. **A follower is told the latest state.** Once it waits, a follower has been told the latest state, on any
   executor. A `next()` reads what is served when it runs, so one that runs past the expiry of a failing key's value
   tells it on its own. A follower that waits is woken at the expiry by the key's worker, during a load too. That
   wake waits for the worker, as the key's loads do. With no worker, made where no runtime runs or after its worker's
   runtime stopped, it comes at the key's next call from a runtime (row 20). With a worker on a `current_thread`
   runtime that nothing drives, it comes once that runtime runs again or stops.
4. **No user code under the lock**, but a key's `Eq`, which runs before any change. The cache catches a panic in the
   user's code it calls, and the panic changes nothing but the answer of the call that ran it. It never catches a
   `Drop` (see [Errors and panics](#errors-and-panics)).
5. **A key has a task only while it has work.** A key has a worker exactly while a load runs, something is due, or a
   followed, failing key's value is left to expire, and a call from a runtime started that worker.
6. **A key has an entry only while it holds something**, but for a key with no worker whose last follower was dropped
   while its thread unwound: its entry stays until an eviction picks it (row 11).
7. **The capacity.** A shard holds no more keys than its part of the capacity, and so a cache no more than its
   capacity, but for the keys whose load runs or is about to start, an orphan's key included, the followed keys, and
   the key just made.
8. **No load comes from elsewhere.** Every load comes from a row: a read with no usable value, a stale read, a
   refresh, a window, or a warm reload.

### Odd inputs

| Input | Where the model takes it |
| --- | --- |
| a `fresh` of zero, no `stale` | expired at once (Age), and kept as any value is (Kept): a read loads again (row 4), and the readers of one load share it (row 3); the last value of each key stays until it is evicted (row 19), up to 10 000 keys by default |
| a `fresh` of zero with `warm()` | not warm (Warm): `Policy::fresh(Duration::ZERO).warm()` is `Policy::fresh(Duration::ZERO)` |
| a `fresh` of zero, followed | warm only while failing (Warm): after a failed load, a load at the end of the wait, never under 100 ms (Reload time); after a success, no load until a read; its value expired at once, a failure tells its followers the error (rule F) |
| a tiny `fresh` with `warm()` | the reload time is never under 100 ms after the last load (Reload time): a value fresh for less than about 112 ms is expired for a while before its reload, and a read then waits for a load |
| `stale(Duration::MAX)`, or no `expire_after` | never expired (Age); after failed loads, the wait doubles from 2 s up to 10 minutes (Wait) |
| a window, a reload or a wait of 100 years or more | Never: row 8, and no due time; a followed, failing key keeps its worker, asleep, until its value expires (row 22) |
| `retry(Duration::ZERO)` | a wait of zero, which doubles to zero: a stale read reloads at once (row 2), and a warm reload waits the 100 ms of Reload time; against a source that keeps failing, a warm or followed key loads 10 times a second with no reader, each failure a `WARN` (row 16); an invalidation keeps the 100 ms (row 12) |
| a `retry` of 10 minutes or more | the wait is `retry`, and never doubles (Wait) |
| a `retry` above `fresh` | the wait is never under `retry` (Wait) |
| `max_capacity(0)` | the values of the followed keys alone are kept (Kept); any other key is evicted as its last load ends (row 19), and its readers share that load; a key whose last follower is dropped is evicted then (row 11); each `build` logs it at `WARN` |
| a call off a runtime | A call of the key: rows 4 to 7 |
| an undriven `current_thread` runtime | its worker does not run: the key's loads stall (holds 2), and the expiry of a followed, failing key's value waits for it (holds 3) |
| a runtime that stops | row 20 |
| a load, an `Expiry` for a value or a key's `Clone` that panics | rows 16 and 17: the `Error`'s `is_panic()` is true |
| an `Expiry` that panics for `None` | logged at `WARN`, which says a key with no value retries as with no `expire_after`, as a key with a value waits by its value's policy; the readers and the followers keep the load's own error, and the wait is that of `Policy::fresh(Duration::MAX)`, the policy with no `expire_after`: 2 s doubled up to 10 minutes (row 17) |
| a `Changes` dropped while its thread unwinds | row 11 removes nothing, drops no value and evicts nothing, as the `Drop` of a value or an error that panics there aborts; the next new key or end of a load evicts (row 19), the key's next load drops its value in a cache of capacity zero, and its worker removes an entry left with nothing; a key with no worker keeps its entry, empty or with its value in a cache of capacity zero, until an eviction picks it (row 19) |
| a key's `Hash` or `Eq` that panics | the call panics before any change (holds 4) |
| a `PartialEq` or a `Display` that panics | caught and logged at `WARN`; a `PartialEq` that panics counts as a change |
| a value's `Clone` that panics | the reader that clones it panics, alone |
| a `Drop` that panics | not caught: it panics where the last handle of what it drops goes; in a key's worker, it may stop the key's work until the key's next call |

Outside the model, and documented as limits: a runtime without timers panics the worker of a key that sleeps or that
waits for an expiry during a load, and a
key's `Eq` that calls its own cache takes the cache's lock again.

## The policy

A `Policy` says how long a value is used once it is loaded, and whether it is reloaded with no reader. Its Age,
Reload time and Wait are defined in [the model](#the-model).

- **`fresh(d)`**: for `d` after its load ends, a read gets the value as it is.
- **`.stale(s)`**: for `s` after that, a read still gets it at once, and starts a reload in the background (row 2).
  Past both, the value is expired: a read waits for a new load. `stale` is zero by default.
- **`.warm()`**: the value is reloaded with no reader at 9/10 of `fresh` after each load ends, from its first load on,
  whether that load failed or not. With no value, the key is loaded again at the end of each wait, while the policy
  that the `Expiry` gives for `None` is warm (see [A policy per value](#a-policy-per-value)).
  The last tenth of `fresh` is the reload's budget: a reload that ends within it leaves no reader waiting, with or
  without a `stale`. A value fresh for a minute, whose load takes a second, starts its reload 54 s after each load
  ends, and no read waits. A value that is not warm is reloaded so too while a `Changes` follows it.
- **`.retry(first)`**: after a failed load, the next load with no reader waits `first`, 2 s by default, then twice as
  long at each failure in a row (see [Errors and panics](#errors-and-panics)).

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
/// Coalescing alone. Each value is kept, expired, until the capacity evicts it: give such a cache a small
/// `max_capacity`.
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
holds for that value. A duration that the app's config gives per key goes there. After a load that fails for a key
with no value, the cache asks it with `None`: that policy gives the key's wait (row 17), which a follower's reloads
or a warm policy for `None` wait for.

```rust
use std::collections::HashMap;
use std::time::Duration;

use quoll_cache::{Cache, Expiry, Policy};

/// The minutes each city's temperature is fresh for, from the app's config.
struct Minutes(HashMap<String, u64>);

impl Expiry<u32, String> for Minutes {
    fn policy(&self, city: &String, _: Option<&u32>) -> Policy {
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

The policy for `None` also says whether a key with no value is loaded again with no reader. A warm one is tried again at
the end of each wait, until a load succeeds or the key is invalidated or evicted. A `Policy` gives itself for `None`
too, so a warm `Policy` keeps retrying a key that never loads, until it is evicted. A keyed cache that does not want an
unknown key retried gives a policy that is not warm for `None`:

```rust
use std::time::Duration;

use quoll_cache::{Cache, Expiry, Policy};

/// Warm once a user is loaded: an unknown id is not tried again with no reader.
struct WarmOnceLoaded;

impl Expiry<String, u64> for WarmOnceLoaded {
    fn policy(&self, _: &u64, user: Option<&String>) -> Policy {
        let policy = Policy::fresh(Duration::from_secs(60));

        if user.is_some() {
            policy.warm()
        } else {
            policy
        }
    }
}

fn main() {
    let users: Cache<String, u64> = Cache::builder()
        .expire_after(WarmOnceLoaded)
        .build(|(), id: u64| async move { Ok::<_, String>(format!("user {id}")) });
    let _ = users;
}
```

## Reads

- `get` gives the value: at once while it is usable, else once a load ends (rows 1 to 5).
- `get_with` reads as `get` does, and gives the load it asks for: the value of a load it asks, missing, expired or
  stale, comes from that `load`, not from the cache's (rows 2, 4 and 14). It is what the call knows that the key does
  not carry, such as the request that asks. A read that asks no load drops its `load` unpolled: it found the value
  fresh, joined a load that runs or was asked before, or ran off a runtime (rows 1, 3 and 5). The refreshes, the
  windows and the warm reloads run the cache's load, but a refresh that comes before the asked load starts joins it,
  and gets its value. An own load is dropped as its load ends, or with the asked load when that goes.
- A value has at most one load running. The readers that come during it wait for it, and share what it gives.
- A load runs in a task of its own. A reader that leaves stops nothing: the load ends, and what it loads is kept.

### Runtimes

- A key's work runs on the Tokio runtime of the call that gives it, or on the one its worker already runs on (a call
  of the key, in [the model](#the-model)). In an app with one runtime, every load runs on it. The cache keeps no
  runtime of its own.
- From a thread with no runtime, enter one with `handle.enter()`. Otherwise a `get` that must start a load returns an
  `Error` that is not a panic, "a cached value must load within a Tokio runtime, and none runs here" (row 5). The
  other calls never panic there: their work waits for the key's next call.
- A runtime that stops ends the loads of its workers (row 20). Their readers get an `Error` that is not a panic: "the
  load of a cached value was dropped before it ended".
- The runtime needs its timers: `enable_time` or `enable_all` on its builder, which `#[tokio::main]` and
  `#[tokio::test]` turn on. On a runtime without them, the worker of a warm key or of a window panics in tokio as it
  goes to sleep, and the read itself still returns. So does the worker of a followed key that fails while it serves
  a value, as it waits for the expiry, during a load too: that load's readers then get "dropped". A follower's
  `next()` sets no timer: it waits there. tokio gives no way to check it beforehand.
- On a `current_thread` runtime, a load runs only while that runtime is driven, inside its `block_on`. A reader on
  another runtime waits for it. The cache cannot detect it, as tokio cannot.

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

- **`refresh()`** says "this changed" (row 6). A load starts now, or once the running one ends, as that one may have
  read before the change. Readers get the kept value meanwhile.
- **Awaited**, the `Refresh` gives the value of a load that started after the call, or that load's error. Dropped,
  the load runs all the same.
- The refreshes that come while a load runs share one load after it: a burst of events is one more load.
- **`refresh_after(window)`** starts a load once `window` has passed (rows 7 and 14). The `refresh_after` calls that
  come meanwhile join it, so the events of a burst give one load. A `refresh` is not delayed by a window.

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

- `changes()` follows a value (row 9). A follower is told what a read gets, as rule F says. Its `next()` gives `Ok`
  with the value a read is served, failing or not: the state as it is first, then each value that differs by
  `PartialEq`. It gives `Err` with the error of a load only when a read would get it: the key fails with no value, or
  with a value that expired. The first value after it is told, even when it is equal.
- A failure while a value is served is no change: a read still gets the value. With no reader, the cache logs the
  failure at `WARN` (row 16).
- A value that expires while its key fails is told then, as `Err`. The key's worker wakes at the expiry, as it does
  for a reload, and wakes the followers (row 22). It waits for the expiry during a load too, for a follower made
  during that load as well. A follower sets no timer of its own: it is told on any executor, a thread with no runtime
  included. A card stale for ever whose source is down for 2 h tells nothing. The containers, usable for 180 s, give
  one `Err` 180 s after their last load, whatever the number of failed loads, and one `Ok` when the source is back.
- Three limits come from the worker:
  - A follower that waits in `next()` is woken at the expiry by the key's worker, as the key's loads wait for it.
    With no worker, it is woken at the key's next call from a runtime: a follower made and polled where no runtime
    runs, on a key with no worker, or a key whose worker's runtime has stopped (row 20). With a worker on a
    `current_thread` runtime that nothing drives, it is woken once that runtime runs again or stops. A `next()` that
    runs past the expiry tells it on its own.
  - A followed, failing key whose `retry` is 100 years or more keeps its worker, asleep, until its value expires.
  - On a runtime without timers, the worker that waits for the expiry panics, during a load too. A follower made
    during a load that started with nobody following the key panics it then, and that load's readers get "dropped"
    (see [Runtimes](#runtimes)).
- It gives the latest state. A value or a failure that came and went while nothing waited is not seen.
- `next()` gives `None` once the cache is dropped.
- A follower is a standing demand for its key's value. A followed value is warm: while a `Changes` of a key lives,
  the key is reloaded as a warm value is, and its followers share each load. Once the last one is dropped, the key
  goes back to its policy (row 11).
- A followed key with no value loads at once, whether it was never loaded, its first load failed, or it was invalidated
  (rows 9 and 12), never sooner than 100 ms after its last load. The end of a load that an invalidation made an orphan
  is a last load too (row 18): a key invalidated in a loop still loads 10 times a second at most. After a failure, it
  loads again at the end of its wait, from the policy that the `Expiry` gives for `None`: 2 s, 4 s, 8 s, up to `fresh`
  or 10 minutes with a plain `Policy` (row 17). An invalidation keeps that wait, and an orphan that fails doubles it.
  With no value served, its followers are told the first failure, then the first success, with no read.
- A followed key is never evicted: it stays past the capacity, which counts the keys that nobody follows (row 19).
  The memory of a cache grows with the keys that it follows, which the app bounds.
- Each follower compares, in its own task, the value it is told with the one it gave last: one comparison per
  follower and per change, out of every lock. `PartialEq` is needed for `changes()` alone.

```rust
use quoll_cache::Cache;

fn follow(containers: &Cache<Vec<String>>) {
    let mut changes = containers.changes();

    tokio::spawn(async move {
        while let Some(change) = changes.next().await {
            match change {
                Ok(names) => println!("the containers: {names:?}"),
                Err(error) => println!("no containers to serve: {error}"),
            }
        }
    });
}

fn main() {
    let _ = follow;
}
```

## Invalidation

- `invalidate()`, or `invalidate(&key)`, drops the key's value, and makes it absent unless a load is asked or a follower
  stays (row 12). The next read waits for a new load. A followed key reloads 100 ms or more after its last load, and its
  followers stay. The key keeps its failure and its wait: a followed key that is failing reloads at the end of its wait,
  as its retry would. Its followers are told the failure at once, as a read gets it: no value is served any more. A
  key nobody follows loses the demand of its warm policy with its value, and stops its reloads.
- A load running then still answers its readers, and keeps nothing (row 18). Its end and its failure are still the
  key's: the 100 ms after the last load and the wait hold, however often the key is invalidated, and its success ends
  the wait. The orphan's failure is not a demand: a warm key nobody follows is not loaded again after it. A refresh
  asked before the invalidation still loads once the orphan ends, and its value is kept: a key has one load at a time.
  That load is a load of the key's new entry, not an orphan, as a read or a refresh asked after the invalidation is: it
  is a demand again when it fails, and a warm key is tried again at the end of its wait.
- `invalidate_entries_if(predicate)` invalidates each key for which `predicate` is true. `invalidate_all()`
  invalidates every key. Both go over the shards one after the other, not all at one moment: a key made by a read
  while they run may be invalidated or kept.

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

- A load that fails gives its error to the readers that wait for it, as a `quoll_cache::Error` (rows 16 and 17).
  Every reader of that load gets a clone of it.
- The `Error` shows as the loader's error, keeps its `source()`, and gives it back by `downcast_ref::<E>()`.
- Nothing is kept of a failed load. A reload that fails leaves the value it would have replaced.
- After a failed load, a load with no reader waits (the Wait of [the model](#the-model)), with or without a value: a
  key with no value waits as the policy that the `Expiry` gives for `None` says. The wait doubles at each failure in a
  row, up to `fresh` or 10 minutes, whichever is shorter: a source down for an hour is tried again within 10 minutes
  of its return. Only a success ends the wait. An invalidation keeps it, and a key that goes absent forgets it. A
  stale read meanwhile gets the stale value and starts nothing. A read with no usable value, a `refresh` and the end
  of a `refresh_after` window load at once, whatever the wait. Against a source that fails at once, a value read a
  thousand times a second is loaded 5 times in the first minute, then once per `fresh` or per 10 minutes, whichever is
  shorter. Fresh for no time and stale for an hour, it is loaded 30 times a minute.
- A failure that no reader waits for is logged at `WARN`, through `tracing`, with its sources, unless a `get_with` gave
  the load: a `get_with` caller logs its own load's failures, a stale reload's included. The field `retry_in`
  gives when the cache loads the value again on its own: its warm reload, the end of a `refresh_after` window, or a
  refresh asked while the load ran, which loads at once (`retry_in=0ns`). It is left out when only a read loads the
  value again.
- The error each reader gets is the load's error, as the load returned it: its text, its sources and its `Debug`.
  `downcast_ref` gives it back by its type.
- A secret written in it, a password in a DSN, a token in a URL's query, is kept out of the logs by the writer of the
  app's subscriber. With quoll, that writer is `quoll::log::Scrubbed`, which the server guide sets up: the userinfo
  of each URL and the value of each sensitive name show as `REDACTED`
  ([Logs](guides/server.md#logs)). A key that quoll's `client::key` adds to a call's query is not in the error,
  unless a middleware after `key` wraps the error in a type of its own.
- The cache catches the panics of the user's code it calls, each at one place it chooses:
  - the load, the `Expiry` and the key's `Clone` for its load: the readers of that load get an `Error` whose
    `is_panic()` is true, and the value kept stays;
  - the `Expiry` asked for `None` after a failed load: logged at `WARN`. The readers and the followers keep the
    load's own error, and the key waits as with no `expire_after`;
  - the value's `PartialEq` in a follower: logged at `WARN`, and counted as a change;
  - the `Display` of an error the cache logs: logged at `WARN`.
- The key's `Hash` and `Eq`, and the value's `Clone` in a read, panic in the call that runs them, and leave the cache
  as it was. The cache hashes a key once per call, and keeps its hash: its worker, an eviction and a table that grows
  never run them. A key's `Eq` must not call the cache that holds it. It runs under the cache's lock, which such a
  call takes again: std's `Mutex` may then deadlock or panic.
- The cache never catches a `Drop`: of a value, of a key, of a load's error, of the load, the `Expiry` and the source
  it holds, or of a caught panic's payload. A `Drop` runs wherever the last handle of what it drops goes, out of the
  cache's lock. A `Drop` that panics is the app's bug, as everywhere in Rust.
- A `Drop` that panics in a key's worker, of the value a load replaced or of a key it evicted, ends that worker as a
  panic does. The key's work may then stop until the key's next call: its warm reloads and its window wait for that
  call, and a follower that waits in `next()` is not woken. The cache past its bound evicts at the next new key or
  the next end of a load.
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
- A new key past its shard's part of the bound, the end of each load past it, and a key's last follower dropped past
  it, evict the key of that shard least recently read, with its value and its warm reloads (row 19). A key whose load
  runs or is about to start is not evicted, nor one whose load still runs after an invalidation, nor the key just
  made: the keys that load together stay past the bound until their loads end. A followed key is not evicted either:
  the bound counts the keys that nobody follows, and a key with a follower leaves room for one more key. An eviction
  looks only at the keys that nobody follows, whatever the number of followed keys.
- A cache of 128 keys or more has several shards (Shard, in the model). The hash of a key picks its shard, so a shard
  may get more keys than its part and evict while the cache holds fewer keys than its bound. After reads of as many
  distinct keys as its bound, a cache holds fewer on average: 3.2 % fewer at 128 keys, 4.8 % at 1 000, 2.2 % at
  5 000, 1.6 % at 10 000 and 0.5 % at 100 000. It always keeps the last 1/16 of its bound read, whatever their
  shards.
- Set the bound above the keys that are read again and again. A shard with more of them than its part evicts each in
  turn: with as many keys as the bound read in a loop, about half the reads load. With a bound 10 % above the keys,
  about one read in 5 still loads up to 1 000 keys, 4 % at 5 000 keys and under 1 % at 10 000. With a bound 25 % above
  them, under 3 % of the reads load up to 1 000 keys. The fix of this is
  [#176](https://github.com/4thlabs/quoll/issues/176).
- With fewer keys in a shard's part than the loads of that shard that run at once, a key whose load ends is evicted
  at once, even one read more recently than the keys that load. With `max_capacity(1)` and a long load of one key
  running, each read of another key loads it.
- `max_capacity(0)` keeps the values of the followed keys alone. Any other load answers its readers alone, and its key
  is evicted as its last load ends. A refresh asked while a load runs keeps the key until that refresh's load ends,
  still with no value. A followed key loads and keeps its value. Its last follower dropped, its value goes, and the key
  is evicted. Each
  `build` of such a cache logs it at `WARN`: "max_capacity(0): this cache keeps the values of its followed keys alone".
- A cache of values usable for no time, `Policy::fresh(Duration::ZERO)`, keeps the last value of each key until it
  is evicted. For coalescing alone, a small `max_capacity` bounds that memory.
- `refresh_after(key, window)` on a key with no entry yet makes one, which counts toward the bound as a read key does.
  Many such keys that are never read evict the values that are. `changes(key)` makes one too, which stays past the
  bound while it is followed, and loads.
- The bound counts keys, not bytes.
- A key costs no task while it has nothing to do. A warm key, a followed one, or one that waits for its window, costs
  one task, which sleeps.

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
- `#[cache(...)]` on a `GET` route keeps its answers in a `Cache` per route, read with `get_with`, each request giving
  its own run of the handler: see [A route's answer](spec.md#a-routes-answer-cache).
- `Hash` on `BasicCredential`, and on the credential of an alternative of schemes, so that a credential can be a key.
- `server::timeout` leaves its deadline in the request's extensions, where a route's load reads it.
