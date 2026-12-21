//! Filters enforced after fusion.
//!
//! Providers get the filters they support natively, but support is uneven,
//! so every filter is checked again here. Removed hits are counted per
//! reason so the user can see what a filter did.

use serde::{Deserialize, Serialize};

use crate::hit::Hit;
use crate::query::{Filters, TimeFilter};
use crate::time::{parse_date, Date};
use crate::url::domain_matches;

/// What the filters removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterReport {
    pub kept: usize,
    pub excluded_domain: usize,
    pub outside_include_domains: usize,
    pub wrong_file_type: usize,
    pub outside_time_range: usize,
    pub undated_dropped: usize,
    pub undated_kept: usize,
}

/// Applies `filters` to `hits` in place and re-numbers ranks.
/// `today` is the current date, used by relative time filters.
pub fn apply_filters(hits: &mut Vec<Hit>, filters: &Filters, today: Date) -> FilterReport {
    let mut report = FilterReport::default();
    let range = filters.time.as_ref().map(|t| date_range(t, today));
    hits.retain_mut(|hit| {
        if filters
            .exclude_domains
            .iter()
            .any(|d| domain_matches(&hit.host, d))
        {
            report.excluded_domain += 1;
            return false;
        }
        if !filters.include_domains.is_empty()
            && !filters
                .include_domains
                .iter()
                .any(|d| domain_matches(&hit.host, d))
        {
            report.outside_include_domains += 1;
            return false;
        }
        if !filters.file_types.is_empty() {
            let path = hit
                .url
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let matches = filters.file_types.iter().any(|ext| {
                let ext = ext.trim_start_matches('.').to_ascii_lowercase();
                path.ends_with(&format!(".{ext}"))
            });
            if !matches {
                report.wrong_file_type += 1;
                return false;
            }
        }
        if let Some((from, to)) = range {
            match hit.published.as_deref().and_then(parse_date) {
                Some(date) => {
                    if from.is_some_and(|f| date < f) || to.is_some_and(|t| date > t) {
                        report.outside_time_range += 1;
                        return false;
                    }
                }
                None if filters.strict_dates => {
                    report.undated_dropped += 1;
                    return false;
                }
                None => {
                    hit.date_unverified = true;
                    report.undated_kept += 1;
                }
            }
        }
        true
    });
    for (i, hit) in hits.iter_mut().enumerate() {
        hit.rank = i as u32 + 1;
    }
    report.kept = hits.len();
    report
}

/// The inclusive date bounds a time filter means on `today`.
pub fn date_range(filter: &TimeFilter, today: Date) -> (Option<Date>, Option<Date>) {
    match filter {
        TimeFilter::Last { period } => {
            let from_days = today.days() - period.days();
            (
                Some(Date::from_millis(from_days.max(0) as u64 * 86_400_000)),
                None,
            )
        }
        TimeFilter::Between { from, to } => (
            from.as_deref().and_then(parse_date),
            to.as_deref().and_then(parse_date),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{Period, SearchKind};

    fn hit(url: &str, host: &str, published: Option<&str>) -> Hit {
        Hit {
            url: url.into(),
            original_url: url.into(),
            host: host.into(),
            title: String::new(),
            snippet: String::new(),
            kind: SearchKind::Web,
            score: 1.0,
            rank: 0,
            providers: Vec::new(),
            published: published.map(str::to_string),
            thumbnail: None,
            favicon: None,
            date_unverified: false,
            provider_text: None,
        }
    }

    const TODAY: Date = Date {
        year: 2026,
        month: 12,
        day: 21,
    };

    #[test]
    fn domain_filters_include_and_exclude() {
        let mut hits = vec![
            hit("https://docs.rs/x", "docs.rs", None),
            hit("https://blog.rust-lang.org/y", "blog.rust-lang.org", None),
            hit("https://spam.example/z", "spam.example", None),
        ];
        let filters = Filters {
            include_domains: vec!["rust-lang.org".into(), "docs.rs".into()],
            exclude_domains: vec!["docs.rs".into()],
            ..Filters::default()
        };
        let report = apply_filters(&mut hits, &filters, TODAY);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].host, "blog.rust-lang.org");
        assert_eq!(hits[0].rank, 1);
        assert_eq!(report.excluded_domain, 1);
        assert_eq!(report.outside_include_domains, 1);
    }

    #[test]
    fn time_filters_mark_or_drop_undated_hits() {
        let make = || {
            vec![
                hit("https://a.example/1", "a.example", Some("2026-12-19")),
                hit("https://a.example/2", "a.example", Some("2026-01-01")),
                hit("https://a.example/3", "a.example", None),
            ]
        };
        let mut filters = Filters {
            time: Some(TimeFilter::Last {
                period: Period::Week,
            }),
            ..Filters::default()
        };
        let mut hits = make();
        let report = apply_filters(&mut hits, &filters, TODAY);
        assert_eq!(hits.len(), 2);
        assert!(hits[1].date_unverified);
        assert_eq!(report.outside_time_range, 1);
        filters.strict_dates = true;
        let mut hits = make();
        apply_filters(&mut hits, &filters, TODAY);
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn between_and_file_type_filters() {
        let mut hits = vec![
            hit(
                "https://a.example/paper.PDF?x=1",
                "a.example",
                Some("2025-06-01"),
            ),
            hit(
                "https://a.example/page.html",
                "a.example",
                Some("2025-06-01"),
            ),
            hit("https://a.example/old.pdf", "a.example", Some("2019-01-01")),
        ];
        let filters = Filters {
            file_types: vec![".pdf".into()],
            time: Some(TimeFilter::Between {
                from: Some("2025-01-01".into()),
                to: Some("2025-12-31".into()),
            }),
            ..Filters::default()
        };
        let report = apply_filters(&mut hits, &filters, TODAY);
        assert_eq!(hits.len(), 1);
        assert_eq!(report.wrong_file_type, 1);
        assert_eq!(report.outside_time_range, 1);
    }
}
