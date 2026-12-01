//! The engine: the value of one key, its loads, and its warm task.
//!
//! A slot keeps the value of one key. Each load runs in a task of its own, so that a reader that leaves cancels
//! nothing, and its readers wait for it on a `watch` channel. A slot has at most one load running: a refresh that comes
//! while one runs queues the next, which starts when it ends, so that the value read after an event was loaded after
//! it. An invalidation drops the running load from the slot: that load still answers its readers, and keeps nothing.
//!
//! The loader and the expiry are the user's code. They run in the load's task, out of the lock, where a panic is
//! caught. What follows the value's changes is told once the slot is unlocked, as comparing two values runs the user's
//! code too.

use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::{Changes, Error, Policy};

/// What loads the value of a key.
pub(crate) type Loader<K, V> = Arc<dyn Fn(K) -> BoxFuture<'static, Result<V, Error>> + Send + Sync>;

/// The policy of a value, chosen once it is loaded, from its key and the value.
pub(crate) type Chooser<K, V> = Arc<dyn Fn(&K, &V) -> Policy + Send + Sync>;

/// What a load gave: its value, or its error, a panic caught.
type Outcome<V> = Result<V, Error>;

/// The end of a load, which its readers wait for.
pub(crate) type Done<V> = watch::Receiver<Option<Outcome<V>>>;

/// Waits for the load of `done` to end, and gives what it gave.
pub(crate) async fn outcome<V: Clone>(mut done: Done<V>) -> Outcome<V> {
    match done.wait_for(Option::is_some).await {
        Ok(ended) => ended.clone().expect("waited for an outcome"),
        // A load's task sends its outcome before it ends, a panic caught: only a runtime that shuts down drops it.
        Err(_) => Err(Error::panicked()),
    }
}

/// What follows the changes of a value: the last value told, and how two values compare.
struct Tell<V> {
    told: watch::Sender<Option<V>>,
    same: fn(&V, &V) -> bool,
}

pub(crate) struct Slot<K, V> {
    chooser: Chooser<K, V>,
    loader: Loader<K, V>,
    /// Set once the slot is out of its cache, invalidated or evicted: its warm task and its gathered refresh end.
    gone: AtomicBool,
    /// Told at the end of each load, for the warm task.
    ended: Notify,
    state: Mutex<State<K, V>>,
}

struct State<K, V> {
    kept: Option<Kept<V>>,
    /// When the last load ended, whatever it gave: a warm value is reloaded `fresh` after it.
    tried: Option<Instant>,
    running: Option<Running<K, V>>,
    next_id: u64,
    /// The key a warm value reloads with, while the policy of its last value is warm.
    warm: Option<K>,
    /// Whether the warm task runs.
    warming: bool,
    /// Whether a `refresh_after` waits for its window to end.
    gathering: bool,
    tell: Option<Arc<Tell<V>>>,
}

struct Kept<V> {
    value: V,
    at: Instant,
    policy: Policy,
}

struct Running<K, V> {
    id: u64,
    done: Done<V>,
    /// The load that a refresh asked for while this one runs: it starts when this one ends.
    queued: Option<Queued<K, V>>,
}

struct Queued<K, V> {
    key: K,
    ends: watch::Sender<Option<Outcome<V>>>,
}

/// What a read finds.
enum Found<V> {
    /// A value to give at once, and whether to reload it in the background.
    Usable {
        value: V,
        reload: bool,
    },
    Expired,
}

impl<K, V> Slot<K, V>
where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    pub(crate) fn new(chooser: Chooser<K, V>, loader: Loader<K, V>) -> Arc<Self> {
        Arc::new(Self {
            chooser,
            loader,
            gone: AtomicBool::new(false),
            ended: Notify::new(),
            state: Mutex::new(State {
                kept: None,
                tried: None,
                running: None,
                next_id: 0,
                warm: None,
                warming: false,
                gathering: false,
                tell: None,
            }),
        })
    }

    /// The value: at once while it is fresh or stale, else once a load ends. `key` loads it when this read starts the
    /// load.
    pub(crate) async fn read(self: &Arc<Self>, key: K) -> Outcome<V> {
        let done = {
            let mut state = self.lock();

            match Self::found(&state) {
                Found::Usable { value, reload } => {
                    if reload && state.running.is_none() {
                        self.start(&mut state, key);
                    }

                    return Ok(value);
                }
                Found::Expired => match &state.running {
                    Some(running) => running.done.clone(),
                    None => self.start(&mut state, key),
                },
            }
        };

        outcome(done).await
    }

    /// Starts a load, now or once the running one ends, and gives its end.
    pub(crate) fn refresh(self: &Arc<Self>, key: K) -> Done<V> {
        let mut state = self.lock();

        match &mut state.running {
            Some(running) => running
                .queued
                .get_or_insert_with(|| Queued {
                    key,
                    ends: watch::Sender::new(None),
                })
                .ends
                .subscribe(),
            None => self.start(&mut state, key),
        }
    }

    /// A refresh `window` from now, which the `refresh_after` calls that come until then join.
    pub(crate) fn refresh_after(self: &Arc<Self>, key: K, window: Duration) {
        {
            let mut state = self.lock();

            if state.gathering {
                return;
            }

            state.gathering = true;
        }

        let slot = Arc::downgrade(self);

        tokio::spawn(async move {
            tokio::time::sleep(window).await;

            let Some(slot) = slot.upgrade() else { return };

            slot.lock().gathering = false;
            // Invalidated or evicted during the window: its key loads again at its next read.
            if !slot.gone.load(Ordering::Acquire) {
                drop(slot.refresh(key));
            }
        });
    }

    /// The values that the loads from now on keep, each one that differs from the one before it.
    pub(crate) fn changes(&self) -> Changes<V>
    where
        V: PartialEq,
    {
        let mut state = self.lock();
        let kept = state.kept.as_ref().map(|kept| kept.value.clone());
        let tell = state.tell.get_or_insert_with(|| {
            Arc::new(Tell {
                told: watch::Sender::new(kept),
                same: V::eq,
            })
        });

        Changes::new(tell.told.subscribe())
    }

    /// Takes the slot out of its cache: drops its value, its warm reloads and what follows its changes. The running
    /// load keeps nothing when it ends, and a refresh queued after it starts now, for whoever awaits it.
    pub(crate) fn leave(self: &Arc<Self>) {
        self.gone.store(true, Ordering::Release);

        let (kept, tell) = {
            let mut state = self.lock();

            state.warm = None;
            if let Some(running) = state.running.take()
                && let Some(queued) = running.queued
            {
                self.start_queued(&mut state, queued);
            }

            (state.kept.take(), state.tell.take())
        };

        // The user's value dropped, and the followers told, out of the lock.
        drop((kept, tell));
    }

    fn found(state: &State<K, V>) -> Found<V> {
        let Some(kept) = &state.kept else {
            return Found::Expired;
        };
        let age = kept.at.elapsed();

        if age < kept.policy.fresh_for() {
            return Found::Usable {
                value: kept.value.clone(),
                reload: false,
            };
        }

        if age < kept.policy.usable_for() {
            return Found::Usable {
                value: kept.value.clone(),
                reload: true,
            };
        }

        Found::Expired
    }

    fn start(self: &Arc<Self>, state: &mut State<K, V>, key: K) -> Done<V> {
        let ends = watch::Sender::new(None);
        let done = ends.subscribe();

        self.start_queued(state, Queued { key, ends });
        done
    }

    fn start_queued(self: &Arc<Self>, state: &mut State<K, V>, queued: Queued<K, V>) {
        let id = state.next_id;

        state.next_id += 1;
        state.running = Some(Running {
            id,
            done: queued.ends.subscribe(),
            queued: None,
        });
        tokio::spawn(Arc::clone(self).run(id, queued));
    }

    /// One load, in its own task: the loader awaited and the policy chosen, a panic of either caught, then the value
    /// kept and given to the readers.
    async fn run(self: Arc<Self>, id: u64, queued: Queued<K, V>) {
        let Queued { key, ends } = queued;
        let attempt = AssertUnwindSafe(async {
            let value = (self.loader)(key.clone()).await?;
            let policy = (self.chooser)(&key, &value);
            let kept = value.clone();

            Ok((value, kept, policy))
        });
        let loaded = attempt
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(Error::panicked()));
        let (outcome, kept) = match loaded {
            Ok((value, kept, policy)) => (Ok(value), Some((kept, policy))),
            Err(error) => (Err(error), None),
        };
        let finished = self.finish(id, key, kept);

        self.ended.notify_waiters();

        if let Err(error) = &outcome
            && ends.receiver_count() == 0
        {
            // No reader waits for it: a stale reload, a warm one, or a refresh nobody awaits.
            tracing::warn!(%error, "a cached value failed to load, and no reader waited for it");
        }

        // The readers have their answer before the user's `Clone` and `PartialEq` run for what follows the changes.
        ends.send_replace(Some(outcome));

        let Some(tell) = finished else { return };
        let value = match &*ends.borrow() {
            Some(Ok(value)) => value.clone(),
            _ => return,
        };

        tell.told.send_if_modified(|told| match told {
            Some(before) if (tell.same)(before, &value) => false,
            _ => {
                *told = Some(value);
                true
            }
        });
    }

    /// Keeps what the load `id` gave, `kept` and its policy, when it is still the running one, and gives what follows
    /// the value's changes. A queued refresh starts.
    fn finish(
        self: &Arc<Self>,
        id: u64,
        key: K,
        kept: Option<(V, Policy)>,
    ) -> Option<Arc<Tell<V>>> {
        let mut state = self.lock();
        // Not the running load any more: invalidated while it ran, it keeps nothing.
        let running = state.running.take_if(|running| running.id == id)?;
        let now = Instant::now();
        let loaded = kept.is_some();

        state.tried = Some(now);
        if let Some((value, policy)) = kept {
            state.kept = Some(Kept {
                value,
                at: now,
                policy,
            });
            state.warm = policy.is_warm().then_some(key);
            if state.warm.is_some() && !state.warming {
                state.warming = true;
                tokio::spawn(keep_warm(Arc::downgrade(self)));
            }
        }

        if let Some(queued) = running.queued {
            self.start_queued(&mut state, queued);
        }

        state.tell.clone().filter(|_| loaded)
    }

    fn lock(&self) -> MutexGuard<'_, State<K, V>> {
        // The user's code that runs under the lock is the `Clone` of a key or a value, before any change of the state:
        // a panic in it leaves the state as it was.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Reloads the slot `fresh` after each load ends, while the policy of its value is warm and the slot is in its cache.
/// It holds no `Arc` while it sleeps, so that the slot dropped, with its cache, ends it. It waits for a load's end on
/// `ended` rather than on the load's `watch`, so that a warm reload that fails has no reader, and is logged.
async fn keep_warm<K, V>(slot: Weak<Slot<K, V>>)
where
    K: Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    loop {
        let Some(strong) = slot.upgrade() else { return };
        let ended = strong.ended.notified();
        let due = {
            let mut state = strong.lock();
            let warm = match (&state.warm, &state.kept, state.tried) {
                (Some(key), Some(kept), Some(tried)) if !strong.gone.load(Ordering::Acquire) => {
                    // Fresh past the end of the clock: never due.
                    tried
                        .checked_add(kept.policy.fresh_for())
                        .map(|due| (key.clone(), due))
                }
                _ => None,
            };
            let Some((key, due)) = warm else {
                state.warming = false;
                return;
            };

            match &state.running {
                Some(_) => None,
                None if due > Instant::now() => Some(due),
                None => {
                    drop(strong.start(&mut state, key));
                    None
                }
            }
        };

        match due {
            // `ended` was made before the lock was taken, so before the load could end: it cannot miss its end.
            None => ended.await,
            Some(due) => {
                drop(ended);
                drop(strong);
                tokio::time::sleep_until(due).await;
            }
        }
    }
}
