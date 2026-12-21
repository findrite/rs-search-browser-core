//! Sessions, sources and snapshots as stored.

use findrite_research_core::hit::Hit;
use findrite_research_core::ids::{sha256_hex, snapshot_id};
use findrite_research_core::query::{QueryVariant, ResearchQuery};
use findrite_research_core::state::SourceState;
use findrite_search::{ProviderSummary, Skipped};
use findrite_web_extract::{
    Block, DiscoveredLink, DocFormat, DocMetadata, ExtractReport, ExtractedDocument, FetchInfo,
};
use serde::{Deserialize, Serialize};

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A new random-looking id with a prefix (`ses_…`, `job_…`).
pub fn new_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = format!("{nanos}:{n}:{}", std::process::id());
    format!("{prefix}_{}", &sha256_hex(seed.as_bytes())[..20])
}

/// Limits on one session. Every one is enforced by the manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionLimits {
    /// Sources a session may hold.
    pub max_sources: usize,
    /// Sources extracted at the same time.
    pub max_concurrent_extractions: usize,
    /// Query variants per search.
    pub max_query_variants: usize,
    /// Pages per provider at deep depth.
    pub max_pages_per_provider: u32,
    /// Pages one crawl may read.
    pub max_crawl_pages: usize,
    /// Links added from one document's "discover links".
    pub max_links_per_expansion: usize,
    /// Automatic retries of a retryable failure.
    pub max_retries: u32,
    /// Wall-clock budget for work in this session, from its creation.
    pub time_budget_secs: u64,
    /// Bytes this session may download.
    pub max_total_bytes: u64,
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            max_sources: 200,
            max_concurrent_extractions: 4,
            max_query_variants: 3,
            max_pages_per_provider: 3,
            max_crawl_pages: 50,
            max_links_per_expansion: 50,
            max_retries: 2,
            time_budget_secs: 24 * 3600,
            max_total_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Active,
    Paused,
    Completed,
    Cancelled,
}

/// How a source entered the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SourceOrigin {
    Search {
        query_id: String,
        rank: u32,
        providers: Vec<String>,
    },
    Link {
        from_source: String,
        text: String,
    },
    Crawl {
        seed: String,
        depth: u32,
    },
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub at_ms: u64,
}

/// One source and where its extraction stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub source_id: String,
    /// Canonical URL.
    pub url: String,
    pub title: String,
    /// Provider snippet (not evidence).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snippet: String,
    pub origin: SourceOrigin,
    pub state: SourceState,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<SourceError>,
    /// The current snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Every snapshot taken, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snapshots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_id: Option<String>,
    /// Extraction options for the next run (`level`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_level: Option<String>,
    pub added_ms: u64,
    pub updated_ms: u64,
}

/// One search run in a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryRecord {
    pub id: String,
    pub query: ResearchQuery,
    pub variants: Vec<QueryVariant>,
    pub hits: Vec<Hit>,
    pub providers: Vec<ProviderSummary>,
    pub skipped: Vec<Skipped>,
    pub fused_total: usize,
    /// What the filters removed after fusion.
    #[serde(default)]
    pub filter_report: findrite_research_core::filter::FilterReport,
    /// Hits not added as sources because the session was full.
    pub not_added: usize,
    pub cancelled: bool,
    pub elapsed_ms: u64,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub status: SessionStatus,
    pub limits: SessionLimits,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub queries: Vec<QueryRecord>,
    pub sources: Vec<SourceRecord>,
    /// Bytes downloaded for this session.
    #[serde(default)]
    pub bytes_downloaded: u64,
    /// Plain-language notes about what happened (limits reached, recovery).
    #[serde(default)]
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub status: SessionStatus,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub queries: usize,
    pub sources: usize,
    pub ready: usize,
    pub failed: usize,
    pub saved: usize,
}

impl Session {
    pub fn new(title: impl Into<String>, limits: SessionLimits) -> Self {
        let now = now_ms();
        Self {
            id: new_id("ses"),
            title: title.into(),
            status: SessionStatus::Active,
            limits,
            created_ms: now,
            updated_ms: now,
            queries: Vec::new(),
            sources: Vec::new(),
            bytes_downloaded: 0,
            notices: Vec::new(),
        }
    }

    pub fn source(&self, id: &str) -> Option<&SourceRecord> {
        self.sources.iter().find(|s| s.source_id == id)
    }

    pub fn source_mut(&mut self, id: &str) -> Option<&mut SourceRecord> {
        self.sources.iter_mut().find(|s| s.source_id == id)
    }

    pub fn summary(&self) -> SessionSummary {
        let count = |f: fn(SourceState) -> bool| self.sources.iter().filter(|s| f(s.state)).count();
        SessionSummary {
            id: self.id.clone(),
            title: self.title.clone(),
            status: self.status,
            created_ms: self.created_ms,
            updated_ms: self.updated_ms,
            queries: self.queries.len(),
            sources: self.sources.len(),
            ready: count(|s| s.has_snapshot()),
            failed: count(|s| s == SourceState::Failed),
            saved: count(|s| s == SourceState::Saved),
        }
    }

    /// Snapshots this session still needs: never collected while the
    /// session is active or paused.
    pub fn live_snapshots(&self) -> impl Iterator<Item = &String> {
        let live = matches!(self.status, SessionStatus::Active | SessionStatus::Paused);
        self.sources
            .iter()
            .filter(move |_| live)
            .flat_map(|s| s.snapshots.iter())
    }

    pub fn past_budget(&self, now: u64) -> bool {
        now.saturating_sub(self.created_ms) > self.limits.time_budget_secs * 1000
    }
}

/// One extracted document, as stored. Content lives in blobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub source_id: String,
    pub url: String,
    pub captured_ms: u64,
    pub format: DocFormat,
    pub metadata: DocMetadata,
    pub blocks: Vec<Block>,
    pub links: Vec<DiscoveredLink>,
    pub report: ExtractReport,
    pub fetch: FetchInfo,
    /// The body exactly as fetched.
    pub raw_blob: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown_blob: Option<String>,
    /// BrowserOxide structure JSON (`structure_schema`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure_blob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure_schema: Option<String>,
    /// HTML that was read (rendered DOM above level 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_blob: Option<String>,
}

impl Snapshot {
    /// The content-derived id: the same bytes read the same way give the
    /// same snapshot.
    pub fn id_for(doc: &ExtractedDocument) -> String {
        let mut basis = format!(
            "{}\n{}\n",
            doc.fetch.sha256,
            doc.report.level.as_deref().unwrap_or(&doc.report.engine)
        );
        for b in &doc.blocks {
            basis.push_str(&b.node_id);
            basis.push(':');
            basis.push_str(&b.fingerprint);
            basis.push('\n');
        }
        snapshot_id(&sha256_hex(basis.as_bytes()))
    }

    pub fn blob_refs(&self) -> Vec<String> {
        let mut refs = vec![self.raw_blob.clone()];
        refs.extend(self.markdown_blob.clone());
        refs.extend(self.structure_blob.clone());
        refs.extend(self.html_blob.clone());
        refs
    }

    pub fn block(&self, node_id: &str) -> Option<&Block> {
        self.blocks.iter().find(|b| b.node_id == node_id)
    }

    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}
