//! Tavily and AnySearch, through A3S Search's own provider implementations.
//!
//! Both offer a keyless mode that sends queries to a commercial third party.
//! The registry keeps them off until the user enables them explicitly, and
//! keyless use additionally needs the user's acknowledgement that queries
//! leave the machine. With a key, usage is metered and needs metered
//! authorization. Upstream code is used unchanged.

use a3s_search::providers::{
    AnySearchConfig, AnySearchProvider, CredentialSource, ProviderAuthentication,
    ProviderReadiness, ProviderRequest, SearchProvider, TavilyConfig, TavilyProvider,
};
use a3s_search::{ProviderErrorKind, SafeSearch, TimeRange};
use async_trait::async_trait;
use findrite_research_core::query::{Period, SearchKind, TimeFilter};

use crate::provider::*;

pub struct UpstreamProvider {
    info: ProviderInfo,
    inner: Box<dyn SearchProvider>,
}

impl UpstreamProvider {
    /// Tavily, keyless when `key` is `None`.
    pub fn tavily(key: Option<String>) -> Result<Self, String> {
        let credential = key
            .filter(|k| !k.trim().is_empty())
            .map(CredentialSource::value)
            .unwrap_or(CredentialSource::none());
        let config = TavilyConfig::new()
            .map_err(|e| e.to_string())?
            .with_api_key(credential)
            .with_project(CredentialSource::none());
        let inner = TavilyProvider::new(config).map_err(|e| e.to_string())?;
        Ok(Self {
            info: tavily_info(),
            inner: Box::new(inner),
        })
    }

    /// AnySearch, keyless when `key` is `None`.
    pub fn anysearch(key: Option<String>) -> Result<Self, String> {
        let credential = key
            .filter(|k| !k.trim().is_empty())
            .map(CredentialSource::value)
            .unwrap_or(CredentialSource::none());
        let config = AnySearchConfig::new()
            .map_err(|e| e.to_string())?
            .with_api_key(credential);
        let inner = AnySearchProvider::new(config).map_err(|e| e.to_string())?;
        Ok(Self {
            info: anysearch_info(),
            inner: Box::new(inner),
        })
    }
}

pub fn tavily_info() -> ProviderInfo {
    ProviderInfo {
        id: "tavily",
        name: "Tavily",
        homepage: "https://tavily.com/",
        terms_url: "https://docs.tavily.com/",
        kinds: vec![SearchKind::Web, SearchKind::News],
        access: AccessPolicy { key: KeyRequirement::Optional, billing: Billing::Metered, keyless_needs_consent: true },
        native_filters: NativeFilters { time: true, language: false, paging: false, safe_search: true, ..NativeFilters::default() },
        rate: RatePolicy { min_interval_ms: 500, max_concurrent: 2 },
        cache_ttl_secs: 3600,
        max_page_size: 10,
        notes: "Off by default. Sends your queries to Tavily. Keyless use needs your acknowledgement; with a key, requests use your credits.",
    }
}

pub fn anysearch_info() -> ProviderInfo {
    ProviderInfo {
        id: "anysearch",
        name: "AnySearch",
        homepage: "https://anysearch.com/",
        terms_url: "https://anysearch.com/",
        kinds: vec![SearchKind::Web],
        access: AccessPolicy { key: KeyRequirement::Optional, billing: Billing::Metered, keyless_needs_consent: true },
        native_filters: NativeFilters::default(),
        rate: RatePolicy { min_interval_ms: 500, max_concurrent: 2 },
        cache_ttl_secs: 3600,
        max_page_size: 10,
        notes: "Off by default. Sends your queries to AnySearch. Keyless use needs your acknowledgement; with a key, requests use your credits.",
    }
}

fn failure_kind(kind: ProviderErrorKind) -> FailureKind {
    match kind {
        ProviderErrorKind::InvalidRequest => FailureKind::InvalidRequest,
        ProviderErrorKind::Authentication | ProviderErrorKind::Permission => {
            FailureKind::Authentication
        }
        ProviderErrorKind::Quota => FailureKind::Quota,
        ProviderErrorKind::RateLimited => FailureKind::RateLimited,
        ProviderErrorKind::Unavailable => FailureKind::Unavailable,
        ProviderErrorKind::InvalidResponse => FailureKind::InvalidResponse,
        ProviderErrorKind::Transport => FailureKind::Transport,
        _ => FailureKind::Unavailable,
    }
}

#[async_trait]
impl Provider for UpstreamProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        matches!(
            self.inner.readiness(),
            ProviderReadiness::Ready {
                authentication: ProviderAuthentication::Authenticated
            }
        )
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let id = self.info.id;
        if query.page > 1 {
            return Err(ProviderFailure::new(
                id,
                FailureKind::Unsupported,
                "this provider returns one page per query",
            ));
        }
        let mut request = ProviderRequest::new(query.text.clone()).with_safe_search(
            if query.filters.safe_search {
                SafeSearch::Strict
            } else {
                SafeSearch::Off
            },
        );
        let mut applied = Vec::new();
        if let Some(TimeFilter::Last { period }) = &query.filters.time {
            if self.info.native_filters.time {
                request = request.with_time_range(match period {
                    Period::Day => TimeRange::Day,
                    Period::Week => TimeRange::Week,
                    Period::Month => TimeRange::Month,
                    Period::Year => TimeRange::Year,
                });
                applied.push("time".to_string());
            }
        }
        let response = self.inner.search(&request).await.map_err(|e| match e {
            a3s_search::SearchError::Provider(p) => {
                let mut f =
                    ProviderFailure::new(id, failure_kind(p.kind()), p.message().to_string());
                f.retry_after_secs = p.retry_after_seconds();
                f
            }
            other => ProviderFailure::new(
                id,
                if other.is_transient() {
                    FailureKind::Unavailable
                } else {
                    FailureKind::Transport
                },
                other.to_string(),
            ),
        })?;
        let credits = response.report.usage.as_ref().and_then(|u| u.credits);
        let items = response
            .results
            .into_iter()
            .take(query.limit)
            .map(|r| {
                let mut item = ProviderItem::new(r.url, r.title, r.snippet, query.kind);
                item.published = r.published_date;
                item.thumbnail = r.thumbnail;
                item.favicon = r.favicon;
                item.relevance = r.relevance_score;
                item.full_text = r.full_text;
                item
            })
            .collect();
        Ok(ProviderPage {
            items,
            total: response.report.total_results,
            more: false,
            applied_filters: applied,
            request_id: response.report.request_id,
            cost_usd: None,
            credits_used: credits,
            quota_remaining: None,
        })
    }
}
