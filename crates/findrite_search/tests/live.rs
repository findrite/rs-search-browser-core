//! Live checks against the real free APIs. Opt-in only:
//!
//! ```sh
//! FINDRITE_LIVE_TESTS=1 cargo test -p findrite_search --test live -- --nocapture --test-threads=1
//! ```
//!
//! One request per provider. Rate limits and outages are reported, not
//! counted as regressions: a test fails only when an API answers with a
//! shape the adapter cannot read, or answers successfully with nothing.

use findrite_research_core::query::{Filters, SearchKind};
use findrite_research_core::time::Date;
use findrite_search::http::{ApiClient, ClientOptions};
use findrite_search::providers::*;
use findrite_search::*;

fn enabled() -> bool {
    if std::env::var("FINDRITE_LIVE_TESTS").as_deref() == Ok("1") {
        true
    } else {
        println!("live test skipped: set FINDRITE_LIVE_TESTS=1 to run it");
        false
    }
}

fn query(text: &str, kind: SearchKind) -> ProviderQuery {
    ProviderQuery {
        text: text.into(),
        kind,
        page: 1,
        limit: 5,
        filters: Filters::default(),
        today: Date {
            year: 2026,
            month: 12,
            day: 21,
        },
    }
}

async fn check(provider: &dyn Provider, q: ProviderQuery) {
    let id = provider.info().id;
    let started = std::time::Instant::now();
    match provider.search(&q).await {
        Ok(page) => {
            println!(
                "{id}: {} results in {} ms; first: {:?}",
                page.items.len(),
                started.elapsed().as_millis(),
                page.items.first().map(|i| (&i.title, &i.url))
            );
            assert!(
                !page.items.is_empty(),
                "{id} answered with no results for a common query"
            );
            for item in &page.items {
                assert!(
                    item.url.starts_with("https://") || item.url.starts_with("http://"),
                    "{id}: {}",
                    item.url
                );
                assert!(!item.title.is_empty(), "{id}: empty title for {}", item.url);
            }
        }
        Err(e) if e.kind.transient() || e.kind == FailureKind::Quota => {
            println!("{id}: not counted, the API is limiting or unavailable: {e}");
        }
        Err(e) => panic!("{id}: {e}"),
    }
}

#[tokio::test]
async fn free_providers_answer_in_the_documented_shape() {
    if !enabled() {
        return;
    }
    let client = ApiClient::new(&ClientOptions::default()).unwrap();
    let ua = findrite_search::http::default_user_agent();
    check(
        &wikipedia::WikipediaProvider::new(&ua).unwrap(),
        query("Rust programming language", SearchKind::Encyclopedia),
    )
    .await;
    check(
        &arxiv::ArxivProvider::new(client.clone()),
        query("transformer attention", SearchKind::Academic),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    check(
        &github::GitHubProvider::new(client.clone(), None),
        query("async runtime", SearchKind::Code),
    )
    .await;
    check(
        &stackexchange::StackExchangeProvider::new(client.clone(), None),
        query("rust borrow checker", SearchKind::Code),
    )
    .await;
    check(
        &commons::CommonsProvider::new(client.clone()),
        query("red panda", SearchKind::Images),
    )
    .await;
    if let Ok(key) = std::env::var("FINDRITE_OPENALEX_KEY") {
        check(
            &openalex::OpenAlexProvider::new(client, Some(key)),
            query("deep learning", SearchKind::Academic),
        )
        .await;
    } else {
        println!("openalex: skipped, no FINDRITE_OPENALEX_KEY");
    }
}

#[tokio::test]
async fn the_orchestrator_fuses_live_results() {
    if !enabled() {
        return;
    }
    let engine = SearchEngine::new(Registry::new(SearchSettings::default()).unwrap());
    let mut q = findrite_research_core::query::ResearchQuery::new("rust ownership");
    q.kinds = vec![SearchKind::Encyclopedia, SearchKind::Code];
    q.depth = findrite_research_core::query::Depth::Quick;
    let out = engine.search(&q, CancellationToken::new(), None).await;
    for p in &out.providers {
        println!(
            "{:>14}: {} items, {} unique, {} ms, {} failures",
            p.provider, p.items, p.unique_urls, p.elapsed_ms, p.failures
        );
    }
    for f in out.pages.iter().filter_map(|p| p.failure.as_ref()) {
        println!("failure (reported, not counted): {f}");
    }
    println!("{} fused hits in {} ms", out.hits.len(), out.elapsed_ms);
    assert!(
        out.pages.iter().any(|p| p.failure.is_none()),
        "every provider failed"
    );
}
