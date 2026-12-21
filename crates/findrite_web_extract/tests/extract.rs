//! Extraction against a local server: one fetch per URL, dispatch by format,
//! bytes kept, robots.txt honoured, cancellation, crawling.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use findrite_research_core::ids::sha256_hex;
use findrite_web_extract::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

type Routes = Arc<HashMap<String, (u16, String, Vec<u8>, u64)>>;

struct Server {
    base: String,
    hits: Arc<Mutex<HashMap<String, usize>>>,
}

impl Server {
    fn hits(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

async fn serve(routes: Vec<(&str, u16, &str, Vec<u8>, u64)>) -> Server {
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
                let mut extra = String::new();
                if status == 302 {
                    extra = format!("location: {}\r\n", String::from_utf8_lossy(&body));
                }
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {ct}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            });
        }
    });
    Server {
        base: format!("http://{addr}"),
        hits,
    }
}

const ARTICLE: &str = r#"<!doctype html><html lang="en"><head><title>Ownership</title></head><body>
<nav><a href="/">Home</a></nav>
<main><h1>Ownership</h1><p>Each value in Rust has an owner. There can only be one owner at a time.</p>
<p>When the owner goes out of scope, the value will be dropped. See <a href="/borrowing.html">borrowing</a>.</p></main>
</body></html>"#;

const BORROWING: &str = r#"<!doctype html><html><head><title>Borrowing</title></head><body><main>
<h1>Borrowing</h1><p>References borrow values without owning them.</p><a href="/article.html">back</a> <a href="/lifetimes.html">lifetimes</a></main></body></html>"#;

/// A one-page PDF whose text layer holds `lines`.
fn pdf_with(lines: &[&str]) -> Vec<u8> {
    let mut content = String::from("BT /F1 12 Tf 72 720 Td 14 TL\n");
    for line in lines {
        content.push_str(&format!(
            "({}) Tj T*\n",
            line.replace('(', "\\(").replace(')', "\\)")
        ));
    }
    content.push_str("ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

fn extractor() -> Extractor {
    Extractor::new(ExtractorConfig {
        allow_private_addresses: true,
        min_delay: Duration::ZERO,
        tier: Some(DeviceTier::Gb8),
        ..ExtractorConfig::default()
    })
    .unwrap()
}

async fn standard_server() -> Server {
    let png = b"\x89PNG\r\n\x1a\n0000IHDR".to_vec();
    serve(vec![
        (
            "/robots.txt",
            200,
            "text/plain",
            b"User-agent: *\nDisallow: /private/\n".to_vec(),
            0,
        ),
        (
            "/article.html",
            200,
            "text/html; charset=utf-8",
            ARTICLE.as_bytes().to_vec(),
            0,
        ),
        (
            "/borrowing.html",
            200,
            "text/html",
            BORROWING.as_bytes().to_vec(),
            0,
        ),
        (
            "/lifetimes.html",
            200,
            "text/html",
            b"<html><body><p>Lifetimes.</p></body></html>".to_vec(),
            0,
        ),
        (
            "/",
            200,
            "text/html",
            b"<html><body><a href=\"/article.html\">start</a></body></html>".to_vec(),
            0,
        ),
        ("/image.png", 200, "image/png", png, 0),
        (
            "/notes.txt",
            200,
            "text/plain",
            b"First note.\n\nSecond note\ncontinues.".to_vec(),
            0,
        ),
        (
            "/paper.pdf",
            200,
            "application/pdf",
            pdf_with(&["Ownership in Rust", "Values have one owner."]),
            0,
        ),
        (
            "/report",
            200,
            "application/octet-stream",
            pdf_with(&["Undeclared PDF"]),
            0,
        ),
        (
            "/fake.pdf",
            200,
            "application/pdf",
            b"<html>not a pdf</html>".to_vec(),
            0,
        ),
        (
            "/private/secret.html",
            200,
            "text/html",
            b"<p>secret</p>".to_vec(),
            0,
        ),
        (
            "/slow.html",
            200,
            "text/html",
            ARTICLE.as_bytes().to_vec(),
            10_000,
        ),
        ("/moved", 302, "text/plain", b"/article.html".to_vec(), 0),
    ])
    .await
}

#[tokio::test]
async fn html_is_read_once_into_blocks_links_and_structure() {
    let server = standard_server().await;
    let ex = extractor();
    let url = format!("{}/article.html", server.base);
    let doc = ex
        .extract(
            &url,
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(doc.format, DocFormat::Html);
    assert_eq!(server.hits("/article.html"), 1, "fetched exactly once");
    assert_eq!(doc.report.engine, "browser_oxide");
    assert_eq!(doc.report.level.as_deref(), Some("static"));
    assert_eq!(doc.report.planned_level.as_deref(), Some("static"));
    assert_eq!(doc.report.completeness, Completeness::Complete);
    assert!(
        doc.report
            .warnings
            .iter()
            .any(|w| w.starts_with("scripts:")),
        "backend limits are reported as warnings"
    );
    let main: Vec<&str> = doc
        .blocks
        .iter()
        .filter(|b| !b.boilerplate)
        .map(|b| b.text.as_str())
        .collect();
    assert_eq!(main[0], "Ownership");
    assert!(main[1].starts_with("Each value in Rust has an owner."));
    assert_eq!(
        doc.blocks
            .iter()
            .find(|b| b.text.starts_with("When the owner"))
            .unwrap()
            .heading
            .as_deref(),
        Some("Ownership")
    );
    assert!(doc
        .links
        .iter()
        .any(|l| l.url.ends_with("/borrowing.html") && l.same_site));
    assert_eq!(doc.metadata.title.as_deref(), Some("Ownership"));
    assert_eq!(
        doc.structure.as_ref().unwrap()["schemaVersion"],
        "0.1-draft"
    );
    assert_eq!(doc.raw, ARTICLE.as_bytes(), "the body is kept exactly");
    assert_eq!(doc.fetch.sha256, sha256_hex(ARTICLE.as_bytes()));
    assert!(doc.fetch.user_agent.starts_with("FindriteDocumentEngine/"));
    assert!(doc.markdown.as_deref().unwrap().contains("# Ownership"));
}

#[tokio::test]
async fn redirects_are_followed_and_reported() {
    let server = standard_server().await;
    let doc = extractor()
        .extract(
            &format!("{}/moved", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert!(doc.fetch.final_url.ends_with("/article.html"));
    assert_eq!(doc.fetch.redirects, 1);
}

#[tokio::test]
async fn files_without_a_reader_keep_their_bytes() {
    let server = standard_server().await;
    let ex = extractor();
    let doc = ex
        .extract(
            &format!("{}/image.png", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        doc.format,
        DocFormat::Other {
            mime: Some("image/png".into())
        }
    );
    assert!(matches!(
        doc.report.completeness,
        Completeness::BytesOnly { .. }
    ));
    assert_eq!(doc.raw, b"\x89PNG\r\n\x1a\n0000IHDR");
    assert!(doc.blocks.is_empty());

    // A file declared as PDF that is not one is never handed to a parser.
    let fake = ex
        .extract(
            &format!("{}/fake.pdf", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        fake.format,
        DocFormat::Other {
            mime: Some("application/pdf".into())
        }
    );
    assert_eq!(fake.raw, b"<html>not a pdf</html>");
}

#[tokio::test]
async fn plain_text_is_split_into_paragraphs() {
    let server = standard_server().await;
    let doc = extractor()
        .extract(
            &format!("{}/notes.txt", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    let texts: Vec<&str> = doc.blocks.iter().map(|b| b.text.as_str()).collect();
    assert_eq!(texts, ["First note.", "Second note continues."]);
    assert_eq!(doc.report.engine, "text");
}

#[tokio::test]
async fn pdfs_are_read_or_kept_depending_on_the_build() {
    let server = standard_server().await;
    let ex = extractor();
    for path in ["/paper.pdf", "/report"] {
        let doc = ex
            .extract(
                &format!("{}{path}", server.base),
                &ExtractOptions::default(),
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(doc.format, DocFormat::Pdf, "{path}: magic bytes decide");
        assert!(doc.raw.starts_with(b"%PDF-1.4"), "bytes kept");
        if cfg!(feature = "pdf") {
            assert_eq!(doc.report.engine, "pdf_oxide");
            assert_eq!(doc.metadata.pages, Some(1));
            assert!(
                doc.text().contains(if path == "/report" {
                    "Undeclared PDF"
                } else {
                    "Values have one owner."
                }),
                "{:?}",
                doc.blocks
            );
            assert!(doc.blocks.iter().all(|b| b.page == Some(1)));
        } else {
            assert_eq!(doc.report.engine, "bytes");
            assert!(matches!(
                doc.report.completeness,
                Completeness::BytesOnly { .. }
            ));
        }
    }
}

#[cfg(feature = "office")]
#[tokio::test]
async fn office_documents_are_read() {
    let mut docx = std::io::Cursor::new(Vec::new());
    office_oxide::create::create_from_markdown_to_writer(
        "# Quarterly report\n\nRevenue grew in every region.\n\n- North\n- South\n",
        office_oxide::DocumentFormat::Docx,
        &mut docx,
    )
    .unwrap();
    let bytes = docx.into_inner();
    let server = serve(vec![(
        "/report.docx",
        200,
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        bytes.clone(),
        0,
    )])
    .await;
    let doc = extractor()
        .extract(
            &format!("{}/report.docx", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        doc.format,
        DocFormat::Office {
            kind: "docx".into()
        }
    );
    assert_eq!(doc.report.engine, "office_oxide");
    assert!(
        doc.text().contains("Revenue grew in every region."),
        "{}",
        doc.text()
    );
    assert_eq!(doc.raw, bytes);
}

#[tokio::test]
async fn robots_txt_is_honoured() {
    let server = standard_server().await;
    let err = extractor()
        .extract(
            &format!("{}/private/secret.html", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "robots_disallowed");
    assert_eq!(server.hits("/private/secret.html"), 0);
}

#[tokio::test]
async fn http_errors_and_private_addresses() {
    let server = standard_server().await;
    let err = extractor()
        .extract(
            &format!("{}/missing", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, ExtractError::HttpStatus { status: 404 });
    assert!(!err.retryable());
    // The default configuration refuses local addresses.
    let strict = Extractor::new(ExtractorConfig {
        tier: Some(DeviceTier::Gb8),
        ..ExtractorConfig::default()
    })
    .unwrap();
    let err = strict
        .extract(
            &format!("{}/article.html", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "private_address");
}

#[tokio::test]
async fn cancellation_stops_a_slow_read() {
    let server = standard_server().await;
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        c.cancel();
    });
    let started = std::time::Instant::now();
    let err = extractor()
        .extract(
            &format!("{}/slow.html", server.base),
            &ExtractOptions::default(),
            &cancel,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, ExtractError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn progress_is_streamed() {
    let server = standard_server().await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    extractor()
        .extract(
            &format!("{}/article.html", server.base),
            &ExtractOptions::default(),
            &CancellationToken::new(),
            Some(&tx),
        )
        .await
        .unwrap();
    let mut kinds = Vec::new();
    while let Ok(p) = rx.try_recv() {
        kinds.push(match p {
            ExtractProgress::Fetching { .. } => "fetching",
            ExtractProgress::Fetched { .. } => "fetched",
            ExtractProgress::Queued { .. } => "queued",
            ExtractProgress::Reading { .. } => "reading",
        });
    }
    assert_eq!(kinds, ["fetching", "fetched", "reading"]);
}

#[tokio::test]
async fn crawling_reads_linked_pages_and_reports_discoveries() {
    let server = standard_server().await;
    let ex = extractor();
    let mut seen = Vec::new();
    let summary = ex
        .crawl(
            &CrawlRequest {
                seed: format!("{}/article.html", server.base),
                max_pages: 3,
                max_depth: 1,
                ..CrawlRequest::default()
            },
            &CancellationToken::new(),
            |page| seen.push(page.url.clone()),
        )
        .await;
    assert!(!summary.cancelled);
    let fetched: Vec<&str> = summary
        .pages
        .iter()
        .filter(|p| p.outcome == "fetched")
        .map(|p| p.url.as_str())
        .collect();
    // Breadth first: the seed, then its links in page order (`/`, borrowing).
    assert_eq!(fetched.len(), 3, "{:#?}", summary.pages);
    assert!(fetched.iter().any(|u| u.ends_with("/borrowing.html")));
    assert!(
        !summary
            .discovered
            .iter()
            .any(|u| u.ends_with("/borrowing.html")),
        "read pages are not listed as discovered"
    );
    assert_eq!(seen.len(), summary.pages.len(), "pages were streamed");
    assert!(
        summary
            .discovered
            .iter()
            .any(|u| u.ends_with("/lifetimes.html")),
        "{:?}",
        summary.discovered
    );
}
