//! Small `Future` combinators and an async notifier for `ultron_async` without external crates.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

/// Outcome of racing two futures.
pub enum Either<A, B> {
    First(A),
    Second(B),
}

struct Select2<A, B> {
    first: Pin<Box<A>>,
    second: Pin<Box<B>>,
}

impl<A: Future, B: Future> Future for Select2<A, B> {
    type Output = Either<A::Output, B::Output>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Poll::Ready(value) = this.first.as_mut().poll(context) {
            return Poll::Ready(Either::First(value));
        }
        if let Poll::Ready(value) = this.second.as_mut().poll(context) {
            return Poll::Ready(Either::Second(value));
        }
        Poll::Pending
    }
}

/// Races two futures, preferring `first` when both are ready simultaneously.
pub fn select2<A: Future, B: Future>(
    first: A,
    second: B,
) -> impl Future<Output = Either<A::Output, B::Output>> {
    Select2 {
        first: Box::pin(first),
        second: Box::pin(second),
    }
}

/// Outcome of racing three futures.
pub enum Either3<A, B, C> {
    First(A),
    Second(B),
    Third(C),
}

struct Select3<A, B, C> {
    first: Pin<Box<A>>,
    second: Pin<Box<B>>,
    third: Pin<Box<C>>,
}

impl<A: Future, B: Future, C: Future> Future for Select3<A, B, C> {
    type Output = Either3<A::Output, B::Output, C::Output>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Poll::Ready(value) = this.first.as_mut().poll(context) {
            return Poll::Ready(Either3::First(value));
        }
        if let Poll::Ready(value) = this.second.as_mut().poll(context) {
            return Poll::Ready(Either3::Second(value));
        }
        if let Poll::Ready(value) = this.third.as_mut().poll(context) {
            return Poll::Ready(Either3::Third(value));
        }
        Poll::Pending
    }
}

/// Races three futures in priority order.
pub fn select3<A: Future, B: Future, C: Future>(
    first: A,
    second: B,
    third: C,
) -> impl Future<Output = Either3<A::Output, B::Output, C::Output>> {
    Select3 {
        first: Box::pin(first),
        second: Box::pin(second),
        third: Box::pin(third),
    }
}

#[derive(Default)]
struct NotifyState {
    generation: u64,
    waiters: Vec<Waker>,
}

/// Generation-based async notifier (replacement for `tokio::sync::Notify`).
#[derive(Default)]
pub struct AsyncNotify {
    state: Mutex<NotifyState>,
}

impl AsyncNotify {
    pub fn snapshot(&self) -> u64 {
        jsrt::sync::lock(&self.state).generation
    }

    pub fn notify_one(&self) {
        let waiter = {
            let mut guard = jsrt::sync::lock(&self.state);
            guard.generation = guard.generation.wrapping_add(1);
            guard.waiters.pop()
        };
        if let Some(waker) = waiter {
            waker.wake();
        }
    }

    pub fn notified(&self, seen_generation: u64) -> Notified<'_> {
        Notified {
            notify: self,
            seen_generation,
        }
    }
}

pub struct Notified<'a> {
    notify: &'a AsyncNotify,
    seen_generation: u64,
}

impl Future for Notified<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        let mut guard = jsrt::sync::lock(&self.notify.state);
        if guard.generation != self.seen_generation {
            return Poll::Ready(());
        }
        guard.waiters.push(context.waker().clone());
        Poll::Pending
    }
}
