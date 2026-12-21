//! Session manager tests against a local web server and in-process search
//! providers: search to sources, extraction, pause/resume/cancel/retry,
//! restart recovery, limits, events, evidence, knowledge and collection.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use findrite_research::*;
use findrite_research_core::evidence::SummaryOptions;
use findrite_research_core::query::{ResearchQuery, SearchKind};
use findrite_research_core::state::SourceState;
use findrite_search::*;
use findrite_web_extract::{DeviceTier, Extractor, ExtractorConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ---- local server ------------------------------------------------------

type Routes = Arc<HashMap<String, (u16, String, Vec<u8>, u64)>>;

async fn serve(
    routes: Vec<(&str, u16, &str, Vec<u8>, u64)>,
) -> (String, Arc<Mutex<HashMap<String, usize>>>) {
    let routes: Routes = Arc::new(
        routes
            .into_iter()
            .map(|(p, s, ct, body, delay)| (p.to_string(), (s, ct.to_string(), body, delay)))
            .collect(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
    let log = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let routes = Arc::clone(&routes);
            let log = Arc::clone(&log);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf);
                let path = head.split(' ').nth(1).unwrap_or("/").to_string();
                *log.lock().unwrap().entry(path.clone()).or_default() += 1;
                let (status, ct, body, delay) = routes.get(&path).cloned().unwrap_or((
                    404,
                    "text/plain".into(),
                    b"not found".to_vec(),
                    0,
                ));
                if delay > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    (format!("http://{addr}"), hits)
}

fn page(title: &str, body: &str) -> Vec<u8> {
    format!(
        "<!doctype html><html lang=\"en\"><head><title>{title}</title></head><body><nav><a href=\"/\">Home</a></nav>\
         <main><h1>{title}</h1>{body}</main><footer>Footer text</footer></body></html>"
    )
    .into_bytes()
}

async fn site() -> String {
    let (base, _) = serve(vec![
        ("/robots.txt", 200, "text/plain", b"User-agent: *\nAllow: /\n".to_vec(), 0),
        (
            "/ownership.html",
            200,
            "text/html",
            page(
                "Ownership",
                "<p>Each value in Rust has an owner. The borrow checker enforces ownership rules at compile time.</p>\
                 <p>When the owner goes out of scope, the value is dropped. See <a href=\"/borrowing.html\">borrowing</a>.</p>",
            ),
            0,
        ),
        (
            "/borrowing.html",
            200,
            "text/html",
            page(
                "Borrowing",
                "<p>References borrow a value without taking ownership. The borrow checker rejects dangling references.</p>",
            ),
            0,
        ),
        ("/lifetimes.html", 200, "text/html", page("Lifetimes", "<p>Lifetimes describe how long references stay valid.</p>"), 0),
        ("/slow.html", 200, "text/html", page("Slow", "<p>This page answers slowly about the borrow checker.</p>"), 1500),
        ("/missing.html", 404, "text/plain", b"gone".to_vec(), 0),
        ("/unavailable.html", 503, "text/plain", b"busy".to_vec(), 0),
    ])
    .await;
    base
}

// ---- search provider ---------------------------------------------------

struct Fixed {
    info: ProviderInfo,
    urls: Vec<(String, String)>,
}

#[async_trait]
impl Provider for Fixed {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }
    fn has_key(&self) -> bool {
        false
    }
    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let items = if query.page == 1 {
            self.urls
                .iter()
                .map(|(u, t)| {
                    ProviderItem::new(
                        u.clone(),
                        t.clone(),
                        format!("snippet {t}"),
                        SearchKind::Web,
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(ProviderPage {
            items,
            more: false,
            ..ProviderPage::default()
        })
    }
}

fn search_engine(base: &str) -> SearchEngine {
    let info = ProviderInfo {
        id: "fixed",
        name: "fixed",
        homepage: "https://example.org",
        terms_url: "https://example.org/terms",
        kinds: vec![SearchKind::Web],
        access: AccessPolicy {
            key: KeyRequirement::None,
            billing: Billing::Free,
            keyless_needs_consent: false,
        },
        native_filters: NativeFilters::default(),
        rate: RatePolicy {
            min_interval_ms: 0,
            max_concurrent: 4,
        },
        cache_ttl_secs: 60,
        max_page_size: 10,
        notes: "",
    };
    let urls = ["ownership", "borrowing", "lifetimes"]
        .iter()
        .map(|p| (format!("{base}/{p}.html"), p.to_string()))
        .collect();
    let mut settings = SearchSettings::default();
    settings.providers.clear();
    settings.providers.insert(
        "fixed".into(),
        ProviderSettings {
            enabled: true,
            ..ProviderSettings::default()
        },
    );
    SearchEngine::new(Registry::with_providers(
        vec![Arc::new(Fixed { info, urls })],
        settings,
    ))
}

// ---- harness -----------------------------------------------------------

fn temp_root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("findrite-sessions-{name}-{}", new_id("t")))
}

fn extractor() -> Extractor {
    Extractor::new(ExtractorConfig {
        min_delay: Duration::ZERO,
        allow_private_addresses: true,
        tier: Some(DeviceTier::Gb8),
        ..ExtractorConfig::default()
    })
    .unwrap()
}

fn open(root: &std::path::Path, base: &str, permissions: DefaultPermissions) -> Research {
    let store: Arc<dyn Store> = Arc::new(
        FsStore::open(root.join("cache"))
            .unwrap()
            .with_blob_grace(Duration::ZERO),
    );
    let knowledge: Arc<dyn KnowledgeSink> =
        Arc::new(LocalKnowledgeStore::open(root.join("knowledge")).unwrap());
    Research::open(
        store,
        search_engine(base),
        extractor(),
        Arc::new(permissions),
        knowledge,
        ResearchConfig::default(),
    )
    .unwrap()
}

async fn wait_for(
    research: &Research,
    id: &str,
    what: &str,
    ok: impl Fn(&Session) -> bool,
) -> Session {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let session = research.session(id).await.unwrap();
        if ok(&session) {
            return session;
        }
        if tokio::time::Instant::now() > deadline {
            panic!(
                "timed out waiting for {what}: {:#?}",
                session
                    .sources
                    .iter()
                    .map(|s| (&s.url, s.state, &s.error))
                    .collect::<Vec<_>>()
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn by_path<'a>(session: &'a Session, path: &str) -> &'a SourceRecord {
    session
        .sources
        .iter()
        .find(|s| s.url.ends_with(path))
        .unwrap_or_else(|| panic!("no source {path}"))
}

// ---- tests -------------------------------------------------------------

#[tokio::test]
async fn search_extract_cite_summarize_and_save() {
    let base = site().await;
    let root = temp_root("flow");
    let research = open(&root, &base, DefaultPermissions::default());
    let session = research
        .create_session("Rust ownership", None)
        .await
        .unwrap();
    let id = session.id.clone();

    let job = research
        .search(&id, ResearchQuery::new("borrow checker"), 2)
        .await
        .unwrap();
    assert_eq!(job.kind, JobKind::Search);
    let s = wait_for(&research, &id, "three sources, two extracted", |s| {
        s.sources.len() == 3 && s.sources.iter().filter(|x| x.state.has_snapshot()).count() == 2
    })
    .await;
    assert_eq!(s.queries.len(), 1);
    assert_eq!(
        s.sources
            .iter()
            .filter(|x| x.state == SourceState::Discovered)
            .count(),
        1
    );

    // Extract the rest on request.
    let more = research.extract_more(&id, 5).await.unwrap();
    assert_eq!(more.len(), 1);
    let s = wait_for(&research, &id, "all extracted", |s| {
        s.sources.iter().all(|x| x.state.has_snapshot())
    })
    .await;
    let own = by_path(&s, "/ownership.html");
    assert_eq!(own.title, "ownership");
    assert_eq!(own.format.as_deref(), Some("html"));

    // Evidence comes from extracted text, not snippets, and skips navigation.
    let (passages, missing) = research
        .passages(&id, "borrow checker", 5, None)
        .await
        .unwrap();
    assert!(missing.is_empty());
    assert!(!passages.is_empty());
    assert!(passages.iter().all(|p| !p.passage.text.contains("snippet")
        && p.passage.text != "Home"
        && p.passage.text != "Footer text"));

    let summary = research
        .summarize(
            &id,
            Some("borrow checker"),
            None,
            &ExtractiveProvider,
            false,
            SummaryOptions::default(),
        )
        .await
        .unwrap();
    assert!(!summary.paragraphs.is_empty());
    for p in &summary.paragraphs {
        assert!(!p.generated);
        for c in &p.citations {
            research
                .validate_citation(c)
                .expect("every citation checks against its stored snapshot");
        }
    }

    // A citation of an exact character range, and a tampered one refused.
    let snap = research
        .snapshot(own.snapshot_id.as_deref().unwrap())
        .unwrap();
    let block = snap
        .blocks
        .iter()
        .find(|b| b.text.starts_with("Each value"))
        .unwrap();
    let c = research.cite(&snap.id, &block.node_id, 0, 10).unwrap();
    assert_eq!(c.quote, "Each value");
    research.validate_citation(&c).unwrap();
    let mut forged = c.clone();
    forged.quote = "Each owner".into();
    assert!(research.validate_citation(&forged).is_err());
    assert!(research.cite(&snap.id, &block.node_id, 5, 100_000).is_err());

    let comparison = research.compare(&id, "borrow checker", None).await.unwrap();
    assert!(serde_json::to_value(&comparison).unwrap().is_object());

    // External intelligence needs consent; the extractive provider is local.
    struct External;
    #[async_trait]
    impl IntelligenceProvider for External {
        fn info(&self) -> IntelligenceInfo {
            IntelligenceInfo {
                id: "ext".into(),
                name: "External".into(),
                kind: IntelligenceKind::Generative,
                external: true,
            }
        }
        async fn summarize(&self, _: &SummaryRequest) -> Result<IntelligenceSummary, String> {
            panic!("must not be called without consent")
        }
    }
    let refused = research
        .summarize(
            &id,
            Some("x"),
            None,
            &External,
            false,
            SummaryOptions::default(),
        )
        .await;
    assert!(matches!(refused, Err(ResearchError::Permission(_))));

    // Save one, then all: the first becomes a duplicate.
    let first = research
        .save(
            &id,
            std::slice::from_ref(&own.source_id),
            vec!["rust".into()],
            None,
        )
        .await
        .unwrap();
    assert!(matches!(first[0].outcome, Some(SaveOutcome::Saved { .. })));
    let all = research.save(&id, &[], vec![], None).await.unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(
        all.iter()
            .filter(|r| matches!(r.outcome, Some(SaveOutcome::Duplicate { .. })))
            .count(),
        1
    );
    let s = research.session(&id).await.unwrap();
    assert!(s
        .sources
        .iter()
        .all(|x| x.state == SourceState::Saved && x.knowledge_id.is_some()));
    assert_eq!(research.knowledge().list().unwrap().len(), 3);

    // Collection never touches an active session, and saved knowledge
    // survives the session's documents being collected.
    let report = research.collect().await.unwrap();
    assert_eq!(report.expired_snapshots + report.quota_snapshots, 0);
    research.complete(&id).await.unwrap();
    let store = FsStore::open(root.join("cache"))
        .unwrap()
        .with_blob_grace(Duration::ZERO);
    let report = store
        .gc(
            &RetentionPolicy {
                max_age_secs: 3600,
                max_bytes: 0,
            },
            &Default::default(),
        )
        .unwrap();
    assert_eq!(report.quota_snapshots, 3);
    let item = research.knowledge().get(&first_id(&first)).unwrap();
    assert!(item
        .snapshot
        .blocks
        .iter()
        .any(|b| b.text.starts_with("Each value")));
    let warn = research
        .summarize(
            &id,
            Some("borrow"),
            None,
            &ExtractiveProvider,
            false,
            SummaryOptions::default(),
        )
        .await;
    assert!(
        warn.is_err(),
        "the collected documents are reported, not silently invented"
    );

    let _ = std::fs::remove_dir_all(root);
}

fn first_id(results: &[SaveResult]) -> String {
    match results[0].outcome.as_ref().unwrap() {
        SaveOutcome::Saved { id, .. } => id.clone(),
        SaveOutcome::Duplicate { existing_id } => existing_id.clone(),
    }
}

#[tokio::test]
async fn pause_interrupts_and_resume_continues() {
    let base = site().await;
    let root = temp_root("pause");
    let research = open(&root, &base, DefaultPermissions::default());
    let id = research.create_session("pause", None).await.unwrap().id;
    let added = research
        .add_urls(&id, &[format!("{base}/slow.html")])
        .await
        .unwrap();
    research.extract(&id, &added, None).await.unwrap();
    wait_for(&research, &id, "fetching", |s| {
        s.sources[0].state == SourceState::Fetching
    })
    .await;

    research.pause(&id).await.unwrap();
    let s = wait_for(&research, &id, "paused", |s| {
        s.sources[0].state == SourceState::Paused
    })
    .await;
    assert_eq!(s.status, SessionStatus::Paused);
    // New work is refused while paused.
    assert!(research.extract(&id, &added, None).await.is_err());

    let resumed = research.resume(&id).await.unwrap();
    assert_eq!(resumed, added);
    let s = wait_for(&research, &id, "ready after resume", |s| {
        s.sources[0].state.has_snapshot()
    })
    .await;
    assert_eq!(s.sources[0].attempts, 2);

    // Events were numbered and can be replayed from any point.
    let (replay, _) = research.subscribe(&id, None).unwrap();
    assert!(replay.windows(2).all(|w| w[0].seq < w[1].seq));
    let states: Vec<String> = replay
        .iter()
        .filter_map(|e| match &e.event {
            ResearchEvent::Source { state, .. } => Some(format!("{state:?}")),
            _ => None,
        })
        .collect();
    assert!(
        states.contains(&"Paused".to_string()) && states.contains(&"Ready".to_string()),
        "{states:?}"
    );
    let (later, _) = research.subscribe(&id, Some(replay[2].seq)).unwrap();
    assert_eq!(later.len(), replay.len() - 3);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn cancel_stops_one_source_or_the_whole_session() {
    let base = site().await;
    let root = temp_root("cancel");
    let research = open(&root, &base, DefaultPermissions::default());
    let id = research.create_session("cancel", None).await.unwrap().id;
    let added = research
        .add_urls(
            &id,
            &[
                format!("{base}/slow.html"),
                format!("{base}/lifetimes.html"),
            ],
        )
        .await
        .unwrap();
    research.extract(&id, &added[..1], None).await.unwrap();
    wait_for(&research, &id, "fetching", |s| {
        by_path(s, "/slow.html").state == SourceState::Fetching
    })
    .await;
    research.cancel_source(&id, &added[0]).await.unwrap();
    let s = wait_for(&research, &id, "cancelled", |s| {
        by_path(s, "/slow.html").state == SourceState::Cancelled
    })
    .await;
    assert_eq!(s.status, SessionStatus::Active);

    // A cancelled source can be retried.
    research
        .retry(&id, &added[0], Some("static"))
        .await
        .unwrap();
    wait_for(&research, &id, "ready", |s| {
        by_path(s, "/slow.html").state.has_snapshot()
    })
    .await;

    research.cancel(&id).await.unwrap();
    let s = research.session(&id).await.unwrap();
    assert_eq!(s.status, SessionStatus::Cancelled);
    assert_eq!(
        by_path(&s, "/lifetimes.html").state,
        SourceState::Discovered
    );
    assert!(research.extract(&id, &added[1..], None).await.is_err());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn failures_are_retried_when_retryable_and_reported_when_not() {
    let base = site().await;
    let root = temp_root("retry");
    let research = open(&root, &base, DefaultPermissions::default());
    let limits = SessionLimits {
        max_retries: 1,
        ..SessionLimits::default()
    };
    let id = research
        .create_session("retry", Some(limits))
        .await
        .unwrap()
        .id;
    let added = research
        .add_urls(
            &id,
            &[
                format!("{base}/missing.html"),
                format!("{base}/unavailable.html"),
            ],
        )
        .await
        .unwrap();
    research.extract(&id, &added, None).await.unwrap();

    let s = wait_for(&research, &id, "404 failed", |s| {
        by_path(s, "/missing.html").state == SourceState::Failed
    })
    .await;
    let missing = by_path(&s, "/missing.html");
    assert_eq!(missing.attempts, 1, "a 404 is not retried");
    assert!(!missing.error.as_ref().unwrap().retryable);

    let s = wait_for(&research, &id, "503 failed after retry", |s| {
        let u = by_path(s, "/unavailable.html");
        u.state == SourceState::Failed && u.attempts == 2
    })
    .await;
    let unavailable = by_path(&s, "/unavailable.html");
    assert!(unavailable.error.as_ref().unwrap().retryable);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        by_path(&research.session(&id).await.unwrap(), "/unavailable.html").attempts,
        2,
        "retries stop at the limit"
    );

    // A manual retry is allowed and runs again.
    research.retry(&id, &missing.source_id, None).await.unwrap();
    wait_for(&research, &id, "second 404", |s| {
        by_path(s, "/missing.html").attempts == 2
            && by_path(s, "/missing.html").state == SourceState::Failed
    })
    .await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn work_in_flight_at_a_restart_is_paused_then_resumed() {
    let base = site().await;
    let root = temp_root("restart");
    let id;
    {
        let research = open(&root, &base, DefaultPermissions::default());
        id = research.create_session("restart", None).await.unwrap().id;
        let added = research
            .add_urls(
                &id,
                &[
                    format!("{base}/slow.html"),
                    format!("{base}/lifetimes.html"),
                ],
            )
            .await
            .unwrap();
        research.extract(&id, &added[..1], None).await.unwrap();
        wait_for(&research, &id, "fetching", |s| {
            by_path(s, "/slow.html").state == SourceState::Fetching
        })
        .await;
        // The process "stops" here: the service is dropped mid-fetch.
    }
    let research = open(&root, &base, DefaultPermissions::default());
    let s = research.session(&id).await.unwrap();
    assert_eq!(s.status, SessionStatus::Paused);
    assert_eq!(by_path(&s, "/slow.html").state, SourceState::Paused);
    assert_eq!(
        by_path(&s, "/lifetimes.html").state,
        SourceState::Discovered,
        "untouched sources keep their state"
    );
    assert!(s.notices.iter().any(|n| n.contains("interrupted")));
    research.resume(&id).await.unwrap();
    wait_for(&research, &id, "ready after restart", |s| {
        by_path(s, "/slow.html").state.has_snapshot()
    })
    .await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn limits_links_and_policy_are_enforced() {
    let base = site().await;
    let root = temp_root("limits");
    let research = open(&root, &base, DefaultPermissions::default());
    let limits = SessionLimits {
        max_sources: 2,
        ..SessionLimits::default()
    };
    let id = research
        .create_session("limits", Some(limits))
        .await
        .unwrap()
        .id;
    research
        .search(&id, ResearchQuery::new("rust"), 0)
        .await
        .unwrap();
    let s = wait_for(&research, &id, "search recorded", |s| !s.queries.is_empty()).await;
    assert_eq!(s.sources.len(), 2);
    assert_eq!(s.queries[0].not_added, 1);
    assert!(s.notices.iter().any(|n| n.contains("at most 2")));

    // Discovering links respects the same cap; a new session has room.
    let id2 = research.create_session("links", None).await.unwrap().id;
    let added = research
        .add_urls(&id2, &[format!("{base}/ownership.html")])
        .await
        .unwrap();
    research.extract(&id2, &added, None).await.unwrap();
    wait_for(&research, &id2, "ready", |s| {
        s.sources[0].state.has_snapshot()
    })
    .await;
    let links = research
        .discover_links(&id2, &added[0], true)
        .await
        .unwrap();
    let s = research.session(&id2).await.unwrap();
    assert!(!links.is_empty());
    assert!(s.sources.iter().any(|x| x.url.ends_with("/borrowing.html")));
    assert!(research
        .add_urls(&id2, &["javascript:alert(1)".into()])
        .await
        .is_err());

    // A blocked domain fails without any request.
    let blocked = temp_root("blocked");
    let research = open(
        &blocked,
        &base,
        DefaultPermissions {
            blocked_domains: vec!["127.0.0.1".into()],
            ..Default::default()
        },
    );
    let id3 = research.create_session("blocked", None).await.unwrap().id;
    let added = research
        .add_urls(&id3, &[format!("{base}/lifetimes.html")])
        .await
        .unwrap();
    research.extract(&id3, &added, None).await.unwrap();
    let s = wait_for(&research, &id3, "blocked", |s| {
        s.sources[0].state == SourceState::Failed
    })
    .await;
    assert_eq!(s.sources[0].error.as_ref().unwrap().code, "blocked");
    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(blocked);
}

#[tokio::test]
async fn generative_drafts_are_grounded_against_the_passages_sent() {
    let base = site().await;
    let root = temp_root("ground");
    let research = open(&root, &base, DefaultPermissions::default());
    let id = research.create_session("ground", None).await.unwrap().id;
    let added = research
        .add_urls(&id, &[format!("{base}/ownership.html")])
        .await
        .unwrap();
    research.extract(&id, &added, None).await.unwrap();
    wait_for(&research, &id, "ready", |s| {
        s.sources[0].state.has_snapshot()
    })
    .await;

    struct Model;
    #[async_trait]
    impl IntelligenceProvider for Model {
        fn info(&self) -> IntelligenceInfo {
            IntelligenceInfo {
                id: "model".into(),
                name: "Model".into(),
                kind: IntelligenceKind::Generative,
                external: true,
            }
        }
        async fn summarize(&self, request: &SummaryRequest) -> Result<IntelligenceSummary, String> {
            let draft = vec![
                DraftParagraph {
                    text: "Rust values have one owner.".into(),
                    passages: vec![1],
                },
                DraftParagraph {
                    text: "An unsupported claim.".into(),
                    passages: vec![99],
                },
            ];
            Ok(ground("model", draft, request))
        }
    }
    let s = research
        .summarize(
            &id,
            Some("owner"),
            None,
            &Model,
            true,
            SummaryOptions::default(),
        )
        .await
        .unwrap();
    assert!(s.paragraphs.iter().all(|p| p.generated));
    assert_eq!(s.paragraphs[0].citations.len(), 1);
    research
        .validate_citation(&s.paragraphs[0].citations[0])
        .unwrap();
    assert!(s.paragraphs[1].citations.is_empty() && !s.paragraphs[1].problems.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_question_no_document_answers_reports_the_missing_terms() {
    let base = site().await;
    let root = temp_root("nomatch");
    let research = open(&root, &base, DefaultPermissions::default());
    let id = research.create_session("nomatch", None).await.unwrap().id;
    let added = research
        .add_urls(&id, &[format!("{base}/ownership.html")])
        .await
        .unwrap();
    research.extract(&id, &added, None).await.unwrap();
    wait_for(&research, &id, "ready", |s| {
        s.sources[0].state.has_snapshot()
    })
    .await;
    let s = research
        .summarize(
            &id,
            Some("quantum chromodynamics"),
            None,
            &ExtractiveProvider,
            false,
            SummaryOptions::default(),
        )
        .await
        .unwrap();
    let json = serde_json::to_value(&s).unwrap();
    assert_eq!(json["status"], "insufficient_evidence");
    assert!(
        json["missing_terms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "quantum"),
        "{json}"
    );
    assert!(
        !json["reason"]
            .as_str()
            .unwrap()
            .contains("no extracted passages"),
        "{json}"
    );
    let _ = std::fs::remove_dir_all(root);
}
