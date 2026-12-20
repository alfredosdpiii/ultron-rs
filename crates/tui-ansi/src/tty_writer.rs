//! Off-thread terminal output pump over any `Write`: enqueueing never blocks on slow
//! terminals, while a background thread drains in bounded chunks and tracks pending bytes.

use std::io::{self, ErrorKind, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Largest single write handed to the terminal.
pub const MAX_TTY_WRITE_CHUNK_BYTES: usize = 16 * 1024;
/// Backlog threshold above which a render loop may defer the next frame.
pub const MAX_PENDING_OUTPUT_BYTES: usize = 256 * 1024;

struct Inner {
    back: Mutex<Vec<u8>>,
    pending: AtomicUsize,
    cv: Condvar,
    stop: AtomicBool,
    dead: AtomicBool,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Vec<u8>> {
        jsrt::sync::lock(&self.back)
    }
}

/// Write `buf` in chunks of at most [`MAX_TTY_WRITE_CHUNK_BYTES`], reporting each completed
/// chunk. Retries `Interrupted` and backs off briefly on `WouldBlock`.
pub fn write_all_chunked(
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
    buf: &[u8],
    mut on_progress: impl FnMut(usize),
) -> io::Result<()> {
    let mut off = 0;
    while off < buf.len() {
        let end = (off + MAX_TTY_WRITE_CHUNK_BYTES).min(buf.len());
        match write(&buf[off..end]) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(written) => {
                off += written;
                on_progress(written);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn flush_front<W: Write>(out: &mut W, inner: &Inner, front: &[u8]) {
    let mut written = 0;
    let result = write_all_chunked(
        |chunk| {
            let count = out.write(chunk)?;
            out.flush()?;
            Ok(count)
        },
        front,
        |count| {
            written += count;
            inner.pending.fetch_sub(count, Ordering::AcqRel);
        },
    );
    if result.is_err() {
        let mut back = inner.lock();
        let dropped = back.len() + (front.len() - written);
        back.clear();
        inner.pending.fetch_sub(dropped, Ordering::AcqRel);
        inner.dead.store(true, Ordering::Release);
    }
}

fn take_next_batch(inner: &Inner, front: &mut Vec<u8>) -> bool {
    let mut back = inner.lock();
    while back.is_empty() {
        if inner.stop.load(Ordering::Acquire) {
            return false;
        }
        back = inner
            .cv
            .wait(back)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    std::mem::swap(&mut *back, front);
    true
}

fn pump<W: Write>(mut out: W, inner: &Inner) {
    let mut front = Vec::new();
    while take_next_batch(inner, &mut front) {
        if inner.dead.load(Ordering::Acquire) {
            inner.pending.fetch_sub(front.len(), Ordering::AcqRel);
        } else {
            flush_front(&mut out, inner, &front);
        }
        front.clear();
        inner.cv.notify_all();
    }
}

/// Dedicated writer thread for one terminal output stream.
pub struct TtyWriter {
    inner: Arc<Inner>,
    thread: Option<JoinHandle<()>>,
}

impl TtyWriter {
    pub fn new<W: Write + Send + 'static>(out: W) -> io::Result<Self> {
        let inner = Arc::new(Inner {
            back: Mutex::new(Vec::new()),
            pending: AtomicUsize::new(0),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            dead: AtomicBool::new(false),
        });
        let pump_inner = Arc::clone(&inner);
        let thread = thread::Builder::new()
            .name("tty-writer".into())
            .spawn(move || pump(out, &pump_inner))?;
        Ok(Self {
            inner,
            thread: Some(thread),
        })
    }

    /// Writer over process stdout.
    pub fn stdout() -> io::Result<Self> {
        Self::new(io::stdout())
    }

    /// Enqueue UTF-8 output without blocking; returns bytes now pending.
    pub fn write(&self, data: &str) -> usize {
        self.write_bytes(data.as_bytes())
    }

    pub fn write_bytes(&self, data: &[u8]) -> usize {
        if data.is_empty() || self.dead() {
            return self.pending();
        }
        {
            let mut back = self.inner.lock();
            back.extend_from_slice(data);
            self.inner.pending.fetch_add(data.len(), Ordering::AcqRel);
        }
        self.inner.cv.notify_all();
        self.pending()
    }

    /// Bytes accepted but not yet written to the underlying sink.
    pub fn pending(&self) -> usize {
        self.inner.pending.load(Ordering::Acquire)
    }

    /// True once a write failed and queued output was discarded.
    pub fn dead(&self) -> bool {
        self.inner.dead.load(Ordering::Acquire)
    }

    /// Block until drained, dead, or `timeout`. Returns true when fully drained.
    pub fn flush_sync(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut back = self.inner.lock();
        while self.pending() > 0 && !self.dead() {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            back = self
                .inner
                .cv
                .wait_timeout(back, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        drop(back);
        self.pending() == 0
    }

    /// Flush (bounded), stop, and join the pump unless it is stuck in a blocked write.
    pub fn stop(&mut self, flush_timeout: Duration) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        let drained = self.flush_sync(flush_timeout);
        self.inner.stop.store(true, Ordering::Release);
        self.inner.cv.notify_all();
        if drained || self.dead() {
            let _ = thread.join();
        }
    }
}

impl Drop for TtyWriter {
    fn drop(&mut self) {
        self.stop(Duration::ZERO);
    }
}

/// Cloneable handle enqueueing into a shared [`TtyWriter`].
#[derive(Clone)]
pub struct TtyHandle(Arc<TtyWriter>);

impl TtyHandle {
    pub fn new(writer: TtyWriter) -> Self {
        Self(Arc::new(writer))
    }

    pub fn write(&self, data: &str) -> usize {
        self.0.write(data)
    }

    pub fn pending(&self) -> usize {
        self.0.pending()
    }

    pub fn dead(&self) -> bool {
        self.0.dead()
    }

    pub fn flush_sync(&self, timeout: Duration) -> bool {
        self.0.flush_sync(timeout)
    }
}
