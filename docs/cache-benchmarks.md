# The benchmarks of quoll-cache

These benchmarks compare `quoll-cache` with [moka](https://crates.io/crates/moka) (its `sync` and its `future`
cache), [quick_cache](https://crates.io/crates/quick_cache) and [mini-moka](https://crates.io/crates/mini-moka). They
time a read, on 1 to 16 threads, and count the hit ratio of each cache's eviction. They are the first step of
[#165](https://github.com/4thlabs/quoll/issues/165): the numbers say whether a faster table is worth a study.

The numbers below were measured on 2026-12-02, on `quoll-cache` 0.12.0 at `fa4d7bc`. The tables of `miss` and of the
hit ratio come from a later run, made after fixes of both benches; the others from the first.

## Running them

The benchmarks are the crate in `benches/cache/`. It is a workspace of its own, out of the root's, so CI never builds
it. It uses each cache through its public API alone, so it still builds when the table of `quoll-cache` changes. In
its directory:

```bash
cd benches/cache
cargo bench --bench throughput                  # every timed bench, about a minute
cargo bench --bench throughput -- small::hit    # the benches whose name holds `small::hit`
cargo bench --bench hit_ratio                   # the hit ratios and what `evict` keeps, under a minute
cargo bench --bench route                       # a request's own work, then a hit
```

`QUOLL_BENCH_WORKERS=2 cargo bench` runs the loads of `quoll-cache` on a runtime of 2 workers, rather than one per
hardware thread.

## The machine

- An Intel Core i5-14400: 6 performance cores and 4 efficient ones, 16 threads, 20 MiB of L3 cache, up to 4.7 GHz.
- 31 GB of memory, Linux 6.18 (Unraid), in a Docker container of the `rust:1` image.
- Rust 1.100.0, `bench` profile. moka 0.12.16, quick_cache 0.7.0, mini-moka 0.10.3, tokio 1.54.1, divan 0.1.21.

The noise to keep in mind:

- The host is shared with other containers. Each run was started once the load average fell to 2. It was 2 to 8
  during the first run and 1.4 to 2.7 during the later one, the bench's own threads included. An earlier run under a load
  of 11 to 18 gave times that differed from these, either way, by up to 30 % at 1 thread and up to 3.5 times at 4
  threads and more.
- 16 threads is more than the 10 cores. At 16 threads, two threads share a performance core, or a thread runs on an
  efficient core. The column for 16 shows contention and the sharing of cores together.
- Each time is the median of 100 samples or more, from one run. A sample is 1 000 operations on one thread, while
  the other threads run theirs too. A sample of `tasks` is one run of all its tasks, 50 samples in all.

## What is measured

Each read gets the value of its key. When the cache does not hold that key, the read loads it. A load makes the
value at once, and it never fails. No value expires. Each cache is used as its API is meant to be used:

- **quoll-cache**: `Cache<V, K>`, read with `get(key).await`. Its load runs in a tokio task of its own.
- **moka sync**: `get_with(key, init)`.
- **moka future**: `get_with(key, init).await`. Its load runs in the reader's own future.
- **quick_cache**: `sync::Cache`, read with `get_or_insert_with(&key, init)`.
- **mini-moka**: `sync::Cache`. It has no read that loads, so a miss is a `get`, then the load, then an `insert`.
  Two readers of one key may then both load it.

quoll-cache and moka take the key by value, so their read clones the caller's key, and the clone is in their time.
quick_cache and mini-moka borrow the key, and clone it only to store it.

The sizes:

- **small**: a `u64` key and a `u64` value. This shows the cost of the cache alone.
- **large**: a `String` key of 56 bytes, the path of a route, and a value of 1 KiB in an `Arc<[u8]>`.
  `quoll-cache`'s docs advise an `Arc` for a value that is costly to clone.

The benches of `throughput`, on 1, 2, 4, 8 and 16 threads:

- **hit**: a read of one of 1 000 keys at random, all of them held, in a cache of 10 000 keys.
- **miss**: a read of a key that no thread read before, so it loads. divan makes a sample's keys before its time
  starts and drops them after it ends. The drop invalidates them, so the cache holds only the keys of the samples
  running, and never fills under 131 072 of them. A check of the loads found every timed read a miss, with the
  default sample size and with 20 000 reads a sample on 32 threads.
- **mixed**: one of 1 000 keys at random. 9 times in 10 it is read, and once it is invalidated. A read after an
  invalidation loads. Its time is that of an operation, a read or an invalidation.
- **evict**: a read of one of 65 536 keys at random, in a full cache of 1 000 keys. Nearly every read loads, then
  stores the new key and evicts another. The last table of the hit ratio checks what each cache keeps there.
- **tasks**: the miss of the two async caches, read from 1 to 16 tokio tasks, as a server's handlers would read it.
  Each task invalidates then reads 1 000 keys of its own.

A time is the median time of one operation on one thread, while every thread runs. In every bench but `mixed`, an
operation is a read, and the total reads per second of the cache is the number of threads divided by that time.

### The driver of the async caches

The bench's threads are divan's, not tokio's. Each thread enters one tokio runtime once, so that `quoll-cache` can
spawn its loads. It then runs each read of `quoll-cache` and of moka's `future` with a small `block_on`. The read is
polled on the reader's thread, and the thread parks while a load runs. `driver` times that:

- `driver::ready`, a future ready at its first poll: 1 to 2 ns. A hit pays only this.
- `driver::spawn`, a task spawned and awaited: about 4.5 µs from 1 to 8 threads, 8.5 µs at 16. The reader parks, and
  a worker of the runtime wakes it.

A miss of `quoll-cache` in `miss`, `mixed` and `evict` pays the second cost, because its load runs in a task. A tokio
task that reads in a server does not park a thread, so `tasks` times the miss there.

### The workers of the runtime

The runtime has one worker per hardware thread, 16 here, beside divan's own threads, on 10 cores. Only the loads of
`quoll-cache` run on it, so at 8 and 16 threads its times of `miss`, `mixed` and `evict` include that
oversubscription. `QUOLL_BENCH_WORKERS=2` caps the runtime at 2 workers. A run of both, for `quoll-cache`, shows that
the cap changes its times by up to 25 %. It makes `miss` and `evict` 3 to 17 % faster at 8 and 16 threads, and
`mixed` 8 to 25 % slower. This table comes from a run of its own, on 2026-12-03, at a load of 1.7 to 5.6. The
results below all use 16 workers.

| bench | workers | 1 thread | 2 | 4 | 8 | 16 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| small miss | 16 | 6.692 µs | 5.414 µs | 8.762 µs | 17.85 µs | 38.07 µs |
| small miss | 2 | 5.855 µs | 5.052 µs | 7.736 µs | 16.14 µs | 32.94 µs |
| small mixed | 16 | 696.9 ns | 838.8 ns | 1.862 µs | 4.397 µs | 9.648 µs |
| small mixed | 2 | 753.3 ns | 976.5 ns | 2.033 µs | 4.961 µs | 10.67 µs |
| small evict | 16 | 6.412 µs | 5.382 µs | 8.276 µs | 16.5 µs | 35.95 µs |
| small evict | 2 | 6.75 µs | 5.586 µs | 7.843 µs | 14.85 µs | 32.34 µs |
| large miss | 16 | 6.632 µs | 5.712 µs | 8.561 µs | 16.84 µs | 35.95 µs |
| large miss | 2 | 6.806 µs | 5.84 µs | 7.5 µs | 14.42 µs | 29.88 µs |
| large mixed | 16 | 767.6 ns | 945.1 ns | 1.962 µs | 4.563 µs | 10.07 µs |
| large mixed | 2 | 959.7 ns | 1.023 µs | 2.236 µs | 5.156 µs | 11.02 µs |
| large evict | 16 | 6.99 µs | 6.516 µs | 8.6 µs | 16.49 µs | 35.82 µs |
| large evict | 2 | 6.762 µs | 5.911 µs | 7.506 µs | 16.06 µs | 32.08 µs |

## Results

### Hit

Small keys and values:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 122.4 ns | 145.3 ns | 203 ns | 14.02 ns | 233.9 ns |
| 2 | 514.5 ns | 197.1 ns | 419.4 ns | 19.94 ns | 511 ns |
| 4 | 1.538 µs | 557.2 ns | 566.4 ns | 32.18 ns | 709.1 ns |
| 8 | 3.814 µs | 1.203 µs | 1.137 µs | 49.73 ns | 1.382 µs |
| 16 | 8.291 µs | 2.296 µs | 2.264 µs | 50.38 ns | 2.54 µs |

Large keys and values:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 158.4 ns | 176.5 ns | 255.8 ns | 27.42 ns | 274 ns |
| 2 | 567.3 ns | 370.2 ns | 474.8 ns | 48.65 ns | 555.1 ns |
| 4 | 1.694 µs | 546.2 ns | 653 ns | 73.6 ns | 751.3 ns |
| 8 | 3.868 µs | 1.243 µs | 1.215 µs | 100.9 ns | 1.372 µs |
| 16 | 8.436 µs | 2.36 µs | 2.243 µs | 114 ns | 2.417 µs |

### Miss

Small:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 6.292 µs | 928.6 ns | 1.32 µs | 110.1 ns | 483.4 ns |
| 2 | 6.089 µs | 1.958 µs | 2.509 µs | 147.7 ns | 867.5 ns |
| 4 | 8.554 µs | 2.767 µs | 3.263 µs | 224.7 ns | 915.1 ns |
| 8 | 17.79 µs | 3.65 µs | 4.194 µs | 301.6 ns | 1.462 µs |
| 16 | 37.89 µs | 6.209 µs | 6.781 µs | 429.7 ns | 2.707 µs |

Large:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 6.85 µs | 1.183 µs | 1.559 µs | 217.5 ns | 616.6 ns |
| 2 | 6.783 µs | 2.41 µs | 2.956 µs | 298.5 ns | 1.031 µs |
| 4 | 8.532 µs | 3.06 µs | 3.692 µs | 390.6 ns | 1.164 µs |
| 8 | 16.78 µs | 4.045 µs | 4.773 µs | 530.8 ns | 1.531 µs |
| 16 | 35.64 µs | 7.24 µs | 7.761 µs | 752.9 ns | 2.961 µs |

### Mixed reads and invalidations

Small:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 733.7 ns | 264.3 ns | 365.9 ns | 26.59 ns | 252.2 ns |
| 2 | 1.005 µs | 558.9 ns | 705.9 ns | 54.42 ns | 518.8 ns |
| 4 | 2.215 µs | 782.1 ns | 929.4 ns | 88.56 ns | 676.3 ns |
| 8 | 5.297 µs | 1 µs | 1.219 µs | 124.6 ns | 1.194 µs |
| 16 | 11.31 µs | 1.716 µs | 1.833 µs | 162.1 ns | 2.233 µs |

Large:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 954.3 ns | 330.9 ns | 440 ns | 54.6 ns | 316.5 ns |
| 2 | 1.065 µs | 684.5 ns | 802.9 ns | 114.8 ns | 636.6 ns |
| 4 | 2.371 µs | 928.1 ns | 1.033 µs | 147.2 ns | 814.4 ns |
| 8 | 5.371 µs | 1.086 µs | 1.313 µs | 218.6 ns | 993.8 ns |
| 16 | 11.66 µs | 1.917 µs | 2.316 µs | 271.2 ns | 1.625 µs |

### Eviction in a full cache

Small:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 6.914 µs | 1.228 µs | 1.627 µs | 122.7 ns | 509.5 ns |
| 2 | 6.237 µs | 2.468 µs | 3.039 µs | 191.4 ns | 877 ns |
| 4 | 9.153 µs | 3.392 µs | 4.12 µs | 268.6 ns | 1.193 µs |
| 8 | 18.35 µs | 4.959 µs | 5.405 µs | 423.5 ns | 2.457 µs |
| 16 | 39.34 µs | 11.47 µs | 12.3 µs | 771.2 ns | 4.971 µs |

Large:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 7.56 µs | 1.68 µs | 2.06 µs | 285.3 ns | 863.5 ns |
| 2 | 6.887 µs | 3.105 µs | 3.668 µs | 380.3 ns | 1.29 µs |
| 4 | 9.3 µs | 4.167 µs | 4.845 µs | 538.3 ns | 1.82 µs |
| 8 | 18.62 µs | 5.952 µs | 6.552 µs | 733.6 ns | 3.298 µs |
| 16 | 39.36 µs | 13.25 µs | 14.24 µs | 1.035 µs | 6.639 µs |

### A miss read from tokio tasks

The total reads per second of every task. Each read is an invalidation, then a read that loads.

Small:

| tasks | quoll-cache | moka future |
| ---: | ---: | ---: |
| 1 | 564 k/s | 435 k/s |
| 2 | 710 k/s | 449 k/s |
| 4 | 479 k/s | 636 k/s |
| 8 | 415 k/s | 849 k/s |
| 16 | 385 k/s | 867 k/s |

Large:

| tasks | quoll-cache | moka future |
| ---: | ---: | ---: |
| 1 | 533 k/s | 403 k/s |
| 2 | 664 k/s | 362 k/s |
| 4 | 452 k/s | 512 k/s |
| 8 | 402 k/s | 589 k/s |
| 16 | 384 k/s | 726 k/s |

### Hit ratio

`hit_ratio` reads 100 000 keys drawn from a Zipf distribution of exponent 0.99, on one thread. The first 100 000
reads warm the cache and are not counted, then 1 000 000 reads are counted. A cache holds 1 % or 10 % of the keys.

- **zipf**: the reads alone.
- **scan**: the same reads in rounds of 20 000. After each round comes a scan: as many new keys as the cache holds,
  each read once and never again. Only the Zipf reads are counted, so the ratio shows how much of the hot set the
  scans pushed out.

A read is a hit when the cache's load did not run for it. Beside each ratio are the keys the cache holds after the
trace, once moka and mini-moka ran the eviction they put off. moka, quick_cache and mini-moka say it through their
`contains_key`, and their `entry_count` or `len` gives the same count. `quoll-cache` has no such method: its keys
are those whose value is still alive, as the value of the trace counts its copies, and `quoll-cache` drops the
value of a key it evicts. The copies alive would not do for moka: its map drops an evicted value later, through
crossbeam-epoch, and up to 5.6 % more values were still alive.

| trace | capacity | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ----- | -------- | ----------- | --------- | ----------- | ----------- | --------- |
| zipf | 1000 | 48.9 % (1000 keys) | 57.2 % (1000 keys) | 57.3 % (1000 keys) | 59.3 % (1024 keys) | 57.2 % (1000 keys) |
| zipf | 10000 | 72.4 % (10000 keys) | 77.9 % (10000 keys) | 77.9 % (10000 keys) | 78.1 % (10048 keys) | 77.9 % (10000 keys) |
| scan | 1000 | 48.2 % (1000 keys) | 56.8 % (1000 keys) | 56.9 % (1000 keys) | 59.3 % (1024 keys) | 57.0 % (1000 keys) |
| scan | 10000 | 61.2 % (10000 keys) | 76.3 % (10000 keys) | 76.3 % (10000 keys) | 77.4 % (10048 keys) | 76.3 % (10000 keys) |

`quoll-cache`, moka and mini-moka hold their capacity exactly. quick_cache holds 2.4 % more at 1 000 and 0.5 % more
at 10 000, as it rounds the room of each of its shards up: its ratios are those of a cache that much larger.

`quoll-cache` evicts the key least recently read (LRU). moka and mini-moka use TinyLFU, and quick_cache uses
S3-FIFO. The traces are the same at each run. Between two runs, the ratios of the other caches moved by up to 0.2
point, as their hashers are seeded at random. Those of `quoll-cache` did not move.

### What `evict` keeps

TinyLFU may refuse a new key whose reads are fewer than those of the key it would evict. Then a read of `evict` would
load without storing. To check it, `hit_ratio` runs the reads of `evict` on one thread: 100 000 reads fill the cache,
then 100 000 more are counted. The table gives their loads, the keys held after them, and how many of the keys held
before them are still held.

| `evict`, 100 000 reads | loads | keys held after | of the keys held before, still held |
| ---------------------- | ----- | --------------- | ----------------------------------- |
| quoll-cache | 98518 | 1000 | 17 |
| moka sync | 98364 | 1000 | 24 |
| moka future | 98444 | 1000 | 19 |
| quick_cache | 98409 | 1024 | 503 |
| mini-moka | 98492 | 1000 | 18 |

Every cache loads on 98.4 to 98.5 % of the reads. `quoll-cache`, moka and mini-moka keep 17 to 24 keys of their 1 000:
they store each new key and evict an old one. So moka and mini-moka do not refuse the keys of this trace, where
every key is read as often as the others. quick_cache keeps 503 keys of its 1 024. S3-FIFO stores a new key in a
small queue first, so the new keys mostly evict each other there, and about half of the cache stays. In each column of
`evict`, a read is then a load, a store and an eviction.

## What the numbers show

- **A hit on one thread** costs `quoll-cache` 120 to 160 ns. That is as much as moka sync, less than moka future and
  mini-moka, and 6 to 9 times quick_cache's.
- **A hit under contention** grows with the threads, as every read of `quoll-cache` takes its one lock. At 16 threads
  a read takes 8.3 µs, against 2.3 µs for moka and 50 to 115 ns for quick_cache. In total that is about 1.9 million
  hits per second for `quoll-cache`, 7 million for moka and 140 to 320 million for quick_cache. With 1 thread,
  `quoll-cache` gives 8 million.
- **A miss read from a thread** costs `quoll-cache` 6.1 to 6.9 µs at 1 and 2 threads. About 4.5 µs of that is the
  park and the wake of `driver::spawn`. The miss also grows with the threads: 36 to 38 µs at 16.
- **A miss read from tasks** gives `quoll-cache` 530 to 710 thousand reads per second at 1 and 2 tasks, more than
  moka future. Past 2 tasks, its total goes down, to about 385 thousand at 16, while moka future's goes up to 730 to
  870 thousand.
- **The hit ratio** of the LRU is 8.3 to 10.4 points below the others on the Zipf trace with a cache of 1 000, and
  5.5 to 5.7 points below with 10 000. On the scan trace, it is 8.6 to 11.1 points below with 1 000, and 15.1 to
  16.2 points below with 10 000, as each scan pushes the hot keys out.

Step 2 of #165, the study of a faster table, starts from these numbers.
