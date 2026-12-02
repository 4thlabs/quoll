//! The time of a read, on 1 to 16 threads, for each cache and each size of key and value.
//!
//! - `hit`: a read of a value the cache holds, one of 1 000 keys at random, in a cache of 10 000.
//! - `miss`: a read of a key that no thread read before, so it loads. divan makes the keys of a sample before its
//!   time starts, and drops them after it ends: the drop invalidates them, so that the cache never fills while each
//!   thread's sample holds fewer than 131 072 / threads keys. Any sample size and any count of threads keep every
//!   read a miss.
//! - `mixed`: one of 1 000 keys at random, read 9 times in 10 and invalidated once, so that some reads load. Its time
//!   is that of an operation, a read or an invalidation.
//! - `evict`: a read of one of 65 536 keys at random, in a full cache of 1 000: nearly every read loads, and evicts.
//! - `driver::ready`: the cost of [`block_on`] alone, which every read of quoll-cache and of moka's `future` pays.
//! - `driver::spawn`: a task spawned on the runtime and awaited through [`block_on`]. A load of quoll-cache runs in a
//!   task of its own, so this is the least a read that loads costs it here: the reading thread parks, and the task
//!   wakes it from a worker of the runtime.
//! - `tasks`: the miss of quoll-cache and of moka's `future`, read from 1 to 16 tasks of the runtime, as a server's
//!   handlers read it. Each read is an invalidation then a read of a key of the task's own. Their time is the whole
//!   run's, given as reads per second.
//!
//! Each sample runs 1 000 reads on each thread, and each sample of `tasks` one run of its tasks. `--sample-size` sets
//! another size for every bench.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use divan::Bencher;
use quoll_cache_benches::{
    Bench, Large, Loads, MiniMoka, MokaFuture, MokaSync, QuickCache, Quoll, Rng, Size, Small,
    block_on, runtime,
};

/// The keys read by `hit` and `mixed`.
const HOT: u64 = 1_000;
/// The capacity of the caches of `hit` and `mixed`, which never fill.
const ROOMY: u64 = 10_000;
/// The keys of `miss` and `evict`.
const POOL: u64 = 1 << 16;
/// The capacity of the cache of `evict`.
const FULL: u64 = 1_000;

/// The reads of a sample on each thread, so that a slow read is not timed alone.
const SAMPLE: u32 = 1_000;

fn main() {
    divan::main();
}

thread_local! {
    /// The generator of each thread, from a seed of its own.
    static RNG: Cell<Option<Rng>> = const { Cell::new(None) };
    /// The slot of each thread, which makes its keys of `miss` its own.
    static SLOT: u64 = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    /// The keys of `miss` this thread made.
    static MADE: Cell<u64> = const { Cell::new(0) };
}

/// The slot of the next thread.
static NEXT_SLOT: AtomicU64 = AtomicU64::new(0);

/// The keys of `miss` that its caches hold at most: each thread holds those of one sample.
const UNFILLED: u64 = 2 * POOL;

/// A key of `miss` that no thread read before: the thread's slot, then its count. Its decimal form stays under 16
/// digits, so a large key is still 56 bytes.
fn fresh() -> u64 {
    let made = MADE.with(|made| {
        let count = made.get();

        made.set(count + 1);
        count
    });

    SLOT.with(|slot| (slot << 32) | made)
}

/// The input of a read of `miss`: a fresh key, invalidated when divan drops it, once its sample is timed.
struct Fresh<'c, C: Bench> {
    cache: &'c C,
    key: <C::S as Size>::Key,
}

impl<C: Bench> Drop for Fresh<'_, C> {
    fn drop(&mut self) {
        self.cache.invalidate(&self.key);
    }
}

/// The seed of the next thread's generator.
static SEED: AtomicU64 = AtomicU64::new(1);

/// A number in `0..n`, from this thread's generator.
fn pick(n: u64) -> u64 {
    RNG.with(|cell| {
        let mut rng = cell
            .take()
            .unwrap_or_else(|| Rng::new(SEED.fetch_add(0x9E37_79B9, Ordering::Relaxed)));
        let picked = rng.below(n);

        cell.set(Some(rng));
        picked
    })
}

/// The keys `0..n`, made before the time starts.
fn keys<S: Size>(n: u64) -> Vec<S::Key> {
    (0..n).map(S::key).collect()
}

/// A cache of `capacity` that holds `keys`.
fn loaded<C: Bench>(capacity: u64, keys: &[<C::S as Size>::Key]) -> C {
    let cache = C::new(capacity, Loads::default());

    for key in keys {
        cache.get(key);
    }

    cache
}

fn hit<C: Bench>(bencher: Bencher) {
    let keys = keys::<C::S>(HOT);
    let cache = loaded::<C>(ROOMY, &keys);

    bencher.bench(|| cache.get(&keys[pick(HOT) as usize]));
}

fn miss<C: Bench>(bencher: Bencher) {
    let cache = C::new(UNFILLED, Loads::default());

    bencher
        .with_inputs(|| Fresh {
            cache: &cache,
            key: C::S::key(fresh()),
        })
        .bench_refs(|fresh| cache.get(&fresh.key));
}

fn mixed<C: Bench>(bencher: Bencher) {
    let keys = keys::<C::S>(HOT);
    let cache = loaded::<C>(ROOMY, &keys);

    bencher.bench(|| {
        let picked = pick(10 * HOT);
        let key = &keys[(picked % HOT) as usize];

        if picked < HOT {
            cache.invalidate(key);
        } else {
            divan::black_box(cache.get(key));
        }
    });
}

fn evict<C: Bench>(bencher: Bencher) {
    let keys = keys::<C::S>(POOL);
    let cache = loaded::<C>(FULL, &keys[..FULL as usize]);

    bencher.bench(|| cache.get(&keys[pick(POOL) as usize]));
}

/// The cost of the driver of the async caches alone.
mod driver {
    use super::*;

    #[divan::bench(threads = [1, 2, 4, 8, 16], sample_size = SAMPLE)]
    fn ready(bencher: Bencher) {
        bencher.bench(|| block_on(async { divan::black_box(1_u64) }));
    }

    #[divan::bench(threads = [1, 2, 4, 8, 16], sample_size = SAMPLE)]
    fn spawn(bencher: Bencher) {
        bencher.bench(|| block_on(async { tokio::spawn(async { divan::black_box(1_u64) }).await }));
    }
}

/// The miss of the two async caches, read from tasks of the runtime.
mod tasks {
    use std::sync::Arc;

    use divan::counter::ItemsCount;

    use super::*;

    /// The reads of each task.
    const READS: usize = 1_000;

    /// Spawns `tasks` tasks, each running `read` on keys of its own, and waits for them.
    fn run<S: Size, F, Fut>(bencher: Bencher, tasks: usize, read: F)
    where
        F: Fn(S::Key) -> Fut + Clone + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send,
    {
        let keys: Arc<Vec<S::Key>> = Arc::new(keys::<S>((tasks * READS) as u64));

        bencher.counter(ItemsCount::new(tasks * READS)).bench(|| {
            runtime().block_on(async {
                let spawned: Vec<_> = (0..tasks)
                    .map(|task| {
                        let keys = Arc::clone(&keys);
                        let read = read.clone();

                        tokio::spawn(async move {
                            for key in &keys[task * READS..(task + 1) * READS] {
                                read(key.clone()).await;
                            }
                        })
                    })
                    .collect();

                for task in spawned {
                    task.await.expect("a task that never panics");
                }
            });
        });
    }

    #[divan::bench(types = [Small, Large], args = [1, 2, 4, 8, 16], sample_size = 1, sample_count = 50)]
    fn quoll<S: Size>(bencher: Bencher, tasks: usize) {
        let cache: quoll_cache::Cache<S::Value, S::Key> = quoll_cache::Cache::builder()
            .max_capacity(2 * tasks * READS)
            .build(|(), key: S::Key| {
                let value = S::value(&key);

                async move { Ok::<_, std::convert::Infallible>(value) }
            });

        run::<S, _, _>(bencher, tasks, move |key| {
            let cache = cache.clone();

            async move {
                cache.invalidate(&key);
                divan::black_box(cache.get(key).await.expect("a load that never fails"));
            }
        });
    }

    #[divan::bench(types = [Small, Large], args = [1, 2, 4, 8, 16], sample_size = 1, sample_count = 50)]
    fn moka_future<S: Size>(bencher: Bencher, tasks: usize) {
        let cache: moka::future::Cache<S::Key, S::Value> =
            moka::future::Cache::new(2 * (tasks * READS) as u64);

        run::<S, _, _>(bencher, tasks, move |key| {
            let cache = cache.clone();

            async move {
                cache.invalidate(&key).await;
                divan::black_box(cache.get_with(key.clone(), async { S::value(&key) }).await);
            }
        });
    }
}

/// The four benches of one size, for each cache.
macro_rules! benches {
    ($module:ident, $size:ident) => {
        #[doc = concat!("The benches of ", stringify!($module), " keys and values.")]
        mod $module {
            use super::*;

            #[divan::bench(
                types = [Quoll<$size>, MokaSync<$size>, MokaFuture<$size>, QuickCache<$size>, MiniMoka<$size>],
                threads = [1, 2, 4, 8, 16],
                sample_size = SAMPLE,
            )]
            fn hit<C: Bench>(bencher: Bencher) {
                super::hit::<C>(bencher);
            }

            #[divan::bench(
                types = [Quoll<$size>, MokaSync<$size>, MokaFuture<$size>, QuickCache<$size>, MiniMoka<$size>],
                threads = [1, 2, 4, 8, 16],
                sample_size = SAMPLE,
            )]
            fn miss<C: Bench>(bencher: Bencher) {
                super::miss::<C>(bencher);
            }

            #[divan::bench(
                types = [Quoll<$size>, MokaSync<$size>, MokaFuture<$size>, QuickCache<$size>, MiniMoka<$size>],
                threads = [1, 2, 4, 8, 16],
                sample_size = SAMPLE,
            )]
            fn mixed<C: Bench>(bencher: Bencher) {
                super::mixed::<C>(bencher);
            }

            #[divan::bench(
                types = [Quoll<$size>, MokaSync<$size>, MokaFuture<$size>, QuickCache<$size>, MiniMoka<$size>],
                threads = [1, 2, 4, 8, 16],
                sample_size = SAMPLE,
            )]
            fn evict<C: Bench>(bencher: Bencher) {
                super::evict::<C>(bencher);
            }
        }
    };
}

benches!(small, Small);
benches!(large, Large);
