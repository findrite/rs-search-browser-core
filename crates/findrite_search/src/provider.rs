//! The provider contract.
//!
//! A provider is one authorized search API. It declares what it serves, how
//! it may be accessed and which filters it applies natively; the registry
//! decides whether it may run, and the orchestrator runs it.

use async_trait::async_trait;
use findrite_research_core::query::{Filters, SearchKind};
use findrite_research_core::time::Date;
use serde::{Deserialize, Serialize};

/// Whether an API key is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyRequirement {
    /// The API is used without a key.
    None,
    /// A key raises limits but is not required.
    Optional,
    /// Requests fail without a key.
    Required,
}

/// What using the provider costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// No charge.
    Free,
    /// Free within a daily or monthly allowance tied to a key.
    FreeAllowance,
    /// Each request may consume paid credits.
    Metered,
}

/// How a provider may be accessed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessPolicy {
    pub key: KeyRequirement,
    pub billing: Billing,
    /// Keyless use sends queries to a commercial third party and needs the
    /// user's explicit acknowledgement before it is used.
    pub keyless_needs_consent: bool,
}

/// Filters a provider applies itself. The rest are enforced after fusion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeFilters {
    pub time: bool,
    pub language: bool,
    pub region: bool,
    pub domains: bool,
    pub paging: bool,
    pub safe_search: bool,
}

/// Request spacing the provider's terms require.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatePolicy {
    /// Minimum time between request starts, in milliseconds.
    pub min_interval_ms: u64,
    /// Requests in flight at once.
    pub max_concurrent: usize,
}

/// Static description of a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub homepage: &'static str,
    /// Terms or API documentation the integration follows.
    pub terms_url: &'static str,
    pub kinds: Vec<SearchKind>,
    pub access: AccessPolicy,
    pub native_filters: NativeFilters,
    pub rate: RatePolicy,
    /// How long a page of results may be reused.
    pub cache_ttl_secs: u64,
    /// Largest page size the API accepts.
    pub max_page_size: usize,
    /// Plain-language limitations shown to users.
    pub notes: &'static str,
}

/// One request to one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderQuery {
    pub text: String,
    pub kind: SearchKind,
    /// From 1.
    pub page: u32,
    pub limit: usize,
    pub filters: Filters,
    /// Today's date, for relative time filters.
    #[serde(skip)]
    pub today: Date,
}

/// One result as a provider reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderItem {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub kind: SearchKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    /// Provider relevance in 0..=1, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relevance: Option<f64>,
    /// Full text supplied by the provider (never treated as evidence).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_text: Option<String>,
}

impl ProviderItem {
    pub fn new(
        url: impl Into<String>,
        title: impl Into<String>,
        snippet: impl Into<String>,
        kind: SearchKind,
    ) -> Self {
        Self {
            url: url.into(),
            title: title.into(),
            snippet: snippet.into(),
            kind,
            published: None,
            thumbnail: None,
            favicon: None,
            relevance: None,
            full_text: None,
        }
    }
}

/// One page of results.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderPage {
    pub items: Vec<ProviderItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    /// Whether the provider says another page exists.
    pub more: bool,
    /// Filters the provider applied natively for this request.
    pub applied_filters: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Cost the provider reported, in US dollars.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Provider-defined credits the request consumed, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits_used: Option<f64>,
    /// Requests left in the provider's allowance, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_remaining: Option<i64>,
}

/// Why a provider request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Authentication,
    Quota,
    RateLimited,
    Unavailable,
    InvalidRequest,
    InvalidResponse,
    Transport,
    Timeout,
    Unsupported,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::Authentication => "authentication",
            FailureKind::Quota => "quota",
            FailureKind::RateLimited => "rate_limited",
            FailureKind::Unavailable => "unavailable",
            FailureKind::InvalidRequest => "invalid_request",
            FailureKind::InvalidResponse => "invalid_response",
            FailureKind::Transport => "transport",
            FailureKind::Timeout => "timeout",
            FailureKind::Unsupported => "unsupported",
        }
    }

    pub fn transient(self) -> bool {
        matches!(
            self,
            FailureKind::RateLimited
                | FailureKind::Unavailable
                | FailureKind::Transport
                | FailureKind::Timeout
        )
    }
}

/// A provider failure. Messages never contain credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{provider}: {kind:?}: {message}")]
pub struct ProviderFailure {
    pub provider: String,
    pub kind: FailureKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

impl ProviderFailure {
    pub fn new(provider: &str, kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            provider: provider.to_string(),
            kind,
            message: message.into(),
            retry_after_secs: None,
        }
    }
}

/// One authorized search API.
#[async_trait]
pub trait Provider: Send + Sync {
    fn info(&self) -> &ProviderInfo;

    /// Whether this instance holds a key.
    fn has_key(&self) -> bool;

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure>;
}
