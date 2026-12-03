//! A fast generator of random numbers, one per thread, and a Zipf distribution over it: enough for the benches, with no
//! dependency.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    /// The generator of each thread, from a seed of its own.
    static RNG: Cell<Option<Rng>> = const { Cell::new(None) };
}

/// The seed of the next thread's generator.
static SEED: AtomicU64 = AtomicU64::new(1);

/// A number in `0..n`, from this thread's generator.
pub fn pick(n: u64) -> u64 {
    RNG.with(|cell| {
        let mut rng = cell
            .take()
            .unwrap_or_else(|| Rng::new(SEED.fetch_add(0x9E37_79B9, Ordering::Relaxed)));
        let picked = rng.below(n);

        cell.set(Some(rng));
        picked
    })
}

/// xorshift64*: fast, and the same numbers for the same seed.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// A generator from `seed`. A seed of zero, which xorshift never leaves, is taken as one.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    /// The next number.
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A number in `0..n`.
    pub fn below(&mut self, n: u64) -> u64 {
        // The high bits, which xorshift64* mixes best, scaled to `n`.
        ((u128::from(self.next_u64()) * u128::from(n)) >> 64) as u64
    }

    /// A number in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Ranks `0..n`, rank `i` drawn with a weight of `1 / (i + 1)^s`: rank 0 is the hottest key.
#[derive(Debug, Clone)]
pub struct Zipf {
    /// The share of the ranks up to each one, the last one 1.
    cumulative: Vec<f64>,
}

impl Zipf {
    /// The distribution over `n` ranks, of exponent `s`.
    ///
    /// # Panics
    ///
    /// If `n` is zero: a distribution needs a rank to draw.
    #[must_use]
    pub fn new(n: usize, s: f64) -> Self {
        assert!(n > 0, "a Zipf distribution of no rank");

        let weights: Vec<f64> = (1..=n).map(|rank| (rank as f64).powf(-s)).collect();
        let total: f64 = weights.iter().sum();
        let mut sum = 0.0;
        let cumulative = weights
            .iter()
            .map(|weight| {
                sum += weight / total;
                sum
            })
            .collect();

        Self { cumulative }
    }

    /// The next rank.
    pub fn sample(&self, rng: &mut Rng) -> u64 {
        let unit = rng.unit();
        let rank = self.cumulative.partition_point(|&share| share <= unit);

        rank.min(self.cumulative.len() - 1) as u64
    }
}
