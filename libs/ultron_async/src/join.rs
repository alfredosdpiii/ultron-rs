//! Concurrently awaited collections of futures.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

/// Polls every future each round, collecting outputs in input order.
///
/// Mirrors the `join_all` helper the agent loop uses for parallel tool
/// calls: no future is starved, and each is polled with the shared
/// waker so any single completion re-polls the whole group.
pub struct JoinAll<T> {
    slots: Vec<Slot<T>>,
}

struct Slot<T> {
    future: Pin<Box<dyn Future<Output = T> + Send>>,
    output: Option<T>,
}

/// Waits for every future in `futures`, returning their outputs.
pub fn join_all<I>(futures: I) -> JoinAll<<I::Item as Future>::Output>
where
    I: IntoIterator,
    I::Item: Future + Send + 'static,
    <I::Item as Future>::Output: Send,
{
    let slots = futures
        .into_iter()
        .map(|future| Slot {
            future: Box::pin(future),
            output: None,
        })
        .collect();

    JoinAll { slots }
}

// JoinAll holds every future behind a Pin<Box>, so moving the collection
// never moves pinned data; that makes an unconditional Unpin sound.
impl<T: Send> Unpin for JoinAll<T> {}

impl<T: Send> Future for JoinAll<T> {
    type Output = Vec<T>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Vec<T>> {
        let group = self.get_mut();
        let mut remaining = 0;

        for slot in group.slots.iter_mut() {
            if slot.output.is_some() {
                continue;
            }

            match slot.future.as_mut().poll(context) {
                Poll::Ready(output) => slot.output = Some(output),
                Poll::Pending => remaining += 1,
            }
        }

        if remaining > 0 {
            return Poll::Pending;
        }

        let outputs = group
            .slots
            .iter_mut()
            .map(|slot| slot.output.take().expect("output present when done"))
            .collect();

        Poll::Ready(outputs)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::runtime::block_on;
    use crate::time::sleep;

    #[test]
    fn join_all_collects_in_order() {
        let results = block_on(async {
            join_all((0..4).map(|step| async move { step * 2 })).await
        });
        assert_eq!(results, vec![0, 2, 4, 6]);
    }

    #[test]
    fn join_all_makes_progress_on_timers() {
        let results = block_on(async {
            let futures = (0..3).map(|step| async move {
                sleep(Duration::from_millis(5)).await;
                step + 1
            });

            join_all(futures).await
        });
        assert_eq!(results, vec![1, 2, 3]);
    }
}
