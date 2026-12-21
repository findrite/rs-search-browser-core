//! Optional bring-your-own-key generative summaries (demo only).
//!
//! Off unless the demo is built with the `generative` feature and the user
//! enters their own Anthropic API key. The key is held in memory only and
//! never written to disk or returned by the API. Every request also needs
//! the user's consent for that request, because it sends extracted document
//! text to Anthropic. The model receives numbered passages and must answer
//! with passage numbers; [`findrite_research::ground`] turns those into
//! citations and flags anything unsupported. Generated text is always
//! marked as generated.

use std::sync::{Arc, Mutex};

use findrite_research::IntelligenceProvider;
use serde::Deserialize;
use serde_json::{json, Value};

pub const DEFAULT_MODEL: &str = "claude-opus-5-5";

#[derive(Debug, Clone, Deserialize)]
pub struct GenerativeSettings {
    /// The user's own API key. Empty or absent with `clear: true` removes it.
    pub key: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub clear: bool,
}

#[derive(Default)]
pub struct GenerativeSlot {
    inner: Mutex<Option<(String, Arc<dyn IntelligenceProvider>)>>,
}

impl GenerativeSlot {
    pub fn provider(&self) -> Option<Arc<dyn IntelligenceProvider>> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|(_, p)| Arc::clone(p))
    }

    pub fn status(&self) -> Value {
        let configured = self
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|(m, _)| m.clone());
        json!({
            "id": "generative",
            "name": "Anthropic (your own key)",
            "kind": "generative",
            "external": true,
            "built": cfg!(feature = "generative"),
            "configured": configured.is_some(),
            "model": configured,
            "default_model": DEFAULT_MODEL,
            "note": if cfg!(feature = "generative") {
                "Sends the selected passages to Anthropic when you consent for a request. Key kept in memory only."
            } else {
                "Not in this build: rebuild the demo with --features generative (needs Rust 1.94.1 or later)."
            },
        })
    }

    pub fn configure(&self, settings: GenerativeSettings) -> Result<(), String> {
        let mut slot = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if settings.clear {
            *slot = None;
            return Ok(());
        }
        let key = settings
            .key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .ok_or("enter your API key")?;
        let model = settings
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.into());
        *slot = Some((model.clone(), build(key, model)?));
        Ok(())
    }
}

#[cfg(not(feature = "generative"))]
fn build(_key: String, _model: String) -> Result<Arc<dyn IntelligenceProvider>, String> {
    Err("this build has no generative provider; rebuild with --features generative".into())
}

#[cfg(feature = "generative")]
fn build(key: String, model: String) -> Result<Arc<dyn IntelligenceProvider>, String> {
    let client = anthropic::Client::new(key)
        .map_err(|e| format!("could not set up the Anthropic client: {e}"))?;
    Ok(Arc::new(anthropic_provider::AnthropicProvider {
        client,
        model,
    }))
}

/// The instructions and the numbered passages sent to the model.
pub fn prompt(request: &findrite_research::SummaryRequest) -> (String, String) {
    let system = "You summarize research evidence. Use only the numbered passages provided. \
        Every paragraph must cite the passages that support it by number. If the passages do not \
        answer the question, say so in one paragraph that cites nothing. Answer with JSON only, no \
        code fences, in exactly this shape: {\"paragraphs\":[{\"text\":\"...\",\"passages\":[1,2]}]}"
        .to_string();
    let mut user = String::new();
    if let Some(q) = &request.query {
        user.push_str(&format!("Question: {q}\n\n"));
    }
    user.push_str("Passages:\n");
    for (i, p) in request.passages.iter().enumerate() {
        user.push_str(&format!(
            "[{}] {} ({})\n{}\n\n",
            i + 1,
            p.passage.title,
            p.passage.url,
            p.passage.text
        ));
    }
    (system, user)
}

/// Reads the model's JSON answer, tolerating surrounding text or fences.
pub fn parse_draft(text: &str) -> Result<Vec<findrite_research::DraftParagraph>, String> {
    #[derive(Deserialize)]
    struct Draft {
        paragraphs: Vec<findrite_research::DraftParagraph>,
    }
    let start = text.find('{').ok_or("the model did not answer with JSON")?;
    let end = text
        .rfind('}')
        .ok_or("the model did not answer with JSON")?;
    let draft: Draft = serde_json::from_str(&text[start..=end])
        .map_err(|e| format!("the model's JSON could not be read: {e}"))?;
    Ok(draft.paragraphs)
}

#[cfg(feature = "generative")]
mod anthropic_provider {
    use anthropic::types::beta::messages::{
        BetaFallbacksParam, BetaMessageParam, MessageCreateParams,
    };
    use async_trait::async_trait;
    use findrite_research::{
        ground, IntelligenceInfo, IntelligenceKind, IntelligenceProvider, IntelligenceSummary,
        SummaryRequest,
    };

    pub struct AnthropicProvider {
        pub client: anthropic::Client,
        pub model: String,
    }

    #[async_trait]
    impl IntelligenceProvider for AnthropicProvider {
        fn info(&self) -> IntelligenceInfo {
            IntelligenceInfo {
                id: "generative".into(),
                name: format!("Anthropic {}", self.model),
                kind: IntelligenceKind::Generative,
                external: true,
            }
        }

        async fn summarize(&self, request: &SummaryRequest) -> Result<IntelligenceSummary, String> {
            let (system, user) = super::prompt(request);
            let params =
                MessageCreateParams::new(self.model.clone(), [BetaMessageParam::user(user)], 16000)
                    .system(system)
                    .add_beta("server-side-fallback-2026-07-01")
                    .fallbacks(BetaFallbacksParam::Default);
            let message = self
                .client
                .beta()
                .messages()
                .create(params)
                .await
                .map_err(|e| format!("Anthropic request failed: {e}"))?;
            if let Some(reason) = &message.stop_reason {
                let reason = format!("{reason:?}");
                if reason.contains("Refusal") {
                    return Err("the model declined this request".into());
                }
                if reason.contains("MaxTokens") {
                    return Err("the answer was cut off; select fewer sources".into());
                }
            }
            let draft = super::parse_draft(&message.text())?;
            Ok(ground(&format!("anthropic:{}", self.model), draft, request))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_are_read_from_fenced_or_bare_json() {
        let d = parse_draft("```json\n{\"paragraphs\":[{\"text\":\"A.\",\"passages\":[1]}]}\n```")
            .unwrap();
        assert_eq!(d[0].passages, vec![1]);
        assert!(parse_draft("no json here").is_err());
    }

    #[test]
    fn unconfigured_slot_has_no_provider_and_keys_are_not_reported() {
        let slot = GenerativeSlot::default();
        assert!(slot.provider().is_none());
        let r = slot.configure(GenerativeSettings {
            key: Some("secret-key".into()),
            model: None,
            clear: false,
        });
        if cfg!(feature = "generative") {
            assert!(r.is_ok());
        } else {
            assert!(r.is_err());
        }
        assert!(!slot.status().to_string().contains("secret-key"));
    }
}

#[cfg(all(test, feature = "generative-test"))]
mod sdk_tests {
    use anthropic::transport::mock::MockHttpClient;
    use anthropic::types::beta::messages::BetaMessage;
    use findrite_research::{IntelligenceKind, IntelligenceProvider, SummaryRequest};
    use findrite_research_core::evidence::{Passage, ScoredPassage, SummaryOptions};

    fn passage(text: &str) -> ScoredPassage {
        ScoredPassage {
            passage: Passage {
                snapshot_id: "snap_1".into(),
                source_id: "src_1".into(),
                url: "https://example.org/a".into(),
                title: "A".into(),
                node_id: "n1".into(),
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

    #[tokio::test]
    async fn the_adapter_sends_numbered_passages_and_grounds_the_answer() {
        let api = MockHttpClient::new();
        let answer = r#"{"paragraphs":[{"text":"Values have one owner.","passages":[1]},{"text":"Made up.","passages":[5]}]}"#;
        api.push_json(
            200,
            serde_json::to_value(BetaMessage::mock(answer)).unwrap(),
        );
        let provider = super::anthropic_provider::AnthropicProvider {
            client: api.client(),
            model: super::DEFAULT_MODEL.into(),
        };
        let request = SummaryRequest {
            query: Some("ownership".into()),
            passages: vec![passage("Each value in Rust has one owner.")],
            options: SummaryOptions::default(),
        };
        let summary = provider.summarize(&request).await.unwrap();
        assert_eq!(summary.kind, IntelligenceKind::Generative);
        assert_eq!(
            summary.paragraphs[0].citations[0].quote,
            "Each value in Rust has one owner."
        );
        assert!(
            summary.paragraphs[1].citations.is_empty()
                && !summary.paragraphs[1].problems.is_empty()
        );

        let sent = api.last_request();
        let body = sent.json();
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["fallbacks"], "default");
        assert!(body["messages"][0]["content"]
            .to_string()
            .contains("[1] A (https://example.org/a)"));
        assert!(sent
            .header("anthropic-beta")
            .unwrap_or_default()
            .contains("server-side-fallback-2026-07-01"));
    }

    #[tokio::test]
    async fn a_refusal_is_reported_not_summarized() {
        let api = MockHttpClient::new();
        let mut refused = serde_json::to_value(BetaMessage::mock("")).unwrap();
        refused["stop_reason"] = serde_json::json!("refusal");
        api.push_json(200, refused);
        let provider = super::anthropic_provider::AnthropicProvider {
            client: api.client(),
            model: super::DEFAULT_MODEL.into(),
        };
        let request = SummaryRequest {
            query: None,
            passages: vec![passage("x")],
            options: SummaryOptions::default(),
        };
        assert!(provider
            .summarize(&request)
            .await
            .unwrap_err()
            .contains("declined"));
    }
}
