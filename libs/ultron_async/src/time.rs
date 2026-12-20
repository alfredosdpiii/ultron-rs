//! Timers: `Sleep`, `sleep`, and `timeout`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::reactor::Reactor;

/// Future that resolves once its deadline passes.
pub struct Sleep {
    reactor: Arc<Reactor>,
    deadline: Instant,
    timer_id: Option<u64>,
}

impl Sleep {
    fn until(deadline: Instant) -> Sleep {
        Sleep {
            reactor: Reactor::shared(),
            deadline,
            timer_id: None,
        }
    }

    fn after(delay: Duration) -> Sleep {
        Sleep::until(Instant::now() + delay)
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some(timer_id) = self.timer_id.take() {
            self.reactor.cancel_timer(timer_id);
        }
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        let timer = self.get_mut();

        if Instant::now() >= timer.deadline {
            if let Some(timer_id) = timer.timer_id.take() {
                timer.reactor.cancel_timer(timer_id);
            }
            return Poll::Ready(());
        }

        match timer.timer_id {
            None => {
                let timer_id = timer
                    .reactor
                    .insert_timer(timer.deadline, context.waker());
                timer.timer_id = Some(timer_id);
            }
            Some(timer_id) => timer.reactor.update_timer(timer_id, context.waker()),
        }

        Poll::Pending
    }
}

/// Sleeps for `delay` before resolving.
pub fn sleep(delay: Duration) -> Sleep {
    Sleep::after(delay)
}

/// Sleeps until an absolute `deadline`.
pub fn sleep_until(deadline: Instant) -> Sleep {
    Sleep::until(deadline)
}

/// Races `future` against a deadline; `Err(Elapsed)` wins on timeout.
pub fn timeout<F: Future>(delay: Duration, future: F) -> TimedOut<F> {
    TimedOut {
        future: Box::pin(future),
        sleep: Sleep::after(delay),
    }
}

/// The error produced when a [`timeout`] deadline expires first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Elapsed;

/// Future behind [`timeout`].
pub struct TimedOut<F> {
    future: Pin<Box<F>>,
    sleep: Sleep,
}

impl<F: Future> Future for TimedOut<F> {
    type Output = Result<F::Output, Elapsed>;

    fn poll(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Result<F::Output, Elapsed>> {
        let this = self.get_mut();

        if let Poll::Ready(output) = this.future.as_mut().poll(context) {
            return Poll::Ready(Ok(output));
        }

        if let Poll::Ready(()) = Pin::new(&mut this.sleep).poll(context) {
            return Poll::Ready(Err(Elapsed));
        }

        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::runtime::block_on;

    #[test]
    fn sleep_until_past_deadline() {
        let target = Instant::now() + Duration::from_millis(10);
        block_on(async {
            sleep_until(target).await;
        });
        assert!(Instant::now() >= target);
    }

    #[test]
    fn timeout_returns_fast_result() {
        let outcome = block_on(async {
            timeout(Duration::from_secs(5), async { 7u32 }).await
        });
        assert_eq!(outcome, Ok(7));
    }

    #[test]
    fn timeout_elapses_when_future_stalls() {
        let outcome = block_on(async {
            timeout(Duration::from_millis(10), std::future::pending::<u32>()).await
        });
        assert_eq!(outcome, Err(Elapsed));
    }
}
