//! Deterministic orchestration tests with in-process providers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use findrite_research_core::query::{Depth, Period, ResearchQuery, SearchKind, TimeFilter};
use findrite_research_core::time::Date;
use findrite_search::*;

struct Fake {
    info: ProviderInfo,
    pages: Vec<Vec<(&'static str, &'static str, Option<&'static str>)>>,
    calls: AtomicUsize,
    delay: Duration,
    fail: Option<FailureKind>,
}

fn info(id: &'static str, kinds: Vec<SearchKind>, access: AccessPolicy) -> ProviderInfo {
    ProviderInfo {
        id,
        name: id,
        homepage: "https://example.org",
        terms_url: "https://example.org/terms",
        kinds,
        access,
        native_filters: NativeFilters::default(),
        rate: RatePolicy {
            min_interval_ms: 0,
            max_concurrent: 4,
        },
        cache_ttl_secs: 60,
        max_page_size: 10,
        notes: "",
    }
}

const FREE: AccessPolicy = AccessPolicy {
    key: KeyRequirement::None,
    billing: Billing::Free,
    keyless_needs_consent: false,
};

impl Fake {
    fn new(
        id: &'static str,
        pages: Vec<Vec<(&'static str, &'static str, Option<&'static str>)>>,
    ) -> Self {
        Self {
            info: info(id, vec![SearchKind::Web], FREE),
            pages,
            calls: AtomicUsize::new(0),
            delay: Duration::ZERO,
            fail: None,
        }
    }
}

#[async_trait]
impl Provider for Fake {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }
    fn has_key(&self) -> bool {
        false
    }
    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if let Some(kind) = self.fail {
            return Err(ProviderFailure::new(self.info.id, kind, "fake failure"));
        }
        let index = query.page as usize - 1;
        let items = self
            .pages
            .get(index)
            .map(|p| {
                p.iter()
                    .map(|(url, title, date)| {
                        let mut item = ProviderItem::new(
                            *url,
                            *title,
                            format!("snippet for {title}"),
                            SearchKind::Web,
                        );
                        item.published = date.map(String::from);
                        item
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(ProviderPage {
            items,
            more: index + 1 < self.pages.len(),
            ..ProviderPage::default()
        })
    }
}

fn settings(ids: &[&str]) -> SearchSettings {
    let mut s = SearchSettings::default();
    s.providers.clear();
    for id in ids {
        s.providers.insert(
            id.to_string(),
            ProviderSettings {
                enabled: true,
                ..ProviderSettings::default()
            },
        );
    }
    s
}

fn engine(providers: Vec<Arc<dyn Provider>>, ids: &[&str]) -> SearchEngine {
    SearchEngine::new(Registry::with_providers(providers, settings(ids))).with_today(Date {
        year: 2026,
        month: 12,
        day: 21,
    })
}

fn quick(text: &str) -> ResearchQuery {
    ResearchQuery {
        depth: Depth::Quick,
        ..ResearchQuery::new(text)
    }
}

#[tokio::test]
async fn results_from_several_providers_are_fused_and_deduplicated() {
    let a = Arc::new(Fake::new(
        "a",
        vec![vec![
            ("https://www.example.org/rust?utm_source=x", "Rust", None),
            ("https://a.example/only-a", "Only A", None),
        ]],
    ));
    let b = Arc::new(Fake::new(
        "b",
        vec![vec![
            ("https://example.org/rust/", "Rust (b)", None),
            ("https://b.example/only-b", "Only B", None),
        ]],
    ));
    let engine = engine(vec![a, b], &["a", "b"]);
    let out = engine
        .search(&quick("rust"), CancellationToken::new(), None)
        .await;
    assert!(!out.cancelled);
    assert_eq!(out.hits.len(), 3, "{:#?}", out.hits);
    let top = &out.hits[0];
    assert_eq!(top.url, "https://www.example.org/rust");
    assert_eq!(top.provider_count(), 2, "both providers credited");
    assert_eq!(top.rank, 1);
    let ranks: Vec<u32> = out.hits.iter().map(|h| h.rank).collect();
    assert_eq!(ranks, [1, 2, 3]);
    let summary_a = out.providers.iter().find(|p| p.provider == "a").unwrap();
    assert_eq!(
        (
            summary_a.items,
            summary_a.unique_urls,
            summary_a.contributed
        ),
        (2, 1, 2)
    );
}

#[tokio::test]
async fn paging_stops_when_the_provider_has_no_more() {
    let a = Arc::new(Fake::new(
        "a",
        vec![
            vec![("https://a.example/1", "One", None)],
            vec![("https://a.example/2", "Two", None)],
        ],
    ));
    let engine = engine(vec![a.clone()], &["a"]);
    let q = ResearchQuery {
        depth: Depth::Deep,
        max_pages: 5,
        expansion: Default::default(),
        ..ResearchQuery::new("paging")
    };
    let q = ResearchQuery {
        expansion: findrite_research_core::query::ExpansionOptions {
            max_variants: 1,
            follow_ups: vec![],
        },
        ..q
    };
    let out = engine.search(&q, CancellationToken::new(), None).await;
    assert_eq!(
        a.calls.load(Ordering::SeqCst),
        2,
        "asked for page 2, then stopped"
    );
    assert_eq!(out.hits.len(), 2);
}

#[tokio::test]
async fn repeated_searches_are_served_from_the_cache() {
    let a = Arc::new(Fake::new(
        "a",
        vec![vec![("https://a.example/1", "One", None)]],
    ));
    let engine = engine(vec![a.clone()], &["a"]);
    engine
        .search(&quick("cache me"), CancellationToken::new(), None)
        .await;
    let out = engine
        .search(&quick("cache me"), CancellationToken::new(), None)
        .await;
    assert_eq!(a.calls.load(Ordering::SeqCst), 1);
    assert!(out.pages.iter().all(|p| p.cached));
    assert_eq!(out.hits.len(), 1);
}

#[tokio::test]
async fn filters_are_enforced_after_fusion() {
    let a = Arc::new(Fake::new(
        "a",
        vec![vec![
            ("https://docs.rs/tokio", "tokio docs", Some("2026-12-20")),
            ("https://spam.example/tokio", "spam", Some("2026-12-20")),
            ("https://docs.rs/old", "old docs", Some("2019-01-01")),
            ("https://docs.rs/undated", "undated", None),
        ]],
    ));
    let engine = engine(vec![a], &["a"]);
    let mut q = quick("tokio");
    q.filters.include_domains = vec!["docs.rs".into()];
    q.filters.time = Some(TimeFilter::Last {
        period: Period::Month,
    });
    let out = engine.search(&q, CancellationToken::new(), None).await;
    let urls: Vec<&str> = out.hits.iter().map(|h| h.url.as_str()).collect();
    assert_eq!(urls, ["https://docs.rs/tokio", "https://docs.rs/undated"]);
    assert!(out.hits[1].date_unverified);
    assert_eq!(out.filters.outside_include_domains, 1);
    assert_eq!(out.filters.outside_time_range, 1);

    q.filters.strict_dates = true;
    let out = engine.search(&q, CancellationToken::new(), None).await;
    assert_eq!(out.hits.len(), 1);
}

#[tokio::test]
async fn cancellation_stops_slow_providers_and_keeps_what_arrived() {
    let fast = Arc::new(Fake::new(
        "fast",
        vec![vec![("https://fast.example/1", "Fast", None)]],
    ));
    let mut slow = Fake::new("slow", vec![vec![("https://slow.example/1", "Slow", None)]]);
    slow.delay = Duration::from_secs(30);
    let engine = engine(vec![fast, Arc::new(slow)], &["fast", "slow"]);
    let cancel = CancellationToken::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let c = cancel.clone();
    tokio::spawn(async move {
        // Cancel as soon as the fast provider's page arrives.
        while let Some(event) = rx.recv().await {
            if matches!(event, SearchEvent::Page(ref p) if p.provider == "fast") {
                c.cancel();
            }
        }
    });
    let started = std::time::Instant::now();
    let out = engine.search(&quick("cancel"), cancel, Some(tx)).await;
    assert!(out.cancelled);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].url, "https://fast.example/1");
}

#[tokio::test]
async fn events_stream_pages_partials_and_the_finish() {
    let a = Arc::new(Fake::new(
        "a",
        vec![vec![("https://a.example/1", "One", None)]],
    ));
    let b = Arc::new(Fake::new(
        "b",
        vec![vec![("https://b.example/1", "Two", None)]],
    ));
    let engine = engine(vec![a, b], &["a", "b"]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    engine
        .search(&quick("events"), CancellationToken::new(), Some(tx))
        .await;
    let mut kinds = Vec::new();
    while let Ok(event) = rx.try_recv() {
        kinds.push(match event {
            SearchEvent::Started { .. } => "started",
            SearchEvent::Page(_) => "page",
            SearchEvent::Partial { .. } => "partial",
            SearchEvent::Finished { .. } => "finished",
        });
    }
    assert_eq!(kinds.first(), Some(&"started"));
    assert_eq!(kinds.last(), Some(&"finished"));
    assert_eq!(kinds.iter().filter(|k| **k == "page").count(), 2);
    assert_eq!(kinds.iter().filter(|k| **k == "partial").count(), 2);
}

#[tokio::test]
async fn ineligible_providers_are_skipped_with_a_reason_and_never_called() {
    let mut metered = Fake::new("metered", vec![vec![("https://m.example/1", "M", None)]]);
    metered.info.access = AccessPolicy {
        key: KeyRequirement::Required,
        billing: Billing::Metered,
        keyless_needs_consent: false,
    };
    let metered = Arc::new(metered);
    let mut keyless = Fake::new("keyless", vec![vec![("https://k.example/1", "K", None)]]);
    keyless.info.access = AccessPolicy {
        key: KeyRequirement::Optional,
        billing: Billing::Metered,
        keyless_needs_consent: true,
    };
    let keyless = Arc::new(keyless);
    let free = Arc::new(Fake::new(
        "free",
        vec![vec![("https://f.example/1", "F", None)]],
    ));
    let mut s = settings(&["metered", "keyless", "free"]);
    s.providers
        .insert("off".into(), ProviderSettings::default());
    let engine = SearchEngine::new(Registry::with_providers(
        vec![metered.clone(), keyless.clone(), free],
        s,
    ));
    let out = engine
        .search(&quick("gate"), CancellationToken::new(), None)
        .await;
    assert_eq!(metered.calls.load(Ordering::SeqCst), 0);
    assert_eq!(keyless.calls.load(Ordering::SeqCst), 0);
    let reasons: Vec<(&str, &str)> = out
        .skipped
        .iter()
        .map(|s| (s.provider.as_str(), s.reason.as_str()))
        .collect();
    assert_eq!(reasons.len(), 2);
    assert!(reasons[0].1.contains("API key"));
    assert!(reasons[1].1.contains("acknowledge"));
    assert_eq!(out.hits.len(), 1);
}

#[tokio::test]
async fn provider_failures_are_reported_without_failing_the_search() {
    let mut bad = Fake::new("bad", vec![]);
    bad.fail = Some(FailureKind::RateLimited);
    let good = Arc::new(Fake::new(
        "good",
        vec![vec![("https://g.example/1", "G", None)]],
    ));
    let engine = engine(vec![Arc::new(bad), good], &["bad", "good"]);
    let out = engine
        .search(&quick("fail"), CancellationToken::new(), None)
        .await;
    let failure = out.pages.iter().find_map(|p| p.failure.clone()).unwrap();
    assert_eq!(failure.kind, FailureKind::RateLimited);
    assert_eq!(out.hits.len(), 1);
}

#[tokio::test]
async fn the_circuit_opens_after_repeated_transient_failures() {
    let mut bad = Fake::new("flaky", vec![]);
    bad.fail = Some(FailureKind::Unavailable);
    let bad = Arc::new(bad);
    let engine = engine(vec![bad.clone()], &["flaky"]);
    for i in 0..12 {
        engine
            .search(&quick(&format!("q{i}")), CancellationToken::new(), None)
            .await;
    }
    let calls = bad.calls.load(Ordering::SeqCst);
    assert!(
        calls < 12,
        "the breaker stopped calling a failing provider ({calls} calls)"
    );
    let status = engine
        .registry()
        .statuses()
        .into_iter()
        .find(|s| s.info.id == "flaky")
        .unwrap();
    assert_eq!(status.circuit, "open");
}

#[tokio::test]
async fn query_variants_reach_fast_providers_only() {
    let fast = Arc::new(Fake::new(
        "fast",
        vec![vec![("https://fast.example/1", "F", None)]],
    ));
    let mut slow = Fake::new("slow", vec![vec![("https://slow.example/1", "S", None)]]);
    slow.info.rate = RatePolicy {
        min_interval_ms: 3_000,
        max_concurrent: 1,
    };
    let slow = Arc::new(slow);
    let engine = engine(vec![fast.clone(), slow.clone()], &["fast", "slow"]);
    let q = ResearchQuery {
        depth: Depth::Standard,
        ..ResearchQuery::new("how does the rust borrow checker work")
    };
    let out = engine.search(&q, CancellationToken::new(), None).await;
    assert!(out.variants.len() >= 2, "{:?}", out.variants);
    assert_eq!(fast.calls.load(Ordering::SeqCst), out.variants.len());
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);
}
