//! Unbounded MPSC and oneshot channels.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

/// Creates an unbounded multi-producer, single-consumer channel.
pub fn unbounded_channel<T>() -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            queue: VecDeque::new(),
            waker: None,
            senders: 1,
            closed: false,
        }),
    });

    (Sender { shared: Arc::clone(&shared) }, Receiver { shared })
}

struct State<T> {
    queue: VecDeque<T>,
    waker: Option<Waker>,
    senders: usize,
    closed: bool,
}

struct Shared<T> {
    state: Mutex<State<T>>,
}

impl<T> Shared<T> {
    fn send(&self, value: T) -> Result<(), T> {
        let mut state = self.state.lock().expect("channel state lock");

        if state.closed {
            return Err(value);
        }

        state.queue.push_back(value);
        let waker = state.waker.take();
        if let Some(waker) = waker {
            waker.wake();
        }

        Ok(())
    }

    fn close_sender(&self) {
        let mut state = self.state.lock().expect("channel state lock");

        state.senders -= 1;
        if state.senders == 0 {
            state.closed = true;
            let waker = state.waker.take();
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    fn recv(&self, waker: &Waker) -> Poll<Option<T>> {
        let mut state = self.state.lock().expect("channel state lock");

        if let Some(value) = state.queue.pop_front() {
            return Poll::Ready(Some(value));
        }

        if state.closed {
            return Poll::Ready(None);
        }

        state.waker = Some(waker.clone());
        Poll::Pending
    }
}

/// Sending half of an unbounded channel; cloneable for many producers.
pub struct Sender<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Sender<T> {
    /// Pushes a value; `Err` returns it when the receiver was dropped.
    pub fn send(&self, value: T) -> Result<(), T> {
        self.shared.send(value)
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Sender<T> {
        let mut state = self.shared.state.lock().expect("channel state lock");
        state.senders += 1;

        Sender {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        self.shared.close_sender();
    }
}

/// Receiving half of an unbounded channel.
pub struct Receiver<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Receiver<T> {
    /// Waits for the next value; `None` once all senders are gone and
    /// the queue is drained.
    pub fn recv(&self) -> Recv<'_, T> {
        Recv { receiver: self }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().expect("channel state lock");
        state.closed = true;
        state.queue.clear();
    }
}

/// Future behind [`Receiver::recv`].
pub struct Recv<'a, T> {
    receiver: &'a Receiver<T>,
}

impl<T> Future for Recv<'_, T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<T>> {
        self.receiver.shared.recv(context.waker())
    }
}

/// Creates a single-shot, single-producer, single-consumer channel.
pub fn oneshot_channel<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    let shared = Arc::new(OneShared {
        state: Mutex::new(OneState {
            value: None,
            waker: None,
        }),
    });

    (OneshotSender { shared: Arc::clone(&shared) }, OneshotReceiver { shared })
}

struct OneState<T> {
    value: Option<T>,
    waker: Option<Waker>,
}

struct OneShared<T> {
    state: Mutex<OneState<T>>,
}

/// Sending half of a oneshot channel.
pub struct OneshotSender<T> {
    shared: Arc<OneShared<T>>,
}

impl<T> OneshotSender<T> {
    /// Delivers the value once; `Err` returns it if the receiver is gone.
    pub fn send(self, value: T) -> Result<(), T> {
        let mut state = self.shared.state.lock().expect("oneshot state lock");

        if state.value.is_some() {
            return Err(value);
        }

        state.value = Some(value);
        let waker = state.waker.take();
        if let Some(waker) = waker {
            waker.wake();
        }

        Ok(())
    }
}

impl<T> Drop for OneshotSender<T> {
    fn drop(&mut self) {
        let mut state = self.shared.state.lock().expect("oneshot state lock");
        let waker = state.waker.take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Receiving half of a oneshot channel.
pub struct OneshotReceiver<T> {
    shared: Arc<OneShared<T>>,
}

impl<T> Future for OneshotReceiver<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<T>> {
        let mut state = self.shared.state.lock().expect("oneshot state lock");

        if let Some(value) = state.value.take() {
            return Poll::Ready(Some(value));
        }

        if Arc::strong_count(&self.shared) == 1 {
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
    fn mpsc_delivers_values_in_order() {
        let outcome = block_on(async {
            let (sender, receiver) = unbounded_channel::<u8>();
            for item in [1, 2, 3] {
                sender.send(item).expect("receiver alive");
            }
            drop(sender);

            let mut collected = Vec::new();
            while let Some(value) = receiver.recv().await {
                collected.push(value);
            }
            collected
        });
        assert_eq!(outcome, vec![1, 2, 3]);
    }

    #[test]
    fn mpsc_wakes_from_sleeping_sender() {
        let outcome = block_on(async {
            let (sender, receiver) = unbounded_channel::<u32>();
            crate::spawn(async move {
                crate::time::sleep(std::time::Duration::from_millis(5)).await;
                sender.send(9).expect("receiver alive");
            });

            receiver.recv().await
        });
        assert_eq!(outcome, Some(9));
    }

    #[test]
    fn sender_error_reports_dropped_receiver() {
        let (sender, receiver) = unbounded_channel::<u32>();
        drop(receiver);
        assert_eq!(sender.send(4), Err(4));
    }

    #[test]
    fn oneshot_delivers_exactly_once() {
        let outcome = block_on(async {
            let (sender, receiver) = oneshot_channel::<&'static str>();
            sender.send("payload").expect("receiver alive");
            receiver.await
        });
        assert_eq!(outcome, Some("payload"));
    }

    #[test]
    fn oneshot_none_when_sender_drops() {
        let outcome = block_on(async {
            let (sender, receiver) = oneshot_channel::<u32>();
            drop(sender);
            receiver.await
        });
        assert_eq!(outcome, None);
    }
}
