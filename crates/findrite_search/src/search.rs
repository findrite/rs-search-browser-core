//! Multi-provider search orchestration.
//!
//! One search: expand the query, pick the eligible providers, run every
//! (provider, variant) pair concurrently with paging, stream each page as it
//! arrives, fuse with A3S Search's weighted reciprocal-rank aggregator,
//! deduplicate on canonical URLs, then enforce every filter. Cancelling the
//! token stops all requests at once; what arrived until then is kept.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use a3s_search::{Aggregator, EngineFailure, ResultType, SearchResult};
use findrite_research_core::filter::{apply_filters, FilterReport};
use findrite_research_core::hit::{Hit, ProviderHit};
use findrite_research_core::query::{expand_query, QueryVariant, ResearchQuery, SearchKind};
use findrite_research_core::time::Date;
use findrite_research_core::url::canonicalize;
use futures::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::cache::{CacheStats, SearchCache};
use crate::provider::*;
use crate::registry::{Eligibility, Registered, Registry};

/// A provider that did not run, and why.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skipped {
    pub provider: String,
    pub reason: String,
}

/// One page request and what came of it.
#[derive(Debug, Clone, Serialize)]
pub struct PageRun {
    pub provider: String,
    pub variant: String,
    pub page: u32,
    pub items: usize,
    pub cached: bool,
    pub elapsed_ms: u64,
    /// Time spent waiting for the provider's rate gate.
    pub waited_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<ProviderFailure>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub applied_filters: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits_used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_remaining: Option<i64>,
}

/// Per-provider totals for one search.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderSummary {
    pub provider: String,
    pub requests: usize,
    pub cached: usize,
    pub failures: usize,
    pub items: usize,
    /// URLs this provider found that no other provider did.
    pub unique_urls: usize,
    /// Hits in the final list this provider contributed to.
    pub contributed: usize,
    pub elapsed_ms: u64,
}

/// Streamed while a search runs.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SearchEvent {
    Started {
        variants: Vec<QueryVariant>,
        providers: Vec<String>,
        skipped: Vec<Skipped>,
    },
    Page(PageRun),
    /// The fused list so far.
    Partial {
        hits: Vec<Hit>,
    },
    Finished {
        elapsed_ms: u64,
        hits: usize,
        cancelled: bool,
    },
}

/// The result of one search.
#[derive(Debug, Clone, Serialize)]
pub struct SearchOutcome {
    pub query: ResearchQuery,
    pub variants: Vec<QueryVariant>,
    pub hits: Vec<Hit>,
    pub pages: Vec<PageRun>,
    pub providers: Vec<ProviderSummary>,
    pub skipped: Vec<Skipped>,
    pub filters: FilterReport,
    /// Results before filtering and truncation.
    pub fused_total: usize,
    pub cancelled: bool,
    pub elapsed_ms: u64,
    pub cache: CacheStats,
}

struct Collected {
    provider: String,
    variant_index: usize,
    variant: String,
    page: u32,
    result: ProviderPage,
}

/// The search service. Cheap to clone.
#[derive(Clone)]
pub struct SearchEngine {
    registry: Arc<Registry>,
    cache: Arc<SearchCache>,
    today: Option<Date>,
}

impl SearchEngine {
    pub fn new(registry: Registry) -> Self {
        let capacity = registry.settings().cache_capacity;
        Self {
            registry: Arc::new(registry),
            cache: Arc::new(SearchCache::new(capacity)),
            today: None,
        }
    }

    /// Fixes "today" (tests, reproducible runs).
    pub fn with_today(mut self, today: Date) -> Self {
        self.today = Some(today);
        self
    }

    /// The same engine with new provider settings. Rate gates, circuit
    /// state and the result cache carry over.
    pub fn reconfigured(&self, settings: crate::registry::SearchSettings) -> Result<Self, String> {
        Ok(Self {
            registry: Arc::new(self.registry.reconfigured(settings)?),
            cache: Arc::clone(&self.cache),
            today: self.today,
        })
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn cache(&self) -> &SearchCache {
        &self.cache
    }

    fn today(&self) -> Date {
        self.today.unwrap_or_else(|| {
            let millis = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            Date::from_millis(millis)
        })
    }

    /// Runs a search to completion (or cancellation).
    pub async fn search(
        &self,
        query: &ResearchQuery,
        cancel: CancellationToken,
        events: Option<mpsc::UnboundedSender<SearchEvent>>,
    ) -> SearchOutcome {
        let started = Instant::now();
        let today = self.today();
        let emit = |event: SearchEvent| {
            if let Some(tx) = &events {
                let _ = tx.send(event);
            }
        };
        let variants = expand_query(query);
        let (selected, skipped) = self.select(query);
        emit(SearchEvent::Started {
            variants: variants.clone(),
            providers: selected
                .iter()
                .map(|(e, _)| e.provider.info().id.to_string())
                .collect(),
            skipped: skipped.clone(),
        });

        let (tx, mut rx) = mpsc::unbounded_channel::<(PageRun, Option<Collected>)>();
        let mut tasks = FuturesUnordered::new();
        for (entry, kind) in &selected {
            let info = entry.provider.info();
            // Providers with strict spacing or per-request billing get the
            // original query only.
            let variant_count =
                if info.rate.min_interval_ms >= 2_000 || info.access.billing == Billing::Metered {
                    1
                } else {
                    variants.len()
                };
            for (vi, variant) in variants.iter().take(variant_count).enumerate() {
                let tx = tx.clone();
                let registry = Arc::clone(&self.registry);
                let cache = Arc::clone(&self.cache);
                let provider_id = info.id;
                let kind = *kind;
                let text = variant.text.clone();
                let first = query.page.max(1);
                let pages = query.pages();
                let limit = query.per_provider_limit.clamp(1, info.max_page_size);
                let filters = query.filters.clone();
                tasks.push(async move {
                    let Some(entry) = registry.get(provider_id) else {
                        return;
                    };
                    for page in first..first + pages {
                        let pq = ProviderQuery {
                            text: text.clone(),
                            kind,
                            page,
                            limit,
                            filters: filters.clone(),
                            today,
                        };
                        let (run, result) = run_page(&registry, entry, &cache, &pq).await;
                        let more = result.as_ref().map(|r| r.more).unwrap_or(false);
                        let collected = result.map(|result| Collected {
                            provider: provider_id.to_string(),
                            variant_index: vi,
                            variant: text.clone(),
                            page,
                            result,
                        });
                        let _ = tx.send((run, collected));
                        if !more {
                            break;
                        }
                    }
                });
            }
        }
        drop(tx);

        let mut pages = Vec::new();
        let mut collected = Vec::new();
        let mut cancelled = false;
        let mut tasks_done = tasks.is_empty();
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => { cancelled = true; break; }
                received = rx.recv() => match received {
                    Some((run, page)) => {
                        emit(SearchEvent::Page(run.clone()));
                        pages.push(run);
                        if let Some(page) = page {
                            collected.push(page);
                            if events.is_some() {
                                let (hits, _, _) = fuse(&collected, query, today);
                                emit(SearchEvent::Partial { hits });
                            }
                        }
                    }
                    None => break,
                },
                done = tasks.next(), if !tasks_done => {
                    if done.is_none() { tasks_done = true; }
                }
            }
        }
        drop(tasks);
        while let Ok((run, page)) = rx.try_recv() {
            pages.push(run);
            if let Some(page) = page {
                collected.push(page);
            }
        }

        let (hits, filters, fused_total) = fuse(&collected, query, today);
        let providers = summarize(&selected, &pages, &collected, &hits);
        let elapsed_ms = started.elapsed().as_millis() as u64;
        emit(SearchEvent::Finished {
            elapsed_ms,
            hits: hits.len(),
            cancelled,
        });
        SearchOutcome {
            query: query.clone(),
            variants,
            hits,
            pages,
            providers,
            skipped,
            filters,
            fused_total,
            cancelled,
            elapsed_ms,
            cache: self.cache.stats(),
        }
    }

    /// Eligible providers for the query, each with the kind it will search.
    fn select(&self, query: &ResearchQuery) -> (Vec<(&Registered, SearchKind)>, Vec<Skipped>) {
        let mut selected = Vec::new();
        let mut skipped = Vec::new();
        let explicit = !query.providers.is_empty();
        for entry in self.registry.entries() {
            let info = entry.provider.info();
            if explicit && !query.providers.iter().any(|p| p == info.id) {
                continue;
            }
            let kind = query.kinds.iter().copied().find(|k| info.kinds.contains(k));
            let kind = match (kind, explicit) {
                (Some(k), _) => k,
                (None, true) => info.kinds[0],
                (None, false) => continue,
            };
            if entry.eligibility != Eligibility::Ready {
                // Only report providers the user asked for, or ones that
                // would have served this kind.
                skipped.push(Skipped {
                    provider: info.id.into(),
                    reason: entry.eligibility.message().into(),
                });
                continue;
            }
            selected.push((entry, kind));
        }
        for wanted in &query.providers {
            if self.registry.get(wanted).is_none() {
                skipped.push(Skipped {
                    provider: wanted.clone(),
                    reason: "unknown provider".into(),
                });
            }
        }
        (selected, skipped)
    }
}

async fn run_page(
    registry: &Registry,
    entry: &Registered,
    cache: &SearchCache,
    query: &ProviderQuery,
) -> (PageRun, Option<ProviderPage>) {
    let info = entry.provider.info();
    let started = Instant::now();
    let mut run = PageRun {
        provider: info.id.into(),
        variant: query.text.clone(),
        page: query.page,
        items: 0,
        cached: false,
        elapsed_ms: 0,
        waited_ms: 0,
        failure: None,
        applied_filters: Vec::new(),
        cost_usd: None,
        credits_used: None,
        quota_remaining: None,
    };
    let key = SearchCache::key(info.id, query);
    if let Some(page) = cache.get(&key) {
        run.cached = true;
        run.items = page.items.len();
        run.applied_filters = page.applied_filters.clone();
        run.elapsed_ms = started.elapsed().as_millis() as u64;
        return (run, Some(page));
    }
    let permit = match registry.circuit.acquire(info.id) {
        Ok(permit) => permit,
        Err(open) => {
            let mut failure = ProviderFailure::new(
                info.id,
                FailureKind::Unavailable,
                "paused after repeated failures",
            );
            failure.retry_after_secs = Some(open.retry_after.as_secs().max(1));
            run.failure = Some(failure);
            return (run, None);
        }
    };
    let (slot, waited) = entry.gate.acquire().await;
    run.waited_ms = waited.as_millis() as u64;
    let call_started = Instant::now();
    let result = match tokio::time::timeout(registry.timeout, entry.provider.search(query)).await {
        Ok(result) => result,
        Err(_) => Err(ProviderFailure::new(
            info.id,
            FailureKind::Timeout,
            "the provider did not answer in time",
        )),
    };
    drop(slot);
    let call: Duration = call_started.elapsed();
    run.elapsed_ms = started.elapsed().as_millis() as u64;
    match result {
        Ok(page) => {
            if page.items.is_empty() {
                permit.record_empty_with_duration(call);
            } else {
                permit.record_success_with_duration(call);
            }
            run.items = page.items.len();
            run.applied_filters = page.applied_filters.clone();
            run.cost_usd = page.cost_usd;
            run.credits_used = page.credits_used;
            run.quota_remaining = page.quota_remaining;
            cache.put(key, page.clone(), Duration::from_secs(info.cache_ttl_secs));
            (run, Some(page))
        }
        Err(failure) => {
            let engine_failure =
                EngineFailure::new(info.id, failure.kind.as_str(), failure.message.clone())
                    .with_transient(failure.kind.transient());
            permit.record_failure_with_duration(&engine_failure, call);
            run.failure = Some(failure);
            (run, None)
        }
    }
}

fn result_type(kind: SearchKind) -> ResultType {
    match kind {
        SearchKind::Images => ResultType::Image,
        SearchKind::Videos => ResultType::Video,
        SearchKind::News => ResultType::News,
        _ => ResultType::Web,
    }
}

struct Seen {
    /// Canonical URL from the best-placed report: lowest position, then
    /// provider id, so the choice does not depend on arrival order.
    url: String,
    best: (u32, String),
    original_url: String,
    host: String,
    kind: SearchKind,
    providers: Vec<ProviderHit>,
}

/// Fuses collected pages into ranked, filtered hits.
fn fuse(
    collected: &[Collected],
    query: &ResearchQuery,
    today: Date,
) -> (Vec<Hit>, FilterReport, usize) {
    let mut by_provider: Vec<(String, Vec<&Collected>)> = Vec::new();
    for c in collected {
        match by_provider.iter_mut().find(|(p, _)| *p == c.provider) {
            Some((_, list)) => list.push(c),
            None => by_provider.push((c.provider.clone(), vec![c])),
        }
    }
    let mut seen: HashMap<String, Seen> = HashMap::new();
    let mut lists = Vec::new();
    for (provider, mut pages) in by_provider {
        pages.sort_by_key(|c| (c.variant_index, c.page));
        let mut list = Vec::new();
        let mut position = 0u32;
        for c in pages {
            for item in &c.result.items {
                let Ok(canonical) = canonicalize(&item.url) else {
                    continue;
                };
                position += 1;
                let entry = seen
                    .entry(canonical.dedup_key.clone())
                    .or_insert_with(|| Seen {
                        url: canonical.url.clone(),
                        best: (position, provider.clone()),
                        original_url: item.url.clone(),
                        host: canonical.host.clone(),
                        kind: item.kind,
                        providers: Vec::new(),
                    });
                if (position, &provider) < (entry.best.0, &entry.best.1) {
                    entry.best = (position, provider.clone());
                    entry.url = canonical.url.clone();
                    entry.original_url = item.url.clone();
                    entry.kind = item.kind;
                }
                entry.providers.push(ProviderHit {
                    provider: provider.clone(),
                    position,
                    variant: c.variant.clone(),
                    relevance: item.relevance,
                });
                let mut result = SearchResult::new(
                    canonical.url.clone(),
                    item.title.clone(),
                    item.snippet.clone(),
                )
                .with_type(result_type(item.kind));
                result.relevance_score = item.relevance;
                result.published_date = item.published.clone();
                result.thumbnail = item.thumbnail.clone();
                result.favicon = item.favicon.clone();
                result.full_text = item.full_text.clone();
                list.push(result);
            }
        }
        lists.push((provider, list));
    }
    let aggregated = Aggregator::new().aggregate(lists);
    let mut hits: Vec<Hit> = Vec::new();
    let mut emitted: HashMap<String, usize> = HashMap::new();
    for result in aggregated.items() {
        let Ok(canonical) = canonicalize(&result.url) else {
            continue;
        };
        if let Some(&at) = emitted.get(&canonical.dedup_key) {
            // A3S normalizes URLs slightly differently; keep the better one.
            hits[at].score = hits[at].score.max(result.score);
            continue;
        }
        let Some(info) = seen.get(&canonical.dedup_key) else {
            continue;
        };
        emitted.insert(canonical.dedup_key.clone(), hits.len());
        hits.push(Hit {
            url: info.url.clone(),
            original_url: info.original_url.clone(),
            host: info.host.clone(),
            title: result.title.clone(),
            snippet: result.content.clone(),
            kind: info.kind,
            score: result.score,
            rank: 0,
            providers: info.providers.clone(),
            published: result.published_date.clone(),
            thumbnail: result.thumbnail.clone(),
            favicon: result.favicon.clone(),
            date_unverified: false,
            provider_text: result.full_text.clone(),
        });
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.provider_count().cmp(&a.provider_count()))
    });
    let fused_total = hits.len();
    let report = apply_filters(&mut hits, &query.filters, today);
    hits.truncate(query.limit.max(1));
    for (i, hit) in hits.iter_mut().enumerate() {
        hit.rank = i as u32 + 1;
    }
    (hits, report, fused_total)
}

fn summarize(
    selected: &[(&Registered, SearchKind)],
    pages: &[PageRun],
    collected: &[Collected],
    hits: &[Hit],
) -> Vec<ProviderSummary> {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    for c in collected {
        for item in &c.result.items {
            if let Ok(canonical) = canonicalize(&item.url) {
                let list = owners.entry(canonical.dedup_key).or_default();
                if !list.contains(&c.provider) {
                    list.push(c.provider.clone());
                }
            }
        }
    }
    selected
        .iter()
        .map(|(entry, _)| {
            let id = entry.provider.info().id;
            let mine = pages.iter().filter(|p| p.provider == id);
            let mut s = ProviderSummary {
                provider: id.into(),
                ..ProviderSummary::default()
            };
            for p in mine {
                s.requests += usize::from(!p.cached);
                s.cached += usize::from(p.cached);
                s.failures += usize::from(p.failure.is_some());
                s.items += p.items;
                s.elapsed_ms += p.elapsed_ms;
            }
            s.unique_urls = owners
                .values()
                .filter(|o| o.len() == 1 && o[0] == id)
                .count();
            s.contributed = hits
                .iter()
                .filter(|h| h.providers.iter().any(|p| p.provider == id))
                .count();
            s
        })
        .collect()
}
