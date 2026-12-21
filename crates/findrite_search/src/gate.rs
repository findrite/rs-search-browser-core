//! Per-provider request spacing and concurrency.
//!
//! Some APIs set hard rules (arXiv: one request every three seconds, one
//! connection). A gate enforces them across every search in the process.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use crate::provider::RatePolicy;

#[derive(Debug)]
pub struct RateGate {
    slots: Arc<Semaphore>,
    next_start: Mutex<Instant>,
    interval: Duration,
}

impl RateGate {
    pub fn new(policy: RatePolicy) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(policy.max_concurrent.max(1))),
            next_start: Mutex::new(Instant::now()),
            interval: Duration::from_millis(policy.min_interval_ms),
        }
    }

    /// Waits for a slot and for the start time, returning the slot and the
    /// time spent waiting. Dropping the future while it waits gives nothing up.
    pub async fn acquire(&self) -> (OwnedSemaphorePermit, Duration) {
        let started = Instant::now();
        let permit = Arc::clone(&self.slots)
            .acquire_owned()
            .await
            .expect("the gate semaphore is never closed");
        let wait_until = {
            let mut next = self.next_start.lock().await;
            let now = Instant::now();
            let at = (*next).max(now);
            *next = at + self.interval;
            at
        };
        tokio::time::sleep_until(wait_until).await;
        (permit, started.elapsed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn starts_are_spaced_by_the_interval() {
        let gate = Arc::new(RateGate::new(RatePolicy {
            min_interval_ms: 3000,
            max_concurrent: 4,
        }));
        let t0 = Instant::now();
        let mut starts = Vec::new();
        for _ in 0..3 {
            let (_permit, _) = gate.acquire().await;
            starts.push(t0.elapsed().as_millis() / 1000);
        }
        assert_eq!(starts, [0, 3, 6]);
    }

    #[tokio::test(start_paused = true)]
    async fn concurrency_is_bounded() {
        let gate = Arc::new(RateGate::new(RatePolicy {
            min_interval_ms: 0,
            max_concurrent: 1,
        }));
        let (held, _) = gate.acquire().await;
        let g = Arc::clone(&gate);
        let waiter = tokio::spawn(async move { g.acquire().await.1 });
        tokio::time::sleep(Duration::from_secs(5)).await;
        drop(held);
        let waited = waiter.await.unwrap();
        assert!(waited >= Duration::from_secs(5));
    }
}
