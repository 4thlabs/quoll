# The benchmarks of quoll-cache

These benchmarks compare `quoll-cache` with [moka](https://crates.io/crates/moka) (its `sync` and its `future`
cache), [quick_cache](https://crates.io/crates/quick_cache) and [mini-moka](https://crates.io/crates/mini-moka). They
time a read, on 1 to 16 threads, and a request that reads the cache, and count the hit ratio of each cache's eviction.
They come from [#165](https://github.com/4thlabs/quoll/issues/165), whose numbers led to the sharded table of
`quoll-cache`.

The numbers below were measured on 2026-12-03, on the sharded table at `2f8500c`. Each time is the median of 3 runs.
Most of them are within 10 % of each other across the runs. The `miss` and `evict` of `quoll-cache` at 8 and 16
threads, and the 16 threads of every cache in a few benches, differ by up to 30 %.

## Running them

The benchmarks are the crate in `benches/cache/`. It is a workspace of its own, out of the root's, so CI never builds
it. It uses each cache through its public API alone, so it still builds when the table of `quoll-cache` changes. In
its directory:

```bash
cd benches/cache
cargo bench --bench throughput                  # every timed bench, about a minute
cargo bench --bench throughput -- small::hit    # the benches whose name holds `small::hit`
cargo bench --bench hit_ratio                   # the hit ratios and what `evict` keeps, under a minute
cargo bench --bench route                       # a request's own work, then a hit, under a minute
```

`QUOLL_BENCH_WORKERS=2 cargo bench` runs the loads of `quoll-cache` on a runtime of 2 workers, rather than one per
hardware thread.

## The machine

- An Intel Core i5-14400: 6 performance cores and 4 efficient ones, 16 threads, 20 MiB of L3 cache, up to 4.7 GHz.
- 31 GB of memory, Linux 6.18 (Unraid), in a Docker container of the `rust:1` image.
- Rust 1.100.0, `bench` profile. moka 0.12.16, quick_cache 0.7.0, mini-moka 0.10.3, tokio 1.54.1, divan 0.1.21.

The noise to keep in mind:

- The host is shared with other containers. Its load average was 7 to 10 during the runs of `throughput` and
  `route`, and 7 to 18 during those of `hit_ratio`, the bench's own threads included. An earlier run under a load of
  12 to 18 gave times that differed from these by up to 2 times, either way. The numbers of 0.12.0, before the
  sharded table, were measured at a load of 2 to 8.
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
- `driver::spawn`, a task spawned and awaited: 4.2 to 5.5 µs from 1 to 8 threads, 10 µs at 16. The reader parks, and
  a worker of the runtime wakes it.

A miss of `quoll-cache` in `miss`, `mixed` and `evict` pays the second cost, because its load runs in a task. A tokio
task that reads in a server does not park a thread, so `tasks` times the miss there.

### The workers of the runtime

The runtime has one worker per hardware thread, 16 here, beside divan's own threads, on 10 cores. Only the loads of
`quoll-cache` run on it, so at 8 and 16 threads its times of `miss`, `mixed` and `evict` include that
oversubscription. `QUOLL_BENCH_WORKERS=2` caps the runtime at 2 workers. Three runs of each, for `quoll-cache`, show
that the cap changes little up to 4 threads. At 8 and 16 threads it makes `miss` and `evict` up to 53 % slower, as
2 workers run the loads of 16 readers. It makes the small `mixed` about 10 % faster, and leaves the large one within
6 %. The runs with 2 workers were made at a load of 8 to 11. The results below all use 16 workers.

| bench | workers | 1 thread | 2 | 4 | 8 | 16 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| small miss | 16 | 8.78 µs | 6.881 µs | 6.173 µs | 9.681 µs | 15.09 µs |
| small miss | 2 | 8.593 µs | 7.064 µs | 6.146 µs | 10.56 µs | 21.93 µs |
| small mixed | 16 | 1.003 µs | 1.021 µs | 1.103 µs | 1.473 µs | 2.512 µs |
| small mixed | 2 | 911.9 ns | 907.6 ns | 1.004 µs | 1.322 µs | 2.282 µs |
| small evict | 16 | 8.559 µs | 7.266 µs | 5.957 µs | 8.403 µs | 14.28 µs |
| small evict | 2 | 8.961 µs | 7.019 µs | 6.212 µs | 10.13 µs | 21.83 µs |
| large miss | 16 | 8.863 µs | 7.636 µs | 6.561 µs | 10.18 µs | 15.34 µs |
| large miss | 2 | 9.245 µs | 7.61 µs | 6.676 µs | 11.68 µs | 23.2 µs |
| large mixed | 16 | 1.002 µs | 1.078 µs | 1.127 µs | 1.342 µs | 2.573 µs |
| large mixed | 2 | 1.061 µs | 1.127 µs | 1.155 µs | 1.322 µs | 2.512 µs |
| large evict | 16 | 9.909 µs | 7.476 µs | 7.613 µs | 12.78 µs | 17.15 µs |
| large evict | 2 | 9.363 µs | 8.413 µs | 7.181 µs | 11.66 µs | 24.4 µs |

## Results

### Hit

Small keys and values:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 158.2 ns | 144.8 ns | 201.2 ns | 14.33 ns | 231.8 ns |
| 2 | 243.2 ns | 312.6 ns | 417.2 ns | 23.69 ns | 522.5 ns |
| 4 | 340.3 ns | 542.2 ns | 602.6 ns | 39.57 ns | 744.8 ns |
| 8 | 497 ns | 1.179 µs | 1.247 µs | 52.15 ns | 1.414 µs |
| 16 | 872.5 ns | 2.143 µs | 1.981 µs | 51.6 ns | 2.149 µs |

Large keys and values:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 159.2 ns | 211.3 ns | 250.8 ns | 28.62 ns | 282.1 ns |
| 2 | 291.4 ns | 389.8 ns | 457 ns | 57.54 ns | 557.5 ns |
| 4 | 426.2 ns | 546.9 ns | 649.9 ns | 80.35 ns | 759.4 ns |
| 8 | 566.8 ns | 1.204 µs | 1.27 µs | 98.49 ns | 1.359 µs |
| 16 | 896.3 ns | 2.15 µs | 2.278 µs | 108.7 ns | 2.362 µs |

### Miss

Small:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 8.78 µs | 966.7 ns | 1.346 µs | 110.6 ns | 516 ns |
| 2 | 6.881 µs | 2.022 µs | 2.55 µs | 156 ns | 969.7 ns |
| 4 | 6.173 µs | 2.832 µs | 3.378 µs | 261.6 ns | 1.035 µs |
| 8 | 9.681 µs | 3.81 µs | 4.422 µs | 334.1 ns | 1.715 µs |
| 16 | 15.09 µs | 6.963 µs | 7.259 µs | 520 ns | 2.654 µs |

Large:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 8.863 µs | 1.194 µs | 1.572 µs | 224.5 ns | 765.8 ns |
| 2 | 7.636 µs | 2.533 µs | 3.079 µs | 294.4 ns | 1.15 µs |
| 4 | 6.561 µs | 3.564 µs | 3.857 µs | 458.5 ns | 1.427 µs |
| 8 | 10.18 µs | 4.244 µs | 5 µs | 582.5 ns | 1.808 µs |
| 16 | 15.34 µs | 7.796 µs | 8.399 µs | 874.5 ns | 3.076 µs |

### Mixed reads and invalidations

Small:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.003 µs | 272.7 ns | 368.8 ns | 33.5 ns | 253.4 ns |
| 2 | 1.021 µs | 598 ns | 702.9 ns | 68.76 ns | 535.2 ns |
| 4 | 1.103 µs | 856.5 ns | 953 ns | 90.93 ns | 707.5 ns |
| 8 | 1.473 µs | 1.098 µs | 1.25 µs | 118.6 ns | 1.059 µs |
| 16 | 2.512 µs | 1.774 µs | 2.055 µs | 155.8 ns | 1.878 µs |

Large:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.002 µs | 329.2 ns | 434.5 ns | 63.63 ns | 317.9 ns |
| 2 | 1.078 µs | 686.4 ns | 791.7 ns | 121.7 ns | 646.1 ns |
| 4 | 1.127 µs | 933.7 ns | 1.027 µs | 161.5 ns | 807.4 ns |
| 8 | 1.342 µs | 1.099 µs | 1.274 µs | 215.7 ns | 942.1 ns |
| 16 | 2.573 µs | 2.02 µs | 2.133 µs | 344.8 ns | 1.61 µs |

### Eviction in a full cache

Small:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 8.559 µs | 1.244 µs | 1.654 µs | 120.4 ns | 517.2 ns |
| 2 | 7.266 µs | 2.662 µs | 3.182 µs | 191.6 ns | 893.6 ns |
| 4 | 5.957 µs | 3.488 µs | 4.334 µs | 281.1 ns | 1.233 µs |
| 8 | 8.403 µs | 5.16 µs | 5.694 µs | 459.4 ns | 2.514 µs |
| 16 | 14.28 µs | 11.48 µs | 12.89 µs | 749.7 ns | 5.122 µs |

Large:

| threads | quoll-cache | moka sync | moka future | quick_cache | mini-moka |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 9.909 µs | 1.746 µs | 2.101 µs | 333.1 ns | 850.3 ns |
| 2 | 7.476 µs | 3.366 µs | 3.775 µs | 401.4 ns | 1.434 µs |
| 4 | 7.613 µs | 4.212 µs | 5.032 µs | 631 ns | 1.891 µs |
| 8 | 12.78 µs | 5.97 µs | 6.769 µs | 713.8 ns | 3.547 µs |
| 16 | 17.15 µs | 13.44 µs | 14.96 µs | 1.159 µs | 7.279 µs |

### A miss read from tokio tasks

The total reads per second of every task. Each read is an invalidation, then a read that loads.

Small:

| tasks | quoll-cache | moka future |
| ---: | ---: | ---: |
| 1 | 458 k/s | 426 k/s |
| 2 | 873 k/s | 427 k/s |
| 4 | 1.35 M/s | 548 k/s |
| 8 | 1.80 M/s | 837 k/s |
| 16 | 1.87 M/s | 880 k/s |

Large:

| tasks | quoll-cache | moka future |
| ---: | ---: | ---: |
| 1 | 406 k/s | 372 k/s |
| 2 | 735 k/s | 356 k/s |
| 4 | 1.22 M/s | 452 k/s |
| 8 | 1.68 M/s | 620 k/s |
| 16 | 1.72 M/s | 680 k/s |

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
| zipf | 1000 | 48.8 % (1000 keys) | 57.2 % (1000 keys) | 57.3 % (1000 keys) | 59.3 % (1024 keys) | 57.2 % (1000 keys) |
| zipf | 10000 | 72.4 % (10000 keys) | 77.9 % (10000 keys) | 77.9 % (10000 keys) | 78.0 % (10048 keys) | 77.9 % (10000 keys) |
| scan | 1000 | 48.1 % (1000 keys) | 56.9 % (1000 keys) | 56.8 % (1000 keys) | 59.3 % (1024 keys) | 57.0 % (1000 keys) |
| scan | 10000 | 61.3 % (10000 keys) | 76.3 % (10000 keys) | 76.4 % (10000 keys) | 77.4 % (10048 keys) | 76.3 % (10000 keys) |

moka and mini-moka hold their capacity exactly. quick_cache holds 2.4 % more at 1 000 and 0.5 % more at 10 000, as
it rounds the room of each of its shards up: its ratios are those of a cache that much larger. `quoll-cache` holds
its capacity after these traces, which read far more distinct keys than it holds, so that each of its shards is
full. It holds a few percent fewer keys than its bound after reads of as many distinct keys as the bound:
[Capacity](cache.md#capacity) gives the numbers.

`quoll-cache` evicts the key of a shard least recently read of that shard (LRU per shard). moka and mini-moka use
TinyLFU, and quick_cache uses S3-FIFO. The traces are the same at each run. The hashers of every cache are seeded at
random, so a key lands in another shard at each run, and the ratios may move between runs. In two runs, those of
the other caches moved by up to 0.6 point, and those of `quoll-cache` by less than 0.1. Its ratios are within 0.1
point of those of the single table of 0.12.0.

### What `evict` keeps

TinyLFU may refuse a new key whose reads are fewer than those of the key it would evict. Then a read of `evict` would
load without storing. To check it, `hit_ratio` runs the reads of `evict` on one thread: 100 000 reads fill the cache,
then 100 000 more are counted. The table gives their loads, the keys held after them, and how many of the keys held
before them are still held.

| `evict`, 100 000 reads | loads | keys held after | of the keys held before, still held |
| ---------------------- | ----- | --------------- | ----------------------------------- |
| quoll-cache | 98522 | 1000 | 16 |
| moka sync | 98435 | 1000 | 17 |
| moka future | 98329 | 1000 | 11 |
| quick_cache | 98424 | 1024 | 480 |
| mini-moka | 98471 | 1000 | 19 |

Every cache loads on 98.3 to 98.5 % of the reads. `quoll-cache`, moka and mini-moka keep 11 to 19 keys of their 1 000:
they store each new key and evict an old one. So moka and mini-moka do not refuse the keys of this trace, where
every key is read as often as the others. quick_cache keeps 480 keys of its 1 024. S3-FIFO stores a new key in a
small queue first, so the new keys mostly evict each other there, and about half of the cache stays. In each column of
`evict`, a read is then a load, a store and an eviction.

### A request: its own work, then a hit

`route` times a request that reads the cache. Each operation runs some work of its own, 0 to 20 units of
arithmetic, then reads one of 1 000 keys at random in a cache of 10 000, with large keys and values. A unit takes
about 0.5 µs here.
The column "work alone" is that work with no read: the time a cache adds is the difference.

| units | threads | work alone | quoll-cache | moka sync | quick_cache |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 1 | 0.885 ns | 148.8 ns | 179.5 ns | 29.27 ns |
| 0 | 2 | 0.665 ns | 365.9 ns | 410.1 ns | 47.38 ns |
| 0 | 4 | 1.563 ns | 410.4 ns | 513.9 ns | 84.05 ns |
| 0 | 8 | 1.253 ns | 572.7 ns | 998.1 ns | 106.7 ns |
| 0 | 16 | 1.343 ns | 725 ns | 1.781 µs | 113 ns |
| 1 | 1 | 478.5 ns | 616.5 ns | 687.6 ns | 512 ns |
| 1 | 2 | 485.3 ns | 754.5 ns | 874.2 ns | 574.7 ns |
| 1 | 4 | 486.6 ns | 921.1 ns | 1.019 µs | 609.9 ns |
| 1 | 8 | 500.9 ns | 948.9 ns | 1.188 µs | 623 ns |
| 1 | 16 | 502.1 ns | 1.072 µs | 1.815 µs | 633.6 ns |
| 5 | 1 | 2.427 µs | 2.643 µs | 2.658 µs | 2.463 µs |
| 5 | 2 | 2.435 µs | 2.729 µs | 2.826 µs | 2.563 µs |
| 5 | 4 | 2.443 µs | 2.75 µs | 2.964 µs | 2.664 µs |
| 5 | 8 | 2.553 µs | 2.942 µs | 3.093 µs | 2.696 µs |
| 5 | 16 | 2.473 µs | 2.906 µs | 3.105 µs | 2.626 µs |
| 20 | 1 | 9.702 µs | 9.907 µs | 9.923 µs | 9.76 µs |
| 20 | 2 | 9.806 µs | 10.1 µs | 10.23 µs | 9.942 µs |
| 20 | 4 | 9.862 µs | 10.15 µs | 10.27 µs | 10.02 µs |
| 20 | 8 | 10.28 µs | 10.59 µs | 10.8 µs | 10.27 µs |
| 20 | 16 | 10.02 µs | 10.68 µs | 10.67 µs | 10.05 µs |

## What the numbers show

- **A hit on one thread** costs `quoll-cache` about 160 ns. That is about as much as moka sync, less than moka
  future and mini-moka, and 5 to 11 times quick_cache's.
- **A hit under contention** grows less with the threads, as each shard has its own lock. At 8 threads a read takes
  500 to 570 ns, against 1.2 to 1.3 µs for moka and 50 to 100 ns for quick_cache. At 16 threads, that is about 18
  million hits per second for `quoll-cache`, 7.5 million for moka and 150 to 310 million for quick_cache. With 1
  thread, `quoll-cache` gives 6 million.
- **A miss read from a thread** costs `quoll-cache` 6.2 to 8.9 µs from 1 to 4 threads. About 5 µs of that is the park
  and the wake of `driver::spawn`. The miss still grows with the threads: 15 µs at 16.
- **A miss read from tasks** gives `quoll-cache` 410 to 460 thousand reads per second at 1 task, more than moka
  future. Its total goes up with the tasks, to 1.7 to 1.9 million at 16, 2 to 2.5 times moka future's.
- **A request** with 0.5 µs of its own work and a hit takes 950 ns at 8 threads, against 1.19 µs with moka and 620 ns
  with quick_cache. To 2.5 µs of work, from 1 to 16 threads, `quoll-cache` adds 0.2 to 0.4 µs, moka 0.2 to 0.6 µs and
  quick_cache 0.2 µs at most.
- **The hit ratio** of the LRU is 8.4 to 10.5 points below the others on the Zipf trace with a cache of 1 000, and
  5.5 to 5.6 points below with 10 000. On the scan trace, it is 8.7 to 11.2 points below with 1 000, and 15.0 to
  16.1 points below with 10 000, as each scan pushes the hot keys out.

On 0.12.0, before the sharded table, every read took the one lock of the table. At 16 threads a hit took 8.3 µs, and
a miss read from 16 tasks gave about 385 thousand reads per second. A frequency-aware eviction is
[#175](https://github.com/4thlabs/quoll/issues/175).
