//! GitHub repository search (REST `GET /search/repositories`).
//!
//! Keyless: 10 requests per minute; with a token: 30 per minute. Results
//! are capped by GitHub at 1,000 per query and queries at 256 characters.

use async_trait::async_trait;
use findrite_research_core::query::{Period, SearchKind, TimeFilter};
use findrite_research_core::time::Date;
use serde::Deserialize;

use crate::http::ApiClient;
use crate::provider::*;

pub const ENDPOINT: &str = "https://api.github.com/search/repositories";

pub struct GitHubProvider {
    info: ProviderInfo,
    client: ApiClient,
    endpoint: String,
    token: Option<String>,
}

impl GitHubProvider {
    pub fn new(client: ApiClient, token: Option<String>) -> Self {
        let mut info = info();
        if token.is_some() {
            info.rate.min_interval_ms = 2_000;
        }
        Self {
            info,
            client,
            endpoint: ENDPOINT.into(),
            token: token.filter(|t| !t.trim().is_empty()),
        }
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "github",
        name: "GitHub",
        homepage: "https://github.com/",
        terms_url: "https://docs.github.com/en/rest/search/search#search-repositories",
        kinds: vec![SearchKind::Code, SearchKind::Docs],
        access: AccessPolicy { key: KeyRequirement::Optional, billing: Billing::Free, keyless_needs_consent: false },
        native_filters: NativeFilters { time: true, paging: true, ..NativeFilters::default() },
        rate: RatePolicy { min_interval_ms: 6_000, max_concurrent: 1 },
        cache_ttl_secs: 3600,
        max_page_size: 100,
        notes: "Repositories only (code search needs a token and is not used). 10 searches per minute without a token, 30 with one.",
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    total_count: u64,
    #[serde(default)]
    items: Vec<Repo>,
}

#[derive(Deserialize)]
struct Repo {
    full_name: String,
    html_url: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    stargazers_count: u64,
    #[serde(default)]
    pushed_at: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    topics: Vec<String>,
}

fn date_string(d: Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year, d.month, d.day)
}

#[async_trait]
impl Provider for GitHubProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        self.token.is_some()
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let mut q = query.text.clone();
        let mut applied = vec!["paging".to_string()];
        match &query.filters.time {
            Some(TimeFilter::Last { period }) => {
                let days = match period {
                    Period::Day => 1,
                    Period::Week => 7,
                    Period::Month => 31,
                    Period::Year => 366,
                };
                let from =
                    Date::from_millis(((query.today.days() - days).max(0) as u64) * 86_400_000);
                q.push_str(&format!(" pushed:>={}", date_string(from)));
                applied.push("time".into());
            }
            Some(TimeFilter::Between { from, to }) => {
                let f = from
                    .as_deref()
                    .and_then(findrite_research_core::time::parse_date);
                let t = to
                    .as_deref()
                    .and_then(findrite_research_core::time::parse_date);
                match (f, t) {
                    (Some(f), Some(t)) => {
                        q.push_str(&format!(" pushed:{}..{}", date_string(f), date_string(t)))
                    }
                    (Some(f), None) => q.push_str(&format!(" pushed:>={}", date_string(f))),
                    (None, Some(t)) => q.push_str(&format!(" pushed:<={}", date_string(t))),
                    (None, None) => {}
                }
                applied.push("time".into());
            }
            None => {}
        }
        if q.chars().count() > 256 {
            return Err(ProviderFailure::new(
                "github",
                FailureKind::InvalidRequest,
                "GitHub accepts queries of at most 256 characters",
            ));
        }
        let per_page = query.limit.clamp(1, self.info.max_page_size);
        let mut request = self
            .client
            .get(&self.endpoint)
            .query(&[
                ("q", q.as_str()),
                ("per_page", &per_page.to_string()),
                ("page", &query.page.to_string()),
            ])
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        let (_, body): (_, Response) = self.client.json("github", request).await?;
        let fetched = (query.page as u64) * per_page as u64;
        let items = body
            .items
            .into_iter()
            .map(|r| {
                let mut snippet = r.description.unwrap_or_default();
                let mut facts = vec![format!("★ {}", r.stargazers_count)];
                if let Some(lang) = r.language {
                    facts.push(lang);
                }
                if !r.topics.is_empty() {
                    facts.push(
                        r.topics
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
                snippet = format!("{snippet} ({})", facts.join(" · "))
                    .trim()
                    .to_string();
                let mut item =
                    ProviderItem::new(r.html_url, r.full_name, snippet, SearchKind::Code);
                item.published = r.pushed_at;
                item
            })
            .collect();
        Ok(ProviderPage {
            items,
            total: Some(body.total_count),
            more: fetched < body.total_count.min(1000),
            applied_filters: applied,
            ..ProviderPage::default()
        })
    }
}
