//! What a cache allocates, counted by the global allocator: the test is alone in its binary, so that no other test
//! allocates meanwhile.

use std::alloc::System;

use cap::Cap;
use quoll_cache::Cache;

#[global_allocator]
static ALLOCATOR: Cap<System> = Cap::new(System, usize::MAX);

/// Far below the room of 10 000 keys, and above what one key takes.
const ONE_KEY: usize = 4 * 1024;

// Model: holds 6.
#[tokio::test]
async fn a_cache_of_one_value_holds_one_keys_room() {
    let before = ALLOCATOR.allocated();
    let value: Cache<u64> = Cache::builder().build(|(), _| async { Ok::<_, String>(7) });
    let built = ALLOCATOR.allocated().saturating_sub(before);

    assert!(built < ONE_KEY, "built: {built} bytes");

    assert_eq!(value.get().await.ok(), Some(7));

    let before = ALLOCATOR.allocated();

    value.invalidate();

    let invalidated = ALLOCATOR.allocated().saturating_sub(before);

    assert!(invalidated < ONE_KEY, "invalidated: {invalidated} bytes");
}
