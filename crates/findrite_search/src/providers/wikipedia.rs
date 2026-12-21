//! Wikipedia, through A3S Search's own MediaWiki API engine.
//!
//! The upstream engine is reused unchanged; it is only given an HTTP client
//! that identifies Findrite as the Wikimedia User-Agent Policy requires
//! (the upstream default sends a browser user agent).

use a3s_search::engines::Wikipedia;
use a3s_search::{Engine, HttpFetcher, SearchQuery};
use async_trait::async_trait;
use findrite_research_core::query::SearchKind;

use crate::provider::*;

pub struct WikipediaProvider {
    info: ProviderInfo,
    client: reqwest::Client,
}

impl WikipediaProvider {
    pub fn new(user_agent: &str) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .user_agent(user_agent)
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            info: info(),
            client,
        })
    }
}

pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "wikipedia",
        name: "Wikipedia",
        homepage: "https://www.wikipedia.org/",
        terms_url: "https://foundation.wikimedia.org/wiki/Policy:Wikimedia_Foundation_User-Agent_Policy",
        kinds: vec![SearchKind::Encyclopedia, SearchKind::Web],
        access: AccessPolicy { key: KeyRequirement::None, billing: Billing::Free, keyless_needs_consent: false },
        native_filters: NativeFilters { language: true, paging: true, ..NativeFilters::default() },
        rate: RatePolicy { min_interval_ms: 200, max_concurrent: 2 },
        cache_ttl_secs: 6 * 3600,
        max_page_size: 10,
        notes: "Encyclopedia articles only. Ten results per page; the language filter picks the language edition.",
    }
}

#[async_trait]
impl Provider for WikipediaProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        false
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let mut engine =
            Wikipedia::with_http_fetcher(HttpFetcher::with_client(self.client.clone()));
        let mut applied = vec!["paging".to_string()];
        if let Some(lang) = query.filters.language.as_deref() {
            let edition: String = lang
                .split(['-', '_'])
                .next()
                .unwrap_or("en")
                .to_ascii_lowercase();
            if edition.len() >= 2
                && edition.len() <= 12
                && edition.chars().all(|c| c.is_ascii_lowercase() || c == '-')
            {
                engine = engine.with_language(edition);
                applied.push("language".into());
            }
        }
        let search_query = SearchQuery::new(query.text.clone()).with_page(query.page);
        let results = engine.search(&search_query).await.map_err(|e| {
            let kind = match e.kind() {
                "rate_limited" => FailureKind::RateLimited,
                "timeout" => FailureKind::Timeout,
                "parse" | "invalid_response" => FailureKind::InvalidResponse,
                _ if e.is_transient() => FailureKind::Unavailable,
                _ => FailureKind::Transport,
            };
            ProviderFailure::new("wikipedia", kind, e.to_string())
        })?;
        let more = results.len() >= 10;
        Ok(ProviderPage {
            items: results
                .into_iter()
                .take(query.limit)
                .map(|r| ProviderItem::new(r.url, r.title, r.content, SearchKind::Encyclopedia))
                .collect(),
            more,
            applied_filters: applied,
            ..ProviderPage::default()
        })
    }
}
