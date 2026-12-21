//! HTML: BrowserOxide's snapshot and structure into blocks, links,
//! metadata and Markdown. Nothing here re-parses or re-detects anything
//! BrowserOxide already did.

use std::collections::HashSet;

use browser_oxide_snapshot::DomSnapshot;
use browser_oxide_structure::{build_structure, NodeKind, StructureOptions, UniversalDocument};
use findrite_research_core::url::canonicalize;

use crate::model::{Block, DiscoveredLink, DocMetadata};

/// Longest text kept per node. BrowserOxide's default (4,000) would cut long
/// paragraphs, and a cut block cannot be cited past the cut.
pub const MAX_NODE_TEXT: usize = 100_000;

pub struct HtmlParts {
    pub blocks: Vec<Block>,
    pub links: Vec<DiscoveredLink>,
    pub metadata: DocMetadata,
    pub markdown: String,
    pub structure: UniversalDocument,
    /// Content that was not read from this page.
    pub gaps: Vec<String>,
    /// What the backend cannot read on any page (BrowserOxide `coverage`).
    pub limits: Vec<String>,
    pub main_found: bool,
}

/// Block kind for a node. Every reading-order node that carries text
/// becomes a block, so no text BrowserOxide found is dropped.
fn kind_name(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Heading => "heading",
        NodeKind::Paragraph => "paragraph",
        NodeKind::ListItem => "list_item",
        NodeKind::TableCell => "table_cell",
        NodeKind::Blockquote => "quote",
        NodeKind::Code => "code",
        NodeKind::Caption => "caption",
        NodeKind::Image | NodeKind::Figure => "figure",
        NodeKind::Control | NodeKind::Form => "form",
        _ => "text",
    }
}

/// Snapshot indexes under the main content element, when BrowserOxide finds
/// one with reasonable confidence.
fn main_content_nodes(snapshot: &DomSnapshot) -> Option<HashSet<u32>> {
    let main = browser_oxide_extract::extract_main_content(snapshot);
    let loc = main.loc?;
    if main.confidence < 0.5 || main.share_of_document < 0.2 {
        return None;
    }
    let mut inside = HashSet::new();
    let mut stack = vec![loc.index];
    while let Some(i) = stack.pop() {
        if inside.insert(i) {
            if let Some(node) = snapshot.nodes.get(i as usize) {
                stack.extend(node.children.iter().copied());
            }
        }
    }
    Some(inside)
}

pub fn read(snapshot: &DomSnapshot, document_url: &str) -> HtmlParts {
    let structure = build_structure(
        snapshot,
        &StructureOptions {
            max_text_chars: MAX_NODE_TEXT,
            ..StructureOptions::default()
        },
    );
    let main = main_content_nodes(snapshot);
    let mut blocks = Vec::new();
    let mut heading: Option<String> = None;
    let limits: Vec<String> = structure
        .coverage
        .iter()
        .map(|g| format!("{}: {}", g.area, g.detail))
        .collect();
    let mut gaps: Vec<String> = Vec::new();
    for id in &structure.reading_order {
        let Some(node) = structure.node(id) else {
            continue;
        };
        let kind = kind_name(node.kind);
        let Some(text) = node
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        if node.text_cut {
            gaps.push(format!(
                "node {} text cut at {MAX_NODE_TEXT} characters",
                node.id
            ));
        }
        if node.kind == NodeKind::Heading {
            heading = Some(text.to_string());
        }
        let boilerplate = main
            .as_ref()
            .map(|m| !m.contains(&node.source.snapshot_index))
            .unwrap_or(false);
        blocks.push(Block {
            node_id: node.id.clone(),
            fingerprint: node.source.fingerprint.clone(),
            kind: kind.into(),
            heading: if node.kind == NodeKind::Heading {
                None
            } else {
                heading.clone()
            },
            text: text.to_string(),
            order: blocks.len() as u32,
            page: None,
            locator: Some(node.source.locator.clone()),
            boilerplate,
        });
    }

    let base_host = canonicalize(document_url)
        .map(|c| c.host)
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let links = browser_oxide_extract::extract_links(snapshot)
        .into_iter()
        .filter_map(|link| {
            let resolved = link.href.resolved.as_deref()?;
            let canonical = canonicalize(resolved).ok()?;
            if !seen.insert(canonical.dedup_key.clone()) {
                return None;
            }
            Some(DiscoveredLink {
                same_site: canonical.host == base_host,
                url: canonical.url,
                text: link.text.split_whitespace().collect::<Vec<_>>().join(" "),
                nofollow: link.nofollow,
            })
        })
        .collect();

    let meta = browser_oxide_extract::extract_metadata(snapshot);
    let metadata = DocMetadata {
        title: meta.title.or(structure.metadata.title.clone()),
        language: meta.lang.or(structure.metadata.language.clone()),
        description: meta.description,
        author: meta.author,
        published: meta.published.or(structure.metadata.published.clone()),
        modified: meta.modified.or(structure.metadata.modified.clone()),
        canonical_url: meta.canonical.and_then(|c| c.resolved),
        pages: None,
    };
    let markdown = browser_oxide_edit::to_markdown(
        snapshot,
        DomSnapshot::ROOT,
        &browser_oxide_edit::MarkdownOptions {
            main_content_only: main.is_some(),
            ..Default::default()
        },
    );
    if snapshot.truncated {
        gaps.push("the page has more nodes than the snapshot limit".into());
    }
    HtmlParts {
        blocks,
        links,
        metadata,
        markdown,
        structure,
        gaps,
        limits,
        main_found: main.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_oxide_snapshot::{snapshot_from_html, SnapshotOptions};

    const PAGE: &str = r#"<!doctype html><html lang="en"><head><title>Borrowing</title>
      <meta name="description" content="How borrowing works">
      <link rel="canonical" href="https://example.org/borrowing"></head>
      <body><nav><a href="/">Home</a> <a href="https://other.example/x?utm_source=a">Other</a></nav>
      <main><article><h1>Borrowing</h1>
      <p>References let you use a value without taking ownership. A <a href="/refs">reference</a> is checked by the borrow checker.</p>
      <p>Mutable references are exclusive.</p>
      <ul><li>One mutable reference</li><li>Or many shared ones</li></ul>
      <h2>Lifetimes</h2><p>Every reference has a lifetime, which the compiler checks against its scope at compile time.</p>
      </article></main><footer>Copyright</footer></body></html>"#;

    #[test]
    fn blocks_follow_reading_order_with_headings_and_main_content() {
        let snapshot = snapshot_from_html(
            PAGE,
            Some("https://example.org/borrowing"),
            &SnapshotOptions::default(),
        );
        let parts = read(&snapshot, "https://example.org/borrowing");
        let texts: Vec<&str> = parts
            .blocks
            .iter()
            .filter(|b| !b.boilerplate)
            .map(|b| b.text.as_str())
            .collect();
        assert_eq!(texts[0], "Borrowing");
        assert!(texts[1].starts_with("References let you use a value"));
        assert!(
            texts[1].contains("A reference is checked"),
            "inline links stay in the sentence: {}",
            texts[1]
        );
        assert!(texts.contains(&"One mutable reference"));
        let lifetimes = parts
            .blocks
            .iter()
            .find(|b| b.text.starts_with("Every reference"))
            .unwrap();
        assert_eq!(lifetimes.heading.as_deref(), Some("Lifetimes"));
        assert_eq!(lifetimes.kind, "paragraph");
        assert!(parts.main_found);
        assert!(parts
            .blocks
            .iter()
            .any(|b| b.boilerplate && b.text.contains("Copyright")));
        // Ids and fingerprints come from BrowserOxide's structure.
        for b in &parts.blocks {
            let node = parts.structure.node(&b.node_id).unwrap();
            assert_eq!(node.source.fingerprint, b.fingerprint);
        }
    }

    #[test]
    fn links_metadata_and_markdown() {
        let snapshot = snapshot_from_html(
            PAGE,
            Some("https://example.org/borrowing"),
            &SnapshotOptions::default(),
        );
        let parts = read(&snapshot, "https://example.org/borrowing");
        let urls: Vec<(&str, bool)> = parts
            .links
            .iter()
            .map(|l| (l.url.as_str(), l.same_site))
            .collect();
        assert!(urls.contains(&("https://example.org/", true)));
        assert!(
            urls.contains(&("https://other.example/x", false)),
            "tracking parameters dropped: {urls:?}"
        );
        assert!(urls.contains(&("https://example.org/refs", true)));
        assert_eq!(parts.metadata.title.as_deref(), Some("Borrowing"));
        assert_eq!(parts.metadata.language.as_deref(), Some("en"));
        assert_eq!(
            parts.metadata.canonical_url.as_deref(),
            Some("https://example.org/borrowing")
        );
        assert!(parts.markdown.contains("# Borrowing"));
        assert!(!parts.markdown.contains("Copyright"), "main content only");
    }
}
