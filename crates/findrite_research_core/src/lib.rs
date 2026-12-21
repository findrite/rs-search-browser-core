//! Portable Findrite research types and algorithms.
//!
//! Everything here is deterministic and free of I/O, clocks and async
//! runtimes, so the same code runs natively, on mobile and in `wasm32`.
//! Native crates supply the network, storage and browser work:
//!
//! - [`query`]: the research query, its filters, normalisation and
//!   rule-based expansion.
//! - [`url`]: URL canonicalisation and domain matching.
//! - [`filter`]: filters applied to fused results after providers answer.
//! - [`hit`]: the fused search result shown to users.
//! - [`state`]: the per-source processing state machine.
//! - [`text`]: tokenising and sentence segmentation with byte offsets.
//! - [`evidence`]: passage ranking, extractive summaries and comparison.
//! - [`citation`]: citation anchors and their validation.
//! - [`ids`], [`time`]: content hashes, identifiers and timestamp formatting.

pub mod citation;
pub mod evidence;
pub mod filter;
pub mod hit;
pub mod ids;
pub mod query;
pub mod state;
pub mod text;
pub mod time;
pub mod url;

pub use citation::{Citation, CitationError, EvidenceKind, NodeText};
pub use evidence::{
    compare_sources, extractive_summary, Comparison, Passage, PassageIndex, ScoredPassage,
    SummaryOptions, SummarySentence, SummaryStatus, SummaryText,
};
pub use filter::{apply_filters, FilterReport};
pub use hit::{Hit, ProviderHit};
pub use query::{
    expand_query, normalize_query, Depth, ExpansionOptions, Filters, QueryVariant, ResearchQuery,
    SearchKind, TimeFilter,
};
pub use state::{SourceState, TransitionError};
pub use url::{canonicalize, domain_matches, CanonicalUrl, UrlError};
