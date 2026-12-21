//! OpenAlex scholarly works search (`GET /works?search=`).
//!
//! Since 13 February 2026 OpenAlex requires a free API key, with a daily
//! allowance; this adapter is therefore off until a key is configured. The
//! key is sent as a bearer token, never in the URL.

use async_trait::async_trait;
use findrite_research_core::filter::date_range;
use findrite_research_core::query::SearchKind;
use serde::Deserialize;
use std::collections::BTreeMap;

use crate::http::ApiClient;
use crate::provider::*;

pub const ENDPOINT: &str = "https://api.openalex.org/works";

pub struct OpenAlexProvider {
    info: ProviderInfo,
    client: ApiClient,
    endpoint: String,
    key: Option<String>,
}

impl OpenAlexProvider {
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
        id: "openalex",
        name: "OpenAlex",
        homepage: "https://openalex.org/",
        terms_url: "https://developers.openalex.org/api-reference/authentication",
        kinds: vec![SearchKind::Academic],
        access: AccessPolicy { key: KeyRequirement::Required, billing: Billing::FreeAllowance, keyless_needs_consent: false },
        native_filters: NativeFilters { time: true, language: true, paging: true, ..NativeFilters::default() },
        rate: RatePolicy { min_interval_ms: 100, max_concurrent: 4 },
        cache_ttl_secs: 12 * 3600,
        max_page_size: 100,
        notes: "Scholarly works across disciplines. Needs a free OpenAlex API key, which carries a daily allowance.",
    }
}

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    meta: Option<Meta>,
    #[serde(default)]
    results: Vec<Work>,
}

#[derive(Deserialize)]
struct Meta {
    #[serde(default)]
    count: Option<u64>,
}

#[derive(Deserialize)]
struct Work {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    doi: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    publication_date: Option<String>,
    #[serde(default)]
    cited_by_count: Option<u64>,
    #[serde(default)]
    primary_location: Option<Location>,
    #[serde(default)]
    abstract_inverted_index: Option<BTreeMap<String, Vec<usize>>>,
}

#[derive(Deserialize)]
struct Location {
    #[serde(default)]
    landing_page_url: Option<String>,
    #[serde(default)]
    source: Option<Source>,
}

#[derive(Deserialize)]
struct Source {
    #[serde(default)]
    display_name: Option<String>,
}

/// Rebuilds abstract text from OpenAlex's inverted index.
pub fn rebuild_abstract(index: &BTreeMap<String, Vec<usize>>) -> String {
    let mut positions: Vec<(usize, &str)> = index
        .iter()
        .flat_map(|(word, at)| at.iter().map(move |p| (*p, word.as_str())))
        .collect();
    positions.sort_unstable();
    positions
        .into_iter()
        .map(|(_, w)| w)
        .collect::<Vec<_>>()
        .join(" ")
}

#[async_trait]
impl Provider for OpenAlexProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        self.key.is_some()
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let Some(key) = &self.key else {
            return Err(ProviderFailure::new(
                "openalex",
                FailureKind::Authentication,
                "OpenAlex needs an API key; add one in the provider settings",
            ));
        };
        let mut filters = Vec::new();
        let mut applied = vec!["paging".to_string()];
        if let Some(t) = &query.filters.time {
            let (from, to) = date_range(t, query.today);
            if let Some(f) = from {
                filters.push(format!("from_publication_date:{}", f.iso()));
            }
            if let Some(t) = to {
                filters.push(format!("to_publication_date:{}", t.iso()));
            }
            applied.push("time".into());
        }
        if let Some(lang) = query.filters.language.as_deref() {
            let code: String = lang
                .split(['-', '_'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if code.len() == 2 && code.chars().all(|c| c.is_ascii_lowercase()) {
                filters.push(format!("language:{code}"));
                applied.push("language".into());
            }
        }
        let per_page = query.limit.clamp(1, self.info.max_page_size);
        let mut params = vec![
            ("search", query.text.clone()),
            ("per-page", per_page.to_string()),
            ("page", query.page.to_string()),
        ];
        if !filters.is_empty() {
            params.push(("filter", filters.join(",")));
        }
        let request = self
            .client
            .get(&self.endpoint)
            .query(&params)
            .bearer_auth(key);
        let (_, body): (_, Response) = self.client.json("openalex", request).await?;
        let total = body.meta.and_then(|m| m.count);
        let items = body
            .results
            .into_iter()
            .filter_map(|w| {
                let landing = w
                    .primary_location
                    .as_ref()
                    .and_then(|l| l.landing_page_url.clone());
                let url = landing.or(w.doi.clone()).or(w.id.clone())?;
                let title = w.display_name.clone().unwrap_or_else(|| url.clone());
                let mut parts = Vec::new();
                if let Some(venue) = w
                    .primary_location
                    .as_ref()
                    .and_then(|l| l.source.as_ref())
                    .and_then(|s| s.display_name.clone())
                {
                    parts.push(venue);
                }
                if let Some(c) = w.cited_by_count {
                    parts.push(format!("cited by {c}"));
                }
                let mut snippet = w
                    .abstract_inverted_index
                    .as_ref()
                    .map(rebuild_abstract)
                    .unwrap_or_default();
                if snippet.chars().count() > 400 {
                    snippet = snippet.chars().take(400).collect::<String>() + "…";
                }
                if !parts.is_empty() {
                    snippet = format!("{} — {snippet}", parts.join(", "))
                        .trim_end_matches(" — ")
                        .to_string();
                }
                let mut item = ProviderItem::new(url, title, snippet, SearchKind::Academic);
                item.published = w.publication_date.clone();
                Some(item)
            })
            .collect::<Vec<_>>();
        let fetched = query.page as u64 * per_page as u64;
        Ok(ProviderPage {
            more: total.map(|t| fetched < t).unwrap_or(false),
            items,
            total,
            applied_filters: applied,
            ..ProviderPage::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuilds_abstracts_in_word_order() {
        let mut index = BTreeMap::new();
        index.insert("safety".to_string(), vec![2]);
        index.insert("Memory".to_string(), vec![0]);
        index.insert("without".to_string(), vec![1, 3]);
        assert_eq!(rebuild_abstract(&index), "Memory without safety without");
    }
}
