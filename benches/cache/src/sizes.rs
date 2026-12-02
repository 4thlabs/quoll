//! The keys and values of the benches: small ones, and large ones.

use std::fmt::Debug;
use std::hash::Hash;
use std::sync::Arc;

/// The type of a key and of its value, and how the `i`th of each is made.
pub trait Size: 'static {
    /// The key.
    type Key: Clone + Debug + Eq + Hash + Send + Sync + 'static;
    /// The value.
    type Value: Clone + Send + Sync + 'static;

    /// The `i`th key.
    fn key(i: u64) -> Self::Key;
    /// The value that a load of `key` gives.
    fn value(key: &Self::Key) -> Self::Value;
}

/// A `u64` key and a `u64` value: the cost of the cache alone.
#[derive(Debug)]
pub struct Small;

impl Size for Small {
    type Key = u64;
    type Value = u64;

    fn key(i: u64) -> u64 {
        i
    }

    fn value(key: &u64) -> u64 {
        key.wrapping_mul(31)
    }
}

/// A `String` key of 60 bytes or more, the path of a route, and a value of 1 KiB, behind an `Arc` as quoll-cache's
/// docs advise for a value that is costly to clone.
#[derive(Debug)]
pub struct Large;

/// The bytes of a large value.
const VALUE: usize = 1024;

impl Size for Large {
    type Key = String;
    type Value = Arc<[u8]>;

    fn key(i: u64) -> String {
        format!("/api/v1/tenants/{:08}/users/{i:016}/settings", i % 97)
    }

    fn value(key: &String) -> Arc<[u8]> {
        let byte = key.len().to_le_bytes()[0];

        Arc::from(vec![byte; VALUE])
    }
}
