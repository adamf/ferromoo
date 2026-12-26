//! The queue between the world thread and the task that writes to a client.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use moo_core::world::{ConnOut, MAX_QUEUED_OUTPUT};
use tokio::sync::Notify;

#[derive(Debug, PartialEq)]
pub enum Out {
    Line(String),
    Raw(Vec<u8>),
    Echo(bool),
}
impl Out {
    fn len(&self) -> usize {
        match self {
            Out::Line(s) => s.len() + 2,
            Out::Raw(b) => b.len(),
            Out::Echo(_) => 0,
        }
    }
}

#[derive(Default)]
struct Inner {
    q: VecDeque<Out>,
    bytes: usize,
    lost: usize,
    closed: bool,
}

#[derive(Default)]
pub struct OutQueue {
    inner: Mutex<Inner>,
    ready: Notify,
    paused: AtomicBool,
    resumed: Notify,
    pub is_binary: AtomicBool,
}

impl OutQueue {
    fn push(&self, o: Out, flush: bool) -> bool {
        let mut i = self.inner.lock().unwrap();
        if i.closed {
            return true;
        }
        let n = o.len();
        if i.bytes > 0 && i.bytes + n > MAX_QUEUED_OUTPUT {
            if !flush {
                return false;
            }
            // Drop the oldest output, as LambdaMOO did for a slow client.
            while i.bytes > 0 && i.bytes + n > MAX_QUEUED_OUTPUT {
                let Some(old) = i.q.pop_front() else { break };
                i.bytes -= old.len();
                i.lost += 1;
            }
        }
        i.bytes += n;
        i.q.push_back(o);
        drop(i);
        self.ready.notify_one();
        true
    }
    pub fn try_next(&self) -> Option<Out> {
        let mut i = self.inner.lock().unwrap();
        if i.lost > 0 {
            let n = std::mem::take(&mut i.lost);
            let (s, have) = if n == 1 { ("", "has") } else { ("s", "have") };
            return Some(Out::Line(format!(
                ">> Network buffer overflow: {n} line{s} of output to you {have} been lost <<"
            )));
        }
        let o = i.q.pop_front()?;
        i.bytes -= o.len();
        Some(o)
    }
    pub fn is_closed(&self) -> bool {
        self.inner.lock().unwrap().closed
    }
    pub fn is_empty(&self) -> bool {
        self.inner.lock().unwrap().q.is_empty()
    }
    /// The next item, or `None` after the queue is closed and empty.
    /// Only one task can wait at a time.
    pub async fn next(&self) -> Option<Out> {
        loop {
            if let Some(o) = self.try_next() {
                return Some(o);
            }
            if self.is_closed() {
                return None;
            }
            self.ready.notified().await;
        }
    }
    /// Wait until there is something to read or the queue is closed.
    pub async fn wait(&self) {
        while self.is_empty() && !self.is_closed() {
            self.ready.notified().await;
        }
    }
    /// Wait while the world has too much input from this connection.
    pub async fn wait_resumed(&self) {
        loop {
            let n = self.resumed.notified();
            if !self.paused.load(Ordering::Acquire) || self.is_closed() {
                return;
            }
            n.await;
        }
    }
}

impl ConnOut for OutQueue {
    fn line(&self, s: &str, flush: bool) -> bool {
        self.push(Out::Line(s.into()), flush)
    }
    fn raw(&self, b: &[u8], flush: bool) -> bool {
        self.push(Out::Raw(b.into()), flush)
    }
    fn echo(&self, on: bool) {
        self.push(Out::Echo(on), true);
    }
    fn binary(&self, on: bool) {
        self.is_binary.store(on, Ordering::Release);
    }
    fn pause(&self, on: bool) {
        self.paused.store(on, Ordering::Release);
        self.resumed.notify_one();
    }
    fn close(&self) {
        self.inner.lock().unwrap().closed = true;
        self.ready.notify_one();
        self.resumed.notify_one();
    }
    fn buffered(&self) -> usize {
        self.inner.lock().unwrap().bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_full_queue_drops_the_oldest_lines() {
        let q = OutQueue::default();
        let long = "x".repeat(40_000);
        assert!(q.line(&long, false));
        assert!(!q.line(&long, false));
        assert!(q.line("b", false));
        assert!(q.line(&long, true));
        assert!(matches!(q.try_next(), Some(Out::Line(s)) if s.contains("1 line of output")));
        assert_eq!(q.try_next(), Some(Out::Line("b".into())));
    }
}
