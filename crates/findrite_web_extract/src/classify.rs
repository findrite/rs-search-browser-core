//! Deciding what a response is: the declared type, checked against the
//! body's first bytes, with the URL's extension as a last hint.

use crate::model::DocFormat;

const OFFICE_EXTENSIONS: [&str; 6] = ["docx", "xlsx", "pptx", "doc", "xls", "ppt"];

fn extension(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let last = path.rsplit('/').next()?;
    let (_, ext) = last.rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

fn office_from_mime(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        "application/msword" => "doc",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.ms-powerpoint" => "ppt",
        _ => return None,
    })
}

/// Classifies a response.
pub fn classify(content_type: Option<&str>, body: &[u8], url: &str) -> DocFormat {
    let mime = content_type
        .map(|c| {
            c.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|m| !m.is_empty());
    let ext = extension(url);
    let head = &body[..body.len().min(1024)];

    // Magic bytes win over a wrong or generic declared type.
    if head.starts_with(b"%PDF-") {
        return DocFormat::Pdf;
    }
    let is_zip = head.starts_with(b"PK\x03\x04");
    let is_ole = head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    if is_zip || is_ole {
        let from_mime = mime.as_deref().and_then(office_from_mime);
        let from_ext = ext.as_deref().filter(|e| OFFICE_EXTENSIONS.contains(e));
        if let Some(kind) = from_mime.or(from_ext) {
            return DocFormat::Office {
                kind: kind.to_string(),
            };
        }
        if is_zip {
            // OOXML packages name their main part.
            let window = &body[..body.len().min(64 * 1024)];
            for (needle, kind) in [(&b"word/"[..], "docx"), (b"xl/", "xlsx"), (b"ppt/", "pptx")] {
                if window.windows(needle.len()).any(|w| w == needle) {
                    return DocFormat::Office { kind: kind.into() };
                }
            }
        }
        return DocFormat::Other { mime };
    }

    match mime.as_deref() {
        Some("text/html" | "application/xhtml+xml") => return DocFormat::Html,
        Some("application/pdf") => return DocFormat::Other { mime }, // declared PDF without a PDF header
        Some(m) if office_from_mime(m).is_some() => return DocFormat::Other { mime },
        Some(m) if m.starts_with("text/") || m == "application/json" || m == "application/xml" => {
            if looks_like_html(head) && m != "text/plain" {
                return DocFormat::Html;
            }
            return DocFormat::Text {
                mime: m.to_string(),
            };
        }
        _ => {}
    }
    if looks_like_html(head) {
        return DocFormat::Html;
    }
    if let Some(e) = ext.as_deref() {
        if matches!(e, "txt" | "md" | "csv" | "tsv") && std::str::from_utf8(head).is_ok() {
            return DocFormat::Text {
                mime: format!("text/{e}"),
            };
        }
    }
    DocFormat::Other { mime }
}

fn looks_like_html(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head)
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    text.starts_with("<!doctype html")
        || text.starts_with("<html")
        || text.starts_with("<head")
        || text.starts_with("<body")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_bytes_beat_declared_types() {
        assert_eq!(
            classify(
                Some("application/octet-stream"),
                b"%PDF-1.7\n",
                "https://x/y"
            ),
            DocFormat::Pdf
        );
        assert_eq!(
            classify(Some("text/html"), b"%PDF-1.4", "https://x/y.html"),
            DocFormat::Pdf
        );
    }

    #[test]
    fn office_packages_are_recognized() {
        let mut docx = b"PK\x03\x04".to_vec();
        docx.extend_from_slice(b"....[Content_Types].xml....word/document.xml");
        assert_eq!(
            classify(Some("application/octet-stream"), &docx, "https://x/file"),
            DocFormat::Office {
                kind: "docx".into()
            }
        );
        assert_eq!(
            classify(
                Some("application/vnd.ms-excel"),
                &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1],
                "https://x/a"
            ),
            DocFormat::Office { kind: "xls".into() }
        );
        assert_eq!(
            classify(None, b"PK\x03\x04", "https://x/a.pptx"),
            DocFormat::Office {
                kind: "pptx".into()
            }
        );
    }

    #[test]
    fn html_text_and_other() {
        assert_eq!(
            classify(Some("text/html; charset=utf-8"), b"<p>hi", "https://x"),
            DocFormat::Html
        );
        assert_eq!(
            classify(None, b"\xef\xbb\xbf  <!DOCTYPE html><html>", "https://x"),
            DocFormat::Html
        );
        assert_eq!(
            classify(Some("text/plain"), b"hello", "https://x/a.txt"),
            DocFormat::Text {
                mime: "text/plain".into()
            }
        );
        assert_eq!(
            classify(Some("image/png"), b"\x89PNG", "https://x/a.png"),
            DocFormat::Other {
                mime: Some("image/png".into())
            }
        );
        // A declared PDF that is not one is kept as bytes, never parsed.
        assert_eq!(
            classify(Some("application/pdf"), b"<html>", "https://x/a.pdf"),
            DocFormat::Other {
                mime: Some("application/pdf".into())
            }
        );
    }
}
