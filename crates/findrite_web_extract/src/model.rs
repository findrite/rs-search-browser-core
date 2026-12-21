//! What an extraction produces.

use serde::{Deserialize, Serialize};

/// The format a response was read as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DocFormat {
    Html,
    Pdf,
    /// `docx`, `xlsx`, `pptx`, `doc`, `xls` or `ppt`.
    Office {
        kind: String,
    },
    /// Plain text, Markdown, CSV and similar.
    Text {
        mime: String,
    },
    /// Anything else: bytes are kept, nothing is read.
    Other {
        mime: Option<String>,
    },
}

impl DocFormat {
    pub fn label(&self) -> String {
        match self {
            DocFormat::Html => "html".into(),
            DocFormat::Pdf => "pdf".into(),
            DocFormat::Office { kind } => kind.clone(),
            DocFormat::Text { .. } => "text".into(),
            DocFormat::Other { .. } => "other".into(),
        }
    }
}

/// One citable piece of text.
///
/// `node_id` and `fingerprint` identify it inside one snapshot; citations
/// are checked against them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub node_id: String,
    pub fingerprint: String,
    /// `heading`, `paragraph`, `list_item`, `table_cell`, `quote`, `code`,
    /// `caption`, `text` or `page`.
    pub kind: String,
    /// The nearest heading above this block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    pub text: String,
    /// Position in reading order, from 0.
    pub order: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// A locator in the source (node path for HTML).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
    /// Outside the page's main content (navigation, footer, sidebars), when
    /// the main content could be found.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub boilerplate: bool,
}

/// A link found in the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredLink {
    /// Canonical URL.
    pub url: String,
    pub text: String,
    /// Same host as the document (without `www.`).
    pub same_site: bool,
    pub nofollow: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
}

/// How the response was fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchInfo {
    pub requested_url: String,
    pub final_url: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub bytes: usize,
    /// SHA-256 of the body as received.
    pub sha256: String,
    /// What robots.txt said.
    pub robots: String,
    pub user_agent: String,
    pub redirects: usize,
    pub waited_ms: u64,
    pub elapsed_ms: u64,
}

/// One BrowserOxide level and what came of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepInfo {
    pub level: String,
    pub outcome: String,
    pub detail: String,
    pub elapsed_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_text_chars: Option<usize>,
}

/// What the static read suggested.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssessInfo {
    pub recommended: String,
    pub needs_scripts: bool,
    pub needs_vision: bool,
    pub script_score: f32,
    pub signals: Vec<String>,
    pub visible_text_chars: usize,
}

/// Whether everything the document holds was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Completeness {
    Complete,
    Partial {
        reasons: Vec<String>,
    },
    /// Bytes kept; no text could be read.
    BytesOnly {
        reason: String,
    },
}

/// How the document was read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtractReport {
    /// `browser_oxide`, `pdf_oxide`, `office_oxide`, `text` or `bytes`.
    pub engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    pub steps: Vec<StepInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assessment: Option<AssessInfo>,
    pub device_tier: String,
    /// The level the scheduler planned before reading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub planned_level: Option<String>,
    /// Time spent waiting for a heavy-level slot.
    pub queued_ms: u64,
    /// A heavier level was wanted but BrowserOxide reported every slot in use;
    /// the result comes from a lower level.
    pub busy_fallback: bool,
    pub completeness: Completeness,
    pub warnings: Vec<String>,
    pub total_ms: u64,
}

/// The result of reading one URL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedDocument {
    pub fetch: FetchInfo,
    pub format: DocFormat,
    pub metadata: DocMetadata,
    pub blocks: Vec<Block>,
    pub links: Vec<DiscoveredLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    /// The BrowserOxide structure (schema `0.1-draft`) for HTML. Not the
    /// Findrite Universal Document; see the structure adapter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure: Option<serde_json::Value>,
    pub report: ExtractReport,
    /// The body exactly as received. Kept for every format.
    #[serde(skip)]
    pub raw: Vec<u8>,
    /// The HTML that was read (serialized DOM above level 1).
    #[serde(skip)]
    pub html: Option<String>,
}

impl ExtractedDocument {
    /// All block text in reading order.
    pub fn text(&self) -> String {
        self.blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}
