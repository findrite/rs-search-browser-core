//! Deterministic benchmark: extraction through a session, evidence
//! operations and the store, against a local server and synthetic pages.
//! No third-party requests. Run in release mode:
//!
//! `cargo run --release -p findrite_research --example bench -- [pages]`
//!
//! Peak memory: wrap in `/usr/bin/time -l` (macOS) or `/usr/bin/time -v` (Linux).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use findrite_research::*;
use findrite_research_core::evidence::SummaryOptions;
use findrite_research_core::state::SourceState;
use findrite_search::{Registry, SearchEngine, SearchSettings};
use findrite_web_extract::{DeviceTier, Extractor, ExtractorConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const WORDS: &[&str] = &[
    "ownership",
    "borrow",
    "lifetime",
    "reference",
    "memory",
    "safety",
    "thread",
    "async",
    "runtime",
    "compiler",
    "trait",
    "generic",
    "closure",
    "iterator",
    "vector",
    "string",
    "error",
    "result",
    "option",
    "pattern",
    "module",
    "crate",
    "package",
    "testing",
    "macro",
    "unsafe",
    "pointer",
    "allocation",
    "scope",
    "value",
];

fn page(i: usize) -> String {
    let mut body = String::new();
    let mut seed = i as u64 * 2_654_435_761 + 1;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for s in 0..12 {
        body.push_str(&format!("<h2>Section {s}</h2>"));
        for _ in 0..6 {
            let n = 25 + (next() % 30) as usize;
            let sentence: Vec<&str> = (0..n)
                .map(|_| WORDS[(next() % WORDS.len() as u64) as usize])
                .collect();
            body.push_str(&format!(
                "<p>{}. {}.</p>",
                sentence.join(" "),
                sentence
                    .iter()
                    .rev()
                    .take(12)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
    }
    format!("<!doctype html><html lang=\"en\"><head><title>Page {i}</title></head><body><nav><a href=\"/\">Home</a></nav><main><h1>Page {i}</h1>{body}</main></body></html>")
}

async fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split(' ').nth(1).unwrap_or("/").to_string();
                let (ct, body) = if path == "/robots.txt" {
                    ("text/plain", "User-agent: *\nAllow: /\n".to_string())
                } else {
                    let i: usize = path
                        .trim_start_matches("/p")
                        .trim_end_matches(".html")
                        .parse()
                        .unwrap_or(0);
                    ("text/html", page(i))
                };
                let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

#[tokio::main]
async fn main() {
    let pages: usize = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(50);
    let base = serve().await;
    let root = std::env::temp_dir().join(format!("findrite-bench-{}", std::process::id()));
    let store: Arc<dyn Store> = Arc::new(FsStore::open(root.join("cache")).unwrap());
    let knowledge: Arc<dyn KnowledgeSink> =
        Arc::new(LocalKnowledgeStore::open(root.join("knowledge")).unwrap());
    let extractor = Extractor::new(ExtractorConfig {
        min_delay: Duration::ZERO,
        allow_private_addresses: true,
        tier: Some(DeviceTier::Gb8),
        ..ExtractorConfig::default()
    })
    .unwrap();
    let mut settings = SearchSettings::default();
    settings.providers.clear();
    let search = SearchEngine::new(Registry::with_providers(vec![], settings));
    let research = Research::open(
        Arc::clone(&store),
        search,
        extractor,
        Arc::new(DefaultPermissions::default()),
        knowledge,
        ResearchConfig::default(),
    )
    .unwrap();
    println!("page size: {} KB, pages: {pages}", page(1).len() / 1024);

    // 1. Extraction through a session (4 at a time).
    let limits = SessionLimits {
        max_concurrent_extractions: 4,
        max_sources: pages + 10,
        ..SessionLimits::default()
    };
    let id = research
        .create_session("bench", Some(limits))
        .await
        .unwrap()
        .id;
    let urls: Vec<String> = (0..pages).map(|i| format!("{base}/p{i}.html")).collect();
    let added = research.add_urls(&id, &urls).await.unwrap();
    let t = Instant::now();
    research.extract(&id, &added, None).await.unwrap();
    loop {
        let s = research.session(&id).await.unwrap();
        if s.sources
            .iter()
            .all(|x| x.state.has_snapshot() || x.state == SourceState::Failed)
        {
            let failed = s
                .sources
                .iter()
                .filter(|x| x.state == SourceState::Failed)
                .count();
            let blocks: usize = s
                .sources
                .iter()
                .filter_map(|x| x.snapshot_id.as_ref())
                .map(|sid| research.snapshot(sid).unwrap().blocks.len())
                .sum();
            let wall = t.elapsed();
            println!(
                "extract: {pages} pages in {:.0} ms ({:.1} ms/page, {:.1} pages/s), {blocks} blocks, {failed} failed",
                ms(wall),
                ms(wall) / pages as f64,
                pages as f64 / wall.as_secs_f64()
            );
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // 2. Evidence.
    let t = Instant::now();
    let (passages, _) = research
        .passages(&id, "borrow checker lifetime", 10, None)
        .await
        .unwrap();
    println!(
        "passage search (index build + query): {:.1} ms, {} results",
        ms(t.elapsed()),
        passages.len()
    );
    let t = Instant::now();
    for q in [
        "ownership scope",
        "async runtime thread",
        "unsafe pointer allocation",
        "trait generic closure",
        "error result option",
    ] {
        let _ = research.passages(&id, q, 10, None).await.unwrap();
    }
    println!("5 more passage searches: {:.1} ms total", ms(t.elapsed()));
    let t = Instant::now();
    let summary = research
        .summarize(
            &id,
            Some("memory safety ownership"),
            None,
            &ExtractiveProvider,
            false,
            SummaryOptions::default(),
        )
        .await
        .unwrap();
    println!(
        "extractive summary: {:.1} ms, {} sentences",
        ms(t.elapsed()),
        summary.paragraphs.len()
    );
    let t = Instant::now();
    let mut valid = 0;
    for p in &summary.paragraphs {
        for c in &p.citations {
            if research.validate_citation(c).is_ok() {
                valid += 1;
            }
        }
    }
    println!(
        "citation validation: {valid} valid in {:.2} ms",
        ms(t.elapsed())
    );
    let t = Instant::now();
    let ten: Vec<String> = research
        .session(&id)
        .await
        .unwrap()
        .sources
        .iter()
        .take(10)
        .map(|s| s.source_id.clone())
        .collect();
    let _ = research
        .compare(&id, "iterator vector", Some(&ten))
        .await
        .unwrap();
    println!("compare 10 sources: {:.1} ms", ms(t.elapsed()));

    // 3. Store.
    let t = Instant::now();
    let mut hashes = Vec::new();
    for i in 0..200u32 {
        let mut blob = vec![(i % 251) as u8; 100 * 1024];
        blob[..4].copy_from_slice(&i.to_le_bytes());
        hashes.push(store.put_blob(&blob).unwrap());
    }
    let write = t.elapsed();
    let t = Instant::now();
    for i in 0..200u32 {
        let mut blob = vec![(i % 251) as u8; 100 * 1024];
        blob[..4].copy_from_slice(&i.to_le_bytes());
        store.put_blob(&blob).unwrap();
    }
    let dedup = t.elapsed();
    let t = Instant::now();
    for h in &hashes {
        store.get_blob(h).unwrap();
    }
    println!(
        "store: 200 × 100 KB writes {:.0} ms (atomic, fsync), duplicate writes {:.0} ms, verified reads {:.0} ms",
        ms(write),
        ms(dedup),
        ms(t.elapsed())
    );
    let t = Instant::now();
    let protected: HashSet<String> = research
        .session(&id)
        .await
        .unwrap()
        .live_snapshots()
        .cloned()
        .collect();
    let r = store.gc(&RetentionPolicy::default(), &protected).unwrap();
    println!(
        "gc: {:.0} ms, {} protected, usage {} MB",
        ms(t.elapsed()),
        r.protected_snapshots,
        r.usage_after.total_bytes / (1024 * 1024)
    );
    let _ = std::fs::remove_dir_all(root);
}
