//! The demo API end to end, against a local web server: security guard,
//! static interface, the research flow, events and key handling.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use findrite_research::RetentionPolicy;
use findrite_research_core::query::SearchKind;
use findrite_research_demo::{build, router, DemoConfig};
use findrite_search::*;
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

const PORT: u16 = 3399;

async fn site() -> String {
    let pages: Vec<(&'static str, String)> = vec![
        ("/robots.txt", "User-agent: *\nAllow: /\n".into()),
        (
            "/a.html",
            "<!doctype html><html lang=\"en\"><head><title>Ownership</title></head><body><nav>Menu</nav><main><h1>Ownership</h1>\
             <p>The borrow checker enforces ownership at compile time. Each value has one owner.</p>\
             <p>Café owners drop values when they go out of scope.</p></main></body></html>"
                .into(),
        ),
    ];
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let pages = pages.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split(' ').nth(1).unwrap_or("/").to_string();
                let (status, ct, body) = match pages.iter().find(|(p, _)| *p == path) {
                    Some((p, b)) => (
                        200,
                        if p.ends_with(".txt") {
                            "text/plain"
                        } else {
                            "text/html; charset=utf-8"
                        },
                        b.clone(),
                    ),
                    None => (404, "text/plain", "missing".into()),
                };
                let resp = format!("HTTP/1.1 {status} X\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

struct Fixed(ProviderInfo, String);

#[async_trait]
impl Provider for Fixed {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }
    fn has_key(&self) -> bool {
        false
    }
    async fn search(&self, q: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let items = if q.page == 1 {
            vec![ProviderItem::new(
                self.1.clone(),
                "Ownership",
                "snippet",
                SearchKind::Web,
            )]
        } else {
            vec![]
        };
        Ok(ProviderPage {
            items,
            ..ProviderPage::default()
        })
    }
}

fn engine(base: &str) -> SearchEngine {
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
            max_concurrent: 2,
        },
        cache_ttl_secs: 60,
        max_page_size: 10,
        notes: "",
    };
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
        vec![Arc::new(Fixed(info, format!("{base}/a.html")))],
        settings,
    ))
}

fn data_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "findrite-demo-{name}-{}-{}",
        std::process::id(),
        name.len()
    ))
}

fn app(name: &str, base: &str) -> axum::Router {
    let dir = data_dir(name);
    let _ = std::fs::remove_dir_all(&dir);
    let config = DemoConfig {
        port: PORT,
        data_dir: dir,
        retention: RetentionPolicy::default(),
        allow_private_addresses: true,
    };
    router(build(config, Some(engine(base))).unwrap())
}

async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, format!("127.0.0.1:{PORT}"));
    let body = match body {
        Some(v) => {
            req = req
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ORIGIN, format!("http://127.0.0.1:{PORT}"));
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into())),
    )
}

#[tokio::test]
async fn the_guard_refuses_rebinding_cross_origin_and_form_posts() {
    let base = site().await;
    let app = app("guard", &base);
    let send = |req: Request<Body>| async { app.clone().oneshot(req).await.unwrap() };

    let res = send(
        Request::get("/")
            .header(header::HOST, "evil.example:3399")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::MISDIRECTED_REQUEST);

    let res = send(
        Request::post("/api/sessions")
            .header(header::HOST, format!("127.0.0.1:{PORT}"))
            .header(header::ORIGIN, "https://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let res = send(
        Request::post("/api/sessions")
            .header(header::HOST, format!("localhost:{PORT}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("title=x"))
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let res = send(
        Request::get("/")
            .header(header::HOST, format!("localhost:{PORT}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let csp = res
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        csp.contains("default-src 'none'")
            && csp.contains("script-src 'self'")
            && csp.contains("frame-ancestors 'none'")
    );
    assert_eq!(
        res.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
}

#[test]
fn the_interface_never_parses_fetched_content_as_html() {
    let js = include_str!("../web/app.js");
    for banned in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
    ] {
        assert!(!js.contains(banned), "{banned} found in app.js");
    }
    let html = include_str!("../web/index.html");
    assert!(
        !html.contains("<script>") && !html.contains("style="),
        "no inline script or style (CSP)"
    );
}

#[tokio::test]
async fn the_research_flow_over_http() {
    let base = site().await;
    let app = app("flow", &base);

    let (s, session) = call(
        &app,
        "POST",
        "/api/sessions",
        Some(json!({ "title": "Ownership" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{session}");
    let id = session["id"].as_str().unwrap().to_string();

    let (s, job) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/search"),
        Some(json!({ "query": { "text": "ownership" }, "auto_extract": 1 })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{job}");

    let mut session = Value::Null;
    for _ in 0..200 {
        let (_, v) = call(&app, "GET", &format!("/api/sessions/{id}"), None).await;
        if v["sources"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["state"] == "ready"))
        {
            session = v;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let source = &session["sources"][0];
    assert_eq!(source["state"], "ready", "{session}");
    let snapshot_id = source["snapshot_id"].as_str().unwrap();

    let (_, snap) = call(&app, "GET", &format!("/api/snapshots/{snapshot_id}"), None).await;
    let block = snap["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["text"].as_str().unwrap().starts_with("Café"))
        .unwrap()
        .clone();
    let (s, citation) = call(
        &app,
        "POST",
        "/api/cite",
        Some(json!({ "snapshot_id": snapshot_id, "node_id": block["node_id"], "start": 0, "end": 4 })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{citation}");
    assert_eq!(citation["quote"], "Café", "character offsets, not bytes");
    let (_, v) = call(
        &app,
        "POST",
        "/api/citations/validate",
        Some(citation.clone()),
    )
    .await;
    assert_eq!(v["valid"], true);
    let mut forged = citation.clone();
    forged["quote"] = json!("Cafe");
    let (_, v) = call(&app, "POST", "/api/citations/validate", Some(forged)).await;
    assert_eq!(v["valid"], false);

    let (s, md) = call(
        &app,
        "GET",
        &format!("/api/snapshots/{snapshot_id}/markdown"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(md.as_str().unwrap().contains("borrow checker"));

    let (s, summary) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/summary"),
        Some(json!({ "query": "borrow checker" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{summary}");
    assert_eq!(summary["kind"], "extractive");
    assert!(summary["paragraphs"][0]["citations"][0]["quote"]
        .as_str()
        .unwrap()
        .contains("borrow checker"));

    let (s, v) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/summary"),
        Some(json!({ "query": "x", "provider": "generative", "consent": true })),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");

    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/compare"),
        Some(json!({ "query": "owner" })),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let (_, saved) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/save"),
        Some(json!({})),
    )
    .await;
    assert_eq!(saved["results"][0]["outcome"]["result"], "saved", "{saved}");
    let (_, k) = call(&app, "GET", "/api/knowledge", None).await;
    assert_eq!(k["items"].as_array().unwrap().len(), 1);

    let (_, d) = call(&app, "GET", "/api/diagnostics", None).await;
    assert!(d["extraction"]["levels"]
        .as_array()
        .unwrap()
        .contains(&json!("static")));
    let (_, c) = call(&app, "GET", "/api/cache", None).await;
    assert!(c["usage"]["snapshots"].as_u64().unwrap() >= 1);

    // Pause / resume over HTTP.
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/control/pause"),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/control/pause"),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = call(
        &app,
        "POST",
        &format!("/api/sessions/{id}/control/resume"),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // Events are replayed with their numbers for reconnecting clients.
    let req = Request::get(format!("/api/sessions/{id}/events?after=1"))
        .header(header::HOST, format!("127.0.0.1:{PORT}"))
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        res.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    let mut stream = res.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&first);
    assert!(text.contains("id: 2"), "{text}");

    let _ = std::fs::remove_dir_all(data_dir("flow"));
}

#[tokio::test]
async fn provider_keys_are_accepted_but_never_returned() {
    // The real provider registry (building it sends no requests).
    let dir = data_dir("keys");
    let _ = std::fs::remove_dir_all(&dir);
    let config = DemoConfig {
        port: PORT,
        data_dir: dir,
        retention: RetentionPolicy::default(),
        allow_private_addresses: false,
    };
    let app = router(build(config, None).unwrap());
    let (s, v) = call(
        &app,
        "PUT",
        "/api/providers/github",
        Some(json!({ "key": "ghp_secret_value", "enabled": true })),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(!v.to_string().contains("ghp_secret_value"));
    let github = v["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "github")
        .unwrap();
    assert_eq!(github["has_key"], true);
    // Metered providers stay unusable until spending is authorised.
    let (_, v) = call(
        &app,
        "PUT",
        "/api/providers/brave",
        Some(json!({ "key": "brave_secret", "enabled": true })),
    )
    .await;
    let brave = v["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "brave")
        .unwrap();
    assert_eq!(brave["eligibility"], "needs_metered_authorization");
    let (_, v) = call(
        &app,
        "PUT",
        "/api/intelligence/generative",
        Some(json!({ "key": "sk-secret" })),
    )
    .await;
    assert!(!v.to_string().contains("sk-secret"));
    let (s, _) = call(&app, "PUT", "/api/providers/nope", Some(json!({}))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(data_dir("keys"));
}
