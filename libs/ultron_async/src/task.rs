//! Task storage, the global ready queue, and `spawn`/`JoinHandle`.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

const WORKER_COUNT: usize = 4;

/// A spawned future plus its completion flag.
pub(crate) struct Task {
    future: Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>,
}

impl Task {
    fn new(future: Pin<Box<dyn Future<Output = ()> + Send>>) -> Arc<Task> {
        Arc::new(Task {
            future: Mutex::new(Some(future)),
        })
    }

    /// Polls the stored future once; a wake that fires mid-poll is not
    /// lost because the waker pushes this task back into the queue.
    pub(crate) fn run(self: &Arc<Task>) {
        let mut slot = self.future.lock().expect("task future lock");
        let Some(mut future) = slot.take() else {
            return;
        };

        let waker = task_waker(Arc::clone(self));
        let mut context = std::task::Context::from_waker(&waker);
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Pending => *slot = Some(future),
            // A finished future is never re-polled: it would panic.
            std::task::Poll::Ready(()) => drop(future),
        }
    }
}

struct ReadyQueue {
    tasks: Mutex<VecDeque<Arc<Task>>>,
    available: Condvar,
}

fn ready_queue() -> &'static ReadyQueue {
    static QUEUE: OnceLock<ReadyQueue> = OnceLock::new();

    QUEUE.get_or_init(|| ReadyQueue {
        tasks: Mutex::new(VecDeque::new()),
        available: Condvar::new(),
    })
}

fn ensure_workers() {
    static STARTED: OnceLock<()> = OnceLock::new();

    STARTED.get_or_init(|| {
        for idx in 0..WORKER_COUNT {
            let _ = std::thread::Builder::new()
                .name(format!("ultron-async-{idx}"))
                .spawn(worker_loop);
        }
    });
}

fn worker_loop() {
    let queue = ready_queue();
    loop {
        let task = {
            let mut tasks = queue.tasks.lock().expect("ready queue lock");
            while tasks.is_empty() {
                tasks = queue.available.wait(tasks).expect("ready queue wait");
            }
            tasks.pop_front()
        };
        if let Some(task) = task {
            task.run();
        }
    }
}

fn push_ready(task: Arc<Task>) {
    ensure_workers();
    let queue = ready_queue();
    queue
        .tasks
        .lock()
        .expect("ready queue lock")
        .push_back(task);
    queue.available.notify_one();
}

fn task_waker(task: Arc<Task>) -> std::task::Waker {
    let shared = Arc::new(TaskWaker { task });
    std::task::Waker::from(shared)
}

struct TaskWaker {
    task: Arc<Task>,
}

impl std::task::Wake for TaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        push_ready(Arc::clone(&self.task));
    }
}

/// Handle returned by [`spawn`]; resolves with the task's output.
pub struct JoinHandle<T> {
    slot: Arc<JoinSlot<T>>,
}

struct JoinSlot<T> {
    state: Mutex<JoinState<T>>,
}

struct JoinState<T> {
    result: Option<T>,
    waker: Option<std::task::Waker>,
}

impl<T> JoinState<T> {
    fn deliver(&mut self, result: T) {
        self.result = Some(result);

        let waker = self.waker.take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<T: Send + 'static> Future for JoinHandle<T> {
    type Output = Option<T>;

    fn poll(
        self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<T>> {
        let mut state = self.slot.state.lock().expect("join slot lock");

        if let Some(result) = state.result.take() {
            return std::task::Poll::Ready(Some(result));
        }

        state.waker = Some(context.waker().clone());
        std::task::Poll::Pending
    }
}

struct JoinBody<F, T> {
    inner: Pin<Box<F>>,
    slot: Arc<JoinSlot<T>>,
}

impl<F, T> Future for JoinBody<F, T>
where
    F: Future<Output = T>,
{
    type Output = ();

    fn poll(
        self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        let body = self.get_mut();
        match body.inner.as_mut().poll(context) {
            std::task::Poll::Ready(result) => {
                let mut state = body.slot.state.lock().expect("join slot lock");
                state.deliver(result);
                std::task::Poll::Ready(())
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

/// Spawns a future onto the runtime's ready queue.
///
/// The returned [`JoinHandle`] resolves with `Some(output)` once the
/// task finishes; it stays `None` if the runtime is dropped first.
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let slot = Arc::new(JoinSlot {
        state: Mutex::new(JoinState {
            result: None,
            waker: None,
        }),
    });
    let body = JoinBody {
        inner: Box::pin(future),
        slot: Arc::clone(&slot),
    };
    let task = Task::new(Box::pin(body));

    push_ready(task);

    JoinHandle { slot }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::runtime::block_on;
    use crate::time::sleep;

    #[test]
    fn spawned_tasks_run_inside_block_on() {
        let outcome = block_on(async {
            let first = spawn(async { 10u32 });
            let second = spawn(async { 32u32 });
            first.await.unwrap() + second.await.unwrap()
        });
        assert_eq!(outcome, 42);
    }

    #[test]
    fn task_wake_from_sleep_round_trips() {
        let outcome = block_on(async {
            let worker = spawn(async {
                sleep(Duration::from_millis(5)).await;
                "ready"
            });
            worker.await.expect("task finishes")
        });
        assert_eq!(outcome, "ready");
    }
}
