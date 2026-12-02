//! The hit ratio of each cache's eviction, on the same traces, read on one thread, then what the eviction of the bench
//! `evict` keeps.
//!
//! The keys are 100 000 ranks of a Zipf distribution of exponent 0.99, rank 0 the hottest. A cache holds 1 % or 10 % of
//! them.
//!
//! - `zipf`: 1 100 000 reads of the distribution. The first 100 000 warm the cache, and are not counted.
//! - `scan`: the same reads in rounds of 20 000, each followed by a scan of as many keys as the cache holds, keys read
//!   once and never again. Only the Zipf reads after the warm-up are counted: the ratio says how much of the hot set
//!   each scan pushed out.
//!
//! A read is a hit when the cache's load did not run for it. Beside each ratio are the keys the cache holds after the
//! trace, once its eviction put off has run. A cache that has a `contains_key` says it. quoll-cache has none: its
//! keys are those whose value is still alive, counted by [`Live`], as it drops the value of a key it evicts.
//!
//! The second table runs the reads of `evict` on one thread: a key of 65 536 at random, in a full cache of 1 000. After
//! 100 000 reads that fill it, it counts the loads of 100 000 more, and how many of the keys held before them are held
//! after them. An eviction that takes each new key keeps almost none. One that refuses new keys keeps most.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use quoll_cache_benches::{
    Bench, Live, Loads, MiniMoka, MokaFuture, MokaSync, QuickCache, Quoll, Rng, Tracked, Zipf,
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

/// The keys of `evict`, the capacity of its cache, and the reads of each of its two parts.
const EVICT_KEYS: u64 = 1 << 16;
const EVICT_FULL: u64 = 1_000;
const EVICT_READS: usize = 100_000;

/// One read of a trace: its key, and whether it counts.
#[derive(Debug, Clone, Copy)]
struct Read {
    key: u64,
    counted: bool,
}

/// The hit ratio of a cache on a trace, and the keys it holds after it.
#[derive(Debug, Clone, Copy)]
struct Ratio {
    hits: f64,
    held: usize,
}

/// What the eviction of `evict` did in its second part.
#[derive(Debug, Clone, Copy)]
struct Turnover {
    loads: u64,
    held: usize,
    kept: usize,
}

fn main() {
    ratios();
    println!();
    turnovers();
}

fn ratios() {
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
                ratio::<Quoll<Tracked>>(&trace, capacity),
                ratio::<MokaSync<Tracked>>(&trace, capacity),
                ratio::<MokaFuture<Tracked>>(&trace, capacity),
                ratio::<QuickCache<Tracked>>(&trace, capacity),
                ratio::<MiniMoka<Tracked>>(&trace, capacity),
            ];
            let cells: Vec<String> = ratios
                .iter()
                .map(|ratio| format!("{:.1} % ({} keys)", 100.0 * ratio.hits, ratio.held))
                .collect();

            println!("| {name} | {capacity} | {} |", cells.join(" | "));
        }
    }
}

fn turnovers() {
    println!(
        "| `evict`, 100 000 reads | loads | keys held after | of the keys held before, still held |"
    );
    println!(
        "| ---------------------- | ----- | --------------- | ----------------------------------- |"
    );

    let turnovers = [
        ("quoll-cache", turnover::<Quoll<Tracked>>()),
        ("moka sync", turnover::<MokaSync<Tracked>>()),
        ("moka future", turnover::<MokaFuture<Tracked>>()),
        ("quick_cache", turnover::<QuickCache<Tracked>>()),
        ("mini-moka", turnover::<MiniMoka<Tracked>>()),
    ];

    for (name, turnover) in turnovers {
        println!(
            "| {name} | {} | {} | {} |",
            turnover.loads, turnover.held, turnover.kept
        );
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

/// The share of the counted reads of `trace` that a cache of `capacity` answered without a load, and the keys it
/// holds after them.
fn ratio<C: Bench<S = Tracked>>(trace: &[Read], capacity: u64) -> Ratio {
    Live::reset();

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

    cache.settle();

    let keys: HashSet<u64> = trace.iter().map(|read| read.key).collect();

    Ratio {
        hits: hits as f64 / counted as f64,
        held: held(&cache, &keys).len(),
    }
}

/// The reads of `evict`, on one thread: a first part that fills the cache, then a second one, whose loads are
/// counted, and the keys held before it that it kept.
fn turnover<C: Bench<S = Tracked>>() -> Turnover {
    Live::reset();

    let loads = Arc::new(AtomicU64::new(0));
    let cache = C::new(EVICT_FULL, Loads::counted(&loads));
    let mut rng = Rng::new(0xE71C7);

    for _ in 0..EVICT_READS {
        cache.get(&rng.below(EVICT_KEYS));
    }

    cache.settle();

    let keys: HashSet<u64> = (0..EVICT_KEYS).collect();
    let before = held(&cache, &keys);
    let loaded = loads.load(Ordering::Relaxed);

    for _ in 0..EVICT_READS {
        cache.get(&rng.below(EVICT_KEYS));
    }

    cache.settle();

    let after = held(&cache, &keys);

    Turnover {
        loads: loads.load(Ordering::Relaxed) - loaded,
        held: after.len(),
        kept: before.intersection(&after).count(),
    }
}

/// The keys of `keys` that `cache` holds: by its `contains_key`, or by the values alive when it has none. moka drops
/// the value of a key it evicted later, through crossbeam-epoch, so its values alive would count keys it no longer
/// holds.
fn held<C: Bench<S = Tracked>>(cache: &C, keys: &HashSet<u64>) -> HashSet<u64> {
    let Some(first) = keys.iter().next() else {
        return HashSet::new();
    };

    if cache.contains(first).is_none() {
        return Live::held();
    }

    keys.iter()
        .copied()
        .filter(|key| cache.contains(key) == Some(true))
        .collect()
}
