//! What a session may do. The host application supplies the policy; the
//! default allows public web reads and refuses everything that sends
//! document content out without explicit consent.

use findrite_research_core::url::{canonicalize, domain_matches};

pub trait Permissions: Send + Sync {
    /// May this URL be fetched?
    fn check_fetch(&self, url: &str) -> Result<(), String>;
    /// May extracted document content be sent to an external intelligence
    /// provider? `consent` is the user's explicit choice for this request.
    fn check_external_intelligence(&self, provider: &str, consent: bool) -> Result<(), String>;
    /// May documents be promoted to permanent knowledge?
    fn check_knowledge_save(&self) -> Result<(), String>;
}

/// Allows public http(s) URLs outside a block list. External intelligence
/// needs consent on every request.
#[derive(Debug, Clone, Default)]
pub struct DefaultPermissions {
    pub blocked_domains: Vec<String>,
    pub knowledge_disabled: bool,
}

impl Permissions for DefaultPermissions {
    fn check_fetch(&self, url: &str) -> Result<(), String> {
        let canonical = canonicalize(url).map_err(|e| format!("cannot read this address: {e}"))?;
        if let Some(d) = self
            .blocked_domains
            .iter()
            .find(|d| domain_matches(&canonical.host, d))
        {
            return Err(format!("{d} is blocked by policy"));
        }
        Ok(())
    }

    fn check_external_intelligence(&self, provider: &str, consent: bool) -> Result<(), String> {
        if consent {
            Ok(())
        } else {
            Err(format!(
                "sending document text to {provider} needs your explicit consent for this request"
            ))
        }
    }

    fn check_knowledge_save(&self) -> Result<(), String> {
        if self.knowledge_disabled {
            Err("saving to knowledge is turned off".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_domains_and_consent() {
        let p = DefaultPermissions {
            blocked_domains: vec!["example.com".into()],
            ..Default::default()
        };
        assert!(p.check_fetch("https://docs.example.com/a").is_err());
        assert!(p.check_fetch("https://example.org/a").is_ok());
        assert!(p.check_fetch("ftp://example.org/a").is_err());
        assert!(p.check_external_intelligence("x", false).is_err());
        assert!(p.check_external_intelligence("x", true).is_ok());
    }
}
