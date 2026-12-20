//! The `block_on` executor loop.

use std::future::Future;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};

use crate::reactor::Reactor;

struct Parker {
    notified: Mutex<bool>,
    condvar: Condvar,
}

impl Parker {
    fn new() -> Arc<Parker> {
        Arc::new(Parker {
            notified: Mutex::new(false),
            condvar: Condvar::new(),
        })
    }

    fn clear(&self) {
        *self.notified.lock().expect("parker lock") = false;
    }

    fn park(&self) {
        let mut notified = self.notified.lock().expect("parker lock");
        while !*notified {
            notified = self.condvar.wait(notified).expect("parker wait");
        }
        *notified = false;
    }
}

impl std::task::Wake for Parker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let mut notified = self.notified.lock().expect("parker lock");
        *notified = true;
        self.condvar.notify_one();
    }
}

/// Drives `future` to completion on the calling thread.
///
/// Any number of threads may call `block_on` concurrently (and re-entrantly):
/// each call parks on its own condvar while the shared background reactor
/// thread dispatches IO and timers and the task worker pool drives spawned
/// futures.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let _ = Reactor::shared();

    let parker = Parker::new();
    let waker = Waker::from(Arc::clone(&parker));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);

    loop {
        parker.clear();

        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }

        parker.park();
    }
}
