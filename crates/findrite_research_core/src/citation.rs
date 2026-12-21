//! Citation anchors and their validation.
//!
//! A citation points at an exact span of text inside one node of one
//! immutable snapshot. It is valid only if that span, read again from the
//! stored snapshot, is exactly the quoted text and the node's content
//! fingerprint still matches. Anything else is rejected, never repaired.

use serde::{Deserialize, Serialize};

use crate::text::byte_offset;

/// Where a piece of evidence came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// Text read from an extracted, stored document snapshot.
    Extracted,
    /// A search provider's snippet. Shown, never cited as verified.
    ProviderSnippet,
}

/// A citation anchor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Citation {
    pub id: String,
    pub kind: EvidenceKind,
    pub snapshot_id: String,
    pub source_id: String,
    /// Canonical URL of the source, for display.
    pub url: String,
    /// Node id in the snapshot's structure document.
    pub node_id: String,
    /// Content fingerprint of that node at capture time.
    pub node_fingerprint: String,
    /// The exact quoted text.
    pub quote: String,
    /// Start of the quote in the node's text, in Unicode scalar values.
    pub start: usize,
    /// End (exclusive), in Unicode scalar values.
    pub end: usize,
    /// Page number, for paginated documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// Native locator, for example a DOM path, for highlighting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
}

/// The text of one node as stored in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeText<'a> {
    pub snapshot_id: &'a str,
    pub node_id: &'a str,
    pub fingerprint: &'a str,
    pub text: &'a str,
}

/// Why a citation does not hold.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum CitationError {
    #[error("provider snippets are not verifiable evidence")]
    NotExtracted,
    #[error("the citation belongs to snapshot {expected}, not {found}")]
    WrongSnapshot { expected: String, found: String },
    #[error("the node is not in the snapshot")]
    NodeMissing,
    #[error("the node changed since the citation was made")]
    FingerprintMismatch,
    #[error("the offsets are outside the node's text")]
    OutOfRange,
    #[error("the text at the offsets is not the quoted text")]
    QuoteMismatch,
    #[error("the quote is empty")]
    Empty,
}

impl Citation {
    /// Checks the citation against the node it names.
    pub fn validate(&self, node: &NodeText<'_>) -> Result<(), CitationError> {
        if self.kind != EvidenceKind::Extracted {
            return Err(CitationError::NotExtracted);
        }
        if self.quote.is_empty() || self.start >= self.end {
            return Err(CitationError::Empty);
        }
        if node.snapshot_id != self.snapshot_id {
            return Err(CitationError::WrongSnapshot {
                expected: self.snapshot_id.clone(),
                found: node.snapshot_id.to_string(),
            });
        }
        if node.node_id != self.node_id {
            return Err(CitationError::NodeMissing);
        }
        if node.fingerprint != self.node_fingerprint {
            return Err(CitationError::FingerprintMismatch);
        }
        let (Some(s), Some(e)) = (
            byte_offset(node.text, self.start),
            byte_offset(node.text, self.end),
        ) else {
            return Err(CitationError::OutOfRange);
        };
        if node.text[s..e] != self.quote {
            return Err(CitationError::QuoteMismatch);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn citation(quote: &str, start: usize, end: usize) -> Citation {
        Citation {
            id: "cit_1".into(),
            kind: EvidenceKind::Extracted,
            snapshot_id: "snap_a".into(),
            source_id: "src_a".into(),
            url: "https://example.org/".into(),
            node_id: "n1".into(),
            node_fingerprint: "f1".into(),
            quote: quote.into(),
            start,
            end,
            page: None,
            locator: None,
        }
    }

    const NODE: NodeText<'static> = NodeText {
        snapshot_id: "snap_a",
        node_id: "n1",
        fingerprint: "f1",
        text: "Héllo world. 台风 landed.",
    };

    #[test]
    fn an_exact_span_validates() {
        assert_eq!(citation("world.", 6, 12).validate(&NODE), Ok(()));
        assert_eq!(citation("台风", 13, 15).validate(&NODE), Ok(()));
    }

    #[test]
    fn every_mismatch_is_rejected() {
        assert_eq!(
            citation("World.", 6, 12).validate(&NODE),
            Err(CitationError::QuoteMismatch)
        );
        assert_eq!(
            citation("x", 90, 91).validate(&NODE),
            Err(CitationError::OutOfRange)
        );
        assert_eq!(
            citation("", 1, 1).validate(&NODE),
            Err(CitationError::Empty)
        );
        let mut changed = NODE.clone();
        changed.fingerprint = "f2";
        assert_eq!(
            citation("world.", 6, 12).validate(&changed),
            Err(CitationError::FingerprintMismatch)
        );
        let mut other = NODE.clone();
        other.snapshot_id = "snap_b";
        assert!(matches!(
            citation("world.", 6, 12).validate(&other),
            Err(CitationError::WrongSnapshot { .. })
        ));
        let mut snippet = citation("world.", 6, 12);
        snippet.kind = EvidenceKind::ProviderSnippet;
        assert_eq!(snippet.validate(&NODE), Err(CitationError::NotExtracted));
    }
}
