//! Per-source processing states.
//!
//! Each URL in a research session moves through these states on its own; one
//! source failing or being cancelled never changes another.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    /// Found by a search, a link or a crawl; nothing fetched yet.
    Discovered,
    /// Waiting for a fetch slot.
    Queued,
    Fetching,
    Extracting,
    /// Building the session's passage index for this snapshot.
    Indexing,
    /// A complete snapshot is stored.
    Ready,
    /// A snapshot is stored but something is known to be missing (for
    /// example a document format with no engine, or a degraded level).
    PartiallyExtracted,
    Failed,
    /// Held by the user; will not be scheduled until resumed.
    Paused,
    Cancelled,
    /// Promoted to permanent knowledge.
    Saved,
}

/// A transition that the state machine does not allow.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a source cannot move from {from:?} to {to:?}")]
pub struct TransitionError {
    pub from: SourceState,
    pub to: SourceState,
}

impl SourceState {
    /// Whether work is in progress for this source.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            SourceState::Queued
                | SourceState::Fetching
                | SourceState::Extracting
                | SourceState::Indexing
        )
    }

    /// Whether a snapshot can be read for this source.
    pub fn has_snapshot(self) -> bool {
        matches!(
            self,
            SourceState::Ready | SourceState::PartiallyExtracted | SourceState::Saved
        )
    }

    /// Whether processing has finished, successfully or not.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            SourceState::Ready
                | SourceState::PartiallyExtracted
                | SourceState::Failed
                | SourceState::Cancelled
                | SourceState::Saved
        )
    }

    /// Checks a transition. Re-entering the same state is allowed.
    pub fn transition(self, to: SourceState) -> Result<SourceState, TransitionError> {
        use SourceState::*;
        let ok = self == to
            || match (self, to) {
                // Scheduling and user holds.
                (Discovered | Paused | Failed | Cancelled, Queued) => true,
                (Discovered | Queued, Paused) => true,
                (Discovered | Queued | Fetching | Extracting | Indexing | Paused, Cancelled) => {
                    true
                }
                // The pipeline.
                (Queued, Fetching) => true,
                (Fetching, Extracting) => true,
                (Extracting, Indexing) => true,
                (Indexing, Ready | PartiallyExtracted) => true,
                // A cache hit skips straight to a stored snapshot.
                (Queued | Fetching, Ready | PartiallyExtracted) => true,
                (Queued | Fetching | Extracting | Indexing, Failed) => true,
                // An interrupted session returns in-flight work to the queue.
                (Fetching | Extracting | Indexing, Queued) => true,
                // Re-extraction of a stored source (for example at a higher level).
                (Ready | PartiallyExtracted, Queued) => true,
                // Saving.
                (Ready | PartiallyExtracted, Saved) => true,
                _ => false,
            };
        if ok {
            Ok(to)
        } else {
            Err(TransitionError { from: self, to })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SourceState::*;

    #[test]
    fn the_happy_path_is_allowed() {
        let mut s = Discovered;
        for next in [Queued, Fetching, Extracting, Indexing, Ready, Saved] {
            s = s.transition(next).unwrap();
        }
        assert_eq!(s, Saved);
    }

    #[test]
    fn invalid_moves_are_refused() {
        assert!(Discovered.transition(Ready).is_err());
        assert!(Saved.transition(Queued).is_err());
        assert!(Failed.transition(Ready).is_err());
        assert!(Ready.transition(Fetching).is_err());
    }

    #[test]
    fn holds_retries_and_recovery() {
        assert_eq!(Queued.transition(Paused), Ok(Paused));
        assert_eq!(Paused.transition(Queued), Ok(Queued));
        assert_eq!(Failed.transition(Queued), Ok(Queued));
        assert_eq!(Extracting.transition(Queued), Ok(Queued));
        assert_eq!(Fetching.transition(Cancelled), Ok(Cancelled));
        assert!(Fetching.is_active() && !Fetching.is_terminal());
        assert!(PartiallyExtracted.has_snapshot());
    }
}
