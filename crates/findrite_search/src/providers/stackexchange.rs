//! Stack Exchange question search (API v2.3 `/search/advanced`).
//!
//! Keyless use has a small daily quota per IP address; an application key
//! (not a secret) raises it. When the API answers with `backoff`, no request
//! for the same method is made until it has passed, as the API requires.
//!
//! The official documentation pages could not be fetched while this was
//! written; parameters follow the published v2.3 API and are checked by the
//! opt-in live test.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use findrite_research_core::filter::date_range;
use findrite_research_core::query::SearchKind;
use serde::Deserialize;
use tokio::sync::Mutex;

use crate::http::{strip_html, ApiClient};
use crate::provider::*;

pub const ENDPOINT: &str = "https://api.stackexchange.com/2.3/search/advanced";

pub struct StackExchangeProvider {
    info: ProviderInfo,
    client: ApiClient,
    endpoint: String,
    key: Option<String>,
    site: String,
    not_before: Mutex<Option<Instant>>,
}

impl StackExchangeProvider {
    pub fn new(client: ApiClient, key: Option<String>) -> Self {
        Self {
            info: info(),
            client,
            endpoint: ENDPOINT.into(),
            key: key.filter(|k| !k.trim().is_empty()),
            site: "stackoverflow".into(),
            not_before: Mutex::new(None),
        }
    }

    pub fn with_site(mut self, site: impl Into<String>) -> Self {
        self.site = site.into();
        self
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "stackexchange",
        name: "Stack Exchange",
        homepage: "https://stackexchange.com/",
        terms_url: "https://api.stackexchange.com/docs/throttle",
        kinds: vec![SearchKind::Code, SearchKind::Docs],
        access: AccessPolicy { key: KeyRequirement::Optional, billing: Billing::Free, keyless_needs_consent: false },
        native_filters: NativeFilters { time: true, paging: true, ..NativeFilters::default() },
        rate: RatePolicy { min_interval_ms: 500, max_concurrent: 1 },
        cache_ttl_secs: 3 * 3600,
        max_page_size: 100,
        notes: "Questions on Stack Overflow. Without an app key the daily quota per IP address is small.",
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    items: Vec<Question>,
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    quota_remaining: Option<i64>,
    #[serde(default)]
    backoff: Option<u64>,
}

#[derive(Deserialize)]
struct Question {
    title: String,
    link: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    score: i64,
    #[serde(default)]
    answer_count: u64,
    #[serde(default)]
    is_answered: bool,
    #[serde(default)]
    creation_date: Option<i64>,
}

#[async_trait]
impl Provider for StackExchangeProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        self.key.is_some()
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        if let Some(at) = *self.not_before.lock().await {
            let now = Instant::now();
            if at > now {
                let mut f = ProviderFailure::new(
                    "stackexchange",
                    FailureKind::RateLimited,
                    "the API asked for a pause before the next request",
                );
                f.retry_after_secs = Some((at - now).as_secs().max(1));
                return Err(f);
            }
        }
        let per_page = query.limit.clamp(1, self.info.max_page_size);
        let mut params = vec![
            ("q", query.text.clone()),
            ("site", self.site.clone()),
            ("pagesize", per_page.to_string()),
            ("page", query.page.to_string()),
            ("order", "desc".to_string()),
            ("sort", "relevance".to_string()),
        ];
        let mut applied = vec!["paging".to_string()];
        if let Some(t) = &query.filters.time {
            let (from, to) = date_range(t, query.today);
            if let Some(f) = from {
                params.push(("fromdate", (f.days() * 86_400).to_string()));
            }
            if let Some(t) = to {
                params.push(("todate", (t.days() * 86_400 + 86_399).to_string()));
            }
            applied.push("time".into());
        }
        if let Some(key) = &self.key {
            params.push(("key", key.clone()));
        }
        let request = self.client.get(&self.endpoint).query(&params);
        let (_, body): (_, Response) = self.client.json("stackexchange", request).await?;
        if let Some(secs) = body.backoff {
            *self.not_before.lock().await =
                Some(Instant::now() + Duration::from_secs(secs.min(3600)));
        }
        let items =
            body.items
                .into_iter()
                .map(|q| {
                    let status = if q.is_answered {
                        "answered"
                    } else {
                        "unanswered"
                    };
                    let snippet = format!(
                        "Score {} · {} answers · {status}{}",
                        q.score,
                        q.answer_count,
                        if q.tags.is_empty() {
                            String::new()
                        } else {
                            format!(" · {}", q.tags.join(", "))
                        }
                    );
                    let mut item =
                        ProviderItem::new(q.link, strip_html(&q.title), snippet, SearchKind::Code);
                    item.published = q.creation_date.filter(|s| *s > 0).map(|s| {
                        findrite_research_core::time::rfc3339_from_millis(s as u64 * 1000)
                    });
                    item
                })
                .collect();
        Ok(ProviderPage {
            items,
            more: body.has_more,
            total: None,
            applied_filters: applied,
            quota_remaining: body.quota_remaining,
            ..ProviderPage::default()
        })
    }
}
