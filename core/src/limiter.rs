//! One shared bandwidth cap for every connection. 0 means unlimited.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

pub struct Limiter {
    rate: AtomicU64,
    /// When the bandwidth handed out so far will have been "paid for".
    next: Mutex<Option<Instant>>,
    changed: Notify,
}

impl Limiter {
    pub fn new(rate: u64) -> Self {
        Self { rate: AtomicU64::new(rate), next: Mutex::new(None), changed: Notify::new() }
    }

    pub fn set(&self, rate: u64) {
        if self.rate.swap(rate, Ordering::Relaxed) != rate {
            *self.next.lock().unwrap() = None;
            // Anyone waiting on the old rate continues immediately.
            self.changed.notify_waiters();
        }
    }

    pub async fn take(&self, bytes: usize) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let changed = self.changed.notified();
        let until = {
            let mut next = self.next.lock().unwrap();
            let now = Instant::now();
            let t = next.map_or(now, |n| n.max(now)) + Duration::from_secs_f64(bytes as f64 / rate as f64);
            *next = Some(t);
            t
        };
        tokio::select! {
            _ = tokio::time::sleep_until(until) => {}
            _ = changed => {}
        }
    }
}
