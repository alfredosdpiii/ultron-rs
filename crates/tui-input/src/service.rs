//! Worker thread fed jobs over a channel, keeping blocking work (such as clipboard round trips)
//! off the paint path.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

enum Msg<J> {
    Job(J),
    Stop,
}

/// Iterator over queued jobs; terminates on stop or when all senders are dropped.
pub struct Jobs<J> {
    rx: Receiver<Msg<J>>,
    stopped: bool,
}

impl<J> Jobs<J> {
    /// Return the next queued job without blocking (to coalesce bursts).
    pub fn try_next(&mut self) -> Option<J> {
        if self.stopped {
            return None;
        }
        match self.rx.try_recv() {
            Ok(Msg::Job(job)) => Some(job),
            Ok(Msg::Stop) => {
                self.stopped = true;
                None
            }
            Err(_) => None,
        }
    }
}

impl<J> Iterator for Jobs<J> {
    type Item = J;

    fn next(&mut self) -> Option<J> {
        if self.stopped {
            return None;
        }
        match self.rx.recv() {
            Ok(Msg::Job(job)) => Some(job),
            Ok(Msg::Stop) | Err(_) => {
                self.stopped = true;
                None
            }
        }
    }
}

/// Queues jobs for a [`ServiceThread`]; sends after shutdown are silently ignored.
pub struct JobSender<J>(Sender<Msg<J>>);

impl<J> Clone for JobSender<J> {
    fn clone(&self) -> Self {
        JobSender(self.0.clone())
    }
}

impl<J> JobSender<J> {
    pub fn send(&self, job: J) {
        let _ = self.0.send(Msg::Job(job));
    }
}

pub struct ServiceThread<J> {
    tx: JobSender<J>,
    worker: Option<JoinHandle<()>>,
}

impl<J: Send + 'static> ServiceThread<J> {
    pub fn spawn(name: &str, run: impl FnOnce(Jobs<J>) + Send + 'static) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || run(Jobs { rx, stopped: false }))?;
        Ok(ServiceThread {
            tx: JobSender(tx),
            worker: Some(worker),
        })
    }
}

impl<J> ServiceThread<J> {
    pub fn send(&self, job: J) {
        self.tx.send(job);
    }

    pub fn sender(&self) -> JobSender<J> {
        self.tx.clone()
    }

    /// Finish queued jobs, then stop and join the worker thread.
    pub fn shutdown(mut self) {
        let _ = self.tx.0.send(Msg::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl<J> Drop for ServiceThread<J> {
    fn drop(&mut self) {
        let _ = self.tx.0.send(Msg::Stop);
    }
}
