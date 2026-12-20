//! The schedule tick: fires due schedules on its own, without anything else waking the session (the TS
//! `ScheduleModule` interval timer, `tickIntervalMs`).
//!
//! A [`ScheduleTicker`] thread sleeps until the earliest next fire time ([`SchedulesModule::next_fire`]) or until it
//! is woken (a committed schedule change, [`ScheduleTicker::wake`]), then runs [`SchedulesModule::tick`]. The next
//! fire time is derived from durable schedule fields, so a reopened ticker recomputes it: slots missed while no
//! worker ran are due at once and coalesce into one run of the latest slot (TS semantics). Each fire is admitted as a
//! task whose key is its slot (`schedule:<id>:<slot>`) after the slot is claimed durably, so a crash between firing
//! and delivery resumes the claimed slot with the same key and the slot runs exactly once.
//!
//! Time comes from a [`TickClock`]: [`SystemTickClock`] in the product, [`ManualTickClock`] in tests, which never
//! sleeps on real time (its waits end only when woken) so tests advance it and wake the ticker.

use crate::schedules::SchedulesModule;
use crate::tasks::TaskHost;
use crate::util::JsonExt;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use ultron_json::JsonValue;

/// After a tick that failed (a store write failed) or settled nothing, wait this long before trying again.
pub const RETRY_MS: i64 = 1000;

/// The ticker's time source.
pub trait TickClock: Send + Sync {
    /// Now, in ms on the schedules' clock.
    fn now(&self) -> i64;
    /// How long to block, at most, before `deadline` may have passed; `None` blocks until woken.
    fn wait_limit(&self, deadline: i64) -> Option<Duration>;
}

/// Wall-clock time; waits end at the deadline.
pub struct SystemTickClock;

impl TickClock for SystemTickClock {
    fn now(&self) -> i64 {
        (crate::util::system_clock())()
    }

    fn wait_limit(&self, deadline: i64) -> Option<Duration> {
        Some(Duration::from_millis(
            deadline.saturating_sub(self.now()).max(0) as u64,
        ))
    }
}

/// A clock that moves only when told to; a ticker on it waits until woken.
pub struct ManualTickClock {
    now: AtomicI64,
}

impl ManualTickClock {
    pub fn new(now: i64) -> Arc<ManualTickClock> {
        Arc::new(ManualTickClock {
            now: AtomicI64::new(now),
        })
    }

    pub fn set(&self, now: i64) {
        self.now.store(now, Ordering::SeqCst);
    }

    pub fn advance(&self, ms: i64) -> i64 {
        self.now.fetch_add(ms, Ordering::SeqCst) + ms
    }

    /// This clock as the schedules module's clock.
    pub fn as_clock(self: &Arc<Self>) -> crate::util::Clock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

impl TickClock for ManualTickClock {
    fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn wait_limit(&self, _deadline: i64) -> Option<Duration> {
        None
    }
}

/// Observes every tick's report (`{fired, failed}`) or error.
pub type TickObserver = Arc<dyn Fn(&Result<JsonValue, String>) + Send + Sync>;

#[derive(Default)]
struct Flags {
    woken: bool,
    closed: bool,
}

struct Shared {
    flags: Mutex<Flags>,
    bell: Condvar,
}

impl Shared {
    fn wake(&self) {
        jsrt::sync::lock(&self.flags).woken = true;
        self.bell.notify_all();
    }
}

pub struct ScheduleTicker {
    shared: Arc<Shared>,
    module: Arc<SchedulesModule>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl ScheduleTicker {
    /// Starts the tick thread over `module` (already started on `host`), admitting firings through `host`.
    /// `observer` sees each tick's report.
    pub fn start(
        module: Arc<SchedulesModule>,
        host: Arc<dyn TaskHost>,
        clock: Arc<dyn TickClock>,
        observer: Option<TickObserver>,
    ) -> ScheduleTicker {
        let shared = Arc::new(Shared {
            flags: Mutex::default(),
            bell: Condvar::new(),
        });
        let waker = shared.clone();
        module.on_change(Some(Arc::new(move || waker.wake())));
        let (thread_shared, thread_module) = (shared.clone(), module.clone());
        let thread = std::thread::Builder::new()
            .name("ultron-schedule-tick".into())
            .spawn(move || {
                run(
                    &thread_shared,
                    &thread_module,
                    host.as_ref(),
                    clock.as_ref(),
                    observer,
                )
            })
            .ok();
        ScheduleTicker {
            shared,
            module,
            thread: Mutex::new(thread),
        }
    }

    /// Re-read the next fire time now (the clock moved, or something outside the module changed).
    pub fn wake(&self) {
        self.shared.wake();
    }

    /// Stops the ticker and waits for its thread; a tick in progress finishes first. Idempotent.
    pub fn close(&self) {
        jsrt::sync::lock(&self.shared.flags).closed = true;
        self.shared.bell.notify_all();
        self.module.on_change(None);
        let thread = jsrt::sync::lock(&self.thread).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

impl Drop for ScheduleTicker {
    fn drop(&mut self) {
        self.close();
    }
}

enum TickStep {
    Continue,
    Wait(Option<i64>),
}

fn step_tick(
    module: &SchedulesModule,
    host: &dyn TaskHost,
    clock: &dyn TickClock,
    observer: &Option<TickObserver>,
) -> TickStep {
    match module.next_fire() {
        Ok(Some(next)) if next <= clock.now() => {
            let report = module.tick(host);
            let settled = report.as_ref().is_ok_and(|report| {
                ["fired", "failed"].iter().any(|key| {
                    report
                        .at(key)
                        .as_array()
                        .is_some_and(|items| !items.is_empty())
                })
            });
            if let Some(observer) = observer {
                observer(&report);
            }
            if settled {
                TickStep::Continue
            } else {
                TickStep::Wait(Some(clock.now().saturating_add(RETRY_MS)))
            }
        }
        Ok(next) => TickStep::Wait(next),
        Err(_) => TickStep::Wait(Some(clock.now().saturating_add(RETRY_MS))),
    }
}

fn wait_once<'a>(
    shared: &Shared,
    flags: std::sync::MutexGuard<'a, Flags>,
    limit: Option<Duration>,
) -> std::sync::MutexGuard<'a, Flags> {
    match limit {
        None => shared
            .bell
            .wait(flags)
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Some(limit) => shared
            .bell
            .wait_timeout(flags, limit)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0,
    }
}

fn wait_for_deadline(shared: &Shared, clock: &dyn TickClock, deadline: Option<i64>) {
    let mut flags = jsrt::sync::lock(&shared.flags);
    while !flags.woken && !flags.closed {
        let limit = deadline.and_then(|deadline| clock.wait_limit(deadline));
        if limit.is_some_and(|duration| duration.is_zero()) {
            break;
        }
        flags = wait_once(shared, flags, limit);
    }
    flags.woken = false;
}

fn run(
    shared: &Shared,
    module: &SchedulesModule,
    host: &dyn TaskHost,
    clock: &dyn TickClock,
    observer: Option<TickObserver>,
) {
    loop {
        if jsrt::sync::lock(&shared.flags).closed {
            return;
        }
        if let TickStep::Wait(deadline) = step_tick(module, host, clock, &observer) {
            wait_for_deadline(shared, clock, deadline);
        }
    }
}
