//! The time of a request that reads the cache, on 1 to 16 threads: some work of its own, then a hit.
//!
//! Each operation runs `work` units of arithmetic, a request's own cost, then reads one of 1 000 keys at random, in a
//! cache of 10 000 with large keys and values. `none` is the work alone, which gives the time of a unit on the host:
//! about 0.5 µs on the machine of `docs/cache-benchmarks.md`.

use divan::Bencher;
use quoll_cache_benches::{Bench, Large, MokaSync, QuickCache, Quoll, keys, loaded, pick};

/// The keys read.
const HOT: u64 = 1_000;
/// The capacity of the caches, which never fill.
const ROOMY: u64 = 10_000;
/// The rounds of arithmetic in a unit of work.
const ROUNDS: u64 = 330;

const THREADS: &[usize] = &[1, 2, 4, 8, 16];
const UNITS: &[u64] = &[0, 1, 5, 20];

fn main() {
    divan::main();
}

/// `units` of xorshift rounds, which the compiler cannot fold away.
#[inline(never)]
fn work(units: u64) -> u64 {
    let mut x = 0x9E37_79B9_7F4A_7C15_u64;

    for _ in 0..units * ROUNDS {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x = divan::black_box(x);
    }

    x
}

fn request<C: Bench<S = Large>>(bencher: Bencher, units: u64) {
    let keys = keys::<Large>(HOT);
    let cache = loaded::<C>(ROOMY, &keys);

    bencher.bench(|| {
        divan::black_box(work(units));
        cache.get(&keys[pick(HOT) as usize])
    });
}

#[divan::bench(threads = THREADS, args = UNITS, sample_size = 200)]
fn none(bencher: Bencher, units: u64) {
    bencher.bench(|| divan::black_box(work(units)));
}

#[divan::bench(threads = THREADS, args = UNITS, sample_size = 200)]
fn quoll(bencher: Bencher, units: u64) {
    request::<Quoll<Large>>(bencher, units);
}

#[divan::bench(threads = THREADS, args = UNITS, sample_size = 200)]
fn moka_sync(bencher: Bencher, units: u64) {
    request::<MokaSync<Large>>(bencher, units);
}

#[divan::bench(threads = THREADS, args = UNITS, sample_size = 200)]
fn quick_cache(bencher: Bencher, units: u64) {
    request::<QuickCache<Large>>(bencher, units);
}
