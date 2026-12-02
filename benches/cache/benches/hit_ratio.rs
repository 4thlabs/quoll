//! The hit ratio of each cache's eviction, on the same traces, read on one thread.
//!
//! The keys are 100 000 ranks of a Zipf distribution of exponent 0.99, rank 0 the hottest. A cache holds 1 % or 10 % of
//! them.
//!
//! - `zipf`: 1 100 000 reads of the distribution. The first 100 000 warm the cache, and are not counted.
//! - `scan`: the same reads in rounds of 20 000, each followed by a scan of as many keys as the cache holds, keys read
//!   once and never again. Only the Zipf reads after the warm-up are counted: the ratio says how much of the hot set
//!   each scan pushed out.
//!
//! A read is a hit when the cache's load did not run for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use quoll_cache_benches::{
    Bench, Loads, MiniMoka, MokaFuture, MokaSync, QuickCache, Quoll, Rng, Small, Zipf,
};

/// The keys of the distribution.
const KEYS: usize = 100_000;
/// Its exponent.
const EXPONENT: f64 = 0.99;
/// The reads that warm a cache, not counted.
const WARM_UP: usize = 100_000;
/// The reads counted.
const COUNTED: usize = 1_000_000;
/// The Zipf reads of a round of `scan`, before its scan.
const ROUND: usize = 20_000;

/// One read of a trace: its key, and whether it counts.
#[derive(Debug, Clone, Copy)]
struct Read {
    key: u64,
    counted: bool,
}

fn main() {
    let zipf = Zipf::new(KEYS, EXPONENT);

    println!(
        "| trace | capacity | quoll-cache | moka sync | moka future | quick_cache | mini-moka |"
    );
    println!(
        "| ----- | -------- | ----------- | --------- | ----------- | ----------- | --------- |"
    );

    for (name, scans) in [("zipf", false), ("scan", true)] {
        for capacity in [1_000, 10_000] {
            let trace = trace(&zipf, scans.then_some(capacity));
            let ratios = [
                ratio::<Quoll<Small>>(&trace, capacity),
                ratio::<MokaSync<Small>>(&trace, capacity),
                ratio::<MokaFuture<Small>>(&trace, capacity),
                ratio::<QuickCache<Small>>(&trace, capacity),
                ratio::<MiniMoka<Small>>(&trace, capacity),
            ];
            let cells: Vec<String> = ratios
                .iter()
                .map(|ratio| format!("{:.1} %", 100.0 * ratio))
                .collect();

            println!("| {name} | {capacity} | {} |", cells.join(" | "));
        }
    }
}

/// The reads of the distribution, with a scan of `scan` keys after each round when it is given.
fn trace(zipf: &Zipf, scan: Option<u64>) -> Vec<Read> {
    let mut rng = Rng::new(0x5EED);
    // The keys of the scans come after the distribution's, each read once.
    let mut once = KEYS as u64;
    let mut reads = Vec::new();

    for i in 0..WARM_UP + COUNTED {
        reads.push(Read {
            key: zipf.sample(&mut rng),
            counted: i >= WARM_UP,
        });

        let Some(scan) = scan else {
            continue;
        };

        if (i + 1) % ROUND == 0 {
            reads.extend((once..once + scan).map(|key| Read {
                key,
                counted: false,
            }));
            once += scan;
        }
    }

    reads
}

/// The share of the counted reads of `trace` that a cache of `capacity` answered without a load.
fn ratio<C: Bench<S = Small>>(trace: &[Read], capacity: u64) -> f64 {
    let loads = Arc::new(AtomicU64::new(0));
    let cache = C::new(capacity, Loads::counted(&loads));
    let mut hits = 0_u64;
    let mut counted = 0_u64;

    for read in trace {
        let before = loads.load(Ordering::Relaxed);

        cache.get(&read.key);

        if read.counted {
            counted += 1;

            if loads.load(Ordering::Relaxed) == before {
                hits += 1;
            }
        }
    }

    hits as f64 / counted as f64
}
