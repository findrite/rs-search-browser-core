//! The research query, its filters, normalisation and expansion.
//!
//! Expansion is rule-based and deterministic: no model is involved. Every
//! variant records why it exists, so the user can see exactly which queries
//! were sent to which provider.

use serde::{Deserialize, Serialize};

/// What kind of result the user wants. Providers declare which kinds they
/// serve; a query is sent only to providers serving one of its kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    Web,
    News,
    Images,
    Videos,
    Academic,
    Code,
    Docs,
    Encyclopedia,
}

impl SearchKind {
    pub const ALL: [SearchKind; 8] = [
        SearchKind::Web,
        SearchKind::News,
        SearchKind::Images,
        SearchKind::Videos,
        SearchKind::Academic,
        SearchKind::Code,
        SearchKind::Docs,
        SearchKind::Encyclopedia,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SearchKind::Web => "web",
            SearchKind::News => "news",
            SearchKind::Images => "images",
            SearchKind::Videos => "videos",
            SearchKind::Academic => "academic",
            SearchKind::Code => "code",
            SearchKind::Docs => "docs",
            SearchKind::Encyclopedia => "encyclopedia",
        }
    }
}

/// A publication-date restriction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TimeFilter {
    /// Relative to now: the last day, week, month or year.
    Last { period: Period },
    /// An inclusive calendar range, `YYYY-MM-DD`. Either end may be open.
    Between {
        from: Option<String>,
        to: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    Day,
    Week,
    Month,
    Year,
}

impl Period {
    pub fn days(self) -> i64 {
        match self {
            Period::Day => 1,
            Period::Week => 7,
            Period::Month => 31,
            Period::Year => 366,
        }
    }
}

/// Restrictions on results. Providers receive what they support natively;
/// [`crate::filter::apply_filters`] enforces all of them afterwards, so a
/// provider that ignores a filter cannot leak results past it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filters {
    pub time: Option<TimeFilter>,
    /// Language hint, BCP 47 (`en`, `de-AT`).
    pub language: Option<String>,
    /// Region hint, ISO 3166-1 alpha-2 (`us`, `in`).
    pub region: Option<String>,
    /// Only results from these domains (and their subdomains).
    pub include_domains: Vec<String>,
    /// Never results from these domains.
    pub exclude_domains: Vec<String>,
    /// Only results whose URL path ends in one of these extensions (`pdf`).
    pub file_types: Vec<String>,
    /// Drop results without a readable date when a time filter is set.
    pub strict_dates: bool,
    pub safe_search: bool,
}

/// How hard to search: how many variants, pages and results per provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Depth {
    /// Original query only, first page.
    Quick,
    /// Original plus a keyword variant, first page.
    #[default]
    Standard,
    /// All variants, up to the page limit.
    Deep,
}

/// Limits on query expansion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExpansionOptions {
    /// Maximum number of variants, the original included.
    pub max_variants: usize,
    /// Extra queries supplied by the user or a follow-up, sent as they are.
    pub follow_ups: Vec<String>,
}

impl Default for ExpansionOptions {
    fn default() -> Self {
        Self {
            max_variants: 3,
            follow_ups: Vec::new(),
        }
    }
}

/// One research query as the user asked it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResearchQuery {
    pub text: String,
    pub kinds: Vec<SearchKind>,
    pub filters: Filters,
    pub depth: Depth,
    /// First page to ask for, from 1.
    pub page: u32,
    /// Pages per provider at `Depth::Deep`.
    pub max_pages: u32,
    /// Results kept per provider per variant.
    pub per_provider_limit: usize,
    /// Results kept after fusion.
    pub limit: usize,
    /// Restrict to these provider ids; empty means every enabled provider.
    pub providers: Vec<String>,
    pub expansion: ExpansionOptions,
}

impl Default for ResearchQuery {
    fn default() -> Self {
        Self {
            text: String::new(),
            kinds: vec![SearchKind::Web],
            filters: Filters::default(),
            depth: Depth::Standard,
            page: 1,
            max_pages: 2,
            per_provider_limit: 10,
            limit: 30,
            providers: Vec::new(),
            expansion: ExpansionOptions::default(),
        }
    }
}

impl ResearchQuery {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Pages to request per provider for this depth.
    pub fn pages(&self) -> u32 {
        match self.depth {
            Depth::Quick | Depth::Standard => 1,
            Depth::Deep => self.max_pages.clamp(1, 5),
        }
    }
}

/// One query string actually sent to providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryVariant {
    pub text: String,
    /// `original`, `keywords`, `phrase` or `follow_up`.
    pub reason: String,
}

/// Unicode-aware whitespace collapse and trim. Control characters are
/// removed; case and punctuation are preserved because providers use them
/// (quotes, `-term`, `site:`).
pub fn normalize_query(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            pending_space = !out.is_empty();
        } else if !c.is_control() {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(c);
        }
    }
    out
}

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "can", "do", "does", "for", "from", "how",
    "i", "in", "is", "it", "me", "my", "of", "on", "or", "should", "tell", "that", "the", "this",
    "to", "was", "what", "when", "where", "which", "who", "why", "will", "with", "about", "you",
];

/// Whether `word` is an English stopword. Exposed for passage scoring.
pub fn is_stopword(word: &str) -> bool {
    STOPWORDS.contains(&word)
}

/// Builds the variants sent to providers, the normalised original first.
///
/// - `keywords`: the original without English question words and stopwords,
///   when that leaves at least two words and differs from the original.
/// - `phrase`: the keywords as one quoted phrase, at `Depth::Deep` only, when
///   there are two to six keywords and the user did not quote anything.
/// - `follow_up`: each user follow-up, normalised.
///
/// Duplicates (case-insensitive) are removed and the list is cut to
/// `max_variants` (follow-ups are kept before the generated variants are cut).
pub fn expand_query(query: &ResearchQuery) -> Vec<QueryVariant> {
    let original = normalize_query(&query.text);
    let mut variants = vec![QueryVariant {
        text: original.clone(),
        reason: "original".into(),
    }];
    let mut generated = Vec::new();
    if query.depth != Depth::Quick {
        let keywords: Vec<&str> = original
            .split(' ')
            .filter(|w| {
                let bare: String = w
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
                    .to_lowercase();
                !bare.is_empty() && !is_stopword(&bare)
            })
            .collect();
        let joined = keywords.join(" ");
        if keywords.len() >= 2 && !joined.eq_ignore_ascii_case(&original) {
            generated.push(QueryVariant {
                text: joined.clone(),
                reason: "keywords".into(),
            });
        }
        if query.depth == Depth::Deep
            && (2..=6).contains(&keywords.len())
            && !original.contains('"')
        {
            let bare: Vec<String> = keywords
                .iter()
                .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_string())
                .collect();
            generated.push(QueryVariant {
                text: format!("\"{}\"", bare.join(" ")),
                reason: "phrase".into(),
            });
        }
    }
    for follow in &query.expansion.follow_ups {
        let text = normalize_query(follow);
        if !text.is_empty() {
            variants.push(QueryVariant {
                text,
                reason: "follow_up".into(),
            });
        }
    }
    variants.extend(generated);
    let mut seen = std::collections::HashSet::new();
    variants.retain(|v| !v.text.is_empty() && seen.insert(v.text.to_lowercase()));
    let max = query.expansion.max_variants.max(1);
    if query.depth == Depth::Quick {
        variants.retain(|v| v.reason != "keywords" && v.reason != "phrase");
    }
    variants.truncate(max);
    variants
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation_collapses_whitespace_and_controls() {
        assert_eq!(
            normalize_query("  rust \t\n async\u{7}  io "),
            "rust async io"
        );
        assert_eq!(
            normalize_query("\"exact phrase\" -noise"),
            "\"exact phrase\" -noise"
        );
    }

    #[test]
    fn standard_depth_adds_a_keyword_variant() {
        let q = ResearchQuery::new("What is the borrow checker in Rust?");
        let v = expand_query(&q);
        assert_eq!(v[0].text, "What is the borrow checker in Rust?");
        assert_eq!(v[1].reason, "keywords");
        assert_eq!(v[1].text, "borrow checker Rust?");
        assert_eq!(v.len(), 2);
    }

    #[test]
    fn quick_depth_sends_only_the_original_and_follow_ups() {
        let mut q = ResearchQuery::new("what is tokio");
        q.depth = Depth::Quick;
        q.expansion.follow_ups = vec!["tokio runtime internals".into()];
        let v = expand_query(&q);
        assert_eq!(
            v.iter().map(|v| v.reason.as_str()).collect::<Vec<_>>(),
            ["original", "follow_up"]
        );
    }

    #[test]
    fn deep_depth_adds_a_phrase_and_respects_the_limit() {
        let mut q = ResearchQuery::new("how does rust async work");
        q.depth = Depth::Deep;
        q.expansion.max_variants = 5;
        let v = expand_query(&q);
        assert!(v.iter().any(|v| v.text == "\"rust async work\""));
        q.expansion.max_variants = 1;
        assert_eq!(expand_query(&q).len(), 1);
    }

    #[test]
    fn duplicates_are_removed() {
        let mut q = ResearchQuery::new("rust tokio");
        q.expansion.follow_ups = vec!["Rust  Tokio".into()];
        assert_eq!(expand_query(&q).len(), 1);
    }

    #[test]
    fn query_round_trips_through_json_with_defaults() {
        let q: ResearchQuery = serde_json::from_str(r#"{"text":"x"}"#).unwrap();
        assert_eq!(q.kinds, vec![SearchKind::Web]);
        assert_eq!(q.page, 1);
    }
}
