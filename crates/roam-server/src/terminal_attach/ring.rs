use super::types::{
    DEFAULT_OUTPUT_MAX_BYTES_PER_WINDOW, DEFAULT_OUTPUT_WINDOW_MS, DEFAULT_SCROLLBACK_MAX_BYTES,
    DEFAULT_SCROLLBACK_MAX_CHUNKS, ScrollbackChunk,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Bounded scrollback ring with strictly monotonic sequence numbers (`InvScrollbackMonotonic`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrollbackRing {
    chunks: VecDeque<ScrollbackChunk>,
    total_bytes: usize,
    max_bytes: usize,
    max_chunks: usize,
    next_seq: u64,
    truncated_before_seq: u64,
}

impl Default for ScrollbackRing {
    fn default() -> Self {
        Self::new(DEFAULT_SCROLLBACK_MAX_BYTES, DEFAULT_SCROLLBACK_MAX_CHUNKS)
    }
}

impl ScrollbackRing {
    pub fn new(max_bytes: usize, max_chunks: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1024),
            max_chunks: max_chunks.max(8),
            next_seq: 1,
            truncated_before_seq: 0,
        }
    }

    pub fn head_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    pub fn truncated_before_seq(&self) -> u64 {
        self.truncated_before_seq
    }

    pub fn push(&mut self, data: String, ts_ms: u64) -> ScrollbackChunk {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let chunk = ScrollbackChunk { seq, data, ts_ms };
        self.total_bytes = self.total_bytes.saturating_add(chunk.data.len());
        self.chunks.push_back(chunk.clone());
        self.evict_overflow();
        chunk
    }

    pub fn read_after(&self, after_seq: u64, max_bytes: usize) -> (Vec<ScrollbackChunk>, bool, u64, u64) {
        let gap = after_seq < self.truncated_before_seq;
        let mut out = Vec::new();
        let mut bytes_used = 0usize;
        for chunk in &self.chunks {
            if chunk.seq <= after_seq {
                continue;
            }
            if !out.is_empty() && max_bytes > 0 && bytes_used.saturating_add(chunk.data.len()) > max_bytes {
                break;
            }
            bytes_used = bytes_used.saturating_add(chunk.data.len());
            out.push(chunk.clone());
        }
        (out, gap, self.truncated_before_seq, self.head_seq())
    }

    fn evict_overflow(&mut self) {
        while self.chunks.len() > self.max_chunks || (self.chunks.len() > 1 && self.total_bytes > self.max_bytes) {
            if let Some(evicted) = self.chunks.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.data.len());
                self.truncated_before_seq = self.truncated_before_seq.max(evicted.seq);
            } else {
                break;
            }
        }
    }
}

/// Sliding-window byte rate limiter to prevent output floods from OOMing or starving input echo.
#[derive(Debug, Clone)]
pub struct OutputRateLimiter {
    window_start_ms: u64,
    bytes_in_window: usize,
    window_ms: u64,
    max_bytes_per_window: usize,
    dropped_bytes: u64,
}

impl Default for OutputRateLimiter {
    fn default() -> Self {
        Self::new(DEFAULT_OUTPUT_WINDOW_MS, DEFAULT_OUTPUT_MAX_BYTES_PER_WINDOW)
    }
}

impl OutputRateLimiter {
    pub fn new(window_ms: u64, max_bytes_per_window: usize) -> Self {
        Self {
            window_start_ms: 0,
            bytes_in_window: 0,
            window_ms: window_ms.max(100),
            max_bytes_per_window: max_bytes_per_window.max(4096),
            dropped_bytes: 0,
        }
    }

    /// Returns `(allowed_slice_len, throttled)`.
    pub fn admit(&mut self, len: usize, now_ms: u64) -> (usize, bool) {
        if now_ms.saturating_sub(self.window_start_ms) >= self.window_ms {
            self.window_start_ms = now_ms;
            self.bytes_in_window = 0;
        }
        let remaining = self.max_bytes_per_window.saturating_sub(self.bytes_in_window);
        if len <= remaining {
            self.bytes_in_window = self.bytes_in_window.saturating_add(len);
            return (len, false);
        }
        self.bytes_in_window = self.max_bytes_per_window;
        self.dropped_bytes = self.dropped_bytes.saturating_add((len - remaining) as u64);
        (remaining, true)
    }

    pub fn dropped_bytes(&self) -> u64 {
        self.dropped_bytes
    }
}
