//! Provider settings, eligibility and the runtime registry.
//!
//! The registry decides whether a provider may run. A provider runs only when
//! all of these hold:
//!
//! - it is enabled (metered and third-party keyless providers are off by
//!   default);
//! - a key is configured if the provider requires one;
//! - for metered use with a key, the user has authorized spending credits;
//! - for keyless use that sends queries to a commercial third party, the user
//!   has acknowledged that.
//!
//! Keys are held in memory and never serialized back out.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use a3s_search::{CircuitBreaker, CircuitBreakerConfig, CircuitState};
use serde::{Deserialize, Serialize};

use crate::gate::RateGate;
use crate::http::{ApiClient, ClientOptions};
use crate::provider::*;
use crate::providers;

/// One provider's settings, as the user chose them.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderSettings {
    pub enabled: bool,
    /// API key or token. Accepted on input, never written back out.
    #[serde(skip_serializing)]
    pub key: Option<String>,
    /// The user accepts that keyless use sends queries to this provider.
    pub keyless_acknowledged: bool,
    /// The user authorizes requests that may consume paid credits.
    pub metered_authorized: bool,
}

impl std::fmt::Debug for ProviderSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderSettings")
            .field("enabled", &self.enabled)
            .field("key", &self.key.as_ref().map(|_| "<redacted>"))
            .field("keyless_acknowledged", &self.keyless_acknowledged)
            .field("metered_authorized", &self.metered_authorized)
            .finish()
    }
}

/// Every provider's settings plus client identification.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    pub providers: BTreeMap<String, ProviderSettings>,
    pub user_agent: String,
    pub timeout_secs: u64,
    /// Pages kept in the result cache.
    pub cache_capacity: usize,
}

/// Provider ids in registry order.
pub const PROVIDER_IDS: [&str; 10] = [
    "wikipedia",
    "arxiv",
    "openalex",
    "github",
    "stackexchange",
    "commons",
    "brave",
    "exa",
    "tavily",
    "anysearch",
];

/// Providers on by default: free, authorized, keyless or key-optional APIs.
pub const DEFAULT_ENABLED: [&str; 5] = ["wikipedia", "arxiv", "github", "stackexchange", "commons"];

impl Default for SearchSettings {
    fn default() -> Self {
        let providers = PROVIDER_IDS
            .iter()
            .map(|id| {
                (
                    id.to_string(),
                    ProviderSettings {
                        enabled: DEFAULT_ENABLED.contains(id),
                        ..ProviderSettings::default()
                    },
                )
            })
            .collect();
        Self {
            providers,
            user_agent: crate::http::default_user_agent(),
            timeout_secs: 15,
            cache_capacity: 512,
        }
    }
}

impl SearchSettings {
    /// Reads keys from the environment, for providers that have none set.
    /// Variables: `FINDRITE_<ID>_KEY`, e.g. `FINDRITE_BRAVE_KEY`. Reading a
    /// key never enables a provider or authorizes metered use.
    pub fn with_environment_keys(mut self) -> Self {
        for (id, settings) in self.providers.iter_mut() {
            if settings.key.is_none() {
                let var = format!("FINDRITE_{}_KEY", id.to_ascii_uppercase());
                settings.key = std::env::var(var).ok().filter(|v| !v.trim().is_empty());
            }
        }
        self
    }

    pub fn provider(&self, id: &str) -> ProviderSettings {
        self.providers.get(id).cloned().unwrap_or_default()
    }
}

/// Whether a provider may run, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Eligibility {
    Ready,
    Disabled,
    NeedsKey,
    NeedsMeteredAuthorization,
    NeedsKeylessConsent,
}

impl Eligibility {
    pub fn message(self) -> &'static str {
        match self {
            Eligibility::Ready => "ready",
            Eligibility::Disabled => "turned off",
            Eligibility::NeedsKey => "needs an API key",
            Eligibility::NeedsMeteredAuthorization => {
                "requests may use paid credits; authorize metered use to turn it on"
            }
            Eligibility::NeedsKeylessConsent => {
                "keyless use sends your queries to this provider; acknowledge it to turn it on"
            }
        }
    }
}

/// The eligibility rule, kept separate so it can be tested on its own.
pub fn eligibility(
    access: &AccessPolicy,
    settings: &ProviderSettings,
    has_key: bool,
) -> Eligibility {
    if !settings.enabled {
        return Eligibility::Disabled;
    }
    if access.key == KeyRequirement::Required && !has_key {
        return Eligibility::NeedsKey;
    }
    if access.billing == Billing::Metered && has_key && !settings.metered_authorized {
        return Eligibility::NeedsMeteredAuthorization;
    }
    if access.keyless_needs_consent && !has_key && !settings.keyless_acknowledged {
        return Eligibility::NeedsKeylessConsent;
    }
    Eligibility::Ready
}

/// A provider with its runtime guards.
pub struct Registered {
    pub provider: Arc<dyn Provider>,
    pub gate: Arc<RateGate>,
    pub eligibility: Eligibility,
}

/// What the registry reports about one provider.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderStatus {
    #[serde(flatten)]
    pub info: ProviderInfo,
    pub enabled: bool,
    pub has_key: bool,
    pub keyless_acknowledged: bool,
    pub metered_authorized: bool,
    pub eligibility: Eligibility,
    pub eligibility_message: &'static str,
    pub circuit: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub circuit_retry_after_secs: Option<u64>,
}

pub struct Registry {
    entries: Vec<Registered>,
    settings: SearchSettings,
    pub(crate) circuit: CircuitBreaker,
    pub(crate) timeout: Duration,
}

impl Registry {
    /// Builds every known provider from `settings`.
    pub fn new(settings: SearchSettings) -> Result<Self, String> {
        let options = ClientOptions {
            user_agent: settings.user_agent.clone(),
            timeout: Duration::from_secs(settings.timeout_secs.clamp(2, 120)),
            ..ClientOptions::default()
        };
        let client = ApiClient::new(&options)?;
        let key = |id: &str| settings.provider(id).key;
        let providers: Vec<Arc<dyn Provider>> = vec![
            Arc::new(providers::wikipedia::WikipediaProvider::new(
                &settings.user_agent,
            )?),
            Arc::new(providers::arxiv::ArxivProvider::new(client.clone())),
            Arc::new(providers::openalex::OpenAlexProvider::new(
                client.clone(),
                key("openalex"),
            )),
            Arc::new(providers::github::GitHubProvider::new(
                client.clone(),
                key("github"),
            )),
            Arc::new(providers::stackexchange::StackExchangeProvider::new(
                client.clone(),
                key("stackexchange"),
            )),
            Arc::new(providers::commons::CommonsProvider::new(client.clone())),
            Arc::new(providers::brave::BraveProvider::new(
                client.clone(),
                key("brave"),
            )),
            Arc::new(providers::exa::ExaProvider::new(client.clone(), key("exa"))),
            Arc::new(providers::upstream::UpstreamProvider::tavily(key(
                "tavily",
            ))?),
            Arc::new(providers::upstream::UpstreamProvider::anysearch(key(
                "anysearch",
            ))?),
        ];
        Ok(Self::with_providers(providers, settings))
    }

    /// Builds a registry over the given providers (tests, custom sets).
    pub fn with_providers(providers: Vec<Arc<dyn Provider>>, settings: SearchSettings) -> Self {
        let entries = providers
            .into_iter()
            .map(|provider| {
                let info = provider.info();
                let eligibility = eligibility(
                    &info.access,
                    &settings.provider(info.id),
                    provider.has_key(),
                );
                Registered {
                    gate: Arc::new(RateGate::new(info.rate)),
                    eligibility,
                    provider,
                }
            })
            .collect();
        let circuit = CircuitBreaker::new(CircuitBreakerConfig::default());
        Self {
            entries,
            timeout: Duration::from_secs(settings.timeout_secs.clamp(2, 120)),
            settings,
            circuit,
        }
    }

    /// A registry with new settings (keys, consents, enabled providers)
    /// that keeps this one's rate gates and circuit state, so changing a
    /// setting can never break a provider's request spacing.
    pub fn reconfigured(&self, settings: SearchSettings) -> Result<Self, String> {
        let mut next = Self::new(settings)?;
        for entry in &mut next.entries {
            if let Some(old) = self.get(entry.provider.info().id) {
                entry.gate = Arc::clone(&old.gate);
            }
        }
        next.circuit = self.circuit.clone();
        Ok(next)
    }

    pub fn settings(&self) -> &SearchSettings {
        &self.settings
    }

    pub fn get(&self, id: &str) -> Option<&Registered> {
        self.entries.iter().find(|e| e.provider.info().id == id)
    }

    pub fn entries(&self) -> &[Registered] {
        &self.entries
    }

    pub fn statuses(&self) -> Vec<ProviderStatus> {
        self.entries
            .iter()
            .map(|e| {
                let info = e.provider.info().clone();
                let s = self.settings.provider(info.id);
                let snap = self.circuit.snapshot(info.id);
                ProviderStatus {
                    enabled: s.enabled,
                    has_key: e.provider.has_key(),
                    keyless_acknowledged: s.keyless_acknowledged,
                    metered_authorized: s.metered_authorized,
                    eligibility: e.eligibility,
                    eligibility_message: e.eligibility.message(),
                    circuit: match snap.state {
                        CircuitState::Closed => "closed",
                        CircuitState::Open => "open",
                        CircuitState::HalfOpen => "half_open",
                    },
                    circuit_retry_after_secs: snap.retry_after.map(|d| d.as_secs()),
                    info,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconfiguring_keeps_rate_gates_and_applies_new_keys() {
        let first = Registry::new(SearchSettings::default()).unwrap();
        assert!(!first.get("github").unwrap().provider.has_key());
        let mut settings = SearchSettings::default();
        settings.providers.get_mut("github").unwrap().key = Some("token".into());
        settings.providers.get_mut("wikipedia").unwrap().enabled = false;
        let next = first.reconfigured(settings).unwrap();
        for id in PROVIDER_IDS {
            assert!(
                Arc::ptr_eq(&first.get(id).unwrap().gate, &next.get(id).unwrap().gate),
                "{id}"
            );
        }
        assert!(next.get("github").unwrap().provider.has_key());
        assert_eq!(
            next.get("wikipedia").unwrap().eligibility,
            Eligibility::Disabled
        );
    }

    fn access(key: KeyRequirement, billing: Billing, consent: bool) -> AccessPolicy {
        AccessPolicy {
            key,
            billing,
            keyless_needs_consent: consent,
        }
    }

    #[test]
    fn disabled_providers_never_run() {
        let s = ProviderSettings {
            enabled: false,
            metered_authorized: true,
            keyless_acknowledged: true,
            key: None,
        };
        assert_eq!(
            eligibility(
                &access(KeyRequirement::None, Billing::Free, false),
                &s,
                false
            ),
            Eligibility::Disabled
        );
    }

    #[test]
    fn a_metered_key_needs_explicit_authorization() {
        let a = access(KeyRequirement::Required, Billing::Metered, false);
        let mut s = ProviderSettings {
            enabled: true,
            ..ProviderSettings::default()
        };
        assert_eq!(eligibility(&a, &s, false), Eligibility::NeedsKey);
        assert_eq!(
            eligibility(&a, &s, true),
            Eligibility::NeedsMeteredAuthorization
        );
        s.metered_authorized = true;
        assert_eq!(eligibility(&a, &s, true), Eligibility::Ready);
    }

    #[test]
    fn keyless_third_party_use_needs_acknowledgement() {
        let a = access(KeyRequirement::Optional, Billing::Metered, true);
        let mut s = ProviderSettings {
            enabled: true,
            ..ProviderSettings::default()
        };
        assert_eq!(eligibility(&a, &s, false), Eligibility::NeedsKeylessConsent);
        s.keyless_acknowledged = true;
        assert_eq!(eligibility(&a, &s, false), Eligibility::Ready);
        // With a key it is metered use instead.
        assert_eq!(
            eligibility(&a, &s, true),
            Eligibility::NeedsMeteredAuthorization
        );
    }

    #[test]
    fn defaults_enable_only_free_authorized_apis() {
        let settings = SearchSettings::default();
        for id in ["brave", "exa", "tavily", "anysearch", "openalex"] {
            assert!(
                !settings.provider(id).enabled,
                "{id} must be off by default"
            );
        }
        for id in DEFAULT_ENABLED {
            assert!(settings.provider(id).enabled);
        }
    }

    #[test]
    fn keys_are_never_serialized() {
        let mut settings = SearchSettings::default();
        settings.providers.get_mut("brave").unwrap().key = Some("secret-token".into());
        let json = serde_json::to_string(&settings).unwrap();
        assert!(!json.contains("secret-token"));
        assert!(!format!("{settings:?}").contains("secret-token"));
    }

    #[test]
    fn the_full_registry_builds_with_defaults() {
        let registry = Registry::new(SearchSettings::default()).unwrap();
        let ready: Vec<_> = registry
            .statuses()
            .into_iter()
            .filter(|s| s.eligibility == Eligibility::Ready)
            .map(|s| s.info.id)
            .collect();
        assert_eq!(
            ready,
            ["wikipedia", "arxiv", "github", "stackexchange", "commons"]
        );
    }
}
