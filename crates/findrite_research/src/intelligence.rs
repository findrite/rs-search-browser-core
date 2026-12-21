//! The intelligence contract: turning retrieved evidence into a summary.
//!
//! The built-in provider is extractive: every sentence is copied from a
//! stored snapshot and carries a citation checked against it. A generative
//! provider (supplied by the host, for example a bring-your-own-key model
//! in the demo) receives numbered passages and must answer with passage
//! references; [`ground`] checks every reference against the passages that
//! were sent and marks the summary as generated. Generated text is never
//! presented as retrieved evidence.

use async_trait::async_trait;
use findrite_research_core::citation::Citation;
use findrite_research_core::evidence::{
    extractive_summary, PassageIndex, ScoredPassage, SummaryOptions, SummaryStatus,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntelligenceKind {
    /// Copies sentences from the evidence.
    Extractive,
    /// Writes new text from the evidence.
    Generative,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntelligenceInfo {
    pub id: String,
    pub name: String,
    pub kind: IntelligenceKind,
    /// Whether document text leaves this machine.
    pub external: bool,
}

/// What a provider is asked to summarize.
#[derive(Debug, Clone)]
pub struct SummaryRequest {
    pub query: Option<String>,
    /// Passages, numbered from 1 in the order given.
    pub passages: Vec<ScoredPassage>,
    pub options: SummaryOptions,
}

/// One paragraph of a summary and the evidence for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummaryParagraph {
    pub text: String,
    pub citations: Vec<Citation>,
    /// True when the text was written by a model rather than copied.
    pub generated: bool,
    /// Generated paragraphs whose references could not all be checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntelligenceSummary {
    pub provider: String,
    pub kind: IntelligenceKind,
    pub method: String,
    #[serde(flatten)]
    pub status: SummaryStatus,
    pub paragraphs: Vec<SummaryParagraph>,
    pub sources: Vec<String>,
    pub warnings: Vec<String>,
}

#[async_trait]
pub trait IntelligenceProvider: Send + Sync {
    fn info(&self) -> IntelligenceInfo;
    async fn summarize(&self, request: &SummaryRequest) -> Result<IntelligenceSummary, String>;
}

/// The built-in, deterministic provider.
pub struct ExtractiveProvider;

#[async_trait]
impl IntelligenceProvider for ExtractiveProvider {
    fn info(&self) -> IntelligenceInfo {
        IntelligenceInfo {
            id: "extractive".into(),
            name: "Extractive (built in)".into(),
            kind: IntelligenceKind::Extractive,
            external: false,
        }
    }

    async fn summarize(&self, request: &SummaryRequest) -> Result<IntelligenceSummary, String> {
        let index = PassageIndex::new(request.passages.iter().map(|p| p.passage.clone()).collect());
        let summary = extractive_summary(&index, request.query.as_deref(), &request.options);
        Ok(IntelligenceSummary {
            provider: "extractive".into(),
            kind: IntelligenceKind::Extractive,
            method: summary.method,
            status: summary.status,
            paragraphs: summary
                .sentences
                .into_iter()
                .map(|s| SummaryParagraph {
                    text: s.text,
                    citations: vec![s.citation],
                    generated: false,
                    problems: Vec::new(),
                })
                .collect(),
            sources: summary.sources,
            warnings: Vec::new(),
        })
    }
}

/// A generative answer before checking: paragraphs with 1-based passage
/// numbers.
#[derive(Debug, Clone, Deserialize)]
pub struct DraftParagraph {
    pub text: String,
    pub passages: Vec<usize>,
}

/// Checks a generative draft against the passages that were sent.
///
/// Each referenced passage becomes a citation of that whole passage (a
/// stored node, checkable later). References to passages that were not sent
/// are removed and reported; a paragraph left without any valid reference is
/// kept but flagged as unsupported.
pub fn ground(
    provider: &str,
    draft: Vec<DraftParagraph>,
    request: &SummaryRequest,
) -> IntelligenceSummary {
    let mut paragraphs = Vec::new();
    let mut sources = Vec::new();
    let mut warnings = Vec::new();
    for p in draft {
        let mut citations = Vec::new();
        let mut problems = Vec::new();
        for n in p.passages {
            match n.checked_sub(1).and_then(|i| request.passages.get(i)) {
                Some(sp) => {
                    let passage = &sp.passage;
                    let citation = passage.cite(0, passage.text.len());
                    if !sources.contains(&passage.source_id) {
                        sources.push(passage.source_id.clone());
                    }
                    if !citations.contains(&citation) {
                        citations.push(citation);
                    }
                }
                None => problems.push(format!("referenced passage {n}, which was not provided")),
            }
        }
        if citations.is_empty() {
            problems.push("no supporting passage".into());
        }
        if !problems.is_empty() {
            warnings.push(format!(
                "{}: {}",
                truncate(&p.text, 60),
                problems.join("; ")
            ));
        }
        paragraphs.push(SummaryParagraph {
            text: p.text,
            citations,
            generated: true,
            problems,
        });
    }
    let status = if paragraphs.iter().any(|p| !p.citations.is_empty()) {
        SummaryStatus::Supported
    } else {
        SummaryStatus::InsufficientEvidence {
            reason: "the generated text is not tied to any provided passage".into(),
            covered_terms: Vec::new(),
            missing_terms: Vec::new(),
        }
    };
    IntelligenceSummary {
        provider: provider.to_string(),
        kind: IntelligenceKind::Generative,
        method: "generated-from-passages".into(),
        status,
        paragraphs,
        sources,
        warnings,
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect::<String>() + "…"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use findrite_research_core::evidence::Passage;

    fn passage(id: &str, text: &str) -> ScoredPassage {
        ScoredPassage {
            passage: Passage {
                snapshot_id: "snap_1".into(),
                source_id: format!("src_{id}"),
                url: "https://example.org".into(),
                title: "T".into(),
                node_id: id.into(),
                node_fingerprint: "f".into(),
                kind: "paragraph".into(),
                heading: None,
                text: text.into(),
                order: 0,
                page: None,
                locator: None,
            },
            score: 1.0,
            matched_terms: vec![],
        }
    }

    #[test]
    fn grounding_keeps_valid_references_and_flags_the_rest() {
        let request = SummaryRequest {
            query: Some("q".into()),
            passages: vec![passage("a", "Alpha text."), passage("b", "Beta text.")],
            options: SummaryOptions::default(),
        };
        let draft = vec![
            DraftParagraph {
                text: "Both say things.".into(),
                passages: vec![1, 2],
            },
            DraftParagraph {
                text: "Invented claim.".into(),
                passages: vec![7],
            },
        ];
        let s = ground("model", draft, &request);
        assert_eq!(s.kind, IntelligenceKind::Generative);
        assert!(s.paragraphs.iter().all(|p| p.generated));
        assert_eq!(s.paragraphs[0].citations.len(), 2);
        assert_eq!(s.paragraphs[0].citations[0].quote, "Alpha text.");
        assert!(s.paragraphs[1].citations.is_empty());
        assert_eq!(s.paragraphs[1].problems.len(), 2);
        assert_eq!(s.warnings.len(), 1);
        assert_eq!(s.status, SummaryStatus::Supported);
    }

    #[tokio::test]
    async fn the_extractive_provider_copies_cited_sentences() {
        let request = SummaryRequest {
            query: Some("borrow checker".into()),
            passages: vec![passage(
                "a",
                "The borrow checker enforces the rules. It runs at compile time.",
            )],
            options: SummaryOptions::default(),
        };
        let s = ExtractiveProvider.summarize(&request).await.unwrap();
        assert!(!s.paragraphs.is_empty());
        for p in &s.paragraphs {
            assert!(!p.generated);
            assert!(request.passages[0].passage.text.contains(&p.text));
            assert_eq!(p.citations[0].quote, p.text);
        }
    }
}
