//! Exa search API (BYOK, metered).
//!
//! Used only with the user's own key and after the user has authorized
//! metered use. Highlights are requested (short, cheap); full text is not.
//! Exa has no page parameter, so later pages are reported as unsupported
//! instead of buying a larger result set.

use async_trait::async_trait;
use findrite_research_core::filter::date_range;
use findrite_research_core::query::SearchKind;
use serde::Deserialize;
use serde_json::json;

use crate::http::ApiClient;
use crate::provider::*;

pub const ENDPOINT: &str = "https://api.exa.ai/search";

pub struct ExaProvider {
    info: ProviderInfo,
    client: ApiClient,
    endpoint: String,
    key: Option<String>,
}

impl ExaProvider {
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
        id: "exa",
        name: "Exa",
        homepage: "https://exa.ai/",
        terms_url: "https://exa.ai/docs/reference/search",
        kinds: vec![SearchKind::Web, SearchKind::News, SearchKind::Academic],
        access: AccessPolicy {
            key: KeyRequirement::Required,
            billing: Billing::Metered,
            keyless_needs_consent: false,
        },
        native_filters: NativeFilters {
            time: true,
            domains: true,
            ..NativeFilters::default()
        },
        rate: RatePolicy {
            min_interval_ms: 250,
            max_concurrent: 2,
        },
        cache_ttl_secs: 3600,
        max_page_size: 25,
        notes: "Neural web search. Uses your own key; each request is billed. First page only.",
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    results: Vec<ExaResult>,
    #[serde(default)]
    cost_dollars: Option<Cost>,
}

#[derive(Deserialize)]
struct Cost {
    #[serde(default)]
    total: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExaResult {
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    published_date: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    highlights: Vec<String>,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    favicon: Option<String>,
}

#[async_trait]
impl Provider for ExaProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        self.key.is_some()
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let Some(key) = &self.key else {
            return Err(ProviderFailure::new(
                "exa",
                FailureKind::Authentication,
                "Exa needs your API key",
            ));
        };
        if query.page > 1 {
            return Err(ProviderFailure::new(
                "exa",
                FailureKind::Unsupported,
                "Exa returns one page per query",
            ));
        }
        let mut body = json!({
            "query": query.text,
            "numResults": query.limit.clamp(1, self.info.max_page_size),
            "type": "auto",
            "contents": { "highlights": { "maxCharacters": 600 } },
        });
        let mut applied = Vec::new();
        match query.kind {
            SearchKind::News => body["category"] = json!("news"),
            SearchKind::Academic => body["category"] = json!("publication"),
            _ => {}
        }
        if !query.filters.include_domains.is_empty() {
            body["includeDomains"] = json!(query.filters.include_domains);
            applied.push("include_domains".to_string());
        }
        if !query.filters.exclude_domains.is_empty() {
            body["excludeDomains"] = json!(query.filters.exclude_domains);
            applied.push("exclude_domains".to_string());
        }
        if let Some(t) = &query.filters.time {
            let (from, to) = date_range(t, query.today);
            if let Some(f) = from {
                body["startPublishedDate"] = json!(format!("{}T00:00:00Z", f.iso()));
            }
            if let Some(t) = to {
                body["endPublishedDate"] = json!(format!("{}T23:59:59Z", t.iso()));
            }
            applied.push("time".into());
        }
        let request = self
            .client
            .post(&self.endpoint)
            .header("x-api-key", key)
            .json(&body);
        let (_, response): (_, Response) = self.client.json("exa", request).await?;
        let items = response
            .results
            .into_iter()
            .map(|r| {
                let mut snippet = r.highlights.join(" … ");
                if let Some(author) = r.author.filter(|a| !a.is_empty()) {
                    snippet = format!("{author}. {snippet}");
                }
                let mut item =
                    ProviderItem::new(r.url.clone(), r.title.unwrap_or(r.url), snippet, query.kind);
                item.published = r.published_date;
                item.thumbnail = r.image;
                item.favicon = r.favicon;
                item
            })
            .collect();
        Ok(ProviderPage {
            items,
            more: false,
            applied_filters: applied,
            request_id: response.request_id,
            cost_usd: response.cost_dollars.and_then(|c| c.total),
            ..ProviderPage::default()
        })
    }
}
