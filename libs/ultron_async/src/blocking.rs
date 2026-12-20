//! Fixed worker pool for blocking jobs off the async executor.

use std::collections::VecDeque;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

const POOL_SIZE: usize = 4;

struct PoolState {
    queue: VecDeque<Box<dyn FnOnce() + Send>>,
    shutdown: bool,
}

struct Pool {
    state: Mutex<PoolState>,
    signal: Condvar,
}

impl Pool {
    /// Returns the shared pool, starting its workers on first use.
    fn global() -> Arc<Pool> {
        static POOL: OnceLock<Arc<Pool>> = OnceLock::new();

        POOL.get_or_init(|| {
            let pool = Arc::new(Pool {
                state: Mutex::new(PoolState {
                    queue: VecDeque::new(),
                    shutdown: false,
                }),
                signal: Condvar::new(),
            });

            for _ in 0..POOL_SIZE {
                spawn_worker(Arc::clone(&pool));
            }

            pool
        })
        .clone()
    }

    fn submit(job: Box<dyn FnOnce() + Send>) {
        let pool = Pool::global();
        let mut state = pool.state.lock().expect("pool state lock");

        state.queue.push_back(job);
        pool.signal.notify_one();
    }
}

fn spawn_worker(pool: Arc<Pool>) {
    let spawned = std::thread::Builder::new()
        .name("ultron-blocking".into())
        .spawn(move || run_worker(pool));

    // Failing to start a worker leaves a smaller pool; jobs still run on
    // the remaining threads, so this degrades capacity, not correctness.
    if let Err(error) = spawned {
        eprintln!("ultron_async: blocking worker start failed: {error}");
    }
}

fn run_worker(pool: Arc<Pool>) {
    loop {
        let job = next_job(&pool);

        let Some(job) = job else {
            return;
        };

        // A panicking job must not take the worker thread with it: the
        // pool would permanently lose capacity. The slot's Arc drops
        // when the closure unwinds, resolving the handle with `None`.
        let _ = catch_unwind(AssertUnwindSafe(job));
    }
}

fn next_job(pool: &Pool) -> Option<Box<dyn FnOnce() + Send>> {
    let mut state = pool.state.lock().expect("pool state lock");

    while state.queue.is_empty() && !state.shutdown {
        state = pool
            .signal
            .wait(state)
            .expect("pool wait re-acquired state lock");
    }

    if state.queue.is_empty() {
        return None;
    }

    state.queue.pop_front()
}

/// Runs `job` on the worker pool; the handle resolves with its output.
pub fn spawn_blocking<F, T>(job: F) -> BlockingJoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let slot = Arc::new(Slot {
        state: Mutex::new(SlotState {
            result: None,
            waker: None,
        }),
    });

    let worker_slot = Arc::clone(&slot);
    Pool::submit(Box::new(move || {
        let output = job();
        let mut state = worker_slot.state.lock().expect("slot state lock");

        state.result = Some(output);
        let waker = state.waker.take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }));

    BlockingJoinHandle { slot }
}

struct SlotState<T> {
    result: Option<T>,
    waker: Option<Waker>,
}

struct Slot<T> {
    state: Mutex<SlotState<T>>,
}

/// Handle returned by [`spawn_blocking`]; resolves with the job output.
pub struct BlockingJoinHandle<T> {
    slot: Arc<Slot<T>>,
}

impl<T> Future for BlockingJoinHandle<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<T>> {
        let mut state = self.slot.state.lock().expect("slot state lock");

        if let Some(result) = state.result.take() {
            return Poll::Ready(Some(result));
        }

        // A dropped Arc on the worker side means the job panicked; resolve
        // `None` rather than parking the executor forever.
        if Arc::strong_count(&self.slot) == 1 {
            return Poll::Ready(None);
        }

        state.waker = Some(context.waker().clone());
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::block_on;

    #[test]
    fn blocking_jobs_return_results() {
        let outcome = block_on(async { spawn_blocking(|| 21u32 * 2).await });
        assert_eq!(outcome, Some(42));
    }

    #[test]
    fn blocking_pool_runs_many_jobs() {
        let outcomes = block_on(async {
            let jobs: Vec<_> = (0..8)
                .map(|step| spawn_blocking(move || step + 1))
                .collect();

            let mut collected = Vec::new();
            for job in jobs {
                collected.push(job.await.expect("job completes"));
            }
            collected
        });
        assert_eq!(outcomes, (1..=8).collect::<Vec<u32>>());
    }
}
