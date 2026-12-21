//! Document engines for responses that are not HTML.
//!
//! An engine turns bytes into citable blocks. Engines run on a blocking
//! thread. The raw bytes are always kept by the caller, so a format with no
//! engine, or an engine that fails, still leaves the document intact.

use findrite_research_core::ids::sha256_hex;

use crate::model::{Block, DocFormat, DocMetadata};

/// Limits for one engine run.
#[derive(Debug, Clone, Copy)]
pub struct EngineLimits {
    pub max_pages: usize,
    pub max_blocks: usize,
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            max_pages: 500,
            max_blocks: 20_000,
        }
    }
}

/// What an engine read.
#[derive(Debug, Clone, Default)]
pub struct EngineOutput {
    pub blocks: Vec<Block>,
    pub metadata: DocMetadata,
    pub markdown: Option<String>,
    /// Content not read (pages over the limit, unreadable parts).
    pub gaps: Vec<String>,
}

/// Reads one family of document formats.
pub trait DocumentEngine: Send + Sync {
    fn id(&self) -> &'static str;
    fn accepts(&self, format: &DocFormat) -> bool;
    fn extract(
        &self,
        bytes: &[u8],
        format: &DocFormat,
        limits: &EngineLimits,
    ) -> Result<EngineOutput, String>;
}

pub(crate) fn fingerprint(text: &str) -> String {
    sha256_hex(text.as_bytes())[..16].to_string()
}

/// Splits text into paragraph blocks on blank lines.
pub fn paragraph_blocks(
    text: &str,
    prefix: &str,
    page: Option<u32>,
    start_order: u32,
    max: usize,
) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut current = Vec::new();
    let flush = |current: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        let joined = current
            .iter()
            .map(|l| l.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let text = joined.split_whitespace().collect::<Vec<_>>().join(" ");
        current.clear();
        if text.is_empty() || blocks.len() >= max {
            return;
        }
        let i = blocks.len();
        blocks.push(Block {
            node_id: format!("{prefix}b{i}"),
            fingerprint: fingerprint(&text),
            kind: if page.is_some() {
                "page".into()
            } else {
                "paragraph".into()
            },
            heading: None,
            text,
            order: start_order + i as u32,
            page,
            locator: page.map(|p| format!("page {p}")),
            boilerplate: false,
        });
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            flush(&mut current, &mut blocks);
        } else {
            current.push(line);
        }
    }
    flush(&mut current, &mut blocks);
    blocks
}

/// Plain text, Markdown, CSV and similar.
pub struct TextEngine;

impl DocumentEngine for TextEngine {
    fn id(&self) -> &'static str {
        "text"
    }

    fn accepts(&self, format: &DocFormat) -> bool {
        matches!(format, DocFormat::Text { .. })
    }

    fn extract(
        &self,
        bytes: &[u8],
        _format: &DocFormat,
        limits: &EngineLimits,
    ) -> Result<EngineOutput, String> {
        let text = String::from_utf8_lossy(bytes);
        let blocks = paragraph_blocks(&text, "", None, 0, limits.max_blocks);
        let mut gaps = Vec::new();
        if blocks.len() >= limits.max_blocks {
            gaps.push(format!("stopped after {} blocks", limits.max_blocks));
        }
        Ok(EngineOutput {
            blocks,
            gaps,
            ..EngineOutput::default()
        })
    }
}

/// PDF through pdf_oxide (MIT OR Apache-2.0).
#[cfg(feature = "pdf")]
pub struct PdfEngine;

#[cfg(feature = "pdf")]
impl DocumentEngine for PdfEngine {
    fn id(&self) -> &'static str {
        "pdf_oxide"
    }

    fn accepts(&self, format: &DocFormat) -> bool {
        matches!(format, DocFormat::Pdf)
    }

    fn extract(
        &self,
        bytes: &[u8],
        _format: &DocFormat,
        limits: &EngineLimits,
    ) -> Result<EngineOutput, String> {
        let doc = pdf_oxide::PdfDocument::from_bytes(bytes.to_vec())
            .map_err(|e| format!("the PDF could not be opened: {e}"))?;
        let pages = doc
            .page_count()
            .map_err(|e| format!("the PDF page tree could not be read: {e}"))?;
        let mut out = EngineOutput::default();
        out.metadata.pages = Some(pages as u32);
        let mut markdown = String::new();
        for index in 0..pages.min(limits.max_pages) {
            let page = index as u32 + 1;
            match doc.extract_text(index) {
                Ok(text) => {
                    let start = out.blocks.len() as u32;
                    let remaining = limits.max_blocks.saturating_sub(out.blocks.len());
                    let blocks =
                        paragraph_blocks(&text, &format!("p{page}."), Some(page), start, remaining);
                    if !text.trim().is_empty() {
                        markdown.push_str(&format!("\n\n<!-- page {page} -->\n\n{}", text.trim()));
                    } else {
                        out.gaps.push(format!("page {page} has no text layer"));
                    }
                    out.blocks.extend(blocks);
                }
                Err(e) => out.gaps.push(format!("page {page}: {e}")),
            }
        }
        if pages > limits.max_pages {
            out.gaps
                .push(format!("read {} of {pages} pages", limits.max_pages));
        }
        out.markdown = Some(markdown.trim().to_string()).filter(|m| !m.is_empty());
        Ok(out)
    }
}

/// Word, Excel and PowerPoint through office_oxide (MIT OR Apache-2.0).
#[cfg(feature = "office")]
pub struct OfficeEngine;

#[cfg(feature = "office")]
impl DocumentEngine for OfficeEngine {
    fn id(&self) -> &'static str {
        "office_oxide"
    }

    fn accepts(&self, format: &DocFormat) -> bool {
        matches!(format, DocFormat::Office { .. })
    }

    fn extract(
        &self,
        bytes: &[u8],
        format: &DocFormat,
        limits: &EngineLimits,
    ) -> Result<EngineOutput, String> {
        let DocFormat::Office { kind } = format else {
            return Err("not an Office document".into());
        };
        let office_format = office_oxide::DocumentFormat::from_extension(kind)
            .ok_or_else(|| format!("unsupported Office format {kind}"))?;
        let doc = office_oxide::Document::from_reader(
            std::io::Cursor::new(bytes.to_vec()),
            office_format,
        )
        .map_err(|e| format!("the {kind} file could not be opened: {e}"))?;
        let text = doc.plain_text();
        let blocks = paragraph_blocks(&text, "", None, 0, limits.max_blocks);
        let mut gaps = Vec::new();
        if blocks.len() >= limits.max_blocks {
            gaps.push(format!("stopped after {} blocks", limits.max_blocks));
        }
        Ok(EngineOutput {
            blocks,
            markdown: Some(doc.to_markdown()),
            gaps,
            ..EngineOutput::default()
        })
    }
}

/// The engines compiled into this build.
pub fn default_engines() -> Vec<std::sync::Arc<dyn DocumentEngine>> {
    #[allow(unused_mut, reason = "engines are added per feature")]
    let mut engines: Vec<std::sync::Arc<dyn DocumentEngine>> =
        vec![std::sync::Arc::new(TextEngine)];
    #[cfg(feature = "pdf")]
    engines.push(std::sync::Arc::new(PdfEngine));
    #[cfg(feature = "office")]
    engines.push(std::sync::Arc::new(OfficeEngine));
    engines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_split_on_blank_lines_and_join_wrapped_lines() {
        let blocks = paragraph_blocks(
            "First line\nwraps here.\n\n\nSecond   para.\n",
            "p2.",
            Some(2),
            5,
            100,
        );
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].text, "First line wraps here.");
        assert_eq!(blocks[0].node_id, "p2.b0");
        assert_eq!(blocks[0].order, 5);
        assert_eq!(blocks[1].text, "Second para.");
        assert_eq!(blocks[1].page, Some(2));
        assert_eq!(blocks[0].fingerprint, fingerprint("First line wraps here."));
    }

    #[test]
    fn block_limit_is_respected() {
        let text = (0..10)
            .map(|i| format!("para {i}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        assert_eq!(paragraph_blocks(&text, "", None, 0, 3).len(), 3);
    }
}
