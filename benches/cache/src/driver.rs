//! The driver of the async caches, quoll-cache and moka's `future`, on the bench's own threads.
//!
//! Each thread enters one multi-thread runtime, once, so that quoll-cache spawns its loads there. A read is then polled
//! on the thread that calls it, and the thread parks while a load runs. A read whose value is kept is ready at its
//! first poll: it costs one poll and no park.

use std::pin::pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use tokio::runtime::{EnterGuard, Runtime};

/// The variable that sets the workers of the runtime: one per hardware thread without it.
const WORKERS: &str = "QUOLL_BENCH_WORKERS";

/// The runtime of every load.
static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    let workers = std::env::var(WORKERS).ok().map(|workers| {
        workers
            .parse::<usize>()
            .expect("QUOLL_BENCH_WORKERS, a count of threads")
    });

    if let Some(workers) = workers {
        builder.worker_threads(workers);
    }

    builder
        .enable_all()
        .build()
        .expect("a runtime for the benches")
});

thread_local! {
    /// The runtime, entered once by each thread, until it ends.
    static ENTERED: EnterGuard<'static> = RUNTIME.enter();
    /// The waker of the thread's reads, made once rather than at each read.
    static WAKER: Waker = Waker::from(Arc::new(Unpark(thread::current())));
}

/// Wakes the thread that waits for a read.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// The runtime of every load, for a bench that runs its reads in tasks.
pub fn runtime() -> &'static Runtime {
    &RUNTIME
}

/// Runs `future` on this thread to its end, in the runtime of the loads.
pub fn block_on<F: Future>(future: F) -> F::Output {
    ENTERED.with(|_| ());

    let mut future = pin!(future);

    WAKER.with(|waker| {
        let mut cx = Context::from_waker(waker);

        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }

            // A wake that came before the park makes it return at once; one with no cause polls again.
            thread::park();
        }
    })
}
