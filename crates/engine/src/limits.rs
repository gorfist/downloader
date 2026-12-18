//! Speed limits (token buckets) and connection caps (gates).

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

/// A token bucket that callers pay *after* receiving data ("debt" style).
///
/// The bucket may go negative; the caller that drove it negative sleeps until
/// it is paid back. All segments of all downloads share the global bucket,
/// so the cap holds for the total, not per connection (SPD-3).
pub struct RateLimiter {
    rate: AtomicU64, // bytes/s, 0 = unlimited
    bucket: Mutex<Bucket>,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(rate: Option<u64>) -> Self {
        Self {
            rate: AtomicU64::new(rate.unwrap_or(0)),
            bucket: Mutex::new(Bucket {
                tokens: 0.0,
                last: Instant::now(),
            }),
        }
    }

    pub fn rate(&self) -> Option<u64> {
        match self.rate.load(Ordering::Relaxed) {
            0 => None,
            r => Some(r),
        }
    }

    pub fn set_rate(&self, rate: Option<u64>) {
        let new = rate.unwrap_or(0);
        if self.rate.swap(new, Ordering::Relaxed) != new {
            let mut b = self.bucket.lock().unwrap();
            b.tokens = 0.0;
            b.last = Instant::now();
        }
    }

    /// Account for `n` bytes; sleeps as needed to keep the average at the rate.
    pub async fn acquire(&self, n: u64) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 || n == 0 {
            return;
        }
        let wait = {
            let mut b = self.bucket.lock().unwrap();
            let now = Instant::now();
            let burst = (rate as f64 * 0.05).max(16.0 * 1024.0);
            let elapsed = now.duration_since(b.last).as_secs_f64();
            b.tokens = (b.tokens + elapsed * rate as f64).min(burst);
            b.last = now;
            b.tokens -= n as f64;
            if b.tokens >= 0.0 {
                0.0
            } else {
                -b.tokens / rate as f64
            }
        };
        if wait > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(wait.min(5.0))).await;
        }
    }

    /// Largest read that keeps the rate smooth.
    pub fn suggested_chunk(&self) -> Option<usize> {
        self.rate().map(|_| 16 * 1024)
    }
}

/// A counting gate with a limit that can change at run time (ENG-14, ENG-15).
pub struct Gate {
    limit: AtomicUsize,
    active: AtomicUsize,
    notify: Notify,
}

pub struct GatePermit {
    gate: Arc<Gate>,
}

impl Drop for GatePermit {
    fn drop(&mut self) {
        self.gate.active.fetch_sub(1, Ordering::SeqCst);
        self.gate.notify.notify_waiters();
    }
}

impl Gate {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit: AtomicUsize::new(limit.max(1)),
            active: AtomicUsize::new(0),
            notify: Notify::new(),
        })
    }

    pub fn limit(&self) -> usize {
        self.limit.load(Ordering::SeqCst)
    }

    pub fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    pub fn set_limit(&self, limit: usize) {
        self.limit.store(limit.max(1), Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn try_acquire(self: &Arc<Self>) -> Option<GatePermit> {
        let mut cur = self.active.load(Ordering::SeqCst);
        loop {
            if cur >= self.limit.load(Ordering::SeqCst) {
                return None;
            }
            match self
                .active
                .compare_exchange(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(GatePermit { gate: self.clone() }),
                Err(actual) => cur = actual,
            }
        }
    }

    pub async fn acquire(self: &Arc<Self>) -> GatePermit {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(p) = self.try_acquire() {
                return p;
            }
            notified.await;
        }
    }
}

/// Connection cap for one host, which backs off when the server pushes back.
pub struct HostGate {
    pub gate: Arc<Gate>,
    configured: AtomicUsize,
    reduced: AtomicUsize, // 0 = not reduced
    last_reduce: Mutex<Option<Instant>>,
}

impl HostGate {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            gate: Gate::new(limit),
            configured: AtomicUsize::new(limit.max(1)),
            reduced: AtomicUsize::new(0),
            last_reduce: Mutex::new(None),
        })
    }

    /// Apply a new configured limit (settings change). A back-off limit stays in force.
    pub fn configure(&self, limit: usize) {
        self.configured.store(limit.max(1), Ordering::SeqCst);
        let reduced = self.reduced.load(Ordering::SeqCst);
        let effective = if reduced > 0 {
            reduced.min(limit)
        } else {
            limit
        };
        self.gate.set_limit(effective);
    }

    /// The server refused a connection (429/503): halve the limit, at most
    /// once every two seconds so a burst of refusals counts once.
    pub fn back_off(&self) {
        let mut last = self.last_reduce.lock().unwrap();
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        *last = Some(Instant::now());
        let current = self.gate.limit();
        let new = (current / 2).max(1);
        self.reduced.store(new, Ordering::SeqCst);
        self.gate.set_limit(new);
        tracing::info!(from = current, to = new, "server limited connections; backing off");
    }

    /// Back-off limit, if the server forced one.
    pub fn reduced_limit(&self) -> Option<u32> {
        match self.reduced.load(Ordering::SeqCst) {
            0 => None,
            n => Some(n as u32),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gate_limits_and_releases() {
        let g = Gate::new(2);
        let a = g.acquire().await;
        let _b = g.acquire().await;
        assert!(g.try_acquire().is_none());
        let g2 = g.clone();
        let waiter = tokio::spawn(async move { g2.acquire().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        drop(a);
        let _c = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("waiter woke")
            .unwrap();
        assert_eq!(g.active(), 2);
    }

    #[tokio::test]
    async fn gate_limit_raise_wakes_waiters() {
        let g = Gate::new(1);
        let _a = g.acquire().await;
        let g2 = g.clone();
        let waiter = tokio::spawn(async move { g2.acquire().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        g.set_limit(2);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("woke on raise")
            .unwrap();
    }

    #[tokio::test]
    async fn host_gate_backs_off() {
        let h = HostGate::new(16);
        h.back_off();
        assert_eq!(h.gate.limit(), 8);
        h.back_off(); // within 2 s: ignored
        assert_eq!(h.gate.limit(), 8);
        assert_eq!(h.reduced_limit(), Some(8));
        h.configure(4);
        assert_eq!(h.gate.limit(), 4);
    }

    #[tokio::test]
    async fn limiter_holds_rate() {
        let l = RateLimiter::new(Some(1_000_000));
        let start = Instant::now();
        for _ in 0..50 {
            l.acquire(20_000).await; // 1 MB total
        }
        let secs = start.elapsed().as_secs_f64();
        assert!((0.9..1.2).contains(&secs), "took {secs}");
    }
}
