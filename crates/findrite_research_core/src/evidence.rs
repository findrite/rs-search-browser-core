//! Passage ranking, extractive summaries and source comparison.
//!
//! All of this is deterministic and model-free:
//!
//! - Passages are text-bearing nodes of stored snapshots.
//! - [`PassageIndex::search`] ranks them with BM25 (k1 = 1.2, b = 0.75).
//! - [`extractive_summary`] picks whole sentences from the best passages,
//!   avoids near-duplicates, and gives every sentence a citation to the exact
//!   span it was copied from. When the query terms are not covered well
//!   enough, it says the evidence is insufficient instead of summarising.
//! - [`compare_sources`] shows what sources share, what each says alone, and
//!   which sentences in different sources corroborate each other.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::citation::{Citation, EvidenceKind};
use crate::ids::citation_id;
use crate::text::{char_offset, sentences, tokens};

/// One text-bearing node of a snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Passage {
    pub snapshot_id: String,
    pub source_id: String,
    pub url: String,
    pub title: String,
    pub node_id: String,
    pub node_fingerprint: String,
    /// Node kind (`paragraph`, `heading`, `list_item`, `table_cell`, …).
    pub kind: String,
    /// Nearest heading above the node, for context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    /// The node's full text, exactly as stored.
    pub text: String,
    /// Position in the snapshot's reading order.
    pub order: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locator: Option<String>,
}

impl Passage {
    /// A citation for the byte span `start..end` of this passage's text.
    pub fn cite(&self, start: usize, end: usize) -> Citation {
        let (cs, ce) = (char_offset(&self.text, start), char_offset(&self.text, end));
        Citation {
            id: citation_id(&self.snapshot_id, &self.node_id, cs, ce),
            kind: EvidenceKind::Extracted,
            snapshot_id: self.snapshot_id.clone(),
            source_id: self.source_id.clone(),
            url: self.url.clone(),
            node_id: self.node_id.clone(),
            node_fingerprint: self.node_fingerprint.clone(),
            quote: self.text[start..end].to_string(),
            start: cs,
            end: ce,
            page: self.page,
            locator: self.locator.clone(),
        }
    }
}

/// A ranked passage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredPassage {
    pub passage: Passage,
    pub score: f64,
    pub matched_terms: Vec<String>,
}

/// BM25 index over passages.
#[derive(Debug, Clone, Default)]
pub struct PassageIndex {
    passages: Vec<Passage>,
    term_freqs: Vec<HashMap<String, u32>>,
    lengths: Vec<usize>,
    doc_freq: HashMap<String, u32>,
    avg_len: f64,
}

const K1: f64 = 1.2;
const B: f64 = 0.75;

impl PassageIndex {
    pub fn new(passages: Vec<Passage>) -> Self {
        let mut index = PassageIndex::default();
        for p in passages {
            index.push(p);
        }
        index
    }

    pub fn push(&mut self, passage: Passage) {
        let toks = tokens(&passage.text);
        let mut tf: HashMap<String, u32> = HashMap::new();
        for t in &toks {
            *tf.entry(t.clone()).or_default() += 1;
        }
        for t in tf.keys() {
            *self.doc_freq.entry(t.clone()).or_default() += 1;
        }
        let n = self.lengths.len() as f64;
        self.avg_len = (self.avg_len * n + toks.len() as f64) / (n + 1.0);
        self.lengths.push(toks.len());
        self.term_freqs.push(tf);
        self.passages.push(passage);
    }

    pub fn len(&self) -> usize {
        self.passages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.passages.is_empty()
    }

    pub fn passages(&self) -> &[Passage] {
        &self.passages
    }

    fn idf(&self, term: &str) -> f64 {
        let n = self.passages.len() as f64;
        let df = f64::from(self.doc_freq.get(term).copied().unwrap_or(0));
        ((n - df + 0.5) / (df + 0.5) + 1.0).ln()
    }

    fn score(&self, i: usize, terms: &[String]) -> (f64, Vec<String>) {
        let tf = &self.term_freqs[i];
        let len = self.lengths[i] as f64;
        let mut score = 0.0;
        let mut matched = Vec::new();
        for term in terms {
            let Some(&f) = tf.get(term) else { continue };
            let f = f64::from(f);
            let norm = K1 * (1.0 - B + B * len / self.avg_len.max(1.0));
            score += self.idf(term) * f * (K1 + 1.0) / (f + norm);
            matched.push(term.clone());
        }
        (score, matched)
    }

    /// The `k` best passages for `query`, at most `per_source` from one
    /// source (0 means no cap). Ties keep reading order.
    pub fn search(&self, query: &str, k: usize, per_source: usize) -> Vec<ScoredPassage> {
        let terms = unique_tokens(query);
        if terms.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(usize, f64, Vec<String>)> = (0..self.passages.len())
            .filter_map(|i| {
                let (s, m) = self.score(i, &terms);
                (s > 0.0).then_some((i, s, m))
            })
            .collect();
        scored.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then_with(|| self.passages[a.0].order.cmp(&self.passages[b.0].order))
        });
        let mut per: HashMap<&str, usize> = HashMap::new();
        let mut out = Vec::new();
        for (i, score, matched_terms) in scored {
            let src = self.passages[i].source_id.as_str();
            let count = per.entry(src).or_default();
            if per_source > 0 && *count >= per_source {
                continue;
            }
            *count += 1;
            out.push(ScoredPassage {
                passage: self.passages[i].clone(),
                score,
                matched_terms,
            });
            if out.len() >= k {
                break;
            }
        }
        out
    }

    /// Query terms that occur in at least one passage.
    fn covered_terms(&self, terms: &[String]) -> Vec<String> {
        terms
            .iter()
            .filter(|t| self.doc_freq.contains_key(*t))
            .cloned()
            .collect()
    }
}

/// Common words and fragments that say nothing about a source's subject.
/// Used only to choose terms to display; scoring uses every token.
const COMMON: &[&str] = &[
    "not",
    "if",
    "but",
    "all",
    "any",
    "has",
    "have",
    "had",
    "its",
    "may",
    "must",
    "also",
    "than",
    "then",
    "there",
    "these",
    "those",
    "they",
    "them",
    "their",
    "such",
    "into",
    "only",
    "other",
    "some",
    "more",
    "most",
    "one",
    "two",
    "use",
    "used",
    "using",
    "each",
    "been",
    "being",
    "were",
    "would",
    "could",
    "over",
    "under",
    "between",
    "both",
    "same",
    "see",
    "via",
    "per",
    "our",
    "out",
    "new",
    "way",
    "here",
    "just",
    "like",
    "so",
    "no",
    "yes",
    "we",
    "he",
    "she",
    "his",
    "her",
    "section",
    "page",
    "figure",
    "table",
    "example",
    "following",
    "however",
    "because",
    "while",
];

/// Whether a term is worth showing as a description of content.
fn descriptive(term: &str) -> bool {
    term.chars().count() >= 3
        && !term.chars().all(|c| c.is_ascii_digit())
        && !COMMON.contains(&term)
}

fn unique_tokens(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    tokens(text)
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .collect()
}

/// Options for [`extractive_summary`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SummaryOptions {
    pub max_sentences: usize,
    /// At most this many sentences from one source (0 = no cap).
    pub max_per_source: usize,
    /// Share of query terms that must occur somewhere in the evidence.
    pub min_term_coverage: f64,
    /// Sentences more similar than this (token Jaccard) are duplicates.
    pub redundancy_threshold: f64,
    /// Passages considered.
    pub candidate_passages: usize,
}

impl Default for SummaryOptions {
    fn default() -> Self {
        Self {
            max_sentences: 6,
            max_per_source: 3,
            min_term_coverage: 0.5,
            redundancy_threshold: 0.6,
            candidate_passages: 40,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SummaryStatus {
    Supported,
    InsufficientEvidence {
        reason: String,
        covered_terms: Vec<String>,
        missing_terms: Vec<String>,
    },
}

/// One copied sentence and where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummarySentence {
    pub text: String,
    pub score: f64,
    pub citation: Citation,
}

/// An extractive summary. Every sentence is a verbatim quote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummaryText {
    #[serde(flatten)]
    pub status: SummaryStatus,
    pub method: String,
    pub query: Option<String>,
    pub sentences: Vec<SummarySentence>,
    pub sources: Vec<String>,
}

/// Builds an extractive summary of the indexed passages.
///
/// With a query, sentences are scored by BM25 term weight within their best
/// passages. Without one (an individual source summary), they are scored by
/// how many of the index's most frequent content terms they contain, with a
/// small bonus for appearing early.
pub fn extractive_summary(
    index: &PassageIndex,
    query: Option<&str>,
    options: &SummaryOptions,
) -> SummaryText {
    let query = query.map(str::trim).filter(|q| !q.is_empty());
    let method = if query.is_some() {
        "bm25-sentences"
    } else {
        "centroid-sentences"
    };
    let empty = |status| SummaryText {
        status,
        method: method.into(),
        query: query.map(str::to_string),
        sentences: Vec::new(),
        sources: Vec::new(),
    };
    if index.is_empty() {
        return empty(SummaryStatus::InsufficientEvidence {
            reason: "no extracted passages are available".into(),
            covered_terms: Vec::new(),
            missing_terms: Vec::new(),
        });
    }

    let (weights, candidates): (HashMap<String, f64>, Vec<Passage>) = match query {
        Some(q) => {
            let terms = unique_tokens(q);
            let covered = index.covered_terms(&terms);
            let coverage = if terms.is_empty() {
                0.0
            } else {
                covered.len() as f64 / terms.len() as f64
            };
            if terms.is_empty() || coverage < options.min_term_coverage {
                let missing = terms
                    .iter()
                    .filter(|t| !covered.contains(t))
                    .cloned()
                    .collect();
                return empty(SummaryStatus::InsufficientEvidence {
                    reason: format!(
                        "the extracted sources contain {} of {} query terms; at least {:.0}% are required",
                        covered.len(),
                        terms.len(),
                        options.min_term_coverage * 100.0
                    ),
                    covered_terms: covered,
                    missing_terms: missing,
                });
            }
            let weights = covered.iter().map(|t| (t.clone(), index.idf(t))).collect();
            let passages = index
                .search(q, options.candidate_passages, 0)
                .into_iter()
                .map(|s| s.passage)
                .collect();
            (weights, passages)
        }
        None => {
            let mut freq: HashMap<String, f64> = HashMap::new();
            for tf in &index.term_freqs {
                for (t, f) in tf {
                    *freq.entry(t.clone()).or_default() += f64::from(*f);
                }
            }
            let mut top: Vec<(String, f64)> = freq.into_iter().collect();
            top.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            top.truncate(25);
            let weights = top.into_iter().map(|(t, f)| (t, f.ln_1p())).collect();
            let mut passages = index.passages.clone();
            passages.retain(|p| p.kind != "heading");
            (weights, passages)
        }
    };

    struct Candidate {
        passage: usize,
        span: (usize, usize),
        score: f64,
        toks: BTreeSet<String>,
    }
    let mut cands = Vec::new();
    for (pi, passage) in candidates.iter().enumerate() {
        for (s, e) in sentences(&passage.text) {
            let sent = &passage.text[s..e];
            let toks: BTreeSet<String> = tokens(sent).into_iter().collect();
            if toks.len() < 3 {
                continue;
            }
            let mut score: f64 = toks.iter().filter_map(|t| weights.get(t)).sum();
            score /= (toks.len() as f64).sqrt();
            if query.is_none() {
                score *= 1.0 + 0.5 / (1.0 + passage.order as f64 / 10.0);
            }
            if score > 0.0 {
                cands.push(Candidate {
                    passage: pi,
                    span: (s, e),
                    score,
                    toks,
                });
            }
        }
    }
    cands.sort_by(|a, b| {
        b.score.total_cmp(&a.score).then_with(|| {
            candidates[a.passage]
                .order
                .cmp(&candidates[b.passage].order)
        })
    });

    let mut chosen: Vec<&Candidate> = Vec::new();
    let mut per: HashMap<&str, usize> = HashMap::new();
    for c in &cands {
        if chosen.len() >= options.max_sentences {
            break;
        }
        let src = candidates[c.passage].source_id.as_str();
        if options.max_per_source > 0
            && per.get(src).copied().unwrap_or(0) >= options.max_per_source
        {
            continue;
        }
        if chosen
            .iter()
            .any(|o| jaccard(&o.toks, &c.toks) > options.redundancy_threshold)
        {
            continue;
        }
        *per.entry(src).or_default() += 1;
        chosen.push(c);
    }
    if chosen.is_empty() {
        return empty(SummaryStatus::InsufficientEvidence {
            reason: "no sentence in the sources matches the query terms".into(),
            covered_terms: Vec::new(),
            missing_terms: Vec::new(),
        });
    }
    // Present in source order, then reading order, so the text reads naturally.
    let mut source_rank: Vec<String> = Vec::new();
    for c in &chosen {
        let s = &candidates[c.passage].source_id;
        if !source_rank.contains(s) {
            source_rank.push(s.clone());
        }
    }
    chosen.sort_by_key(|c| {
        let p = &candidates[c.passage];
        (
            source_rank.iter().position(|s| *s == p.source_id),
            p.order,
            c.span.0,
        )
    });
    SummaryText {
        status: SummaryStatus::Supported,
        method: method.into(),
        query: query.map(str::to_string),
        sentences: chosen
            .iter()
            .map(|c| {
                let p = &candidates[c.passage];
                SummarySentence {
                    text: p.text[c.span.0..c.span.1].to_string(),
                    score: c.score,
                    citation: p.cite(c.span.0, c.span.1),
                }
            })
            .collect(),
        sources: source_rank,
    }
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

/// What one source contributes to a comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceView {
    pub source_id: String,
    pub url: String,
    pub title: String,
    pub top_passages: Vec<ScoredPassage>,
    /// Frequent content terms found in this source and no other compared one.
    pub distinct_terms: Vec<String>,
}

/// Two sentences in different sources that say much the same thing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Corroboration {
    pub similarity: f64,
    pub a: Citation,
    pub b: Citation,
}

/// Side-by-side comparison of sources for a query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub query: String,
    pub sources: Vec<SourceView>,
    /// Content terms present in every compared source.
    pub shared_terms: Vec<String>,
    pub corroborations: Vec<Corroboration>,
    /// Query terms that no compared source contains.
    pub unanswered_terms: Vec<String>,
}

/// Compares the indexed sources for `query`.
pub fn compare_sources(index: &PassageIndex, query: &str, top_per_source: usize) -> Comparison {
    let terms = unique_tokens(query);
    let mut by_source: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, p) in index.passages.iter().enumerate() {
        by_source.entry(p.source_id.clone()).or_default().push(i);
    }
    let mut term_sets: BTreeMap<String, HashMap<String, u32>> = BTreeMap::new();
    for (src, idxs) in &by_source {
        let set = term_sets.entry(src.clone()).or_default();
        for &i in idxs {
            for (t, f) in &index.term_freqs[i] {
                if descriptive(t) {
                    *set.entry(t.clone()).or_default() += f;
                }
            }
        }
    }
    let shared: Vec<String> = if term_sets.is_empty() {
        Vec::new()
    } else {
        let mut iter = term_sets.values();
        let first: BTreeSet<&String> = iter.next().map(|m| m.keys().collect()).unwrap_or_default();
        let mut acc = first;
        for m in iter {
            acc.retain(|t| m.contains_key(*t));
        }
        let mut v: Vec<String> = acc.into_iter().cloned().collect();
        v.sort_by(|a, b| {
            let fa: u32 = term_sets.values().filter_map(|m| m.get(a)).sum();
            let fb: u32 = term_sets.values().filter_map(|m| m.get(b)).sum();
            fb.cmp(&fa).then_with(|| a.cmp(b))
        });
        v.truncate(30);
        v
    };

    let ranked = index.search(query, top_per_source * by_source.len().max(1) * 4, 0);
    let mut sources = Vec::new();
    for (src, idxs) in &by_source {
        let first = &index.passages[idxs[0]];
        let top: Vec<ScoredPassage> = ranked
            .iter()
            .filter(|s| &s.passage.source_id == src)
            .take(top_per_source)
            .cloned()
            .collect();
        let own = &term_sets[src];
        let mut distinct: Vec<(&String, u32)> = own
            .iter()
            .filter(|(t, _)| {
                term_sets
                    .iter()
                    .all(|(other, m)| other == src || !m.contains_key(*t))
            })
            .map(|(t, f)| (t, *f))
            .collect();
        distinct.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        sources.push(SourceView {
            source_id: src.clone(),
            url: first.url.clone(),
            title: first.title.clone(),
            top_passages: top,
            distinct_terms: distinct
                .into_iter()
                .take(12)
                .map(|(t, _)| t.clone())
                .collect(),
        });
    }

    // Corroborating sentence pairs among the best passages of different sources.
    struct Sent<'a> {
        passage: &'a Passage,
        span: (usize, usize),
        toks: BTreeSet<String>,
    }
    let sents: Vec<Sent> = sources
        .iter()
        .flat_map(|s| s.top_passages.iter())
        .flat_map(|sp| {
            sentences(&sp.passage.text)
                .into_iter()
                .filter_map(move |(a, b)| {
                    let toks: BTreeSet<String> =
                        tokens(&sp.passage.text[a..b]).into_iter().collect();
                    (toks.len() >= 4).then_some(Sent {
                        passage: &sp.passage,
                        span: (a, b),
                        toks,
                    })
                })
        })
        .collect();
    let mut corroborations = Vec::new();
    for (i, x) in sents.iter().enumerate() {
        for y in &sents[i + 1..] {
            if x.passage.source_id == y.passage.source_id {
                continue;
            }
            let sim = jaccard(&x.toks, &y.toks);
            if sim >= 0.35 {
                corroborations.push(Corroboration {
                    similarity: (sim * 1000.0).round() / 1000.0,
                    a: x.passage.cite(x.span.0, x.span.1),
                    b: y.passage.cite(y.span.0, y.span.1),
                });
            }
        }
    }
    corroborations.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
    corroborations.truncate(20);

    Comparison {
        query: query.to_string(),
        unanswered_terms: terms
            .iter()
            .filter(|t| !index.doc_freq.contains_key(*t))
            .cloned()
            .collect(),
        sources,
        shared_terms: shared,
        corroborations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::citation::NodeText;

    fn passage(src: &str, node: &str, order: usize, text: &str) -> Passage {
        Passage {
            snapshot_id: format!("snap_{src}"),
            source_id: src.into(),
            url: format!("https://{src}.example/"),
            title: src.into(),
            node_id: node.into(),
            node_fingerprint: format!("fp_{node}"),
            kind: "paragraph".into(),
            heading: None,
            text: text.into(),
            order,
            page: None,
            locator: None,
        }
    }

    fn index() -> PassageIndex {
        PassageIndex::new(vec![
            passage("a", "a1", 0, "Rust is a systems programming language. The borrow checker enforces memory safety at compile time."),
            passage("a", "a2", 1, "Cargo is the Rust package manager and build tool."),
            passage("b", "b1", 0, "The borrow checker in Rust enforces memory safety during compilation. It rejects data races."),
            passage("b", "b2", 1, "Unrelated text about gardening and tomatoes grows here in summer."),
            passage("c", "c1", 0, "Python uses garbage collection instead of ownership."),
        ])
    }

    #[test]
    fn bm25_ranks_matching_passages_and_caps_per_source() {
        let idx = index();
        let hits = idx.search("borrow checker memory safety", 10, 0);
        assert_eq!(hits.len(), 2);
        assert!(hits
            .iter()
            .all(|h| h.matched_terms.contains(&"borrow".to_string())));
        let capped = idx.search("rust", 10, 1);
        let mut srcs: Vec<_> = capped
            .iter()
            .map(|h| h.passage.source_id.as_str())
            .collect();
        srcs.sort();
        assert_eq!(srcs, ["a", "b"]);
        assert!(idx.search("the of and", 10, 0).is_empty());
    }

    #[test]
    fn summary_sentences_are_verbatim_and_their_citations_validate() {
        let idx = index();
        let summary = extractive_summary(
            &idx,
            Some("borrow checker memory safety"),
            &SummaryOptions::default(),
        );
        assert_eq!(summary.status, SummaryStatus::Supported);
        assert!(!summary.sentences.is_empty());
        for s in &summary.sentences {
            let p = idx
                .passages()
                .iter()
                .find(|p| p.node_id == s.citation.node_id)
                .unwrap();
            assert!(p.text.contains(&s.text));
            let node = NodeText {
                snapshot_id: &p.snapshot_id,
                node_id: &p.node_id,
                fingerprint: &p.node_fingerprint,
                text: &p.text,
            };
            assert_eq!(s.citation.validate(&node), Ok(()));
        }
        // The paraphrased borrow-checker sentences (token overlap 0.5) are both
        // kept by default: they come from two sources and corroborate. With a
        // stricter redundancy threshold only one survives.
        let borrow = |s: &SummaryText| {
            s.sentences
                .iter()
                .filter(|s| s.text.contains("borrow checker"))
                .count()
        };
        assert_eq!(borrow(&summary), 2);
        let strict = SummaryOptions {
            redundancy_threshold: 0.4,
            ..SummaryOptions::default()
        };
        let summary = extractive_summary(&idx, Some("borrow checker memory safety"), &strict);
        assert_eq!(borrow(&summary), 1);
    }

    #[test]
    fn poor_coverage_reports_insufficient_evidence() {
        let summary = extractive_summary(
            &index(),
            Some("quantum chromodynamics lattice"),
            &SummaryOptions::default(),
        );
        match summary.status {
            SummaryStatus::InsufficientEvidence { missing_terms, .. } => {
                assert_eq!(missing_terms.len(), 3)
            }
            other => panic!("expected insufficient evidence, got {other:?}"),
        }
        assert!(summary.sentences.is_empty());
        let empty = extractive_summary(&PassageIndex::default(), None, &SummaryOptions::default());
        assert!(matches!(
            empty.status,
            SummaryStatus::InsufficientEvidence { .. }
        ));
    }

    #[test]
    fn a_source_summary_without_a_query_uses_frequent_terms() {
        let idx = PassageIndex::new(vec![
            passage(
                "a",
                "a1",
                0,
                "Tokio is an asynchronous runtime for Rust. Tokio provides tasks, timers and IO.",
            ),
            passage("a", "a2", 1, "The weather was nice."),
        ]);
        let summary = extractive_summary(
            &idx,
            None,
            &SummaryOptions {
                max_sentences: 1,
                ..Default::default()
            },
        );
        assert_eq!(summary.method, "centroid-sentences");
        assert!(summary.sentences[0].text.contains("Tokio"));
    }

    #[test]
    fn comparison_finds_shared_terms_and_corroboration() {
        let idx = index();
        let cmp = compare_sources(&idx, "borrow checker memory safety", 2);
        assert_eq!(cmp.sources.len(), 3);
        assert!(cmp.corroborations.iter().any(|c| {
            let pair = [c.a.source_id.as_str(), c.b.source_id.as_str()];
            pair.contains(&"a") && pair.contains(&"b")
        }));
        assert!(cmp.unanswered_terms.is_empty());
        let b = cmp.sources.iter().find(|s| s.source_id == "b").unwrap();
        assert!(b.distinct_terms.contains(&"tomatoes".to_string()));
    }
}
