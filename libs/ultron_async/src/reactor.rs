//! Global epoll reactor for IO readiness, timers, and cross-thread wakes.

use std::collections::{BinaryHeap, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use linux_shim::{Epoll, EpollEvent, EventFd, Interest, TimerFd};

const WAKE_TOKEN: u64 = u64::MAX;
const TIMER_TOKEN: u64 = u64::MAX - 1;

/// Which half of a descriptor a future is waiting on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Direction {
    Read,
    Write,
}

#[derive(Default)]
struct Slot {
    ready: bool,
    waker: Option<Waker>,
}

#[derive(Default)]
struct Source {
    read: Slot,
    write: Slot,
    registered: bool,
}

struct TimerEntry {
    deadline: Instant,
    timer_id: u64,
}

impl Eq for TimerEntry {}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &TimerEntry) -> bool {
        self.deadline == other.deadline && self.timer_id == other.timer_id
    }
}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &TimerEntry) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &TimerEntry) -> std::cmp::Ordering {
        // BinaryHeap pops the greatest entry; ordering by reversed deadline
        // makes the earliest deadline pop first.
        other
            .deadline
            .cmp(&self.deadline)
            .then(other.timer_id.cmp(&self.timer_id))
    }
}

/// The process-wide reactor. Exactly one instance exists, shared by the
/// executor, async IO types, and cross-thread wakers.
pub struct Reactor {
    epoll: Epoll,
    wake: EventFd,
    timer: TimerFd,
    sources: Mutex<HashMap<i32, Source>>,
    due: Mutex<BinaryHeap<TimerEntry>>,
    timer_wakers: Mutex<HashMap<u64, Waker>>,
    live_timers: Mutex<HashSet<u64>>,
    next_timer_id: AtomicU64,
}

impl Reactor {
    /// Returns the shared reactor, creating it and starting its background
    /// dispatch thread on first use.
    pub fn shared() -> Arc<Reactor> {
        static SHARED: OnceLock<Arc<Reactor>> = OnceLock::new();

        SHARED
            .get_or_init(|| match Reactor::build() {
                Ok(reactor) => {
                    let reactor = Arc::new(reactor);
                    spawn_reactor_thread(Arc::clone(&reactor));
                    reactor
                }
                Err(error) => panic!("ultron_async reactor bootstrap failed: {error}"),
            })
            .clone()
    }

    fn build() -> std::io::Result<Reactor> {
        let epoll = Epoll::new()?;
        let wake = EventFd::new()?;
        let timer = TimerFd::new()?;

        epoll.add(
            wake.raw_handle(),
            WAKE_TOKEN,
            Interest { readable: true, writable: false },
        )?;
        epoll.add(
            timer.raw_handle(),
            TIMER_TOKEN,
            Interest { readable: true, writable: false },
        )?;

        Ok(Reactor {
            epoll,
            wake,
            timer,
            sources: Mutex::new(HashMap::new()),
            due: Mutex::new(BinaryHeap::new()),
            timer_wakers: Mutex::new(HashMap::new()),
            live_timers: Mutex::new(HashSet::new()),
            next_timer_id: AtomicU64::new(1),
        })
    }

    /// Wakes the executor from any thread; cheap when already awake.
    pub fn notify(&self) {
        // A failed notify (descriptor closed mid-test) is unrecoverable;
        // panic keeps that loud instead of silently losing wakes.
        self.wake.notify().expect("reactor wake eventfd write");
    }

    /// Starts tracking `handle` for readiness waits.
    pub fn register(&self, handle: i32) {
        self.sources
            .lock()
            .expect("reactor sources lock")
            .entry(handle)
            .or_default();
    }

    /// Stops tracking `handle` and removes it from the epoll set.
    pub fn unregister(&self, handle: i32) {
        self.sources
            .lock()
            .expect("reactor sources lock")
            .remove(&handle);
        self.remove_quietly(handle);
    }

    /// Consumes readiness for `handle`; returns `true` when ready now.
    /// Otherwise the waker is stored and the descriptor re-registered.
    pub fn poll_ready(
        &self,
        handle: i32,
        direction: Direction,
        waker: &Waker,
    ) -> bool {
        let mut sources = self.sources.lock().expect("reactor sources lock");
        let source = sources.entry(handle).or_default();

        let slot = match direction {
            Direction::Read => &mut source.read,
            Direction::Write => &mut source.write,
        };
        if slot.ready {
            slot.ready = false;
            slot.waker = None;
            return true;
        }

        slot.waker = Some(waker.clone());
        if !source.registered {
            let added = self.epoll.add(
                handle,
                handle as u64,
                Interest { readable: true, writable: true },
            );
            // ENOENT means the descriptor closed between register and
            // poll; the IO call that follows surfaces the real error.
            match added {
                Ok(()) => source.registered = true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("epoll add failed: {error}"),
            }
        }

        false
    }

    /// Blocks until IO is ready, a timer expires, or the executor is
    /// woken. `deadline` bounds the wait for pending timers.
    pub fn dispatch(&self, deadline: Option<Instant>) {
        if let Some(moment) = deadline
            && moment <= Instant::now()
        {
            self.fire_due_timers(Instant::now());
            return;
        }
        let timeout =
            deadline.map(|moment| moment.saturating_duration_since(Instant::now()));
        let mut events = Vec::with_capacity(32);

        let counted = match self.epoll.wait(&mut events, timeout) {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => return,
            Err(error) => panic!("epoll wait failed: {error}"),
        };

        for event in events.drain(..counted) {
            self.handle_event(event);
        }
        if deadline.is_some() {
            self.fire_due_timers(Instant::now());
        }
    }

    fn handle_event(&self, event: EpollEvent) {
        if event.token == WAKE_TOKEN {
            let _ = self.wake.drain();
            return;
        }

        if event.token == TIMER_TOKEN {
            let _ = self.timer.drain();
            self.fire_due_timers(Instant::now());
            return;
        }

        self.publish_source_event(event.token as i32, event.readable, event.writable);
    }

    fn publish_source_event(&self, handle: i32, readable: bool, writable: bool) {
        let (read_waker, write_waker) = {
            let mut sources = self.sources.lock().expect("reactor sources lock");
            let Some(source) = sources.get_mut(&handle) else {
                return;
            };

            let (read_waker, read_kept) = take_ready_waker(&mut source.read, readable);
            let (write_waker, write_kept) = take_ready_waker(&mut source.write, writable);
            if !read_kept && !write_kept {
                // Level-triggered epoll would keep reporting an unwatched
                // descriptor and spin the reactor; drop it until a future
                // polls again.
                source.registered = false;
                self.remove_quietly(handle);
            }
            (read_waker, write_waker)
        };

        if let Some(waker) = read_waker {
            waker.wake();
        }
        if let Some(waker) = write_waker {
            waker.wake();
        }
    }

    /// Removes a descriptor from the epoll set, tolerating one that was
    /// never registered; any other failure means the set disagreed with
    /// the sources map and must fail loudly.
    fn remove_quietly(&self, handle: i32) {
        if let Err(error) = self.epoll.remove(handle)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            panic!("epoll remove failed: {error}");
        }
    }

    fn drain_due_timer_wakers(&self, now: Instant) -> Vec<Waker> {
        let mut due = self.due.lock().expect("reactor due lock");
        let mut live = self.live_timers.lock().expect("live timers lock");
        let mut wakers = self.timer_wakers.lock().expect("timer wakers lock");
        let mut to_wake = Vec::new();

        while let Some(entry) = due.peek() {
            if entry.deadline > now {
                break;
            }
            let entry = due.pop().expect("peeked entry exists");
            if !live.remove(&entry.timer_id) {
                continue;
            }
            if let Some(waker) = wakers.remove(&entry.timer_id) {
                to_wake.push(waker);
            }
        }
        to_wake
    }

    fn fire_due_timers(&self, now: Instant) {
        let to_wake = self.drain_due_timer_wakers(now);
        self.refresh_timer();
        for waker in to_wake {
            waker.wake();
        }
    }

    /// Schedules a wake at `deadline`; returns the timer id for cancels.
    pub fn insert_timer(&self, deadline: Instant, waker: &Waker) -> u64 {
        let timer_id = self.next_timer_id.fetch_add(1, Ordering::Relaxed);

        self.live_timers
            .lock()
            .expect("live timers lock")
            .insert(timer_id);
        self.due.lock().expect("reactor due lock").push(TimerEntry { deadline, timer_id });
        self.timer_wakers
            .lock()
            .expect("timer wakers lock")
            .insert(timer_id, waker.clone());
        self.refresh_timer();

        timer_id
    }

    /// Cancels a timer scheduled by [`Reactor::insert_timer`].
    pub fn cancel_timer(&self, timer_id: u64) {
        self.live_timers
            .lock()
            .expect("live timers lock")
            .remove(&timer_id);
        self.timer_wakers
            .lock()
            .expect("timer wakers lock")
            .remove(&timer_id);
        self.refresh_timer();
    }

    /// Replaces the waker bound to a live timer after a re-poll.
    pub fn update_timer(&self, timer_id: u64, waker: &Waker) {
        let mut wakers = self.timer_wakers.lock().expect("timer wakers lock");
        if let Some(bound) = wakers.get_mut(&timer_id) {
            bound.clone_from(waker);
        }
    }

    /// The earliest pending live deadline, pruning any cancelled entries at the top.
    pub fn next_deadline(&self) -> Option<Instant> {
        let mut due = self.due.lock().expect("reactor due lock");
        let live = self.live_timers.lock().expect("live timers lock");
        while let Some(entry) = due.peek() {
            if live.contains(&entry.timer_id) {
                return Some(entry.deadline);
            }
            due.pop();
        }
        None
    }

    fn refresh_timer(&self) {
        let Some(earliest) = self.next_deadline() else {
            let _ = self.timer.arm(Duration::ZERO);
            return;
        };

        // Zero disarms timerfd; clamp already-due deadlines to 1ns so epoll wakes immediately.
        let delay = earliest
            .saturating_duration_since(Instant::now())
            .max(Duration::from_nanos(1));
        if let Err(error) = self.timer.arm(delay) {
            panic!("timerfd arm failed: {error}");
        }
    }
}

fn spawn_reactor_thread(reactor: Arc<Reactor>) {
    let _ = std::thread::Builder::new()
        .name("ultron-reactor".to_string())
        .spawn(move || loop {
            reactor.dispatch(reactor.next_deadline());
        });
}

fn take_ready_waker(slot: &mut Slot, ready: bool) -> (Option<Waker>, bool) {
    if !ready {
        return (None, slot.waker.is_some());
    }

    slot.ready = true;
    let waker = slot.waker.take();
    let had_waiter = waker.is_some();
    (waker, had_waiter)
}

/// Future resolving when `handle` is ready in the wanted direction.
pub struct Readiness {
    reactor: Arc<Reactor>,
    handle: i32,
    direction: Direction,
}

impl Readiness {
    /// Waits for `handle` to become readable or writable.
    pub fn new(handle: i32, direction: Direction) -> Readiness {
        Readiness {
            reactor: Reactor::shared(),
            handle,
            direction,
        }
    }
}

impl Future for Readiness {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if self.reactor.poll_ready(self.handle, self.direction, context.waker()) {
            return Poll::Ready(());
        }

        Poll::Pending
    }
}
