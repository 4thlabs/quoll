use std::sync::{Arc, Mutex, MutexGuard};

use futures_util::{Stream, stream};
use list_api::{Change, Item};
use tokio::sync::broadcast;

/// The changes a watcher may be behind by before its stream ends.
const CHANGES_KEPT: usize = 64;

/// The shared list, in memory, and the watchers of its changes.
#[derive(Debug, Clone)]
pub(crate) struct List {
    inner: Arc<Mutex<Inner>>,
    changes: broadcast::Sender<Change>,
}

#[derive(Debug, Default)]
struct Inner {
    items: Vec<Item>,
    last_id: u64,
}

impl Default for List {
    fn default() -> Self {
        Self {
            inner: Arc::default(),
            changes: broadcast::channel(CHANGES_KEPT).0,
        }
    }
}

impl List {
    pub(crate) fn items(&self) -> Vec<Item> {
        self.lock().items.clone()
    }

    pub(crate) fn add(&self, text: String) -> Item {
        let mut inner = self.lock();

        inner.last_id += 1;

        let item = Item {
            id: inner.last_id,
            text,
            done: false,
        };

        inner.items.push(item.clone());
        // Sent under the lock, so that the watchers see the changes in the order of the list.
        let _no_watcher = self.changes.send(Change::Added(item.clone()));
        item
    }

    /// The item turned done or not done, or `None` when no item has this id. It is read and turned under the lock, so
    /// that two toggles at once are two turns.
    pub(crate) fn toggle(&self, id: u64) -> Option<Item> {
        let mut inner = self.lock();
        let item = inner.items.iter_mut().find(|item| item.id == id)?;

        item.done = !item.done;

        let item = item.clone();

        let _no_watcher = self.changes.send(Change::Ticked {
            id,
            done: item.done,
        });
        Some(item)
    }

    /// The changes from now on. A watcher that fell behind has missed some: its stream ends, and the client calls
    /// again and reads the list anew.
    pub(crate) fn watch(&self) -> impl Stream<Item = Change> + Send + 'static {
        stream::unfold(self.changes.subscribe(), |mut changes| async move {
            let change = changes.recv().await.ok()?;

            Some((change, changes))
        })
    }

    /// A poisoned lock is a bug: the call stops, rather than go on with what a panic left half written.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .expect("no code panics while holding the lock of the list")
    }
}
