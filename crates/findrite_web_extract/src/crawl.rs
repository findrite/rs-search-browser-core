//! Site crawling through BrowserOxide's crawler (static reads, same-site,
//! robots.txt and host spacing honoured), with link discovery and
//! cancellation that keeps the pages already read.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use browser_oxide_crawl::{crawl, CrawlOptions, Outcome, Scope};
use findrite_research_core::url::canonicalize;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::extractor::Extractor;

/// Hard ceiling, whatever a caller asks for.
pub const MAX_CRAWL_PAGES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CrawlRequest {
    pub seed: String,
    pub max_pages: usize,
    pub max_depth: u32,
    /// `same_host`, `same_origin` or `path_prefix`.
    pub scope: String,
    /// Follow only pagination links (next page, page numbers).
    pub pagination_only: bool,
    /// Only URLs containing one of these.
    pub include: Vec<String>,
    /// Never URLs containing one of these.
    pub exclude: Vec<String>,
    pub time_budget_secs: u64,
}

impl Default for CrawlRequest {
    fn default() -> Self {
        Self {
            seed: String::new(),
            max_pages: 10,
            max_depth: 2,
            scope: "same_host".into(),
            pagination_only: false,
            include: Vec::new(),
            exclude: Vec::new(),
            time_budget_secs: 120,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawledPage {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    pub depth: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// `fetched`, `duplicate`, `skipped_robots`, `skipped_scope`,
    /// `not_html` or `failed`.
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub links_found: usize,
    pub bytes: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlSummary {
    pub seed: String,
    pub pages: Vec<CrawledPage>,
    /// Canonical URLs linked from the pages read, not yet read.
    pub discovered: Vec<String>,
    /// Why the crawl ended.
    pub stopped: String,
    pub cancelled: bool,
}

fn outcome_name(outcome: &Outcome) -> (&'static str, Option<String>) {
    match outcome {
        Outcome::Fetched => ("fetched", None),
        Outcome::Duplicate { of } => ("duplicate", Some(format!("same content as {of}"))),
        Outcome::SkippedRobots => ("skipped_robots", None),
        Outcome::SkippedScope => ("skipped_scope", None),
        Outcome::NotHtml => ("not_html", None),
        Outcome::Failed { kind, message } => ("failed", Some(format!("{kind}: {message}"))),
    }
}

impl Extractor {
    /// Crawls from `request.seed`. `on_page` is called as each page is read.
    pub async fn crawl(
        &self,
        request: &CrawlRequest,
        cancel: &CancellationToken,
        mut on_page: impl FnMut(&CrawledPage) + Send,
    ) -> CrawlSummary {
        let options = CrawlOptions {
            max_pages: request.max_pages.clamp(1, MAX_CRAWL_PAGES),
            max_depth: request.max_depth.min(5),
            scope: match request.scope.as_str() {
                "same_origin" => Scope::SameOrigin,
                "path_prefix" => Scope::PathPrefix,
                _ => Scope::SameHost,
            },
            follow_pagination_only: request.pagination_only,
            include: request.include.clone(),
            exclude: request.exclude.clone(),
            time_budget: Duration::from_secs(request.time_budget_secs.clamp(5, 1800)),
            ..CrawlOptions::default()
        };
        let pages: Arc<Mutex<Vec<CrawledPage>>> = Arc::default();
        let discovered: Arc<Mutex<Vec<String>>> = Arc::default();
        let sink_pages = Arc::clone(&pages);
        let sink_links = Arc::clone(&discovered);
        let run = crawl(
            self.fetcher(),
            &request.seed,
            &options,
            move |record, snapshot| {
                let (outcome, detail) = outcome_name(&record.outcome);
                let page = CrawledPage {
                    url: record.url.clone(),
                    final_url: record.final_url.clone(),
                    depth: record.depth,
                    status: record.status,
                    outcome: outcome.into(),
                    detail,
                    title: record.title.clone(),
                    links_found: record.links_found,
                    bytes: record.bytes,
                    elapsed_ms: record.elapsed_ms,
                };
                on_page(&page);
                sink_pages
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(page);
                if let Some(snapshot) = snapshot {
                    let mut found = sink_links.lock().unwrap_or_else(|p| p.into_inner());
                    for link in browser_oxide_extract::extract_links(snapshot) {
                        if let Some(c) = link
                            .href
                            .resolved
                            .as_deref()
                            .and_then(|u| canonicalize(u).ok())
                        {
                            if !found.contains(&c.url) && found.len() < 5_000 {
                                found.push(c.url);
                            }
                        }
                    }
                }
            },
        );
        let (stopped, cancelled) = tokio::select! {
            biased;
            _ = cancel.cancelled() => ("cancelled".to_string(), true),
            report = run => (serde_json::to_value(report.stopped).ok().and_then(|v| v.as_str().map(String::from).or_else(|| Some(v.to_string()))).unwrap_or_default(), false),
        };
        let pages = std::mem::take(&mut *pages.lock().unwrap_or_else(|p| p.into_inner()));
        let read: std::collections::HashSet<String> = pages
            .iter()
            .flat_map(|p| [Some(p.url.clone()), p.final_url.clone()])
            .flatten()
            .filter_map(|u| canonicalize(&u).ok().map(|c| c.url))
            .collect();
        let discovered = std::mem::take(&mut *discovered.lock().unwrap_or_else(|p| p.into_inner()))
            .into_iter()
            .filter(|u| !read.contains(u))
            .collect();
        CrawlSummary {
            seed: request.seed.clone(),
            pages,
            discovered,
            stopped,
            cancelled,
        }
    }
}
