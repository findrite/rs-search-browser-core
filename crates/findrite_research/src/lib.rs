//! Findrite research sessions.
//!
//! A session holds queries, sources and their extraction state. The manager
//! ([`Research`]) is the authority on that state: it runs searches,
//! extracts sources with bounded concurrency, records every change in the
//! store and announces it as an event. Sessions survive restarts: work in
//! flight is paused and resumes on request.
//!
//! Storage, permissions, intelligence and knowledge are traits, so a host
//! can supply its own. The implementations here (filesystem store, default
//! permissions, extractive summaries, local knowledge store) are working
//! reference implementations.

pub mod events;
pub mod evidence;
pub mod intelligence;
pub mod jobs;
pub mod knowledge;
pub mod manager;
pub mod model;
pub mod permissions;
pub mod store;

pub use events::{Envelope, EventHub, ResearchEvent};
pub use intelligence::{
    ground, DraftParagraph, ExtractiveProvider, IntelligenceInfo, IntelligenceKind,
    IntelligenceProvider, IntelligenceSummary, SummaryParagraph, SummaryRequest,
};
pub use jobs::{JobInfo, JobKind, JobStatus};
pub use knowledge::{
    KnowledgeItem, KnowledgeSink, KnowledgeSummary, LocalKnowledgeStore, SaveOutcome, SaveRequest,
};
pub use manager::{Research, ResearchConfig, ResearchError, SaveResult};
pub use model::*;
pub use permissions::{DefaultPermissions, Permissions};
pub use store::{FsStore, GcReport, RetentionPolicy, Store, StoreError, StoreUsage};
