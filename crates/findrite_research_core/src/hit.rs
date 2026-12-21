//! The fused search result.
//!
//! Text in a hit (title, snippet) comes from the search provider. It is never
//! evidence: citations are made only from extracted document snapshots.

use serde::{Deserialize, Serialize};

use crate::query::SearchKind;

/// One provider's report of a URL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderHit {
    pub provider: String,
    /// 1-based position in that provider's list.
    pub position: u32,
    /// The query variant that found it.
    pub variant: String,
    /// The provider's own relevance score, when it reports one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relevance: Option<f64>,
}

/// One fused, deduplicated result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hit {
    /// Canonical, fetchable URL.
    pub url: String,
    /// The URL as the first provider reported it.
    pub original_url: String,
    pub host: String,
    pub title: String,
    /// Provider snippet. Not verified against the page.
    pub snippet: String,
    pub kind: SearchKind,
    /// Fused score, higher is better. Comparable only within one search.
    pub score: f64,
    /// 1-based rank after fusion and filtering.
    pub rank: u32,
    pub providers: Vec<ProviderHit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    /// Set when a time filter is active and the date could not be read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub date_unverified: bool,
    /// Full text supplied by a provider. Like the snippet, not evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_text: Option<String>,
}

impl Hit {
    /// Number of distinct providers that returned this URL.
    pub fn provider_count(&self) -> usize {
        let mut names: Vec<&str> = self.providers.iter().map(|p| p.provider.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        names.len()
    }
}
