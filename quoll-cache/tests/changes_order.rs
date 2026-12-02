//! What follows the changes of a value is told the values in the order of their loads, and ends on the value kept, on
//! a runtime of several threads where events come from several tasks at once.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use quoll_cache::Cache;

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
    let followed = tokio::spawn(async move {
        let mut told = Vec::new();

        while let Some(version) = changes.next().await {
            told.push(version.expect("no load fails"));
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
    drop(value);

    let told = followed.await.unwrap();

    assert!(
        told.windows(2).all(|pair| pair[0] < pair[1]),
        "an older value told after a newer one: {told:?}"
    );
    assert_eq!(told.last(), Some(&kept));
}
