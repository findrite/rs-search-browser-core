//! Device-tier scheduling for the heavy BrowserOxide levels.
//!
//! BrowserOxide caps engine runs and open browsers process-wide and answers
//! "every slot is in use" when a cap is reached, after which the page is
//! read at a lower level. A research session reads many pages at once, so
//! this scheduler queues heavy reads explicitly instead: a read that is
//! expected to need level 2 or 3 waits for a slot sized to the same caps,
//! and the wait is reported. Static reads never wait.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use browser_oxide_universal::{Level, TierPolicy};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Debug, Clone, Copy, Serialize)]
pub struct SchedulerStats {
    pub engine_slots: usize,
    pub engine_in_use: usize,
    pub chromium_slots: usize,
    pub chromium_in_use: usize,
    pub waiting: usize,
}

#[derive(Debug)]
pub struct Scheduler {
    engine: Arc<Semaphore>,
    chromium: Arc<Semaphore>,
    engine_slots: usize,
    chromium_slots: usize,
    waiting: AtomicUsize,
}

/// A held slot. Released on drop.
#[derive(Debug)]
pub struct Slot {
    _permit: Option<OwnedSemaphorePermit>,
    pub level: Level,
}

impl Scheduler {
    pub fn new(policy: &TierPolicy) -> Self {
        Self {
            engine: Arc::new(Semaphore::new(policy.engine_pages.max(1))),
            chromium: Arc::new(Semaphore::new(policy.chromium_pages.max(1))),
            engine_slots: policy.engine_pages.max(1),
            chromium_slots: policy.chromium_pages.max(1),
            waiting: AtomicUsize::new(0),
        }
    }

    /// Whether a slot for `level` is free right now.
    pub fn would_wait(&self, level: Level) -> bool {
        match level {
            Level::Static => false,
            Level::Engine => self.engine.available_permits() == 0,
            Level::Chromium | Level::Vision => self.chromium.available_permits() == 0,
        }
    }

    /// Waits for a slot for `level`. Dropping the future gives up the place
    /// in the queue.
    pub async fn acquire(&self, level: Level) -> Slot {
        let semaphore = match level {
            Level::Static => {
                return Slot {
                    _permit: None,
                    level,
                }
            }
            Level::Engine => &self.engine,
            Level::Chromium | Level::Vision => &self.chromium,
        };
        self.waiting.fetch_add(1, Ordering::SeqCst);
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _waiting = Waiting(&self.waiting);
        let permit = Arc::clone(semaphore)
            .acquire_owned()
            .await
            .expect("the scheduler semaphores are never closed");
        Slot {
            _permit: Some(permit),
            level,
        }
    }

    pub fn stats(&self) -> SchedulerStats {
        SchedulerStats {
            engine_slots: self.engine_slots,
            engine_in_use: self.engine_slots - self.engine.available_permits(),
            chromium_slots: self.chromium_slots,
            chromium_in_use: self.chromium_slots - self.chromium.available_permits(),
            waiting: self.waiting.load(Ordering::SeqCst),
        }
    }
}

/// The level a read is expected to reach, from the static assessment, the
/// device policy and the levels this build has.
pub fn plan_level(
    recommended: Level,
    explicit: Option<Level>,
    policy: &TierPolicy,
    available: &[Level],
) -> Level {
    let (wanted, allowed) = match explicit {
        Some(level) => (level, policy.explicit_max_level),
        None => (recommended, policy.auto_max_level),
    };
    let has = |l: Level| available.contains(&l);
    let mut level = wanted.min(allowed);
    if level == Level::Vision && !has(Level::Vision) {
        level = Level::Chromium;
    }
    if level == Level::Chromium && !has(Level::Chromium) {
        level = if has(Level::Engine) {
            Level::Engine
        } else {
            Level::Static
        };
    }
    // Without the engine, a page that needs scripts falls through to Chromium
    // when the tier allows it (BrowserOxide does the same).
    if level == Level::Engine && !has(Level::Engine) {
        level = if has(Level::Chromium) && allowed >= Level::Chromium {
            Level::Chromium
        } else {
            Level::Static
        };
    }
    level
}

/// Whether a step's failure was BrowserOxide refusing for lack of a slot.
pub fn is_busy_detail(detail: &str) -> bool {
    detail.contains("slot is in use")
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_oxide_universal::DeviceTier;
    use std::time::Duration;

    #[test]
    fn planning_respects_tier_and_build() {
        let p4 = DeviceTier::Gb4.policy();
        let p16 = DeviceTier::Gb16.policy();
        let all = [Level::Static, Level::Engine, Level::Chromium];
        assert_eq!(
            plan_level(Level::Chromium, None, &p4, &all),
            Level::Engine,
            "4 GB never auto-launches a browser"
        );
        assert_eq!(
            plan_level(Level::Chromium, None, &p16, &all),
            Level::Chromium
        );
        assert_eq!(
            plan_level(Level::Engine, None, &p16, &[Level::Static, Level::Chromium]),
            Level::Chromium
        );
        assert_eq!(
            plan_level(Level::Engine, None, &p16, &[Level::Static]),
            Level::Static
        );
        assert_eq!(
            plan_level(Level::Static, Some(Level::Chromium), &p4, &all),
            Level::Chromium
        );
        assert_eq!(plan_level(Level::Static, None, &p16, &all), Level::Static);
    }

    #[tokio::test]
    async fn heavy_reads_queue_and_static_reads_never_wait() {
        let scheduler = Arc::new(Scheduler::new(&DeviceTier::Gb8.policy()));
        let held = scheduler.acquire(Level::Chromium).await;
        assert!(scheduler.would_wait(Level::Chromium));
        assert!(!scheduler.would_wait(Level::Static));
        let _static = scheduler.acquire(Level::Static).await;
        let s = Arc::clone(&scheduler);
        let waiter = tokio::spawn(async move { s.acquire(Level::Chromium).await.level });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(scheduler.stats().waiting, 1);
        assert_eq!(scheduler.stats().chromium_in_use, 1);
        drop(held);
        assert_eq!(waiter.await.unwrap(), Level::Chromium);
        assert_eq!(scheduler.stats().waiting, 0);
    }

    #[tokio::test]
    async fn cancelling_a_queued_read_gives_up_its_place() {
        let scheduler = Arc::new(Scheduler::new(&DeviceTier::Gb8.policy()));
        let _held = scheduler.acquire(Level::Engine).await;
        let s = Arc::clone(&scheduler);
        let waiter = tokio::spawn(async move { s.acquire(Level::Engine).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        waiter.abort();
        let _ = waiter.await;
        assert_eq!(scheduler.stats().waiting, 0);
    }
}
