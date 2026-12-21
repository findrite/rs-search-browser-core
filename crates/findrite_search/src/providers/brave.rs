//! Brave Search API, web results (BYOK, metered).
//!
//! Used only with the user's own subscription token; each request may
//! consume paid credits, so the registry runs it only after the user has
//! authorized metered use.

use async_trait::async_trait;
use findrite_research_core::filter::date_range;
use findrite_research_core::query::{Period, SearchKind, TimeFilter};
use serde::Deserialize;

use crate::http::{strip_html, ApiClient};
use crate::provider::*;

pub const ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

pub struct BraveProvider {
    info: ProviderInfo,
    client: ApiClient,
    endpoint: String,
    key: Option<String>,
}

impl BraveProvider {
    pub fn new(client: ApiClient, key: Option<String>) -> Self {
        Self {
            info: info(),
            client,
            endpoint: ENDPOINT.into(),
            key: key.filter(|k| !k.trim().is_empty()),
        }
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "brave",
        name: "Brave Search API",
        homepage: "https://brave.com/search/api/",
        terms_url: "https://api-dashboard.search.brave.com/app/documentation/web-search",
        kinds: vec![SearchKind::Web],
        access: AccessPolicy { key: KeyRequirement::Required, billing: Billing::Metered, keyless_needs_consent: false },
        native_filters: NativeFilters { time: true, language: true, region: true, paging: true, safe_search: true, domains: false },
        rate: RatePolicy { min_interval_ms: 1_000, max_concurrent: 1 },
        cache_ttl_secs: 3600,
        max_page_size: 20,
        notes: "General web index. Uses your own subscription token; each request may use paid credits. At most 10 pages of 20 results.",
    }
}

/// The `freshness` value for a time filter.
pub fn freshness(filter: &TimeFilter, today: findrite_research_core::time::Date) -> Option<String> {
    match filter {
        TimeFilter::Last { period } => Some(
            match period {
                Period::Day => "pd",
                Period::Week => "pw",
                Period::Month => "pm",
                Period::Year => "py",
            }
            .to_string(),
        ),
        between => {
            let (from, to) = date_range(between, today);
            let from = from.map(|d| d.iso()).unwrap_or_else(|| "1990-01-01".into());
            let to = to.unwrap_or(today).iso();
            Some(format!("{from}to{to}"))
        }
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    web: Option<Web>,
    #[serde(default)]
    query: Option<QueryInfo>,
}

#[derive(Deserialize)]
struct QueryInfo {
    #[serde(default)]
    more_results_available: bool,
}

#[derive(Deserialize)]
struct Web {
    #[serde(default)]
    results: Vec<WebResult>,
}

#[derive(Deserialize)]
struct WebResult {
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    page_age: Option<String>,
    #[serde(default)]
    thumbnail: Option<Thumb>,
}

#[derive(Deserialize)]
struct Thumb {
    #[serde(default)]
    src: Option<String>,
}

#[async_trait]
impl Provider for BraveProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        self.key.is_some()
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let Some(key) = &self.key else {
            return Err(ProviderFailure::new(
                "brave",
                FailureKind::Authentication,
                "Brave Search needs your subscription token",
            ));
        };
        if query.page > 10 {
            return Ok(ProviderPage::default());
        }
        let count = query.limit.clamp(1, self.info.max_page_size);
        let mut params = vec![
            ("q", query.text.clone()),
            ("count", count.to_string()),
            ("offset", (query.page - 1).min(9).to_string()),
            (
                "safesearch",
                if query.filters.safe_search {
                    "strict"
                } else {
                    "moderate"
                }
                .to_string(),
            ),
            ("text_decorations", "false".to_string()),
        ];
        let mut applied = vec!["paging".to_string(), "safe_search".to_string()];
        if let Some(f) = query
            .filters
            .time
            .as_ref()
            .and_then(|t| freshness(t, query.today))
        {
            params.push(("freshness", f));
            applied.push("time".into());
        }
        if let Some(lang) = query.filters.language.as_deref() {
            params.push(("search_lang", lang.to_ascii_lowercase()));
            applied.push("language".into());
        }
        if let Some(region) = query.filters.region.as_deref() {
            params.push(("country", region.to_ascii_uppercase()));
            applied.push("region".into());
        }
        let request = self
            .client
            .get(&self.endpoint)
            .query(&params)
            .header("X-Subscription-Token", key);
        let (_, body): (_, Response) = self.client.json("brave", request).await?;
        let items = body
            .web
            .map(|w| w.results)
            .unwrap_or_default()
            .into_iter()
            .map(|r| {
                let mut item = ProviderItem::new(
                    r.url,
                    strip_html(&r.title),
                    strip_html(r.description.as_deref().unwrap_or("")),
                    SearchKind::Web,
                );
                item.published = r.page_age;
                item.thumbnail = r.thumbnail.and_then(|t| t.src);
                item
            })
            .collect();
        Ok(ProviderPage {
            items,
            more: body
                .query
                .map(|q| q.more_results_available)
                .unwrap_or(false)
                && query.page < 10,
            applied_filters: applied,
            ..ProviderPage::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use findrite_research_core::time::Date;

    #[test]
    fn freshness_values() {
        let today = Date {
            year: 2026,
            month: 12,
            day: 21,
        };
        assert_eq!(
            freshness(
                &TimeFilter::Last {
                    period: Period::Week
                },
                today
            )
            .as_deref(),
            Some("pw")
        );
        assert_eq!(
            freshness(
                &TimeFilter::Between {
                    from: Some("2026-01-01".into()),
                    to: None
                },
                today
            )
            .as_deref(),
            Some("2026-01-01to2026-12-21")
        );
    }
}
