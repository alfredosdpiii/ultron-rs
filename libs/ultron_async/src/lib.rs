//! Minimal single-threaded async runtime for the ultron stack.
//!
//! The executor parks in [`linux_shim`] epoll with a timerfd for deadlines
//! and an eventfd for cross-thread wakes. Tasks are `Pin`-boxed futures
//! driven by a global ready queue, mirroring the Rattle `PinBox<dyn
//! Future>` design in the rewrite plan.
//!
//! Scope: `spawn`/`block_on`/`JoinHandle`, `Sleep`/`timeout`, unbounded
//! MPSC and oneshot channels, a blocking worker pool, `join_all`, and
//! non-blocking TCP streams/listeners.

pub mod blocking;
pub mod channel;
pub mod join;
pub mod net;
pub mod reactor;
pub mod runtime;
pub mod task;
pub mod time;

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

pub use blocking::spawn_blocking;
pub use channel::{oneshot_channel, unbounded_channel};
pub use join::join_all;
pub use net::{AsyncTcpListener, AsyncTcpStream};
pub use reactor::{Direction, Readiness};
pub use runtime::block_on;
pub use task::{spawn, JoinHandle};
pub use time::{sleep, sleep_until, timeout, Sleep};

/// Yields control back to the executor once.
pub fn yield_now() -> Yield {
    Yield { polled: false }
}

/// Future behind [`yield_now`].
pub struct Yield {
    polled: bool,
}

impl Future for Yield {
    type Output = ();

    fn poll(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<()> {
        if self.polled {
            context.waker().wake_by_ref();
            return Poll::Ready(());
        }

        self.polled = true;
        context.waker().wake_by_ref();
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn yield_now_resumes_after_parking() {
        let ran = block_on(async {
            yield_now().await;
            yield_now().await;
            41 + 1
        });
        assert_eq!(ran, 42);
    }

    #[test]
    fn spawn_joins_and_channels_round_trip() {
        let outcome = block_on(async {
            let (sender, receiver) = unbounded_channel::<u32>();
            let worker = spawn(async move {
                let mut total = 0;
                while let Some(value) = receiver.recv().await {
                    total += value;
                }
                total
            });

            for item in [1, 2, 3] {
                sender.send(item).expect("receiver alive");
            }
            drop(sender);

            worker.await.expect("task completes")
        });
        assert_eq!(outcome, 6);
    }

    #[test]
    fn join_all_collects_every_result() {
        let results = block_on(async {
            join_all((0..4).map(|step| async move { step * step })).await
        });
        assert_eq!(results, vec![0, 1, 4, 9]);
    }

    #[test]
    fn sleep_completes_without_task_wakes() {
        let started = std::time::Instant::now();
        block_on(async {
            sleep(Duration::from_millis(5)).await;
        });
        assert!(started.elapsed() >= Duration::from_millis(5));
    }
}
