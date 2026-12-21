//! Findrite unified search.
//!
//! Authorized search APIs behind one contract, with consent and billing
//! gates, per-provider rate gates and circuit breakers, query expansion,
//! streaming, cancellation, caching, and rank fusion through the upstream
//! A3S Search aggregator.
//!
//! Policy, enforced in code:
//!
//! - Only official APIs are used. No consumer search-result page is scraped,
//!   and there is no anti-bot or proxy-rotation logic.
//! - Requests identify the client truthfully; no browser user agent.
//! - Metered providers run only with the user's own key and explicit
//!   authorization; keyless third-party modes run only after the user has
//!   acknowledged that queries leave the machine. All are off by default.
//! - Provider text is never treated as evidence.

pub mod cache;
pub mod gate;
pub mod http;
pub mod provider;
pub mod providers;
pub mod registry;
pub mod search;

pub use cache::{CacheStats, SearchCache};
pub use provider::{
    AccessPolicy, Billing, FailureKind, KeyRequirement, NativeFilters, Provider, ProviderFailure,
    ProviderInfo, ProviderItem, ProviderPage, ProviderQuery, RatePolicy,
};
pub use registry::{Eligibility, ProviderSettings, ProviderStatus, Registry, SearchSettings};
pub use search::{PageRun, ProviderSummary, SearchEngine, SearchEvent, SearchOutcome, Skipped};
pub use tokio_util::sync::CancellationToken;
