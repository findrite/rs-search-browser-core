//! URL canonicalisation.
//!
//! A canonical URL is a real, fetchable address (unlike A3S Search's
//! `normalized_url`, which is a scheme-less deduplication key). The rules are
//! conservative: they only remove parts that never select different content.
//!
//! - http and https only; user names and passwords are refused.
//! - The host is lower-cased (IDNA handled by the `url` crate) and a trailing
//!   dot is removed; the default port is dropped.
//! - The fragment is dropped.
//! - Dot segments are resolved; an empty path becomes `/`.
//! - Known tracking parameters (`utm_*`, `gclid`, `fbclid`, …) are removed and
//!   the remaining query pairs are sorted, so parameter order does not create
//!   duplicates. Values are kept byte for byte.
//!
//! `www.` and trailing slashes are not folded: they can be different pages.
//! The deduplication key additionally folds them.

use serde::{Deserialize, Serialize};

/// A canonicalised URL with its host and a looser deduplication key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CanonicalUrl {
    /// Fetchable canonical form.
    pub url: String,
    /// Lower-case host without `www.`.
    pub host: String,
    /// Key that also folds scheme, `www.` and a trailing slash.
    pub dedup_key: String,
}

/// Why a URL was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UrlError {
    #[error("not a valid absolute URL")]
    Invalid,
    #[error("only http and https URLs are accepted")]
    Scheme,
    #[error("URLs with user names or passwords are refused")]
    Credentials,
    #[error("the URL has no host")]
    NoHost,
}

const TRACKING: &[&str] = &[
    "fbclid",
    "gclid",
    "dclid",
    "gbraid",
    "wbraid",
    "msclkid",
    "mc_cid",
    "mc_eid",
    "igshid",
    "yclid",
    "_hsenc",
    "_hsmi",
    "mkt_tok",
    "oly_anon_id",
    "oly_enc_id",
    "vero_id",
    "ref_src",
];

fn is_tracking(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("utm_") || TRACKING.contains(&key.as_str())
}

/// Canonicalises `raw`. A missing scheme is read as `https://`.
pub fn canonicalize(raw: &str) -> Result<CanonicalUrl, UrlError> {
    let trimmed = raw.trim();
    let mut url = match ::url::Url::parse(trimmed) {
        Ok(url) => url,
        Err(::url::ParseError::RelativeUrlWithoutBase) => {
            ::url::Url::parse(&format!("https://{trimmed}")).map_err(|_| UrlError::Invalid)?
        }
        Err(_) => return Err(UrlError::Invalid),
    };
    if !matches!(url.scheme(), "http" | "https") {
        return Err(UrlError::Scheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UrlError::Credentials);
    }
    let host = url
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or(UrlError::NoHost)?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    url.set_host(Some(&host)).map_err(|_| UrlError::Invalid)?;
    url.set_fragment(None);

    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !is_tracking(k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    pairs.sort();
    if pairs.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }

    let bare_host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let path = url.path().trim_end_matches('/');
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
    let dedup_key = format!("{bare_host}{port}{path}{query}");
    Ok(CanonicalUrl {
        url: url.to_string(),
        host: bare_host,
        dedup_key,
    })
}

/// Whether `host` is `domain` or a subdomain of it. Both are compared without
/// a leading `www.` and case-insensitively.
pub fn domain_matches(host: &str, domain: &str) -> bool {
    let norm = |s: &str| {
        let s = s.trim().trim_end_matches('.').to_ascii_lowercase();
        s.strip_prefix("www.").map(str::to_string).unwrap_or(s)
    };
    let (host, domain) = (norm(host), norm(domain));
    !domain.is_empty()
        && (host == domain
            || host
                .strip_suffix(&domain)
                .is_some_and(|prefix| prefix.ends_with('.')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_form_drops_only_noise() {
        let c =
            canonicalize("HTTPS://Example.ORG:443/a/./b/../c?utm_source=x&b=2&a=1&gclid=9#frag")
                .unwrap();
        assert_eq!(c.url, "https://example.org/a/c?a=1&b=2");
        assert_eq!(c.host, "example.org");
        assert_eq!(c.dedup_key, "example.org/a/c?a=1&b=2");
    }

    #[test]
    fn www_and_trailing_slash_fold_only_in_the_key() {
        let a = canonicalize("https://www.example.org/docs/").unwrap();
        let b = canonicalize("http://example.org/docs").unwrap();
        assert_ne!(a.url, b.url);
        assert_eq!(a.dedup_key, b.dedup_key);
    }

    #[test]
    fn values_and_case_sensitive_paths_are_kept() {
        let c = canonicalize("https://example.org/Path?q=Hello%20World").unwrap();
        assert_eq!(c.url, "https://example.org/Path?q=Hello+World");
    }

    #[test]
    fn unsafe_or_invalid_urls_are_refused() {
        assert_eq!(
            canonicalize("ftp://example.org").unwrap_err(),
            UrlError::Scheme
        );
        assert_eq!(
            canonicalize("file:///etc/passwd").unwrap_err(),
            UrlError::Scheme
        );
        assert_eq!(
            canonicalize("javascript:alert(1)").unwrap_err(),
            UrlError::Scheme
        );
        assert_eq!(
            canonicalize("https://user:pw@example.org/").unwrap_err(),
            UrlError::Credentials
        );
        assert_eq!(canonicalize("http://").unwrap_err(), UrlError::Invalid);
    }

    #[test]
    fn bare_hosts_default_to_https() {
        assert_eq!(
            canonicalize("example.org").unwrap().url,
            "https://example.org/"
        );
    }

    #[test]
    fn domain_matching_respects_label_boundaries() {
        assert!(domain_matches("docs.rust-lang.org", "rust-lang.org"));
        assert!(domain_matches("www.rust-lang.org", "rust-lang.org"));
        assert!(!domain_matches("evilrust-lang.org", "rust-lang.org"));
        assert!(!domain_matches("rust-lang.org", ""));
    }
}
