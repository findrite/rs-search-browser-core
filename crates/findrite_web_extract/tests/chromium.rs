//! Level 3 with a real installed Chrome or Edge. Built only with the
//! `chromium` feature; skipped when no browser is found.

#![cfg(feature = "chromium")]

use std::time::Duration;

use findrite_web_extract::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const SCRIPTED: &str = r#"<!doctype html><html><head><title>App</title>
<script src="/app.js"></script></head><body><div id="root"></div>
<noscript>Enable JavaScript to view this page.</noscript></body></html>"#;

const APP_JS: &str = r#"document.addEventListener('DOMContentLoaded', function () {
  document.getElementById('root').innerHTML =
    '<main><h1>Rendered heading</h1><p>This paragraph exists only after the script runs, so a static read cannot see it.</p></main>';
});"#;

async fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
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
                let path = head.split(' ').nth(1).unwrap_or("/");
                let (status, ct, body) = match path {
                    "/robots.txt" => (404, "text/plain", "".to_string()),
                    "/app.js" => (200, "application/javascript", APP_JS.to_string()),
                    p if p.starts_with("/page") => (200, "text/html", SCRIPTED.to_string()),
                    _ => (404, "text/plain", "".to_string()),
                };
                let out = format!("HTTP/1.1 {status} X\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = socket.write_all(out.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

/// The lightest level that runs scripts in this build: the V8 engine when
/// it is built in (Chromium is then never launched for this page), else
/// Chromium.
const SCRIPT_LEVEL: &str = if cfg!(feature = "engine") {
    "engine"
} else {
    "chromium"
};

fn extractor() -> Option<Extractor> {
    let ex = Extractor::new(ExtractorConfig {
        allow_private_addresses: true,
        min_delay: Duration::ZERO,
        tier: Some(DeviceTier::Gb8),
        ..ExtractorConfig::default()
    })
    .unwrap();
    if !ex.levels().contains(&Level::Chromium) {
        println!("no Chrome or Edge found; skipped");
        return None;
    }
    Some(ex)
}

#[tokio::test]
async fn a_scripted_page_is_planned_for_the_lightest_script_level_and_read_fully() {
    let Some(ex) = extractor() else { return };
    let base = serve().await;
    let doc = ex
        .extract(
            &format!("{base}/page"),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    println!("{:#?}", doc.report.steps);
    let assessment = doc.report.assessment.as_ref().unwrap();
    assert!(assessment.needs_scripts, "{assessment:?}");
    assert_eq!(doc.report.planned_level.as_deref(), Some(SCRIPT_LEVEL));
    assert_eq!(doc.report.level.as_deref(), Some(SCRIPT_LEVEL));
    assert!(
        doc.text().contains("exists only after the script runs"),
        "{}",
        doc.text()
    );
    assert!(!doc.report.busy_fallback);
    assert_eq!(
        doc.raw,
        SCRIPTED.as_bytes(),
        "the fetched body is kept, not the rendered DOM"
    );
    assert!(
        doc.html.as_deref().unwrap().contains("Rendered heading"),
        "rendered DOM kept separately"
    );
}

#[tokio::test]
async fn concurrent_heavy_reads_queue_instead_of_falling_back() {
    let Some(ex) = extractor() else { return };
    let base = serve().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (url_a, url_b) = (format!("{base}/page-a"), format!("{base}/page-b"));
    let options = ExtractOptions::default();
    let cancel = CancellationToken::new();
    let a = ex.extract(&url_a, &options, &cancel, Some(&tx));
    let b = ex.extract(&url_b, &options, &cancel, Some(&tx));
    let (a, b) = tokio::join!(a, b);
    let (a, b) = (a.unwrap(), b.unwrap());
    for doc in [&a, &b] {
        assert_eq!(doc.report.level.as_deref(), Some(SCRIPT_LEVEL));
        assert!(!doc.report.busy_fallback, "{:#?}", doc.report.steps);
        assert!(doc.text().contains("exists only after the script runs"));
    }
    let mut queued = 0;
    while let Ok(p) = rx.try_recv() {
        if matches!(p, ExtractProgress::Queued { .. }) {
            queued += 1;
        }
    }
    assert_eq!(
        queued, 1,
        "the 8 GB tier has one engine slot and one browser slot; the second read waited for it"
    );
    assert!(a.report.queued_ms > 0 || b.report.queued_ms > 0);
}

#[tokio::test]
async fn an_explicit_chromium_request_uses_chromium() {
    let Some(ex) = extractor() else { return };
    let base = serve().await;
    let options = ExtractOptions {
        level: Some(Level::Chromium),
    };
    let doc = ex
        .extract(
            &format!("{base}/page"),
            &options,
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        doc.report.level.as_deref(),
        Some("chromium"),
        "{:#?}",
        doc.report.steps
    );
    assert!(doc.text().contains("exists only after the script runs"));
}
