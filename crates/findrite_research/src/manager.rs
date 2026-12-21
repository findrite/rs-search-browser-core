//! The research session manager. It is the authority on session state:
//! every change is applied under the session's lock, written to the store
//! atomically, then announced as an event.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use findrite_research_core::evidence::{ScoredPassage, SummaryOptions};
use findrite_research_core::ids::source_id;
use findrite_research_core::query::ResearchQuery;
use findrite_research_core::state::SourceState;
use findrite_research_core::url::canonicalize;
use findrite_research_core::Citation;
use findrite_search::SearchEngine;
use findrite_web_extract::{
    CrawlRequest, ExtractError, ExtractOptions, ExtractProgress, ExtractedDocument, Extractor,
    Level,
};
use serde::Serialize;
use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::events::{Envelope, EventHub, ResearchEvent};
use crate::evidence;
use crate::intelligence::{IntelligenceProvider, IntelligenceSummary, SummaryRequest};
use crate::jobs::{JobInfo, JobKind, JobStatus, Jobs};
use crate::knowledge::{KnowledgeSink, SaveOutcome, SaveRequest};
use crate::model::*;
use crate::permissions::Permissions;
use crate::store::{GcReport, RetentionPolicy, Store, StoreError, StoreUsage};

#[derive(Debug, thiserror::Error, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum ResearchError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Limit(String),
    #[error("{0}")]
    Permission(String),
    #[error("{0}")]
    Conflict(String),
    #[error("storage: {0}")]
    Store(String),
}

impl From<StoreError> for ResearchError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::NotFound(m) => ResearchError::NotFound(m),
            other => ResearchError::Store(other.to_string()),
        }
    }
}

pub type Result<T> = std::result::Result<T, ResearchError>;

#[derive(Debug, Clone)]
pub struct ResearchConfig {
    pub retention: RetentionPolicy,
    pub default_limits: SessionLimits,
    pub event_buffer: usize,
}

impl Default for ResearchConfig {
    fn default() -> Self {
        Self {
            retention: RetentionPolicy::default(),
            default_limits: SessionLimits::default(),
            event_buffer: 2_000,
        }
    }
}

struct Handle {
    session: tokio::sync::Mutex<Session>,
    /// Cancelled on pause and cancel; replaced on resume.
    run: Mutex<CancellationToken>,
    slots: Arc<Semaphore>,
    source_tokens: Mutex<HashMap<String, CancellationToken>>,
    /// When the session was last written durably.
    last_save: Mutex<std::time::Instant>,
    /// A delayed write is scheduled.
    flush_pending: std::sync::atomic::AtomicBool,
    /// Set when the session is deleted, so no late write brings it back.
    deleted: std::sync::atomic::AtomicBool,
}

/// Least time between two durable writes of one session. Changes in between
/// are written by one delayed flush. Work in flight that a crash loses in
/// that window is recovered as paused, and stored snapshots deduplicate.
const SAVE_INTERVAL: Duration = Duration::from_millis(250);

impl Handle {
    fn new(session: Session) -> Arc<Self> {
        let slots = Arc::new(Semaphore::new(
            session.limits.max_concurrent_extractions.clamp(1, 32),
        ));
        Arc::new(Self {
            session: tokio::sync::Mutex::new(session),
            run: Mutex::new(CancellationToken::new()),
            slots,
            source_tokens: Mutex::new(HashMap::new()),
            last_save: Mutex::new(std::time::Instant::now() - SAVE_INTERVAL),
            flush_pending: std::sync::atomic::AtomicBool::new(false),
            deleted: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn run_token(&self) -> CancellationToken {
        self.run.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

struct Inner {
    store: Arc<dyn Store>,
    search: std::sync::RwLock<SearchEngine>,
    extractor: Extractor,
    events: EventHub,
    jobs: Jobs,
    sessions: Mutex<HashMap<String, Arc<Handle>>>,
    passages: evidence::PassageCache,
    permissions: Arc<dyn Permissions>,
    knowledge: Arc<dyn KnowledgeSink>,
    config: ResearchConfig,
}

/// The research service. Cheap to clone.
#[derive(Clone)]
pub struct Research {
    inner: Arc<Inner>,
}

/// Result of saving one source.
#[derive(Debug, Clone, Serialize)]
pub struct SaveResult {
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SaveOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn parse_level(level: Option<&str>) -> Option<Level> {
    match level? {
        "static" => Some(Level::Static),
        "engine" => Some(Level::Engine),
        "chromium" => Some(Level::Chromium),
        "vision" => Some(Level::Vision),
        _ => None,
    }
}

fn move_to(source: &mut SourceRecord, to: SourceState) -> bool {
    match source.state.transition(to) {
        Ok(state) => {
            source.state = state;
            source.updated_ms = now_ms();
            true
        }
        Err(e) => {
            tracing::debug!("{}: {e}", source.source_id);
            false
        }
    }
}

impl Research {
    /// Opens the service over `store`, loading every stored session. Work
    /// that was in flight when the process stopped is paused, never lost:
    /// those sessions resume on request.
    pub fn open(
        store: Arc<dyn Store>,
        search: SearchEngine,
        extractor: Extractor,
        permissions: Arc<dyn Permissions>,
        knowledge: Arc<dyn KnowledgeSink>,
        config: ResearchConfig,
    ) -> Result<Self> {
        let mut sessions = HashMap::new();
        for summary in store.list_sessions()? {
            let mut session = store.load_session(&summary.id)?;
            let mut interrupted = 0;
            for source in &mut session.sources {
                if source.state.is_active() {
                    if source.state != SourceState::Queued {
                        move_to(source, SourceState::Queued);
                    }
                    move_to(source, SourceState::Paused);
                    interrupted += 1;
                }
            }
            if session.status == SessionStatus::Active && interrupted > 0 {
                session.status = SessionStatus::Paused;
                session.notices.push(format!("{interrupted} source(s) were interrupted when the service stopped; resume to continue"));
                store.save_session(&session)?;
            } else if interrupted > 0 {
                store.save_session(&session)?;
            }
            sessions.insert(session.id.clone(), Handle::new(session));
        }
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                search: std::sync::RwLock::new(search),
                extractor,
                events: EventHub::new(config.event_buffer),
                jobs: Jobs::default(),
                sessions: Mutex::new(sessions),
                passages: Default::default(),
                permissions,
                knowledge,
                config,
            }),
        })
    }

    pub fn store(&self) -> &Arc<dyn Store> {
        &self.inner.store
    }

    /// The current search engine (cheap clone).
    pub fn search_engine(&self) -> SearchEngine {
        self.inner
            .search
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Replaces the search engine, for example after provider settings
    /// change. Searches already running finish with the engine they began with.
    pub fn set_search_engine(&self, engine: SearchEngine) {
        *self.inner.search.write().unwrap_or_else(|p| p.into_inner()) = engine;
    }

    pub fn extractor(&self) -> &Extractor {
        &self.inner.extractor
    }

    pub fn knowledge(&self) -> &Arc<dyn KnowledgeSink> {
        &self.inner.knowledge
    }

    pub fn permissions(&self) -> &Arc<dyn Permissions> {
        &self.inner.permissions
    }

    pub fn retention(&self) -> RetentionPolicy {
        self.inner.config.retention
    }

    fn handle(&self, id: &str) -> Result<Arc<Handle>> {
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| ResearchError::NotFound(format!("session {id} not found")))
    }

    /// Applies `f` to the session under its lock and writes the result.
    /// Applies `f` to the session under its lock and records the change.
    /// Writes are coalesced (see [`SAVE_INTERVAL`]).
    async fn mutate<R>(&self, handle: &Handle, f: impl FnOnce(&mut Session) -> R) -> Result<R> {
        self.apply(handle, f, false).await
    }

    /// Like [`Self::mutate`], but written before returning: for changes a
    /// user makes directly (pause, cancel, rename…).
    async fn mutate_now<R>(&self, handle: &Handle, f: impl FnOnce(&mut Session) -> R) -> Result<R> {
        self.apply(handle, f, true).await
    }

    async fn apply<R>(
        &self,
        handle: &Handle,
        f: impl FnOnce(&mut Session) -> R,
        now: bool,
    ) -> Result<R> {
        use std::sync::atomic::Ordering;
        let mut session = handle.session.lock().await;
        let result = f(&mut session);
        session.updated_ms = now_ms();
        let due = handle
            .last_save
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .elapsed()
            >= SAVE_INTERVAL;
        if now || due {
            self.inner.store.save_session(&session)?;
            *handle.last_save.lock().unwrap_or_else(|p| p.into_inner()) = std::time::Instant::now();
        } else if !handle.flush_pending.swap(true, Ordering::SeqCst) {
            let this = self.clone();
            let id = session.id.clone();
            tokio::spawn(async move {
                tokio::time::sleep(SAVE_INTERVAL).await;
                let Ok(handle) = this.handle(&id) else { return };
                let session = handle.session.lock().await;
                handle.flush_pending.store(false, Ordering::SeqCst);
                if handle.deleted.load(Ordering::SeqCst) {
                    return;
                }
                if let Err(e) = this.inner.store.save_session(&session) {
                    tracing::warn!("session {id}: delayed write failed: {e}");
                }
                *handle.last_save.lock().unwrap_or_else(|p| p.into_inner()) =
                    std::time::Instant::now();
            });
        }
        Ok(result)
    }

    /// Writes every session now. Hosts call this before shutting down.
    pub async fn flush_all(&self) -> Result<()> {
        let handles: Vec<Arc<Handle>> = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        for h in handles {
            let session = h.session.lock().await;
            if !h.deleted.load(std::sync::atomic::Ordering::SeqCst) {
                self.inner.store.save_session(&session)?;
            }
        }
        Ok(())
    }

    fn emit(&self, session_id: &str, event: ResearchEvent) {
        self.inner.events.emit(session_id, event);
    }

    fn emit_source(&self, session_id: &str, s: &SourceRecord, detail: Option<String>) {
        self.emit(
            session_id,
            ResearchEvent::Source {
                source_id: s.source_id.clone(),
                url: s.url.clone(),
                state: s.state,
                detail,
                snapshot_id: s.snapshot_id.clone(),
            },
        );
    }

    // ---- sessions ------------------------------------------------------

    pub async fn create_session(
        &self,
        title: &str,
        limits: Option<SessionLimits>,
    ) -> Result<Session> {
        let title = title.trim();
        let session = Session::new(
            if title.is_empty() {
                "Untitled research"
            } else {
                title
            },
            limits.unwrap_or(self.inner.config.default_limits),
        );
        self.inner.store.save_session(&session)?;
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session.id.clone(), Handle::new(session.clone()));
        Ok(session)
    }

    pub async fn sessions(&self) -> Vec<SessionSummary> {
        let handles: Vec<Arc<Handle>> = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        let mut out = Vec::new();
        for h in handles {
            out.push(h.session.lock().await.summary());
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        out
    }

    pub async fn session(&self, id: &str) -> Result<Session> {
        Ok(self.handle(id)?.session.lock().await.clone())
    }

    pub async fn rename(&self, id: &str, title: &str) -> Result<()> {
        let handle = self.handle(id)?;
        self.mutate_now(&handle, |s| s.title = title.trim().to_string())
            .await
    }

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        let handle = self.handle(id)?;
        handle.run_token().cancel();
        let _session = handle.session.lock().await;
        handle
            .deleted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        self.inner.store.delete_session(id)?;
        Ok(())
    }

    pub fn subscribe(
        &self,
        id: &str,
        after: Option<u64>,
    ) -> Result<(Vec<Envelope>, tokio::sync::broadcast::Receiver<Envelope>)> {
        self.handle(id)?;
        Ok(self.inner.events.subscribe(id, after))
    }

    pub fn jobs(&self, id: &str) -> Vec<JobInfo> {
        self.inner.jobs.for_session(id)
    }

    pub fn job(&self, job_id: &str) -> Option<JobInfo> {
        self.inner.jobs.get(job_id)
    }

    pub fn cancel_job(&self, job_id: &str) -> bool {
        self.inner.jobs.cancel(job_id)
    }

    fn finish_job(&self, job: &JobInfo, status: JobStatus, detail: Option<String>) {
        if let Some(info) = self.inner.jobs.finish(&job.id, status, detail) {
            self.emit(&job.session_id, ResearchEvent::Job { job: info });
        }
    }

    fn check_open(session: &Session) -> Result<()> {
        match session.status {
            SessionStatus::Cancelled => {
                Err(ResearchError::Conflict("the session was cancelled".into()))
            }
            SessionStatus::Completed => Err(ResearchError::Conflict(
                "the session is completed; reopen it to continue".into(),
            )),
            _ if session.past_budget(now_ms()) => Err(ResearchError::Limit(format!(
                "the session's time budget of {} s is used up",
                session.limits.time_budget_secs
            ))),
            _ => Ok(()),
        }
    }

    // ---- search --------------------------------------------------------

    /// Starts a search. Results become `discovered` sources; the first
    /// `auto_extract` new ones are queued for extraction.
    pub async fn search(
        &self,
        id: &str,
        mut query: ResearchQuery,
        auto_extract: usize,
    ) -> Result<JobInfo> {
        let handle = self.handle(id)?;
        let limits = {
            let session = handle.session.lock().await;
            Self::check_open(&session)?;
            session.limits
        };
        if query.text.trim().is_empty() {
            return Err(ResearchError::Invalid("the query is empty".into()));
        }
        query.expansion.max_variants = query
            .expansion
            .max_variants
            .clamp(1, limits.max_query_variants.max(1));
        query.max_pages = query
            .max_pages
            .clamp(1, limits.max_pages_per_provider.max(1));
        let token = handle.run_token().child_token();
        let job = self.inner.jobs.start(id, JobKind::Search, token.clone());
        self.emit(id, ResearchEvent::Job { job: job.clone() });
        let this = self.clone();
        let job2 = job.clone();
        let session_id = id.to_string();
        tokio::spawn(async move {
            let query_id = new_id("q");
            let (tx, mut rx) = mpsc::unbounded_channel();
            let forward = {
                let this = this.clone();
                let (sid, qid) = (session_id.clone(), query_id.clone());
                tokio::spawn(async move {
                    while let Some(event) = rx.recv().await {
                        this.emit(
                            &sid,
                            ResearchEvent::Search {
                                query_id: qid.clone(),
                                event,
                            },
                        );
                    }
                })
            };
            let outcome = this.search_engine().search(&query, token, Some(tx)).await;
            let _ = forward.await;
            let added = this
                .mutate(&handle, |s| {
                    let mut added = Vec::new();
                    let mut not_added = 0;
                    for hit in &outcome.hits {
                        let sid = source_id(&hit.url);
                        if s.source(&sid).is_some() {
                            continue;
                        }
                        if s.sources.len() >= s.limits.max_sources {
                            not_added += 1;
                            continue;
                        }
                        let now = now_ms();
                        s.sources.push(SourceRecord {
                            source_id: sid.clone(),
                            url: hit.url.clone(),
                            title: hit.title.clone(),
                            snippet: hit.snippet.clone(),
                            origin: SourceOrigin::Search {
                                query_id: query_id.clone(),
                                rank: hit.rank,
                                providers: hit.providers.iter().map(|p| p.provider.clone()).collect::<HashSet<_>>().into_iter().collect(),
                            },
                            state: SourceState::Discovered,
                            attempts: 0,
                            error: None,
                            snapshot_id: None,
                            snapshots: Vec::new(),
                            format: None,
                            level: None,
                            bytes: 0,
                            knowledge_id: None,
                            requested_level: None,
                            added_ms: now,
                            updated_ms: now,
                        });
                        added.push(sid);
                    }
                    if not_added > 0 {
                        s.notices.push(format!("{not_added} result(s) were not added: the session holds at most {} sources", s.limits.max_sources));
                    }
                    s.queries.push(QueryRecord {
                        id: query_id.clone(),
                        query: outcome.query.clone(),
                        variants: outcome.variants.clone(),
                        hits: outcome.hits.clone(),
                        providers: outcome.providers.clone(),
                        skipped: outcome.skipped.clone(),
                        fused_total: outcome.fused_total,
                        filter_report: outcome.filters.clone(),
                        not_added,
                        cancelled: outcome.cancelled,
                        elapsed_ms: outcome.elapsed_ms,
                        at_ms: now_ms(),
                    });
                    added
                })
                .await;
            match added {
                Ok(added) => {
                    if !added.is_empty() {
                        this.emit(
                            &session_id,
                            ResearchEvent::SourcesAdded {
                                source_ids: added.clone(),
                            },
                        );
                    }
                    if auto_extract > 0 && !outcome.cancelled {
                        let first: Vec<String> = added.into_iter().take(auto_extract).collect();
                        let _ = this.queue(&session_id, &first, None).await;
                    }
                    let status = if outcome.cancelled {
                        JobStatus::Cancelled
                    } else {
                        JobStatus::Completed
                    };
                    this.finish_job(
                        &job2,
                        status,
                        Some(format!("{} results", outcome.hits.len())),
                    );
                }
                Err(e) => this.finish_job(&job2, JobStatus::Failed, Some(e.to_string())),
            }
        });
        Ok(job)
    }

    // ---- sources -------------------------------------------------------

    /// Adds URLs typed or pasted by the user.
    pub async fn add_urls(&self, id: &str, urls: &[String]) -> Result<Vec<String>> {
        let handle = self.handle(id)?;
        let mut invalid = Vec::new();
        let added = self
            .mutate_now(&handle, |s| {
                let mut added = Vec::new();
                for raw in urls {
                    let Ok(c) = canonicalize(raw.trim()) else {
                        invalid.push(raw.clone());
                        continue;
                    };
                    let sid = source_id(&c.url);
                    if s.source(&sid).is_some() || s.sources.len() >= s.limits.max_sources {
                        continue;
                    }
                    let now = now_ms();
                    s.sources.push(SourceRecord {
                        source_id: sid.clone(),
                        title: c.url.clone(),
                        url: c.url,
                        snippet: String::new(),
                        origin: SourceOrigin::Manual,
                        state: SourceState::Discovered,
                        attempts: 0,
                        error: None,
                        snapshot_id: None,
                        snapshots: Vec::new(),
                        format: None,
                        level: None,
                        bytes: 0,
                        knowledge_id: None,
                        requested_level: None,
                        added_ms: now,
                        updated_ms: now,
                    });
                    added.push(sid);
                }
                added
            })
            .await?;
        if !invalid.is_empty() && added.is_empty() {
            return Err(ResearchError::Invalid(format!(
                "not a web address: {}",
                invalid.join(", ")
            )));
        }
        if !added.is_empty() {
            self.emit(
                id,
                ResearchEvent::SourcesAdded {
                    source_ids: added.clone(),
                },
            );
        }
        Ok(added)
    }

    /// Adds links found in a stored document as new sources.
    pub async fn discover_links(
        &self,
        id: &str,
        from_source: &str,
        same_site_only: bool,
    ) -> Result<Vec<String>> {
        let handle = self.handle(id)?;
        let snapshot_id = {
            let session = handle.session.lock().await;
            let source = session.source(from_source).ok_or_else(|| {
                ResearchError::NotFound(format!("source {from_source} not found"))
            })?;
            source
                .snapshot_id
                .clone()
                .ok_or_else(|| ResearchError::Conflict("extract the source first".into()))?
        };
        let snapshot = self.inner.store.get_snapshot(&snapshot_id)?;
        let added = self
            .mutate(&handle, |s| {
                let mut added = Vec::new();
                for link in snapshot
                    .links
                    .iter()
                    .filter(|l| !same_site_only || l.same_site)
                {
                    if added.len() >= s.limits.max_links_per_expansion
                        || s.sources.len() >= s.limits.max_sources
                    {
                        break;
                    }
                    let sid = source_id(&link.url);
                    if s.source(&sid).is_some() {
                        continue;
                    }
                    let now = now_ms();
                    s.sources.push(SourceRecord {
                        source_id: sid.clone(),
                        url: link.url.clone(),
                        title: if link.text.is_empty() {
                            link.url.clone()
                        } else {
                            link.text.clone()
                        },
                        snippet: String::new(),
                        origin: SourceOrigin::Link {
                            from_source: from_source.to_string(),
                            text: link.text.clone(),
                        },
                        state: SourceState::Discovered,
                        attempts: 0,
                        error: None,
                        snapshot_id: None,
                        snapshots: Vec::new(),
                        format: None,
                        level: None,
                        bytes: 0,
                        knowledge_id: None,
                        requested_level: None,
                        added_ms: now,
                        updated_ms: now,
                    });
                    added.push(sid);
                }
                added
            })
            .await?;
        if !added.is_empty() {
            self.emit(
                id,
                ResearchEvent::SourcesAdded {
                    source_ids: added.clone(),
                },
            );
        }
        Ok(added)
    }

    /// Crawls from `seed`; pages read become sources.
    pub async fn crawl(&self, id: &str, mut request: CrawlRequest) -> Result<JobInfo> {
        let handle = self.handle(id)?;
        {
            let session = handle.session.lock().await;
            Self::check_open(&session)?;
            request.max_pages = request
                .max_pages
                .clamp(1, session.limits.max_crawl_pages.max(1));
        }
        self.inner
            .permissions
            .check_fetch(&request.seed)
            .map_err(ResearchError::Permission)?;
        let token = handle.run_token().child_token();
        let job = self.inner.jobs.start(id, JobKind::Crawl, token.clone());
        self.emit(id, ResearchEvent::Job { job: job.clone() });
        let this = self.clone();
        let job2 = job.clone();
        let session_id = id.to_string();
        tokio::spawn(async move {
            let (sid, jid) = (session_id.clone(), job2.id.clone());
            let emitter = this.clone();
            let summary = this
                .inner
                .extractor
                .crawl(&request, &token, move |page| {
                    emitter.emit(
                        &sid,
                        ResearchEvent::Crawl {
                            job_id: jid.clone(),
                            page: page.clone(),
                        },
                    )
                })
                .await;
            let seed = request.seed.clone();
            let result = this
                .mutate(&handle, |s| {
                    let mut added = Vec::new();
                    for page in summary.pages.iter().filter(|p| p.outcome == "fetched") {
                        let url = page.final_url.clone().unwrap_or_else(|| page.url.clone());
                        let Ok(c) = canonicalize(&url) else { continue };
                        let sid = source_id(&c.url);
                        if s.source(&sid).is_some() || s.sources.len() >= s.limits.max_sources {
                            continue;
                        }
                        let now = now_ms();
                        s.sources.push(SourceRecord {
                            source_id: sid.clone(),
                            url: c.url.clone(),
                            title: page.title.clone().unwrap_or(c.url),
                            snippet: String::new(),
                            origin: SourceOrigin::Crawl {
                                seed: seed.clone(),
                                depth: page.depth,
                            },
                            state: SourceState::Discovered,
                            attempts: 0,
                            error: None,
                            snapshot_id: None,
                            snapshots: Vec::new(),
                            format: None,
                            level: None,
                            bytes: 0,
                            knowledge_id: None,
                            requested_level: None,
                            added_ms: now,
                            updated_ms: now,
                        });
                        added.push(sid);
                    }
                    added
                })
                .await;
            match result {
                Ok(added) => {
                    if !added.is_empty() {
                        this.emit(
                            &session_id,
                            ResearchEvent::SourcesAdded { source_ids: added },
                        );
                    }
                    let status = if summary.cancelled {
                        JobStatus::Cancelled
                    } else {
                        JobStatus::Completed
                    };
                    this.finish_job(
                        &job2,
                        status,
                        Some(format!(
                            "{} pages, stopped: {}",
                            summary.pages.len(),
                            summary.stopped
                        )),
                    );
                }
                Err(e) => this.finish_job(&job2, JobStatus::Failed, Some(e.to_string())),
            }
        });
        Ok(job)
    }

    // ---- extraction ----------------------------------------------------

    /// Queues sources for extraction. `level` asks for a BrowserOxide level
    /// (`static`, `engine`, `chromium`).
    pub async fn extract(
        &self,
        id: &str,
        source_ids: &[String],
        level: Option<&str>,
    ) -> Result<Vec<String>> {
        if level.is_some() && parse_level(level).is_none() {
            return Err(ResearchError::Invalid(format!(
                "unknown level {}",
                level.unwrap_or_default()
            )));
        }
        self.queue(id, source_ids, level).await
    }

    /// Queues the next `count` discovered sources, best ranked first.
    pub async fn extract_more(&self, id: &str, count: usize) -> Result<Vec<String>> {
        let handle = self.handle(id)?;
        let ids: Vec<String> = {
            let session = handle.session.lock().await;
            let mut discovered: Vec<&SourceRecord> = session
                .sources
                .iter()
                .filter(|s| s.state == SourceState::Discovered)
                .collect();
            discovered.sort_by_key(|s| match &s.origin {
                SourceOrigin::Search { rank, .. } => (0, *rank, s.added_ms),
                SourceOrigin::Manual => (0, 0, s.added_ms),
                _ => (1, 0, s.added_ms),
            });
            discovered
                .into_iter()
                .take(count)
                .map(|s| s.source_id.clone())
                .collect()
        };
        self.queue(id, &ids, None).await
    }

    async fn queue(
        &self,
        id: &str,
        source_ids: &[String],
        level: Option<&str>,
    ) -> Result<Vec<String>> {
        let handle = self.handle(id)?;
        let queued = self
            .mutate_now(&handle, |s| -> Result<Vec<String>> {
                Self::check_open(s)?;
                if s.status == SessionStatus::Paused {
                    return Err(ResearchError::Conflict(
                        "the session is paused; resume it first".into(),
                    ));
                }
                let mut queued = Vec::new();
                for sid in source_ids {
                    let Some(source) = s.source_mut(sid) else {
                        continue;
                    };
                    if move_to(source, SourceState::Queued) {
                        source.requested_level = level.map(String::from);
                        source.error = None;
                        queued.push(sid.clone());
                    }
                }
                Ok(queued)
            })
            .await??;
        {
            let session = handle.session.lock().await;
            for sid in &queued {
                if let Some(s) = session.source(sid) {
                    self.emit_source(id, s, None);
                }
            }
        }
        for sid in &queued {
            self.spawn_source(id, &handle, sid.clone(), Duration::ZERO);
        }
        Ok(queued)
    }

    fn spawn_source(
        &self,
        session_id: &str,
        handle: &Arc<Handle>,
        source: String,
        delay: Duration,
    ) {
        let token = handle.run_token().child_token();
        handle
            .source_tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(source.clone(), token.clone());
        let this = self.clone();
        let handle = Arc::clone(handle);
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::select! {
                    _ = token.cancelled() => {}
                    _ = tokio::time::sleep(delay) => {}
                }
            }
            this.run_source(&session_id, &handle, &source, &token).await;
            handle
                .source_tokens
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&source);
        });
    }

    async fn settle_cancelled(&self, session_id: &str, handle: &Handle, source: &str) {
        let updated = self
            .mutate(handle, |s| {
                let paused = s.status == SessionStatus::Paused;
                let src = s.source_mut(source)?;
                if paused {
                    if src.state != SourceState::Queued {
                        move_to(src, SourceState::Queued);
                    }
                    move_to(src, SourceState::Paused);
                } else {
                    move_to(src, SourceState::Cancelled);
                }
                Some(src.clone())
            })
            .await;
        if let Ok(Some(src)) = updated {
            self.emit_source(session_id, &src, None);
        }
    }

    async fn run_source(
        &self,
        session_id: &str,
        handle: &Arc<Handle>,
        source: &str,
        token: &CancellationToken,
    ) {
        // 1. A slot.
        let permit = tokio::select! {
            biased;
            _ = token.cancelled() => { self.settle_cancelled(session_id, handle, source).await; return; }
            p = Arc::clone(&handle.slots).acquire_owned() => match p { Ok(p) => p, Err(_) => return },
        };
        // 2. Start, unless something changed while waiting.
        let started = self
            .mutate(
                handle,
                |s| -> std::result::Result<(String, Option<String>), String> {
                    if s.past_budget(now_ms()) {
                        return Err("the session's time budget is used up".into());
                    }
                    if s.bytes_downloaded >= s.limits.max_total_bytes {
                        return Err("the session's download limit is reached".into());
                    }
                    let src = s.source_mut(source).ok_or("gone")?;
                    if src.state != SourceState::Queued || !move_to(src, SourceState::Fetching) {
                        return Err(String::new());
                    }
                    src.attempts += 1;
                    Ok((src.url.clone(), src.requested_level.clone()))
                },
            )
            .await;
        let (url, level) = match started {
            Ok(Ok(v)) => v,
            Ok(Err(reason)) => {
                if !reason.is_empty() {
                    let _ = self
                        .mutate(handle, |s| {
                            if let Some(src) = s.source_mut(source) {
                                move_to(src, SourceState::Paused);
                            }
                            if !s.notices.contains(&reason) {
                                s.notices.push(reason.clone());
                            }
                        })
                        .await;
                    self.emit(session_id, ResearchEvent::Notice { message: reason });
                }
                return;
            }
            Err(e) => {
                tracing::warn!("session {session_id}: {e}");
                return;
            }
        };
        if let Some(src) = handle.session.lock().await.source(source) {
            self.emit_source(session_id, src, None);
        }

        // 3. Policy.
        if let Err(reason) = self.inner.permissions.check_fetch(&url) {
            self.fail(
                session_id,
                handle,
                source,
                ExtractError::Fetch {
                    code: "blocked".into(),
                    message: reason,
                },
            )
            .await;
            return;
        }

        // 4. Read, with progress forwarded and the state advanced on fetch.
        let (tx, mut rx) = mpsc::unbounded_channel::<ExtractProgress>();
        let forward = {
            let this = self.clone();
            let handle = Arc::clone(handle);
            let (sid, src) = (session_id.to_string(), source.to_string());
            tokio::spawn(async move {
                while let Some(progress) = rx.recv().await {
                    if matches!(progress, ExtractProgress::Fetched { .. }) {
                        if let Ok(Some(rec)) = this
                            .mutate(&handle, |s| {
                                let r = s.source_mut(&src)?;
                                move_to(r, SourceState::Extracting).then(|| r.clone())
                            })
                            .await
                        {
                            this.emit_source(&sid, &rec, None);
                        }
                    }
                    this.emit(
                        &sid,
                        ResearchEvent::Extract {
                            source_id: src.clone(),
                            progress,
                        },
                    );
                }
            })
        };
        let options = ExtractOptions {
            level: parse_level(level.as_deref()),
        };
        let result = self
            .inner
            .extractor
            .extract(&url, &options, token, Some(&tx))
            .await;
        drop(tx);
        let _ = forward.await;
        drop(permit);

        match result {
            Ok(doc) => self.store_document(session_id, handle, source, doc).await,
            Err(ExtractError::Cancelled) => self.settle_cancelled(session_id, handle, source).await,
            Err(e) => self.fail(session_id, handle, source, e).await,
        }
    }

    async fn fail(
        &self,
        session_id: &str,
        handle: &Arc<Handle>,
        source: &str,
        error: ExtractError,
    ) {
        let retry = self
            .mutate(handle, |s| {
                let max = s.limits.max_retries;
                let active = s.status == SessionStatus::Active;
                let src = s.source_mut(source)?;
                move_to(src, SourceState::Failed);
                src.error = Some(SourceError {
                    code: error.code().into(),
                    message: error.to_string(),
                    retryable: error.retryable(),
                    at_ms: now_ms(),
                });
                let again = active && error.retryable() && src.attempts <= max;
                if again {
                    move_to(src, SourceState::Queued);
                }
                Some((src.clone(), again, src.attempts))
            })
            .await;
        if let Ok(Some((src, again, attempts))) = retry {
            let detail = src.error.as_ref().map(|e| e.message.clone());
            self.emit_source(session_id, &src, detail);
            if again {
                self.spawn_source(
                    session_id,
                    handle,
                    source.to_string(),
                    Duration::from_secs(2u64.pow(attempts.min(5))),
                );
            }
        }
    }

    async fn store_document(
        &self,
        session_id: &str,
        handle: &Arc<Handle>,
        source: &str,
        doc: ExtractedDocument,
    ) {
        let _ = self
            .mutate(handle, |s| {
                if let Some(src) = s.source_mut(source) {
                    move_to(src, SourceState::Indexing);
                }
            })
            .await;
        let store = Arc::clone(&self.inner.store);
        let sid = source.to_string();
        let saved = tokio::task::spawn_blocking(
            move || -> std::result::Result<(Snapshot, u64), StoreError> {
                let raw_blob = store.put_blob(&doc.raw)?;
                let markdown_blob = doc
                    .markdown
                    .as_ref()
                    .map(|m| store.put_blob(m.as_bytes()))
                    .transpose()?;
                let structure_blob = doc
                    .structure
                    .as_ref()
                    .map(|v| store.put_blob(&serde_json::to_vec(v).unwrap_or_default()))
                    .transpose()?;
                let html_blob = doc
                    .html
                    .as_ref()
                    .map(|h| store.put_blob(h.as_bytes()))
                    .transpose()?;
                let canonical = canonicalize(&doc.fetch.requested_url)
                    .map(|c| c.url)
                    .unwrap_or_else(|_| doc.fetch.requested_url.clone());
                let snapshot = Snapshot {
                    id: Snapshot::id_for(&doc),
                    source_id: sid,
                    url: canonical,
                    captured_ms: now_ms(),
                    structure_schema: doc
                        .structure
                        .as_ref()
                        .map(|_| "browser_oxide/universal-structure-0.1-draft".to_string()),
                    format: doc.format,
                    metadata: doc.metadata,
                    blocks: doc.blocks,
                    links: doc.links,
                    report: doc.report,
                    fetch: doc.fetch,
                    raw_blob,
                    markdown_blob,
                    structure_blob,
                    html_blob,
                };
                store.put_snapshot(&snapshot)?;
                let bytes = doc.raw.len() as u64;
                Ok((snapshot, bytes))
            },
        )
        .await;
        let (snapshot, bytes) = match saved {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                self.fail(
                    session_id,
                    handle,
                    source,
                    ExtractError::Internal(format!("could not store the document: {e}")),
                )
                .await;
                return;
            }
            Err(e) => {
                self.fail(
                    session_id,
                    handle,
                    source,
                    ExtractError::Internal(format!("the storage task stopped: {e}")),
                )
                .await;
                return;
            }
        };
        let partial = !matches!(
            snapshot.report.completeness,
            findrite_web_extract::Completeness::Complete
        );
        let detail = match &snapshot.report.completeness {
            findrite_web_extract::Completeness::Complete => None,
            findrite_web_extract::Completeness::Partial { reasons } => Some(reasons.join("; ")),
            findrite_web_extract::Completeness::BytesOnly { reason } => Some(reason.clone()),
        };
        let updated = self
            .mutate(handle, |s| {
                s.bytes_downloaded += bytes;
                let src = s.source_mut(source)?;
                move_to(
                    src,
                    if partial {
                        SourceState::PartiallyExtracted
                    } else {
                        SourceState::Ready
                    },
                );
                if !src.snapshots.contains(&snapshot.id) {
                    src.snapshots.push(snapshot.id.clone());
                }
                src.snapshot_id = Some(snapshot.id.clone());
                if let Some(title) = snapshot
                    .metadata
                    .title
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                {
                    if matches!(
                        src.origin,
                        SourceOrigin::Manual
                            | SourceOrigin::Link { .. }
                            | SourceOrigin::Crawl { .. }
                    ) || src.title.is_empty()
                    {
                        src.title = title;
                    }
                }
                src.format = Some(snapshot.format.label());
                src.level = snapshot
                    .report
                    .level
                    .clone()
                    .or(Some(snapshot.report.engine.clone()));
                src.bytes = bytes;
                src.error = None;
                Some(src.clone())
            })
            .await;
        if let Ok(Some(src)) = updated {
            self.emit_source(session_id, &src, detail);
        }
    }

    // ---- control -------------------------------------------------------

    /// Stops new work and interrupts work in flight; interrupted sources
    /// become `paused` and keep their place.
    pub async fn pause(&self, id: &str) -> Result<()> {
        let handle = self.handle(id)?;
        self.mutate_now(&handle, |s| -> Result<()> {
            if s.status != SessionStatus::Active {
                return Err(ResearchError::Conflict(
                    "only an active session can be paused".into(),
                ));
            }
            s.status = SessionStatus::Paused;
            for src in &mut s.sources {
                if src.state == SourceState::Discovered {
                    continue;
                }
                if src.state == SourceState::Queued {
                    move_to(src, SourceState::Paused);
                }
            }
            Ok(())
        })
        .await??;
        handle.run_token().cancel();
        self.emit(
            id,
            ResearchEvent::Session {
                status: SessionStatus::Paused,
            },
        );
        Ok(())
    }

    /// Continues a paused session: paused sources are queued again.
    pub async fn resume(&self, id: &str) -> Result<Vec<String>> {
        let handle = self.handle(id)?;
        let queued = self
            .mutate_now(&handle, |s| -> Result<Vec<String>> {
                if s.status != SessionStatus::Paused {
                    return Err(ResearchError::Conflict(
                        "only a paused session can be resumed".into(),
                    ));
                }
                s.status = SessionStatus::Active;
                let mut queued = Vec::new();
                for src in &mut s.sources {
                    if src.state == SourceState::Paused && move_to(src, SourceState::Queued) {
                        queued.push(src.source_id.clone());
                    }
                }
                Ok(queued)
            })
            .await??;
        *handle.run.lock().unwrap_or_else(|p| p.into_inner()) = CancellationToken::new();
        self.emit(
            id,
            ResearchEvent::Session {
                status: SessionStatus::Active,
            },
        );
        for sid in &queued {
            self.spawn_source(id, &handle, sid.clone(), Duration::ZERO);
        }
        Ok(queued)
    }

    /// Stops everything in the session for good.
    pub async fn cancel(&self, id: &str) -> Result<()> {
        let handle = self.handle(id)?;
        self.mutate_now(&handle, |s| {
            s.status = SessionStatus::Cancelled;
            for src in &mut s.sources {
                if src.state.is_active() || src.state == SourceState::Paused {
                    move_to(src, SourceState::Cancelled);
                }
            }
        })
        .await?;
        handle.run_token().cancel();
        self.emit(
            id,
            ResearchEvent::Session {
                status: SessionStatus::Cancelled,
            },
        );
        Ok(())
    }

    /// Marks the session completed. Its documents become collectable after
    /// the retention period; saved knowledge is unaffected.
    pub async fn complete(&self, id: &str) -> Result<()> {
        let handle = self.handle(id)?;
        self.mutate_now(&handle, |s| s.status = SessionStatus::Completed)
            .await?;
        handle.run_token().cancel();
        self.emit(
            id,
            ResearchEvent::Session {
                status: SessionStatus::Completed,
            },
        );
        Ok(())
    }

    /// Reopens a completed or cancelled session.
    pub async fn reopen(&self, id: &str) -> Result<()> {
        let handle = self.handle(id)?;
        self.mutate_now(&handle, |s| s.status = SessionStatus::Active)
            .await?;
        *handle.run.lock().unwrap_or_else(|p| p.into_inner()) = CancellationToken::new();
        self.emit(
            id,
            ResearchEvent::Session {
                status: SessionStatus::Active,
            },
        );
        Ok(())
    }

    pub async fn cancel_source(&self, id: &str, source: &str) -> Result<()> {
        let handle = self.handle(id)?;
        let token = handle
            .source_tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(source)
            .cloned();
        match token {
            Some(token) => token.cancel(),
            None => {
                let rec = self
                    .mutate(&handle, |s| {
                        let src = s.source_mut(source)?;
                        move_to(src, SourceState::Cancelled).then(|| src.clone())
                    })
                    .await?;
                if let Some(rec) = rec {
                    self.emit_source(id, &rec, None);
                }
            }
        }
        Ok(())
    }

    /// Queues a failed, cancelled or extracted source again.
    pub async fn retry(&self, id: &str, source: &str, level: Option<&str>) -> Result<()> {
        let queued = self.extract(id, &[source.to_string()], level).await?;
        if queued.is_empty() {
            return Err(ResearchError::Conflict(
                "this source cannot be retried in its current state".into(),
            ));
        }
        Ok(())
    }

    // ---- documents and evidence ---------------------------------------

    pub fn snapshot(&self, snapshot_id: &str) -> Result<Snapshot> {
        Ok(self.inner.store.get_snapshot(snapshot_id)?)
    }

    pub fn blob(&self, sha256: &str) -> Result<Vec<u8>> {
        Ok(self.inner.store.get_blob(sha256)?)
    }

    pub async fn passages(
        &self,
        id: &str,
        query: &str,
        k: usize,
        sources: Option<&[String]>,
    ) -> Result<(Vec<ScoredPassage>, Vec<String>)> {
        let session = self.session(id).await?;
        let (index, missing) = evidence::session_index(
            self.inner.store.as_ref(),
            &session,
            sources,
            Some(&self.inner.passages),
        );
        Ok((evidence::search_passages(&index, query, k, 3), missing))
    }

    /// A summary of the session's evidence (or of the listed sources).
    pub async fn summarize(
        &self,
        id: &str,
        query: Option<&str>,
        sources: Option<&[String]>,
        provider: &dyn IntelligenceProvider,
        consent: bool,
        options: SummaryOptions,
    ) -> Result<IntelligenceSummary> {
        let info = provider.info();
        if info.external {
            self.inner
                .permissions
                .check_external_intelligence(&info.name, consent)
                .map_err(ResearchError::Permission)?;
        }
        let session = self.session(id).await?;
        let (index, missing) = evidence::session_index(
            self.inner.store.as_ref(),
            &session,
            sources,
            Some(&self.inner.passages),
        );
        if index.is_empty() {
            return Err(ResearchError::Conflict(
                "no extracted documents to summarize yet".into(),
            ));
        }
        let passages = match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => {
                let found = index.search(
                    q,
                    options.candidate_passages.max(1),
                    options.max_per_source.max(1) * 3,
                );
                // Nothing matches: let the summarizer see the documents so it
                // reports which question terms are missing, rather than
                // claiming there are no documents.
                if found.is_empty() {
                    index
                        .passages()
                        .iter()
                        .take(options.candidate_passages.max(1))
                        .map(|p| ScoredPassage {
                            passage: p.clone(),
                            score: 0.0,
                            matched_terms: Vec::new(),
                        })
                        .collect()
                } else {
                    found
                }
            }
            None => index
                .passages()
                .iter()
                .take(options.candidate_passages.max(1) * 4)
                .map(|p| ScoredPassage {
                    passage: p.clone(),
                    score: 0.0,
                    matched_terms: Vec::new(),
                })
                .collect(),
        };
        let request = SummaryRequest {
            query: query.map(String::from),
            passages,
            options,
        };
        let mut summary = provider
            .summarize(&request)
            .await
            .map_err(ResearchError::Invalid)?;
        if !missing.is_empty() {
            summary.warnings.push(format!("{} source(s) were collected from the cache and left out; extract them again to include them", missing.len()));
        }
        Ok(summary)
    }

    pub async fn compare(
        &self,
        id: &str,
        query: &str,
        sources: Option<&[String]>,
    ) -> Result<findrite_research_core::Comparison> {
        let session = self.session(id).await?;
        let (index, _) = evidence::session_index(
            self.inner.store.as_ref(),
            &session,
            sources,
            Some(&self.inner.passages),
        );
        Ok(evidence::compare(&index, query))
    }

    pub fn cite(
        &self,
        snapshot_id: &str,
        node_id: &str,
        start: usize,
        end: usize,
    ) -> Result<Citation> {
        evidence::cite(self.inner.store.as_ref(), snapshot_id, node_id, start, end).map_err(|e| {
            match e {
                evidence::CiteError::SnapshotMissing(m) => {
                    ResearchError::NotFound(format!("snapshot {m} is not stored"))
                }
                other => ResearchError::Invalid(other.to_string()),
            }
        })
    }

    pub fn validate_citation(
        &self,
        citation: &Citation,
    ) -> std::result::Result<(), findrite_research_core::CitationError> {
        evidence::validate(self.inner.store.as_ref(), citation)
    }

    // ---- knowledge -----------------------------------------------------

    /// Saves sources (all extracted ones when `sources` is empty) to
    /// permanent knowledge.
    pub async fn save(
        &self,
        id: &str,
        sources: &[String],
        tags: Vec<String>,
        note: Option<String>,
    ) -> Result<Vec<SaveResult>> {
        self.inner
            .permissions
            .check_knowledge_save()
            .map_err(ResearchError::Permission)?;
        let handle = self.handle(id)?;
        let targets: Vec<(String, String)> = {
            let session = handle.session.lock().await;
            session
                .sources
                .iter()
                .filter(|s| sources.is_empty() || sources.contains(&s.source_id))
                .filter(|s| s.state.has_snapshot())
                .filter_map(|s| {
                    s.snapshot_id
                        .clone()
                        .map(|snap| (s.source_id.clone(), snap))
                })
                .collect()
        };
        if targets.is_empty() {
            return Err(ResearchError::Conflict("nothing extracted to save".into()));
        }
        let mut results = Vec::new();
        for (source, snapshot_id) in targets {
            let outcome = (|| -> std::result::Result<SaveOutcome, String> {
                let snapshot = self
                    .inner
                    .store
                    .get_snapshot(&snapshot_id)
                    .map_err(|e| e.to_string())?;
                let raw = self
                    .inner
                    .store
                    .get_blob(&snapshot.raw_blob)
                    .map_err(|e| e.to_string())?;
                let markdown = snapshot
                    .markdown_blob
                    .as_ref()
                    .and_then(|h| self.inner.store.get_blob(h).ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned());
                self.inner.knowledge.save(SaveRequest {
                    snapshot,
                    raw,
                    markdown,
                    session_id: id.to_string(),
                    tags: tags.clone(),
                    note: note.clone(),
                })
            })();
            match outcome {
                Ok(outcome) => {
                    let kid = match &outcome {
                        SaveOutcome::Saved { id, .. } => id.clone(),
                        SaveOutcome::Duplicate { existing_id } => existing_id.clone(),
                    };
                    let rec = self
                        .mutate(&handle, |s| {
                            let src = s.source_mut(&source)?;
                            move_to(src, SourceState::Saved);
                            src.knowledge_id = Some(kid);
                            Some(src.clone())
                        })
                        .await?;
                    if let Some(rec) = rec {
                        self.emit_source(id, &rec, None);
                    }
                    results.push(SaveResult {
                        source_id: source,
                        outcome: Some(outcome),
                        error: None,
                    });
                }
                Err(e) => results.push(SaveResult {
                    source_id: source,
                    outcome: None,
                    error: Some(e),
                }),
            }
        }
        Ok(results)
    }

    // ---- storage -------------------------------------------------------

    pub fn usage(&self) -> Result<StoreUsage> {
        Ok(self.inner.store.usage()?)
    }

    /// Collects expired and over-quota documents. Documents of active and
    /// paused sessions are never collected.
    pub async fn collect(&self) -> Result<GcReport> {
        let handles: Vec<Arc<Handle>> = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect();
        let mut protected = HashSet::new();
        for h in handles {
            protected.extend(h.session.lock().await.live_snapshots().cloned());
        }
        let store = Arc::clone(&self.inner.store);
        let policy = self.inner.config.retention;
        tokio::task::spawn_blocking(move || store.gc(&policy, &protected))
            .await
            .map_err(|e| ResearchError::Store(e.to_string()))?
            .map_err(ResearchError::from)
    }

    /// The default store root for a platform data directory.
    pub fn default_root(base: impl Into<PathBuf>) -> PathBuf {
        base.into().join("findrite-research")
    }
}
