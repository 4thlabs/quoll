//! What follows the changes of a value ends on the value kept, whatever order the loads tell theirs in. On a runtime of
//! several threads, the refresh queued after a load starts as that load ends, and may tell its value first.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use quoll_cache::Cache;
use tokio::sync::{Semaphore, watch};
use tokio::time::timeout;

/// What stops the `Clone` of the value 2 that tells it, until the test lets it go.
#[derive(Default)]
struct Gate {
    clones: AtomicU32,
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    fn pass(&self) {
        // The first clone of 2 is the one the cache keeps, the second the one it tells: no reader waits for 2.
        if self.clones.fetch_add(1, Ordering::SeqCst) != 1 {
            return;
        }

        // The load's worker hands its other tasks to another thread meanwhile, the refresh it has just spawned among
        // them.
        tokio::task::block_in_place(|| {
            let open = self.open.lock().unwrap();
            let _open = self.opened.wait_while(open, |open| !*open).unwrap();
        });
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

struct Value {
    version: u64,
    gate: Arc<Gate>,
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Value({})", self.version)
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        if self.version == 2 {
            self.gate.pass();
        }

        Self {
            version: self.version,
            gate: Arc::clone(&self.gate),
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version
    }
}

/// What the loads read: the version, read when a load starts, and a permit each load waits for.
struct Source {
    version: AtomicU64,
    started: watch::Sender<u64>,
    permits: Semaphore,
    gate: Arc<Gate>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_load_that_tells_last_does_not_hide_the_value_kept() {
    let gate = Arc::new(Gate::default());
    let source = Arc::new(Source {
        version: AtomicU64::new(1),
        started: watch::Sender::new(0),
        permits: Semaphore::new(1),
        gate: Arc::clone(&gate),
    });
    let value: Cache<Value> =
        Cache::builder()
            .source(&source)
            .build(|source: Arc<Source>, _| async move {
                let version = source.version.load(Ordering::SeqCst);

                source.started.send_modify(|count| *count += 1);
                source.permits.acquire().await.unwrap().forget();
                Ok::<_, String>(Value {
                    version,
                    gate: Arc::clone(&source.gate),
                })
            });

    assert_eq!(value.get().await.unwrap().version, 1);

    let mut changes = value.changes();

    // The load of 2 runs, and a refresh queues after it, which loads 3.
    source.version.store(2, Ordering::SeqCst);
    drop(value.refresh());
    source
        .started
        .subscribe()
        .wait_for(|count| *count == 2)
        .await
        .unwrap();

    let queued = value.refresh();

    source.version.store(3, Ordering::SeqCst);
    source.permits.add_permits(2);
    assert_eq!(queued.await.unwrap().version, 3);
    assert_eq!(changes.next().await.map(|value| value.version), Some(3));

    // The load of 2 tells its value now, after the load of 3.
    gate.open();

    let after = timeout(Duration::from_millis(500), changes.next()).await;

    assert!(
        !matches!(&after, Ok(Some(value)) if value.version == 2),
        "an older value told after the kept one: {after:?}"
    );
    assert_eq!(value.get().await.unwrap().version, 3);
}
