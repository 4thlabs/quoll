//! What follows the changes of a value is told the values in the order of their loads, and ends on the value kept, on
//! a runtime of several threads where events come from several tasks at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use quoll_cache::Cache;
use tokio::sync::watch;
use tokio::time::timeout;

// Model: rule F, holds 3.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_values_told_follow_the_loads_and_end_on_the_value_kept() {
    let version = Arc::new(AtomicU64::new(0));
    let value: Cache<u64> =
        Cache::builder()
            .source(&version)
            .build(|version: Arc<AtomicU64>, _| async move {
                let read = version.load(Ordering::SeqCst);

                tokio::task::yield_now().await;
                Ok::<_, String>(read)
            });

    value.get().await.unwrap();

    let mut changes = value.changes();
    // The last value the follower told, which the test awaits before it drops the cache.
    let (last, mut lasts) = watch::channel(0);
    let followed = tokio::spawn(async move {
        let mut told = Vec::new();

        while let Some(version) = changes.next().await {
            let version = version.expect("no load fails");

            told.push(version);
            last.send_replace(version);
        }

        told
    });
    let events: Vec<_> = (0..8)
        .map(|_| {
            let (value, version) = (value.clone(), Arc::clone(&version));

            tokio::spawn(async move {
                for _ in 0..200 {
                    version.fetch_add(1, Ordering::SeqCst);
                    value.refresh().await.unwrap();
                }
            })
        })
        .collect();

    for events in events {
        events.await.unwrap();
    }

    let kept = value.get().await.unwrap();

    assert_eq!(
        kept,
        8 * 200,
        "the last refresh loaded after the last change"
    );
    // Told once the follower catches up: a cache dropped before then ends it with `None`, the latest state untold.
    timeout(
        Duration::from_secs(10),
        lasts.wait_for(|last| *last == kept),
    )
    .await
    .expect("the follower tells the value kept")
    .expect("the follower runs");
    drop(value);

    let told = followed.await.unwrap();

    assert!(
        told.windows(2).all(|pair| pair[0] < pair[1]),
        "an older value told after a newer one: {told:?}"
    );
    assert_eq!(told.last(), Some(&kept));
}
