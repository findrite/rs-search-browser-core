//! Search result cache.
//!
//! Caches one provider page per exact request (provider, query text, kind,
//! page, size and the filters the provider applies itself). Entries expire
//! after the provider's TTL and the oldest are evicted beyond the capacity.
//! It is in memory: research sessions persist their own results, so a
//! restart loses only reuse, never data.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::provider::{ProviderPage, ProviderQuery};

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct CacheStats {
    pub entries: usize,
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

#[derive(Debug)]
struct Entry {
    page: ProviderPage,
    stored: Instant,
    ttl: Duration,
}

#[derive(Debug)]
pub struct SearchCache {
    inner: Mutex<(HashMap<String, Entry>, CacheStats)>,
}

impl SearchCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new((
                HashMap::new(),
                CacheStats {
                    capacity,
                    ..CacheStats::default()
                },
            )),
        }
    }

    /// The cache key. Filters are included whole: two requests that differ in
    /// any filter never share an entry.
    pub fn key(provider: &str, query: &ProviderQuery) -> String {
        format!(
            "{provider}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
            query.text,
            query.kind.as_str(),
            query.page,
            query.limit,
            serde_json::to_string(&query.filters).unwrap_or_default()
        )
    }

    pub fn get(&self, key: &str) -> Option<ProviderPage> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let (map, stats) = &mut *guard;
        let fresh = map
            .get(key)
            .filter(|e| e.stored.elapsed() < e.ttl)
            .map(|e| e.page.clone());
        if fresh.is_some() {
            stats.hits += 1;
        } else {
            map.remove(key);
            stats.misses += 1;
        }
        stats.entries = map.len();
        fresh
    }

    pub fn put(&self, key: String, page: ProviderPage, ttl: Duration) {
        if ttl.is_zero() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let (map, stats) = &mut *guard;
        map.retain(|_, e| e.stored.elapsed() < e.ttl);
        while map.len() >= stats.capacity.max(1) {
            let Some(oldest) = map
                .iter()
                .min_by_key(|(_, e)| e.stored)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            map.remove(&oldest);
            stats.evictions += 1;
        }
        map.insert(
            key,
            Entry {
                page,
                stored: Instant::now(),
                ttl,
            },
        );
        stats.entries = map.len();
    }

    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.0.clear();
        guard.1.entries = 0;
    }

    pub fn stats(&self) -> CacheStats {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use findrite_research_core::query::{Filters, SearchKind};
    use findrite_research_core::time::Date;

    fn query(text: &str) -> ProviderQuery {
        ProviderQuery {
            text: text.into(),
            kind: SearchKind::Web,
            page: 1,
            limit: 10,
            filters: Filters::default(),
            today: Date {
                year: 2026,
                month: 12,
                day: 21,
            },
        }
    }

    #[test]
    fn hits_misses_expiry_and_eviction() {
        let cache = SearchCache::new(2);
        let (a, b, c) = (
            SearchCache::key("p", &query("a")),
            SearchCache::key("p", &query("b")),
            SearchCache::key("p", &query("c")),
        );
        assert!(cache.get(&a).is_none());
        cache.put(a.clone(), ProviderPage::default(), Duration::from_secs(60));
        assert!(cache.get(&a).is_some());
        cache.put(b.clone(), ProviderPage::default(), Duration::from_secs(60));
        cache.put(c.clone(), ProviderPage::default(), Duration::from_secs(60));
        assert!(cache.get(&a).is_none(), "the oldest entry was evicted");
        cache.put(a.clone(), ProviderPage::default(), Duration::from_nanos(1));
        std::thread::sleep(Duration::from_millis(2));
        assert!(cache.get(&a).is_none(), "expired");
        let stats = cache.stats();
        assert_eq!((stats.hits, stats.evictions), (1, 2));
    }

    #[test]
    fn different_filters_never_share_an_entry() {
        let mut q2 = query("a");
        q2.filters.include_domains = vec!["docs.rs".into()];
        assert_ne!(
            SearchCache::key("p", &query("a")),
            SearchCache::key("p", &q2)
        );
    }
}
