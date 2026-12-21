//! Findrite web extraction.
//!
//! Each URL is fetched once through BrowserOxide's fetcher (truthful user
//! agent, robots.txt, per-host spacing, address guard, size cap). The body
//! is classified, then read by the matching engine:
//!
//! - HTML: BrowserOxide's resource-adaptive pipeline, with heavy levels
//!   queued against the device tier's slots ([`scheduler`]).
//! - PDF and Office: document adapters (features `pdf`, `office`).
//! - Plain text: split into paragraphs.
//! - Anything else: the bytes are kept and reported as such.
//!
//! The raw body is kept for every format. Nothing here parses HTML, lays
//! out pages or detects semantics itself: that is BrowserOxide's job.

pub mod classify;
pub mod crawl;
pub mod engines;
pub mod extractor;
pub mod html;
pub mod model;
pub mod scheduler;

pub use browser_oxide_universal::{DeviceTier, Level};
pub use crawl::{CrawlRequest, CrawlSummary, CrawledPage, MAX_CRAWL_PAGES};
pub use engines::{DocumentEngine, EngineLimits, EngineOutput};
pub use extractor::{ExtractError, ExtractOptions, ExtractProgress, Extractor, ExtractorConfig};
pub use model::*;
pub use scheduler::SchedulerStats;
