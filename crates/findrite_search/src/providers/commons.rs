//! Wikimedia Commons image search through the MediaWiki Action API
//! (`generator=search` over the File namespace with `prop=imageinfo`).

use std::collections::BTreeMap;

use async_trait::async_trait;
use findrite_research_core::query::SearchKind;
use serde::Deserialize;

use crate::http::{strip_html, ApiClient};
use crate::provider::*;

pub const ENDPOINT: &str = "https://commons.wikimedia.org/w/api.php";

pub struct CommonsProvider {
    info: ProviderInfo,
    client: ApiClient,
    endpoint: String,
}

impl CommonsProvider {
    pub fn new(client: ApiClient) -> Self {
        Self {
            info: info(),
            client,
            endpoint: ENDPOINT.into(),
        }
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "commons",
        name: "Wikimedia Commons",
        homepage: "https://commons.wikimedia.org/",
        terms_url: "https://www.mediawiki.org/wiki/API:Etiquette",
        kinds: vec![SearchKind::Images],
        access: AccessPolicy { key: KeyRequirement::None, billing: Billing::Free, keyless_needs_consent: false },
        native_filters: NativeFilters { paging: true, ..NativeFilters::default() },
        rate: RatePolicy { min_interval_ms: 200, max_concurrent: 2 },
        cache_ttl_secs: 6 * 3600,
        max_page_size: 50,
        notes: "Freely licensed media files. Each result links to the file's description page, which states its licence.",
    }
}

#[derive(Deserialize)]
struct Response {
    /// MediaWiki reports errors in a 200 answer.
    #[serde(default)]
    error: Option<ApiError>,
    #[serde(default)]
    query: Option<Query>,
    #[serde(rename = "continue", default)]
    cont: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ApiError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    info: String,
}

/// Maps a MediaWiki error code to a failure kind.
pub fn error_kind(code: &str) -> FailureKind {
    if code.contains("too-busy")
        || code == "maxlag"
        || code == "readonly"
        || code.contains("unavailable")
    {
        FailureKind::Unavailable
    } else if code.contains("ratelimit") {
        FailureKind::RateLimited
    } else if code.contains("permission") || code.contains("badtoken") || code.contains("blocked") {
        FailureKind::Authentication
    } else {
        FailureKind::InvalidRequest
    }
}

#[derive(Deserialize)]
struct Query {
    #[serde(default)]
    pages: BTreeMap<String, Page>,
}

#[derive(Deserialize)]
struct Page {
    title: String,
    #[serde(default)]
    index: u32,
    #[serde(default)]
    imageinfo: Vec<ImageInfo>,
}

#[derive(Deserialize)]
struct ImageInfo {
    #[serde(default)]
    thumburl: Option<String>,
    #[serde(default)]
    descriptionurl: Option<String>,
    #[serde(default)]
    extmetadata: BTreeMap<String, Meta>,
}

#[derive(Deserialize)]
struct Meta {
    value: serde_json::Value,
}

fn meta(info: &ImageInfo, key: &str) -> Option<String> {
    info.extmetadata
        .get(key)
        .map(|m| match &m.value {
            serde_json::Value::String(s) => strip_html(s),
            other => other.to_string(),
        })
        .filter(|s| !s.is_empty())
}

#[async_trait]
impl Provider for CommonsProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        false
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let limit = query.limit.clamp(1, self.info.max_page_size);
        let offset = (query.page.saturating_sub(1) as usize) * limit;
        let request = self.client.get(&self.endpoint).query(&[
            ("action", "query"),
            ("format", "json"),
            ("generator", "search"),
            ("gsrsearch", query.text.as_str()),
            ("gsrnamespace", "6"),
            ("gsrlimit", &limit.to_string()),
            ("gsroffset", &offset.to_string()),
            ("prop", "imageinfo"),
            ("iiprop", "url|extmetadata"),
            ("iiurlwidth", "320"),
            (
                "iiextmetadatafilter",
                "ImageDescription|DateTimeOriginal|LicenseShortName|Artist",
            ),
        ]);
        let (_, body): (_, Response) = self.client.json("commons", request).await?;
        if let Some(error) = body.error {
            return Err(ProviderFailure::new(
                "commons",
                error_kind(&error.code),
                format!("{}: {}", error.code, error.info),
            ));
        }
        let mut pages: Vec<Page> = body
            .query
            .map(|q| q.pages.into_values().collect())
            .unwrap_or_default();
        pages.sort_by_key(|p| p.index);
        let items = pages
            .into_iter()
            .filter_map(|p| {
                let ii = p.imageinfo.into_iter().next()?;
                let url = ii.descriptionurl.clone()?;
                let title = p.title.trim_start_matches("File:").to_string();
                let mut snippet = meta(&ii, "ImageDescription").unwrap_or_default();
                if let Some(licence) = meta(&ii, "LicenseShortName") {
                    snippet = format!("{snippet} [{licence}]").trim().to_string();
                }
                let mut item = ProviderItem::new(url, title, snippet, SearchKind::Images);
                item.thumbnail = ii.thumburl.clone();
                item.published = meta(&ii, "DateTimeOriginal");
                Some(item)
            })
            .collect();
        Ok(ProviderPage {
            items,
            more: body.cont.is_some(),
            applied_filters: vec!["paging".into()],
            ..ProviderPage::default()
        })
    }
}
