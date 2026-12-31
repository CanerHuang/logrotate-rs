//! Hands lines from the logging threads to one background worker.
//!
//! The worker swaps the whole buffer out, so a line costs the caller one copy
//! under a short lock, and one system call can write many lines. There is no
//! timer: the worker starts as soon as there is something to do, and what
//! piles up meanwhile becomes the next batch.

use std::mem;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// Bytes that may wait to be written before callers have to wait.
const PUSH_BYTES: usize = 1 << 20;
/// Bytes that may wait to be forwarded, whatever the number of lines.
const OFFER_BYTES: usize = 4 << 20;

#[derive(Default)]
pub(crate) struct Batch {
    pub bytes: Vec<u8>,
    /// End of each line and its tag; only filled by [`Queue::offer`].
    pub ends: Vec<(usize, u8)>,
}

impl Batch {
    fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
        self.bytes.shrink_to(2 * PUSH_BYTES); // after a burst or a huge line
    }
}

#[derive(Default)]
struct State {
    batch: Batch,
    /// Pushes so far, those the worker has taken, and those it is done with.
    pushed: u64,
    taken: u64,
    done: u64,
    /// The worker sleeps and has to be woken.
    idle: bool,
    /// Threads waiting on `progress`.
    waiting: usize,
    closed: bool,
}

#[derive(Default)]
pub(crate) struct Queue {
    state: Mutex<State>,
    wake: Condvar,
    progress: Condvar,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, mut s: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        s.waiting += 1;
        s = self.progress.wait(s).unwrap_or_else(PoisonError::into_inner);
        s.waiting -= 1;
        s
    }

    fn pushed(&self, mut s: MutexGuard<'_, State>) {
        s.pushed += 1;
        let wake = mem::take(&mut s.idle);
        drop(s);
        if wake {
            self.wake.notify_one();
        }
    }

    /// Adds a line, waiting for space if the queue is full. Does nothing once
    /// the queue is closed.
    pub fn push(&self, line: &[u8]) {
        let mut s = self.lock();
        while s.batch.bytes.len() >= PUSH_BYTES && !s.closed {
            s = self.wait(s);
        }
        if s.closed {
            return;
        }
        s.batch.bytes.extend_from_slice(line);
        self.pushed(s);
    }

    /// Adds the tagged lines, or returns false if the queue is full.
    pub fn offer(&self, lines: &[(&[u8], u8)], max_lines: usize) -> bool {
        let mut s = self.lock();
        if s.closed {
            return true;
        }
        if s.batch.ends.len() + lines.len() > max_lines || s.batch.bytes.len() >= OFFER_BYTES {
            return false;
        }
        for &(line, tag) in lines {
            s.batch.bytes.extend_from_slice(line);
            let end = s.batch.bytes.len();
            s.batch.ends.push((end, tag));
        }
        self.pushed(s);
        true
    }

    /// For the worker: finishes the previous batch and swaps in the next one,
    /// waiting for it. Returns false when the queue is closed and empty.
    pub fn take(&self, batch: &mut Batch) -> bool {
        batch.clear();
        let mut s = self.lock();
        s.done = s.taken;
        if s.waiting > 0 {
            self.progress.notify_all();
        }
        while s.batch.bytes.is_empty() {
            if s.closed {
                return false;
            }
            s.idle = true;
            s = self.wake.wait(s).unwrap_or_else(PoisonError::into_inner);
        }
        s.idle = false;
        mem::swap(&mut s.batch, batch);
        s.taken = s.pushed;
        if s.waiting > 0 {
            self.progress.notify_all();
        }
        true
    }

    /// Waits until everything pushed so far has been handled.
    pub fn flush(&self) {
        let mut s = self.lock();
        let goal = s.pushed;
        while s.done < goal {
            s = self.wait(s);
        }
    }

    /// Refuses further lines; the worker still gets those already queued.
    pub fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_one();
        self.progress.notify_all();
    }
}
