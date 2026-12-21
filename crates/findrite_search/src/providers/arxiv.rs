//! arXiv preprint search through the official export API (Atom feed).
//!
//! Terms of use: no more than one request every three seconds, one
//! connection at a time, and repeated identical queries served from cache.
//! The gate and a 24-hour cache TTL enforce both. Metadata is CC0; e-prints
//! are linked, never stored or served by this library.

use async_trait::async_trait;
use findrite_research_core::filter::date_range;
use findrite_research_core::query::SearchKind;
use quick_xml::events::Event;
use quick_xml::Reader;

use crate::http::{strip_html, ApiClient};
use crate::provider::*;

pub const ENDPOINT: &str = "https://export.arxiv.org/api/query";

pub struct ArxivProvider {
    info: ProviderInfo,
    client: ApiClient,
    endpoint: String,
}

impl ArxivProvider {
    pub fn new(client: ApiClient) -> Self {
        Self {
            info: info(),
            client,
            endpoint: ENDPOINT.into(),
        }
    }

    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

pub fn info() -> ProviderInfo {
    ProviderInfo {
        id: "arxiv",
        name: "arXiv",
        homepage: "https://arxiv.org/",
        terms_url: "https://info.arxiv.org/help/api/tou.html",
        kinds: vec![SearchKind::Academic],
        access: AccessPolicy { key: KeyRequirement::None, billing: Billing::Free, keyless_needs_consent: false },
        native_filters: NativeFilters { time: true, paging: true, ..NativeFilters::default() },
        rate: RatePolicy { min_interval_ms: 3_000, max_concurrent: 1 },
        cache_ttl_secs: 24 * 3600,
        max_page_size: 50,
        notes: "Preprints in physics, mathematics, computer science and related fields. One request every three seconds, as arXiv's terms require.",
    }
}

/// Builds `search_query`: every term must appear somewhere in the record.
pub fn search_query(text: &str, from: Option<String>, to: Option<String>) -> String {
    let terms: Vec<String> = text
        .split_whitespace()
        .map(|t| {
            t.chars()
                .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '.'))
                .collect::<String>()
        })
        .filter(|t| !t.is_empty() && !matches!(t.as_str(), "AND" | "OR" | "ANDNOT"))
        .map(|t| format!("all:{t}"))
        .collect();
    let mut q = terms.join(" AND ");
    if from.is_some() || to.is_some() {
        let from = from.unwrap_or_else(|| "199101010000".into());
        let to = to.unwrap_or_else(|| "209912312359".into());
        q.push_str(&format!(" AND submittedDate:[{from} TO {to}]"));
    }
    q
}

#[derive(Debug, Default, PartialEq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub published: String,
    pub authors: Vec<String>,
    pub pdf: Option<String>,
    pub primary_category: Option<String>,
}

/// Parses an arXiv Atom feed into entries and `opensearch:totalResults`.
pub fn parse_feed(xml: &str) -> Result<(Vec<Entry>, Option<u64>), String> {
    let mut reader = Reader::from_str(xml);
    let mut entries = Vec::new();
    let mut total = None;
    let mut current: Option<Entry> = None;
    let mut field: Option<&'static str> = None;
    let mut text = String::new();
    loop {
        match reader
            .read_event()
            .map_err(|e| format!("the feed is not valid XML: {e}"))?
        {
            Event::Start(e) => {
                let name = e.name();
                match (name.as_ref(), current.is_some()) {
                    (b"entry", _) => current = Some(Entry::default()),
                    (b"id", true) => field = Some("id"),
                    (b"title", true) => field = Some("title"),
                    (b"summary", true) => field = Some("summary"),
                    (b"published", true) => field = Some("published"),
                    (b"name", true) => field = Some("name"),
                    (b"opensearch:totalResults", false) => field = Some("total"),
                    _ => {}
                }
                text.clear();
            }
            Event::Empty(e) => {
                if let Some(entry) = current.as_mut() {
                    let attr = |key: &[u8]| {
                        e.attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == key)
                            .map(|a| String::from_utf8_lossy(&a.value).into_owned())
                    };
                    match e.name().as_ref() {
                        b"link" if attr(b"title").as_deref() == Some("pdf") => {
                            entry.pdf = attr(b"href")
                        }
                        b"arxiv:primary_category" => entry.primary_category = attr(b"term"),
                        _ => {}
                    }
                }
            }
            Event::Text(t) => {
                if field.is_some() {
                    text.push_str(&String::from_utf8_lossy(t.as_ref()));
                }
            }
            Event::GeneralRef(r) => {
                if field.is_some() {
                    let name = String::from_utf8_lossy(r.as_ref()).into_owned();
                    text.push_str(match name.as_str() {
                        "amp" => "&",
                        "lt" => "<",
                        "gt" => ">",
                        "quot" => "\"",
                        "apos" => "'",
                        _ => "",
                    });
                }
            }
            Event::CData(t) => {
                if field.is_some() {
                    text.push_str(&String::from_utf8_lossy(t.as_ref()));
                }
            }
            Event::End(e) => {
                let value = findrite_research_core::query::normalize_query(&text);
                match (field.take(), current.as_mut()) {
                    (Some("id"), Some(entry)) => entry.id = value,
                    (Some("title"), Some(entry)) => entry.title = value,
                    (Some("summary"), Some(entry)) => entry.summary = value,
                    (Some("published"), Some(entry)) => entry.published = value,
                    (Some("name"), Some(entry)) => entry.authors.push(value),
                    (Some("total"), None) => total = value.parse().ok(),
                    _ => {}
                }
                text.clear();
                if e.name().as_ref() == b"entry" {
                    if let Some(entry) = current.take() {
                        entries.push(entry);
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok((entries, total))
}

#[async_trait]
impl Provider for ArxivProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn has_key(&self) -> bool {
        false
    }

    async fn search(&self, query: &ProviderQuery) -> Result<ProviderPage, ProviderFailure> {
        let (from, to) = query
            .filters
            .time
            .as_ref()
            .map(|t| date_range(t, query.today))
            .unwrap_or((None, None));
        let stamp = |d: findrite_research_core::time::Date, end: bool| {
            format!(
                "{:04}{:02}{:02}{}",
                d.year,
                d.month,
                d.day,
                if end { "2359" } else { "0000" }
            )
        };
        let q = search_query(
            &query.text,
            from.map(|d| stamp(d, false)),
            to.map(|d| stamp(d, true)),
        );
        if q.is_empty() {
            return Err(ProviderFailure::new(
                "arxiv",
                FailureKind::InvalidRequest,
                "the query has no searchable terms",
            ));
        }
        let limit = query.limit.clamp(1, self.info.max_page_size);
        let start = (query.page.saturating_sub(1) as usize) * limit;
        let request = self.client.get(&self.endpoint).query(&[
            ("search_query", q.as_str()),
            ("start", &start.to_string()),
            ("max_results", &limit.to_string()),
            ("sortBy", "relevance"),
            ("sortOrder", "descending"),
        ]);
        let (_, body) = self.client.send("arxiv", request).await?;
        let xml = String::from_utf8_lossy(&body);
        let (entries, total) = parse_feed(&xml)
            .map_err(|e| ProviderFailure::new("arxiv", FailureKind::InvalidResponse, e))?;
        // arXiv reports errors as a single entry whose id points at the API
        // error page.
        if let Some(first) = entries.first() {
            if first.id.contains("arxiv.org/api/errors") {
                return Err(ProviderFailure::new(
                    "arxiv",
                    FailureKind::InvalidRequest,
                    first.summary.clone(),
                ));
            }
        }
        let mut applied = vec!["paging".to_string()];
        if query.filters.time.is_some() {
            applied.push("time".into());
        }
        let items = entries
            .into_iter()
            .filter(|e| !e.id.is_empty())
            .map(|e| {
                let url = e.id.replacen("http://", "https://", 1);
                let mut authors = e
                    .authors
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                if e.authors.len() > 3 {
                    authors.push_str(" et al.");
                }
                let mut snippet = strip_html(&e.summary);
                if snippet.chars().count() > 400 {
                    snippet = snippet.chars().take(400).collect::<String>() + "…";
                }
                if !authors.is_empty() {
                    snippet = format!("{authors}. {snippet}");
                }
                let mut item = ProviderItem::new(url, e.title, snippet, SearchKind::Academic);
                item.published = Some(e.published).filter(|p| !p.is_empty());
                item
            })
            .collect::<Vec<_>>();
        let more = total
            .map(|t| (start + items.len()) < t as usize)
            .unwrap_or(false);
        Ok(ProviderPage {
            items,
            total,
            more,
            applied_filters: applied,
            ..ProviderPage::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/" xmlns:arxiv="http://arxiv.org/schemas/atom">
  <title type="html">ArXiv Query</title>
  <id>http://arxiv.org/api/abc</id>
  <opensearch:totalResults>2</opensearch:totalResults>
  <entry>
    <id>http://arxiv.org/abs/2101.00001v1</id>
    <published>2021-01-01T00:00:00Z</published>
    <title>Ownership &amp; Borrowing
      in Rust</title>
    <summary>  We study the borrow checker.  </summary>
    <author><name>Ada Lovelace</name></author>
    <author><name>Alan Turing</name></author>
    <link href="http://arxiv.org/abs/2101.00001v1" rel="alternate" type="text/html"/>
    <link title="pdf" href="http://arxiv.org/pdf/2101.00001v1" rel="related" type="application/pdf"/>
    <arxiv:primary_category term="cs.PL" scheme="http://arxiv.org/schemas/atom"/>
  </entry>
</feed>"#;

    #[test]
    fn parses_entries_and_total() {
        let (entries, total) = parse_feed(FEED).unwrap();
        assert_eq!(total, Some(2));
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.id, "http://arxiv.org/abs/2101.00001v1");
        assert_eq!(e.title, "Ownership & Borrowing in Rust");
        assert_eq!(e.summary, "We study the borrow checker.");
        assert_eq!(e.authors, ["Ada Lovelace", "Alan Turing"]);
        assert_eq!(e.pdf.as_deref(), Some("http://arxiv.org/pdf/2101.00001v1"));
        assert_eq!(e.primary_category.as_deref(), Some("cs.PL"));
    }

    #[test]
    fn builds_a_conjunctive_query_with_dates() {
        assert_eq!(
            search_query("rust borrow", None, None),
            "all:rust AND all:borrow"
        );
        assert_eq!(
            search_query("rust (OR) AND", Some("202401010000".into()), None),
            "all:rust AND submittedDate:[202401010000 TO 209912312359]"
        );
    }
}
