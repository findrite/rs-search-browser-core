//! Local demo server for the Findrite research engine.
//!
//! Every page in the interface calls the real backend: searches go to the
//! enabled providers, extraction goes through BrowserOxide, and sessions are
//! kept in the filesystem store. Nothing in the interface is a mock.
//!
//! Security: the server binds to 127.0.0.1 only, accepts only `localhost`
//! and `127.0.0.1` Host headers (DNS-rebinding defence), requires a JSON
//! body and a same-origin `Origin` for every state-changing request (CSRF
//! defence), and sends a strict Content-Security-Policy. Fetched documents
//! are never rendered as HTML: the interface shows extracted text only, and
//! original bytes are served as attachments.

pub mod generative;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use findrite_research::*;
use findrite_research_core::citation::Citation;
use findrite_research_core::evidence::SummaryOptions;
use findrite_research_core::query::ResearchQuery;
use findrite_search::{ProviderSettings, Registry, SearchEngine, SearchSettings};
use findrite_web_extract::{CrawlRequest, ExtractOptions, Extractor, ExtractorConfig, Level};
use futures::stream::{self, Stream, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

/// How the demo is started.
#[derive(Debug, Clone)]
pub struct DemoConfig {
    pub port: u16,
    pub data_dir: PathBuf,
    pub retention: RetentionPolicy,
    /// Allow fetching private and loopback addresses (tests only).
    pub allow_private_addresses: bool,
}

pub struct App {
    pub research: Research,
    pub settings: Mutex<SearchSettings>,
    pub generative: generative::GenerativeSlot,
    pub config: DemoConfig,
    pub started: std::time::Instant,
}

pub type Shared = Arc<App>;

/// Builds the service: store, knowledge, search and extraction.
pub fn build(config: DemoConfig, search: Option<SearchEngine>) -> Result<Shared, String> {
    let store: Arc<dyn Store> =
        Arc::new(FsStore::open(config.data_dir.join("cache")).map_err(|e| e.to_string())?);
    let knowledge: Arc<dyn KnowledgeSink> = Arc::new(
        LocalKnowledgeStore::open(config.data_dir.join("knowledge")).map_err(|e| e.to_string())?,
    );
    let settings = SearchSettings::default().with_environment_keys();
    let search = match search {
        Some(s) => s,
        None => SearchEngine::new(Registry::new(settings.clone())?),
    };
    let extractor = Extractor::new(ExtractorConfig {
        allow_private_addresses: config.allow_private_addresses,
        ..ExtractorConfig::default()
    })
    .map_err(|e| e.to_string())?;
    let research = Research::open(
        store,
        search,
        extractor,
        Arc::new(DefaultPermissions::default()),
        knowledge,
        ResearchConfig {
            retention: config.retention,
            ..ResearchConfig::default()
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(Arc::new(App {
        research,
        settings: Mutex::new(settings),
        generative: generative::GenerativeSlot::default(),
        config,
        started: std::time::Instant::now(),
    }))
}

// ---- errors ------------------------------------------------------------

pub struct ApiError(StatusCode, String);

impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }
    fn not_found(message: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, message.into())
    }
}

impl From<ResearchError> for ApiError {
    fn from(e: ResearchError) -> Self {
        let status = match &e {
            ResearchError::NotFound(_) => StatusCode::NOT_FOUND,
            ResearchError::Invalid(_) => StatusCode::BAD_REQUEST,
            ResearchError::Limit(_) => StatusCode::UNPROCESSABLE_ENTITY,
            ResearchError::Permission(_) => StatusCode::FORBIDDEN,
            ResearchError::Conflict(_) => StatusCode::CONFLICT,
            ResearchError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, e.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

fn ok<T>(value: T) -> ApiResult<T> {
    Ok(Json(value))
}

// ---- security ----------------------------------------------------------

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; \
                   font-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

async fn guard(State(app): State<Shared>, request: Request, next: Next) -> Response {
    let port = app.config.port;
    let host_ok = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(|h| h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}"))
        .unwrap_or(false);
    if !host_ok {
        return ApiError(
            StatusCode::MISDIRECTED_REQUEST,
            "unexpected Host header".into(),
        )
        .into_response();
    }
    let changes_state = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if changes_state {
        let origin_ok = match request
            .headers()
            .get(header::ORIGIN)
            .and_then(|o| o.to_str().ok())
        {
            None => true, // non-browser clients
            Some(o) => {
                o == format!("http://127.0.0.1:{port}") || o == format!("http://localhost:{port}")
            }
        };
        if !origin_ok {
            return ApiError(StatusCode::FORBIDDEN, "cross-origin request refused".into())
                .into_response();
        }
        let json_body = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|c| c.to_str().ok())
            .map(|c| c.starts_with("application/json"))
            .unwrap_or(false);
        if !json_body {
            return ApiError(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "send a JSON body".into(),
            )
            .into_response();
        }
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// ---- static interface --------------------------------------------------

async fn index() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        include_str!("../web/index.html"),
    )
}
async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../web/app.js"),
    )
}
async fn styles() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../web/app.css"),
    )
}

// ---- router ------------------------------------------------------------

pub fn router(app: Shared) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/app.js", get(script))
        .route("/app.css", get(styles))
        .route("/api/diagnostics", get(diagnostics))
        .route("/api/providers", get(providers))
        .route("/api/providers/{id}", put(update_provider))
        .route("/api/search", post(quick_search))
        .route("/api/extract", post(quick_extract))
        .route("/api/sessions", get(sessions).post(create_session))
        .route(
            "/api/sessions/{id}",
            get(session).patch(rename_session).delete(delete_session),
        )
        .route("/api/sessions/{id}/events", get(events))
        .route("/api/sessions/{id}/jobs", get(jobs))
        .route("/api/sessions/{id}/search", post(session_search))
        .route("/api/sessions/{id}/urls", post(add_urls))
        .route("/api/sessions/{id}/extract", post(extract))
        .route("/api/sessions/{id}/extract-more", post(extract_more))
        .route("/api/sessions/{id}/crawl", post(crawl))
        .route("/api/sessions/{id}/control/{action}", post(control))
        .route(
            "/api/sessions/{id}/sources/{source}/links",
            post(discover_links),
        )
        .route(
            "/api/sessions/{id}/sources/{source}/cancel",
            post(cancel_source),
        )
        .route(
            "/api/sessions/{id}/sources/{source}/retry",
            post(retry_source),
        )
        .route("/api/sessions/{id}/passages", post(passages))
        .route("/api/sessions/{id}/summary", post(summary))
        .route("/api/sessions/{id}/compare", post(compare))
        .route("/api/sessions/{id}/save", post(save))
        .route("/api/jobs/{job}/cancel", post(cancel_job))
        .route("/api/snapshots/{id}", get(snapshot))
        .route("/api/snapshots/{id}/{part}", get(snapshot_part))
        .route("/api/cite", post(cite))
        .route("/api/citations/validate", post(validate))
        .route("/api/knowledge", get(knowledge))
        .route(
            "/api/knowledge/{id}",
            get(knowledge_item).delete(knowledge_delete),
        )
        .route("/api/cache", get(cache))
        .route("/api/cache/collect", post(collect))
        .route("/api/intelligence", get(intelligence))
        .route("/api/intelligence/generative", put(configure_generative))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// Runs the server until the process stops.
pub async fn serve(app: Shared) -> std::io::Result<()> {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], app.config.port));
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!(
        "Findrite research demo: http://127.0.0.1:{}/",
        app.config.port
    );
    println!("Data directory: {}", app.config.data_dir.display());
    let research = app.research.clone();
    axum::serve(listener, router(app))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
            println!("Shutting down: writing sessions…");
        })
        .await?;
    // Session writes are coalesced; write everything before exiting.
    research
        .flush_all()
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))
}

// ---- diagnostics and providers ----------------------------------------

async fn diagnostics(State(app): State<Shared>) -> ApiResult<Value> {
    let ex = app.research.extractor();
    let search = app.research.search_engine();
    ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_secs": app.started.elapsed().as_secs(),
        "platform": { "os": std::env::consts::OS, "arch": std::env::consts::ARCH },
        "build": {
            "pdf": cfg!(feature = "pdf"), "office": cfg!(feature = "office"),
            "chromium": cfg!(feature = "chromium"), "engine": cfg!(feature = "engine"),
            "generative": cfg!(feature = "generative"),
        },
        "extraction": {
            "device_tier": format!("{:?}", ex.tier().tier),
            "auto_max_level": format!("{:?}", ex.tier().auto_max_level),
            "explicit_max_level": format!("{:?}", ex.tier().explicit_max_level),
            "levels": ex.levels().iter().map(|l| format!("{l:?}").to_lowercase()).collect::<Vec<_>>(),
            "engines": ex.engine_ids(),
            "scheduler": serde_json::to_value(ex.scheduler()).unwrap_or(Value::Null),
        },
        "search_cache": serde_json::to_value(search.cache().stats()).unwrap_or(Value::Null),
        "store": app.research.usage().ok(),
        "retention": app.research.retention(),
        "data_dir": app.config.data_dir,
    }))
}

async fn providers(State(app): State<Shared>) -> ApiResult<Value> {
    ok(json!({ "providers": app.research.search_engine().registry().statuses() }))
}

#[derive(Deserialize)]
struct ProviderUpdate {
    enabled: Option<bool>,
    key: Option<String>,
    #[serde(default)]
    clear_key: bool,
    keyless_acknowledged: Option<bool>,
    metered_authorized: Option<bool>,
}

async fn update_provider(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(u): Json<ProviderUpdate>,
) -> ApiResult<Value> {
    let engine = app.research.search_engine();
    if engine.registry().get(&id).is_none() {
        return Err(ApiError::not_found(format!("provider {id} not found")));
    }
    let settings = {
        let mut settings = app.settings.lock().unwrap_or_else(|p| p.into_inner());
        let entry: &mut ProviderSettings = settings.providers.entry(id.clone()).or_default();
        if let Some(v) = u.enabled {
            entry.enabled = v;
        }
        if let Some(k) = u
            .key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
        {
            entry.key = Some(k);
        }
        if u.clear_key {
            entry.key = None;
        }
        if let Some(v) = u.keyless_acknowledged {
            entry.keyless_acknowledged = v;
        }
        if let Some(v) = u.metered_authorized {
            entry.metered_authorized = v;
        }
        settings.clone()
    };
    let next = engine.reconfigured(settings).map_err(ApiError::bad)?;
    app.research.set_search_engine(next);
    providers(State(app)).await
}

// ---- stateless search and extraction ----------------------------------

async fn quick_search(
    State(app): State<Shared>,
    Json(query): Json<ResearchQuery>,
) -> ApiResult<Value> {
    if query.text.trim().is_empty() {
        return Err(ApiError::bad("the query is empty"));
    }
    let outcome = app
        .research
        .search_engine()
        .search(&query, CancellationToken::new(), None)
        .await;
    ok(serde_json::to_value(outcome).unwrap_or(Value::Null))
}

#[derive(Deserialize)]
struct ExtractRequest {
    url: String,
    level: Option<String>,
}

fn parse_level(level: Option<&str>) -> Result<Option<Level>, ApiError> {
    Ok(match level {
        None | Some("") | Some("auto") => None,
        Some("static") => Some(Level::Static),
        Some("engine") => Some(Level::Engine),
        Some("chromium") => Some(Level::Chromium),
        Some("vision") => Some(Level::Vision),
        Some(other) => return Err(ApiError::bad(format!("unknown level {other}"))),
    })
}

async fn quick_extract(
    State(app): State<Shared>,
    Json(r): Json<ExtractRequest>,
) -> ApiResult<Value> {
    app.research
        .permissions()
        .check_fetch(&r.url)
        .map_err(|e| ApiError(StatusCode::FORBIDDEN, e))?;
    let options = ExtractOptions {
        level: parse_level(r.level.as_deref())?,
    };
    let doc = app
        .research
        .extractor()
        .extract(&r.url, &options, &CancellationToken::new(), None)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("{}: {e}", e.code())))?;
    ok(serde_json::to_value(doc).unwrap_or(Value::Null))
}

// ---- sessions ----------------------------------------------------------

async fn sessions(State(app): State<Shared>) -> ApiResult<Value> {
    ok(json!({ "sessions": app.research.sessions().await }))
}

#[derive(Deserialize)]
struct NewSession {
    #[serde(default)]
    title: String,
    limits: Option<SessionLimits>,
}

async fn create_session(
    State(app): State<Shared>,
    Json(n): Json<NewSession>,
) -> ApiResult<Session> {
    ok(app.research.create_session(&n.title, n.limits).await?)
}

async fn session(State(app): State<Shared>, Path(id): Path<String>) -> ApiResult<Session> {
    ok(app.research.session(&id).await?)
}

#[derive(Deserialize)]
struct Rename {
    title: String,
}

async fn rename_session(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(r): Json<Rename>,
) -> ApiResult<Value> {
    app.research.rename(&id, &r.title).await?;
    ok(json!({ "ok": true }))
}

async fn delete_session(State(app): State<Shared>, Path(id): Path<String>) -> ApiResult<Value> {
    app.research.delete_session(&id).await?;
    ok(json!({ "ok": true }))
}

#[derive(Deserialize)]
struct After {
    after: Option<u64>,
}

async fn events(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Query(q): Query<After>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let after = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .or(q.after);
    let (replay, rx) = app.research.subscribe(&id, after)?;
    let to_event = |e: Envelope| {
        Event::default()
            .id(e.seq.to_string())
            .json_data(&e)
            .unwrap_or_default()
    };
    let replayed = stream::iter(replay.into_iter().map(move |e| Ok(to_event(e))));
    let live = stream::unfold(rx, move |mut rx| async move {
        let event = match rx.recv().await {
            Ok(e) => to_event(e),
            // The client fell behind: tell it to reload the session.
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                Event::default().event("lagged").data(n.to_string())
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
        };
        Some((Ok(event), rx))
    });
    Ok(Sse::new(replayed.chain(live))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn jobs(State(app): State<Shared>, Path(id): Path<String>) -> ApiResult<Value> {
    ok(json!({ "jobs": app.research.jobs(&id) }))
}

async fn cancel_job(State(app): State<Shared>, Path(job): Path<String>) -> ApiResult<Value> {
    ok(json!({ "cancelled": app.research.cancel_job(&job) }))
}

#[derive(Deserialize)]
struct SessionSearch {
    query: ResearchQuery,
    #[serde(default)]
    auto_extract: usize,
}

async fn session_search(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(s): Json<SessionSearch>,
) -> ApiResult<JobInfo> {
    ok(app
        .research
        .search(&id, s.query, s.auto_extract.min(50))
        .await?)
}

#[derive(Deserialize)]
struct Urls {
    urls: Vec<String>,
}

async fn add_urls(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(u): Json<Urls>,
) -> ApiResult<Value> {
    ok(json!({ "added": app.research.add_urls(&id, &u.urls).await? }))
}

#[derive(Deserialize)]
struct ExtractSources {
    source_ids: Vec<String>,
    level: Option<String>,
}

async fn extract(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(e): Json<ExtractSources>,
) -> ApiResult<Value> {
    let level = e.level.filter(|l| !l.is_empty() && l != "auto");
    ok(json!({ "queued": app.research.extract(&id, &e.source_ids, level.as_deref()).await? }))
}

#[derive(Deserialize)]
struct Count {
    count: usize,
}

async fn extract_more(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(c): Json<Count>,
) -> ApiResult<Value> {
    ok(json!({ "queued": app.research.extract_more(&id, c.count.min(100)).await? }))
}

async fn crawl(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(r): Json<CrawlRequest>,
) -> ApiResult<JobInfo> {
    ok(app.research.crawl(&id, r).await?)
}

async fn control(
    State(app): State<Shared>,
    Path((id, action)): Path<(String, String)>,
    Json(_): Json<Value>,
) -> ApiResult<Value> {
    let r = &app.research;
    match action.as_str() {
        "pause" => r.pause(&id).await?,
        "resume" => {
            r.resume(&id).await?;
        }
        "cancel" => r.cancel(&id).await?,
        "complete" => r.complete(&id).await?,
        "reopen" => r.reopen(&id).await?,
        other => return Err(ApiError::bad(format!("unknown action {other}"))),
    }
    ok(json!({ "ok": true }))
}

#[derive(Deserialize)]
struct Links {
    #[serde(default)]
    same_site_only: bool,
}

async fn discover_links(
    State(app): State<Shared>,
    Path((id, source)): Path<(String, String)>,
    Json(l): Json<Links>,
) -> ApiResult<Value> {
    ok(json!({ "added": app.research.discover_links(&id, &source, l.same_site_only).await? }))
}

async fn cancel_source(
    State(app): State<Shared>,
    Path((id, source)): Path<(String, String)>,
    Json(_): Json<Value>,
) -> ApiResult<Value> {
    app.research.cancel_source(&id, &source).await?;
    ok(json!({ "ok": true }))
}

#[derive(Deserialize)]
struct Retry {
    level: Option<String>,
}

async fn retry_source(
    State(app): State<Shared>,
    Path((id, source)): Path<(String, String)>,
    Json(r): Json<Retry>,
) -> ApiResult<Value> {
    let level = r.level.filter(|l| !l.is_empty() && l != "auto");
    app.research.retry(&id, &source, level.as_deref()).await?;
    ok(json!({ "ok": true }))
}

// ---- evidence ----------------------------------------------------------

#[derive(Deserialize)]
struct PassageQuery {
    query: String,
    #[serde(default = "ten")]
    k: usize,
    sources: Option<Vec<String>>,
}

fn ten() -> usize {
    10
}

async fn passages(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(q): Json<PassageQuery>,
) -> ApiResult<Value> {
    let (passages, missing) = app
        .research
        .passages(&id, &q.query, q.k, q.sources.as_deref())
        .await?;
    ok(json!({ "passages": passages, "missing_sources": missing }))
}

#[derive(Deserialize)]
struct SummaryRequestBody {
    query: Option<String>,
    sources: Option<Vec<String>>,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    consent: bool,
    options: Option<SummaryOptions>,
}

async fn summary(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<SummaryRequestBody>,
) -> ApiResult<IntelligenceSummary> {
    let options = b.options.unwrap_or_default();
    let query = b.query.as_deref().filter(|q| !q.trim().is_empty());
    let sources = b.sources.as_deref().filter(|s| !s.is_empty());
    let summary = match b.provider.as_str() {
        "" | "extractive" => {
            app.research
                .summarize(&id, query, sources, &ExtractiveProvider, false, options)
                .await?
        }
        "generative" => {
            let provider = app.generative.provider().ok_or_else(|| {
                ApiError(
                    StatusCode::CONFLICT,
                    "the generative provider is not configured (it needs your own API key)".into(),
                )
            })?;
            app.research
                .summarize(&id, query, sources, provider.as_ref(), b.consent, options)
                .await?
        }
        other => return Err(ApiError::bad(format!("unknown provider {other}"))),
    };
    ok(summary)
}

#[derive(Deserialize)]
struct CompareBody {
    query: String,
    sources: Option<Vec<String>>,
}

async fn compare(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<CompareBody>,
) -> ApiResult<Value> {
    let sources = b.sources.as_deref().filter(|s| !s.is_empty());
    ok(
        serde_json::to_value(app.research.compare(&id, &b.query, sources).await?)
            .unwrap_or(Value::Null),
    )
}

#[derive(Deserialize)]
struct SaveBody {
    #[serde(default)]
    source_ids: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    note: Option<String>,
}

async fn save(
    State(app): State<Shared>,
    Path(id): Path<String>,
    Json(b): Json<SaveBody>,
) -> ApiResult<Value> {
    ok(json!({ "results": app.research.save(&id, &b.source_ids, b.tags, b.note).await? }))
}

// ---- documents and citations ------------------------------------------

async fn snapshot(State(app): State<Shared>, Path(id): Path<String>) -> ApiResult<Snapshot> {
    ok(app.research.snapshot(&id)?)
}

async fn snapshot_part(
    State(app): State<Shared>,
    Path((id, part)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let snap = app.research.snapshot(&id)?;
    let (hash, content_type, attachment) = match part.as_str() {
        "markdown" => (
            snap.markdown_blob.clone(),
            "text/markdown; charset=utf-8",
            false,
        ),
        "structure" => (snap.structure_blob.clone(), "application/json", false),
        "raw" => (
            Some(snap.raw_blob.clone()),
            "application/octet-stream",
            true,
        ),
        "html" => (snap.html_blob.clone(), "application/octet-stream", true),
        _ => return Err(ApiError::not_found(format!("no part {part}"))),
    };
    let hash = hash.ok_or_else(|| ApiError::not_found(format!("this document has no {part}")))?;
    let bytes = app.research.blob(&hash)?;
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    if attachment {
        let name = format!("attachment; filename=\"{}-{}.bin\"", id, part);
        if let Ok(v) = HeaderValue::from_str(&name) {
            headers.insert(header::CONTENT_DISPOSITION, v);
        }
    }
    Ok(response)
}

#[derive(Deserialize)]
struct CiteBody {
    snapshot_id: String,
    node_id: String,
    start: usize,
    end: usize,
}

async fn cite(State(app): State<Shared>, Json(b): Json<CiteBody>) -> ApiResult<Citation> {
    ok(app
        .research
        .cite(&b.snapshot_id, &b.node_id, b.start, b.end)?)
}

async fn validate(State(app): State<Shared>, Json(c): Json<Citation>) -> ApiResult<Value> {
    ok(match app.research.validate_citation(&c) {
        Ok(()) => json!({ "valid": true }),
        Err(e) => json!({ "valid": false, "reason": e.to_string() }),
    })
}

// ---- knowledge and cache ----------------------------------------------

async fn knowledge(State(app): State<Shared>) -> ApiResult<Value> {
    let items = app
        .research
        .knowledge()
        .list()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    ok(json!({ "items": items, "sink": app.research.knowledge().id() }))
}

async fn knowledge_item(
    State(app): State<Shared>,
    Path(id): Path<String>,
) -> ApiResult<KnowledgeItem> {
    ok(app
        .research
        .knowledge()
        .get(&id)
        .map_err(ApiError::not_found)?)
}

async fn knowledge_delete(State(app): State<Shared>, Path(id): Path<String>) -> ApiResult<Value> {
    app.research
        .knowledge()
        .delete(&id)
        .map_err(ApiError::not_found)?;
    ok(json!({ "ok": true }))
}

async fn cache(State(app): State<Shared>) -> ApiResult<Value> {
    ok(json!({ "usage": app.research.usage()?, "retention": app.research.retention() }))
}

async fn collect(State(app): State<Shared>, Json(_): Json<Value>) -> ApiResult<GcReport> {
    ok(app.research.collect().await?)
}

// ---- intelligence ------------------------------------------------------

async fn intelligence(State(app): State<Shared>) -> ApiResult<Value> {
    let mut providers =
        vec![serde_json::to_value(ExtractiveProvider.info()).unwrap_or(Value::Null)];
    providers.push(app.generative.status());
    ok(json!({ "providers": providers }))
}

async fn configure_generative(
    State(app): State<Shared>,
    Json(c): Json<generative::GenerativeSettings>,
) -> ApiResult<Value> {
    app.generative.configure(c).map_err(ApiError::bad)?;
    ok(app.generative.status())
}

/// Reads `--port`, `--data-dir`, `--retention-days`, `--max-cache-mb` and
/// the matching `FINDRITE_DEMO_*` variables.
pub fn config_from_args(args: &[String]) -> Result<DemoConfig, String> {
    let mut flags = BTreeMap::new();
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        let name = arg
            .strip_prefix("--")
            .ok_or_else(|| format!("unexpected argument {arg}"))?;
        if name == "help" {
            return Err("usage: findrite_research_demo [--port 3300] [--data-dir DIR] [--retention-days 7] [--max-cache-mb 1024]".into());
        }
        let value = it.next().ok_or_else(|| format!("--{name} needs a value"))?;
        flags.insert(name.to_string(), value.clone());
    }
    let get = |flag: &str, var: &str| flags.get(flag).cloned().or_else(|| std::env::var(var).ok());
    let port = get("port", "FINDRITE_DEMO_PORT")
        .map(|p| p.parse::<u16>().map_err(|_| format!("bad port {p}")))
        .transpose()?
        .unwrap_or(3300);
    let data_dir = get("data-dir", "FINDRITE_DEMO_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join(".findrite-research-demo")
        });
    let mut retention = RetentionPolicy::default();
    if let Some(d) = get("retention-days", "FINDRITE_DEMO_RETENTION_DAYS") {
        retention.max_age_secs =
            d.parse::<u64>().map_err(|_| format!("bad retention {d}"))? * 86_400;
    }
    if let Some(m) = get("max-cache-mb", "FINDRITE_DEMO_MAX_CACHE_MB") {
        retention.max_bytes = m
            .parse::<u64>()
            .map_err(|_| format!("bad cache size {m}"))?
            * 1024
            * 1024;
    }
    Ok(DemoConfig {
        port,
        data_dir,
        retention,
        allow_private_addresses: false,
    })
}
