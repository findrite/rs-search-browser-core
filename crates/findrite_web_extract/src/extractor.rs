//! Reading one URL: fetch once, classify, then the matching engine.

use std::sync::Arc;
use std::time::{Duration, Instant};

use browser_oxide_fetch::{FetchError, FetchPolicy, FetchResult, Fetcher, RobotsSource};
use browser_oxide_snapshot::{snapshot_from_html, SnapshotOptions};
use browser_oxide_universal::{
    assess, available_levels, DeviceTier, Level, Pipeline, PipelineError, Request, StepOutcome,
    TierPolicy,
};
use findrite_research_core::ids::sha256_hex;
use serde::Serialize;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::classify::classify;
use crate::engines::{default_engines, DocumentEngine, EngineLimits};
use crate::model::*;
use crate::scheduler::{is_busy_detail, plan_level, Scheduler, SchedulerStats};

/// Extraction settings.
#[derive(Debug, Clone)]
pub struct ExtractorConfig {
    /// Sent as `User-Agent`. Must identify the client truthfully.
    pub user_agent: String,
    /// Least time between two requests to one host.
    pub min_delay: Duration,
    pub timeout: Duration,
    pub max_body_bytes: usize,
    /// Allow private and loopback addresses. Tests and user-owned sources
    /// only; off by default.
    pub allow_private_addresses: bool,
    /// Device tier; detected from installed memory when `None`.
    pub tier: Option<DeviceTier>,
    pub limits: EngineLimits,
}

impl Default for ExtractorConfig {
    fn default() -> Self {
        Self {
            user_agent: format!(
                "{}/{} (Findrite research; https://findrite.ai) browser_oxide",
                FetchPolicy::DEFAULT_ROBOTS_TOKEN,
                env!("CARGO_PKG_VERSION")
            ),
            min_delay: Duration::from_millis(1000),
            timeout: Duration::from_secs(30),
            max_body_bytes: 32 * 1024 * 1024,
            allow_private_addresses: false,
            tier: None,
            limits: EngineLimits::default(),
        }
    }
}

/// Options for one read.
#[derive(Debug, Clone, Default)]
pub struct ExtractOptions {
    /// Read at exactly this level (HTML only).
    pub level: Option<Level>,
}

/// Streamed while a read runs.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ExtractProgress {
    Fetching {
        url: String,
    },
    Fetched {
        status: u16,
        bytes: usize,
        content_type: Option<String>,
        format: String,
    },
    /// Waiting for a heavy-level slot.
    Queued {
        level: String,
    },
    Reading {
        engine: String,
        level: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExtractError {
    #[error("{message}")]
    Fetch { code: String, message: String },
    #[error("the server answered HTTP {status}")]
    HttpStatus { status: u16 },
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Internal(String),
}

impl ExtractError {
    pub fn code(&self) -> &str {
        match self {
            ExtractError::Fetch { code, .. } => code,
            ExtractError::HttpStatus { .. } => "http_status",
            ExtractError::Cancelled => "cancelled",
            ExtractError::Internal(_) => "internal",
        }
    }

    /// Whether trying again later may succeed.
    pub fn retryable(&self) -> bool {
        match self {
            ExtractError::Fetch { code, .. } => matches!(code.as_str(), "timeout" | "http"),
            ExtractError::HttpStatus { status } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}

fn fetch_error(e: FetchError) -> ExtractError {
    ExtractError::Fetch {
        code: e.kind().to_string(),
        message: e.to_string(),
    }
}

/// Reads URLs. Cheap to clone; share one per process so host spacing and
/// slots are shared.
#[derive(Clone)]
pub struct Extractor {
    pipeline: Arc<Pipeline>,
    scheduler: Arc<Scheduler>,
    engines: Arc<Vec<Arc<dyn DocumentEngine>>>,
    levels: Arc<Vec<Level>>,
    limits: EngineLimits,
}

impl Extractor {
    pub fn new(config: ExtractorConfig) -> Result<Self, ExtractError> {
        let policy = FetchPolicy {
            user_agent: config.user_agent,
            respect_robots: true,
            min_delay: config.min_delay,
            timeout: config.timeout,
            max_body_bytes: config.max_body_bytes,
            allow_private_addresses: config.allow_private_addresses,
            ..FetchPolicy::default()
        };
        let fetcher = Fetcher::new(policy).map_err(fetch_error)?;
        let tier = config.tier.unwrap_or_else(DeviceTier::detect).policy();
        Ok(Self {
            scheduler: Arc::new(Scheduler::new(&tier)),
            pipeline: Arc::new(Pipeline::new(fetcher, tier)),
            engines: Arc::new(default_engines()),
            levels: Arc::new(available_levels()),
            limits: config.limits,
        })
    }

    /// Replaces the document engines (tests, custom adapters).
    pub fn with_engines(mut self, engines: Vec<Arc<dyn DocumentEngine>>) -> Self {
        self.engines = Arc::new(engines);
        self
    }

    pub fn fetcher(&self) -> &Fetcher {
        &self.pipeline.fetcher
    }

    pub fn tier(&self) -> &TierPolicy {
        &self.pipeline.policy
    }

    pub fn levels(&self) -> &[Level] {
        &self.levels
    }

    pub fn engine_ids(&self) -> Vec<&'static str> {
        self.engines.iter().map(|e| e.id()).collect()
    }

    pub fn scheduler(&self) -> SchedulerStats {
        self.scheduler.stats()
    }

    /// Reads `url`.
    pub async fn extract(
        &self,
        url: &str,
        options: &ExtractOptions,
        cancel: &CancellationToken,
        progress: Option<&mpsc::UnboundedSender<ExtractProgress>>,
    ) -> Result<ExtractedDocument, ExtractError> {
        let started = Instant::now();
        let emit = |p: ExtractProgress| {
            if let Some(tx) = progress {
                let _ = tx.send(p);
            }
        };
        emit(ExtractProgress::Fetching {
            url: url.to_string(),
        });
        let fetch = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ExtractError::Cancelled),
            r = self.pipeline.fetcher.fetch(url) => r.map_err(fetch_error)?,
        };
        if !(200..300).contains(&fetch.status) {
            return Err(ExtractError::HttpStatus {
                status: fetch.status,
            });
        }
        let format = classify(fetch.content_type.as_deref(), &fetch.body, &fetch.final_url);
        emit(ExtractProgress::Fetched {
            status: fetch.status,
            bytes: fetch.body.len(),
            content_type: fetch.content_type.clone(),
            format: format.label(),
        });
        let info = fetch_info(&fetch);
        let tier = format!("{:?}", self.pipeline.policy.tier);
        let mut doc = match &format {
            DocFormat::Html => self.read_html(fetch, options, cancel, &emit).await?,
            _ => {
                let raw = fetch.body;
                let engine = self.engines.iter().find(|e| e.accepts(&format)).cloned();
                let mut report = ExtractReport {
                    engine: "bytes".into(),
                    level: None,
                    steps: Vec::new(),
                    assessment: None,
                    device_tier: tier.clone(),
                    planned_level: None,
                    queued_ms: 0,
                    busy_fallback: false,
                    completeness: Completeness::BytesOnly {
                        reason: format!("no reader for {} in this build", format.label()),
                    },
                    warnings: Vec::new(),
                    total_ms: 0,
                };
                let mut doc = ExtractedDocument {
                    fetch: info.clone(),
                    format: format.clone(),
                    metadata: DocMetadata::default(),
                    blocks: Vec::new(),
                    links: Vec::new(),
                    markdown: None,
                    structure: None,
                    report: report.clone(),
                    raw: Vec::new(),
                    html: None,
                };
                if let Some(engine) = engine {
                    emit(ExtractProgress::Reading {
                        engine: engine.id().into(),
                        level: None,
                    });
                    report.engine = engine.id().into();
                    let bytes = raw.clone();
                    let fmt = format.clone();
                    let limits = self.limits;
                    let run =
                        tokio::task::spawn_blocking(move || engine.extract(&bytes, &fmt, &limits));
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(ExtractError::Cancelled),
                        r = run => r.map_err(|e| ExtractError::Internal(format!("the document reader stopped: {e}")))?,
                    };
                    match result {
                        Ok(out) => {
                            report.completeness = if out.blocks.is_empty() {
                                Completeness::BytesOnly {
                                    reason: "no text could be read".into(),
                                }
                            } else if out.gaps.is_empty() {
                                Completeness::Complete
                            } else {
                                Completeness::Partial {
                                    reasons: out.gaps.clone(),
                                }
                            };
                            doc.blocks = out.blocks;
                            doc.metadata = out.metadata;
                            doc.markdown = out.markdown;
                        }
                        Err(e) => {
                            report.completeness = Completeness::BytesOnly { reason: e.clone() };
                            report.warnings.push(e);
                        }
                    }
                }
                doc.report = report;
                doc.raw = raw;
                doc
            }
        };
        doc.fetch = info;
        doc.report.device_tier = tier;
        doc.report.total_ms = started.elapsed().as_millis() as u64;
        Ok(doc)
    }

    async fn read_html(
        &self,
        fetch: FetchResult,
        options: &ExtractOptions,
        cancel: &CancellationToken,
        emit: &impl Fn(ExtractProgress),
    ) -> Result<ExtractedDocument, ExtractError> {
        let policy = &self.pipeline.policy;
        // Plan before reading: a cheap static assessment says whether a heavy
        // level is likely, so the slot is taken (or waited for) up front.
        let decoded = fetch.text();
        let pre = assess(&snapshot_from_html(
            &decoded.text,
            Some(&fetch.final_url),
            &SnapshotOptions::default(),
        ));
        let planned = plan_level(pre.recommended, options.level, policy, &self.levels);
        let queue_started = Instant::now();
        if self.scheduler.would_wait(planned) {
            emit(ExtractProgress::Queued {
                level: format!("{planned:?}").to_lowercase(),
            });
        }
        let slot = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ExtractError::Cancelled),
            slot = self.scheduler.acquire(planned) => slot,
        };
        let queued_ms = queue_started.elapsed().as_millis() as u64;
        emit(ExtractProgress::Reading {
            engine: "browser_oxide".into(),
            level: Some(format!("{planned:?}").to_lowercase()),
        });
        let raw = fetch.body.clone();
        let final_url = fetch.final_url.clone();
        let mut request = Request::new(final_url.clone());
        request.level = options.level;
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ExtractError::Cancelled),
            r = self.pipeline.read_fetched(&request, fetch) => r,
        };
        drop(slot);
        let outcome = outcome.map_err(|e| match e {
            PipelineError::Fetch(e) => fetch_error(e),
            PipelineError::HttpStatus(status) => ExtractError::HttpStatus { status },
            PipelineError::NotHtml(kind) => ExtractError::Internal(format!(
                "classified as HTML but BrowserOxide disagrees ({kind:?})"
            )),
        })?;

        let parts = crate::html::read(&outcome.snapshot, &final_url);
        let busy_fallback = outcome
            .steps
            .iter()
            .any(|s| s.outcome == StepOutcome::Failed && is_busy_detail(&s.detail));
        let mut reasons = parts.gaps.clone();
        if busy_fallback {
            reasons.push("a heavier level was wanted but every slot was in use".into());
        }
        if outcome.assessment.needs_scripts && outcome.level == Level::Static {
            reasons.push("the page seems to need scripts and was read without running them".into());
        }
        if outcome.assessment.needs_vision && outcome.level < Level::Vision {
            reasons.push("the page seems to hold its content in pictures".into());
        }
        let completeness = if parts.blocks.is_empty() {
            Completeness::Partial {
                reasons: {
                    let mut r = reasons.clone();
                    r.insert(0, "no text was found".into());
                    r
                },
            }
        } else if reasons.is_empty() {
            Completeness::Complete
        } else {
            Completeness::Partial { reasons }
        };
        let a = &outcome.assessment;
        let report = ExtractReport {
            engine: "browser_oxide".into(),
            level: Some(format!("{:?}", outcome.level).to_lowercase()),
            steps: outcome
                .steps
                .iter()
                .map(|s| StepInfo {
                    level: format!("{:?}", s.level).to_lowercase(),
                    outcome: format!("{:?}", s.outcome).to_lowercase(),
                    detail: s.detail.clone(),
                    elapsed_ms: s.elapsed_ms,
                    visible_text_chars: s.visible_text_chars,
                })
                .collect(),
            assessment: Some(AssessInfo {
                recommended: format!("{:?}", a.recommended).to_lowercase(),
                needs_scripts: a.needs_scripts,
                needs_vision: a.needs_vision,
                script_score: a.script_score,
                signals: a
                    .signals
                    .iter()
                    .map(|s| format!("{}: {}", s.code, s.detail))
                    .collect(),
                visible_text_chars: a.visible_text_chars,
            }),
            device_tier: String::new(),
            planned_level: Some(format!("{planned:?}").to_lowercase()),
            queued_ms,
            busy_fallback,
            completeness,
            warnings: parts.limits.clone(),
            total_ms: 0,
        };
        let structure = serde_json::to_value(&parts.structure).ok();
        Ok(ExtractedDocument {
            fetch: fetch_info(&outcome.fetch),
            format: DocFormat::Html,
            metadata: parts.metadata,
            blocks: parts.blocks,
            links: parts.links,
            markdown: Some(parts.markdown).filter(|m| !m.trim().is_empty()),
            structure,
            report,
            raw,
            html: Some(outcome.html),
        })
    }
}

fn fetch_info(fetch: &FetchResult) -> FetchInfo {
    FetchInfo {
        requested_url: fetch.requested_url.clone(),
        final_url: fetch.final_url.clone(),
        status: fetch.status,
        content_type: fetch.content_type.clone(),
        bytes: fetch.body.len().max(fetch.body_bytes),
        sha256: sha256_hex(&fetch.body),
        robots: match fetch.robots.source {
            RobotsSource::NotChecked => "not checked",
            RobotsSource::Rules => "allowed by robots.txt",
            RobotsSource::Missing => "no robots.txt",
            RobotsSource::Unreachable => "robots.txt unreachable",
        }
        .into(),
        user_agent: fetch.user_agent.clone(),
        redirects: fetch.redirects.len(),
        waited_ms: fetch.waited_ms,
        elapsed_ms: fetch.elapsed_ms,
    }
}
