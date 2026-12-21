//! The HTTP client every Findrite provider uses.
//!
//! - A truthful, descriptive user agent with a contact (Wikimedia and others
//!   require one); never a browser user agent.
//! - No redirects: API endpoints do not redirect, and following one could
//!   send a key to another host.
//! - A response size cap, read incrementally.
//! - Status codes mapped to typed failures; `Retry-After` honoured.
//! - Credentials are added by the caller per request and never logged.

use std::time::Duration;

use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, StatusCode};

use crate::provider::{FailureKind, ProviderFailure};

/// Default identification, overridable through [`ClientOptions::user_agent`].
pub fn default_user_agent() -> String {
    format!(
        "FindriteResearch/{} (https://findrite.ai) a3s-search/3.4 reqwest",
        env!("CARGO_PKG_VERSION")
    )
}

#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub user_agent: String,
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            user_agent: default_user_agent(),
            timeout: Duration::from_secs(15),
            max_response_bytes: 4 * 1024 * 1024,
        }
    }
}

/// Shared provider HTTP client.
#[derive(Debug, Clone)]
pub struct ApiClient {
    client: Client,
    max_bytes: usize,
}

impl ApiClient {
    pub fn new(options: &ClientOptions) -> Result<Self, String> {
        // A per-request Accept header replaces this default.
        let mut defaults = HeaderMap::new();
        defaults.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, */*;q=0.5"),
        );
        let client = Client::builder()
            .user_agent(options.user_agent.clone())
            .default_headers(defaults)
            .timeout(options.timeout)
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("could not build the HTTP client: {e}"))?;
        Ok(Self {
            client,
            max_bytes: options.max_response_bytes,
        })
    }

    pub fn get(&self, url: &str) -> RequestBuilder {
        self.client.get(url)
    }

    pub fn post(&self, url: &str) -> RequestBuilder {
        self.client.post(url)
    }

    /// Sends `request` and returns the body of a 2xx answer.
    pub async fn send(
        &self,
        provider: &str,
        request: RequestBuilder,
    ) -> Result<(HeaderMap, Vec<u8>), ProviderFailure> {
        let response = request.send().await.map_err(|e| {
            let kind = if e.is_timeout() {
                FailureKind::Timeout
            } else {
                FailureKind::Transport
            };
            // reqwest errors carry the URL; strip it, since some APIs take
            // keys as query parameters.
            ProviderFailure::new(provider, kind, describe(&e.without_url()))
        })?;
        let status = response.status();
        let headers = response.headers().clone();
        if !status.is_success() {
            let mut failure = ProviderFailure::new(
                provider,
                status_kind(status),
                format!("the API answered HTTP {}", status.as_u16()),
            );
            failure.retry_after_secs = headers
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|s| s.min(3600));
            return Err(failure);
        }
        if let Some(len) = response.content_length() {
            if len as usize > self.max_bytes {
                return Err(ProviderFailure::new(
                    provider,
                    FailureKind::InvalidResponse,
                    format!(
                        "the response is {len} bytes, over the {} byte limit",
                        self.max_bytes
                    ),
                ));
            }
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                ProviderFailure::new(provider, FailureKind::Transport, describe(&e.without_url()))
            })?;
            if body.len() + chunk.len() > self.max_bytes {
                return Err(ProviderFailure::new(
                    provider,
                    FailureKind::InvalidResponse,
                    format!("the response exceeded the {} byte limit", self.max_bytes),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok((headers, body))
    }

    /// Sends `request` and decodes a JSON body.
    pub async fn json<T: serde::de::DeserializeOwned>(
        &self,
        provider: &str,
        request: RequestBuilder,
    ) -> Result<(HeaderMap, T), ProviderFailure> {
        let (headers, body) = self.send(provider, request).await?;
        let value = serde_json::from_slice(&body).map_err(|e| {
            ProviderFailure::new(
                provider,
                FailureKind::InvalidResponse,
                format!("the response is not the expected JSON: {e}"),
            )
        })?;
        Ok((headers, value))
    }
}

fn status_kind(status: StatusCode) -> FailureKind {
    match status.as_u16() {
        401 | 403 => FailureKind::Authentication,
        402 => FailureKind::Quota,
        400 | 404 | 405 | 409 | 413 | 422 => FailureKind::InvalidRequest,
        429 => FailureKind::RateLimited,
        300..=399 => FailureKind::InvalidResponse,
        _ => FailureKind::Unavailable,
    }
}

fn describe(e: &reqwest::Error) -> String {
    if e.is_connect() {
        "could not connect to the API".into()
    } else if e.is_timeout() {
        "the API did not answer in time".into()
    } else if e.is_decode() || e.is_body() {
        "the response body could not be read".into()
    } else {
        "the request failed".into()
    }
}

/// Removes HTML tags and decodes the common entities in provider text.
pub fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for c in input.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let decoded = out
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#039;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&");
    findrite_research_core::query::normalize_query(&decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_map_to_failure_kinds() {
        assert_eq!(
            status_kind(StatusCode::UNAUTHORIZED),
            FailureKind::Authentication
        );
        assert_eq!(
            status_kind(StatusCode::TOO_MANY_REQUESTS),
            FailureKind::RateLimited
        );
        assert_eq!(
            status_kind(StatusCode::PAYMENT_REQUIRED),
            FailureKind::Quota
        );
        assert_eq!(
            status_kind(StatusCode::BAD_GATEWAY),
            FailureKind::Unavailable
        );
        assert_eq!(status_kind(StatusCode::FOUND), FailureKind::InvalidResponse);
    }

    #[test]
    fn html_is_stripped_and_entities_decoded() {
        assert_eq!(
            strip_html("<span class=\"searchmatch\">Rust</span> &amp; &quot;safety&quot;\n  ok"),
            "Rust & \"safety\" ok"
        );
    }

    #[test]
    fn the_user_agent_identifies_the_client_not_a_browser() {
        let ua = default_user_agent();
        assert!(ua.starts_with("FindriteResearch/"));
        assert!(ua.contains("https://findrite.ai"));
        assert!(!ua.contains("Mozilla"));
    }
}
