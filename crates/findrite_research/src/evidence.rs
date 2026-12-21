//! Evidence from a session's stored snapshots: passages, citations,
//! summaries and source comparison. Only extracted text is used; provider
//! snippets never are.

use findrite_research_core::citation::{Citation, CitationError, NodeText};
use findrite_research_core::evidence::{
    compare_sources, Comparison, Passage, PassageIndex, ScoredPassage,
};
use findrite_research_core::text::byte_offset;

use crate::model::{Session, Snapshot};
use crate::store::Store;

/// Passages from one snapshot. Boilerplate blocks (navigation, footers) are
/// left out when the page's main content was found.
pub fn passages_of(snapshot: &Snapshot, title: &str) -> Vec<Passage> {
    let has_main = snapshot.blocks.iter().any(|b| !b.boilerplate);
    snapshot
        .blocks
        .iter()
        .filter(|b| !(has_main && b.boilerplate))
        .map(|b| Passage {
            snapshot_id: snapshot.id.clone(),
            source_id: snapshot.source_id.clone(),
            url: snapshot.url.clone(),
            title: snapshot
                .metadata
                .title
                .clone()
                .unwrap_or_else(|| title.to_string()),
            node_id: b.node_id.clone(),
            node_fingerprint: b.fingerprint.clone(),
            kind: b.kind.clone(),
            heading: b.heading.clone(),
            text: b.text.clone(),
            order: b.order as usize,
            page: b.page,
            locator: b.locator.clone(),
        })
        .collect()
}

/// An index over the current snapshots of the session's sources, or of the
/// listed sources only. Missing snapshots (collected from the cache) are
/// reported by source id.
/// Passages already read from immutable snapshots, keyed by snapshot id and
/// fallback title. Snapshots are content-addressed, so an entry never goes
/// stale; it is used only while the snapshot is still stored.
pub type PassageCache =
    std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<Vec<Passage>>>>;

const PASSAGE_CACHE_ENTRIES: usize = 4_000;

pub fn session_index(
    store: &dyn Store,
    session: &Session,
    only: Option<&[String]>,
    cache: Option<&PassageCache>,
) -> (PassageIndex, Vec<String>) {
    let mut passages = Vec::new();
    let mut missing = Vec::new();
    for source in &session.sources {
        if only.is_some_and(|ids| !ids.contains(&source.source_id)) {
            continue;
        }
        let Some(id) = source.snapshot_id.as_deref() else {
            continue;
        };
        if !source.state.has_snapshot() {
            continue;
        }
        let key = format!("{id}\u{0}{}", source.title);
        let cached = cache.and_then(|c| {
            c.lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&key)
                .cloned()
        });
        if let Some(found) = cached.filter(|_| store.has_snapshot(id)) {
            passages.extend(found.iter().cloned());
            continue;
        }
        match store.get_snapshot(id) {
            Ok(snapshot) => {
                let read = std::sync::Arc::new(passages_of(&snapshot, &source.title));
                passages.extend(read.iter().cloned());
                if let Some(c) = cache {
                    let mut c = c.lock().unwrap_or_else(|p| p.into_inner());
                    if c.len() >= PASSAGE_CACHE_ENTRIES {
                        c.clear();
                    }
                    c.insert(key, read);
                }
            }
            Err(_) => missing.push(source.source_id.clone()),
        }
    }
    (PassageIndex::new(passages), missing)
}

pub fn search_passages(
    index: &PassageIndex,
    query: &str,
    k: usize,
    per_source: usize,
) -> Vec<ScoredPassage> {
    index.search(query, k.clamp(1, 100), per_source)
}

pub fn compare(index: &PassageIndex, query: &str) -> Comparison {
    compare_sources(index, query, 3)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum CiteError {
    #[error("snapshot {0} is not stored (it may have been collected from the cache)")]
    SnapshotMissing(String),
    #[error("node {0} is not in the snapshot")]
    NodeMissing(String),
    #[error("the range is outside the node's text")]
    OutOfRange,
    #[error("{0}")]
    Invalid(String),
}

/// A citation of characters `start..end` of a stored block.
pub fn cite(
    store: &dyn Store,
    snapshot_id: &str,
    node_id: &str,
    start: usize,
    end: usize,
) -> Result<Citation, CiteError> {
    let snapshot = store
        .get_snapshot(snapshot_id)
        .map_err(|_| CiteError::SnapshotMissing(snapshot_id.into()))?;
    let passage = passages_of(&snapshot, "")
        .into_iter()
        .chain(
            // Boilerplate blocks may be cited explicitly too.
            snapshot
                .blocks
                .iter()
                .filter(|b| b.boilerplate)
                .map(|b| Passage {
                    snapshot_id: snapshot.id.clone(),
                    source_id: snapshot.source_id.clone(),
                    url: snapshot.url.clone(),
                    title: String::new(),
                    node_id: b.node_id.clone(),
                    node_fingerprint: b.fingerprint.clone(),
                    kind: b.kind.clone(),
                    heading: b.heading.clone(),
                    text: b.text.clone(),
                    order: b.order as usize,
                    page: b.page,
                    locator: b.locator.clone(),
                }),
        )
        .find(|p| p.node_id == node_id)
        .ok_or_else(|| CiteError::NodeMissing(node_id.into()))?;
    if start >= end {
        return Err(CiteError::OutOfRange);
    }
    let (Some(s), Some(e)) = (
        byte_offset(&passage.text, start),
        byte_offset(&passage.text, end),
    ) else {
        return Err(CiteError::OutOfRange);
    };
    Ok(passage.cite(s, e))
}

/// Checks a citation against the snapshot it names.
pub fn validate(store: &dyn Store, citation: &Citation) -> Result<(), CitationError> {
    let snapshot = store
        .get_snapshot(&citation.snapshot_id)
        .map_err(|_| CitationError::NodeMissing)?;
    let block = snapshot
        .block(&citation.node_id)
        .ok_or(CitationError::NodeMissing)?;
    citation.validate(&NodeText {
        snapshot_id: &snapshot.id,
        node_id: &block.node_id,
        fingerprint: &block.fingerprint,
        text: &block.text,
    })
}
