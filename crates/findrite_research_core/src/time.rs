//! Timestamp formatting and lenient date parsing without a clock.
//!
//! Native code reads the clock and passes Unix milliseconds in. Published
//! dates from pages and providers arrive as free text; [`parse_date`] reads
//! the common ISO and RFC 2822 shapes and gives up otherwise.

/// Formats Unix milliseconds as RFC 3339 UTC, e.g. `2026-12-21T09:45:00.123Z`.
pub fn rfc3339_from_millis(millis: u64) -> String {
    let secs = millis / 1000;
    let ms = millis % 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    )
}

/// A calendar date, compared as `(year, month, day)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl Date {
    /// Days since 1970-01-01.
    pub fn days(self) -> i64 {
        days_from_civil(self.year, u32::from(self.month), u32::from(self.day))
    }

    /// `YYYY-MM-DD`.
    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// The date `days` days since 1970-01-01.
    pub fn from_days(days: i64) -> Self {
        let (year, month, day) = civil_from_days(days);
        Date {
            year,
            month: month as u8,
            day: day as u8,
        }
    }

    /// The date of Unix milliseconds.
    pub fn from_millis(millis: u64) -> Self {
        let (year, month, day) = civil_from_days((millis / 86_400_000) as i64);
        Date {
            year,
            month: month as u8,
            day: day as u8,
        }
    }
}

/// Reads `YYYY-MM-DD…`, `YYYY/MM/DD`, `YYYY-MM`, `YYYY` and RFC 2822 forms
/// such as `Mon, 21 Dec 2026 10:00:00 GMT` or `21 Dec 2026`.
pub fn parse_date(raw: &str) -> Option<Date> {
    let s = raw.trim();
    if s.len() >= 4 && s.as_bytes()[..4].iter().all(u8::is_ascii_digit) {
        let year: i32 = s[..4].parse().ok()?;
        let rest = &s[4..];
        let mut parts = rest
            .split(['-', '/', '.'])
            .skip(1)
            .map(|p| {
                p.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
            });
        let month = parts.next().and_then(|m| m.parse::<u8>().ok());
        let day = parts.next().and_then(|d| d.parse::<u8>().ok());
        let (month, day) = match (rest.chars().next(), month, day) {
            (None, _, _) => (1, 1),
            (Some('-' | '/' | '.'), Some(m), d) => (m, d.unwrap_or(1)),
            (Some('T' | ' '), _, _) => (1, 1),
            _ => return None,
        };
        return valid(year, month, day);
    }
    // RFC 2822 / "21 Dec 2026"
    let cleaned = s.split_once(',').map_or(s, |(_, after)| after).trim();
    let mut words = cleaned.split_whitespace();
    let day: u8 = words.next()?.parse().ok()?;
    let month = month_from_name(words.next()?)?;
    let year: i32 = words.next()?.parse().ok()?;
    valid(year, month, day)
}

fn valid(year: i32, month: u8, day: u8) -> Option<Date> {
    ((1..=12).contains(&month) && (1..=31).contains(&day) && (1000..=9999).contains(&year))
        .then_some(Date { year, month, day })
}

fn month_from_name(name: &str) -> Option<u8> {
    const NAMES: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let lower = name.to_ascii_lowercase();
    NAMES
        .iter()
        .position(|n| lower.starts_with(n))
        .map(|i| i as u8 + 1)
}

// Howard Hinnant's civil-date algorithms.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + i64::from(m <= 2)) as i32, m, d)
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rfc3339() {
        assert_eq!(rfc3339_from_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            rfc3339_from_millis(1_798_191_900_123),
            "2026-12-25T09:45:00.123Z"
        );
    }

    #[test]
    fn parses_common_date_shapes() {
        let d = |y, m, d| {
            Some(Date {
                year: y,
                month: m,
                day: d,
            })
        };
        assert_eq!(parse_date("2026-12-21T10:00:00Z"), d(2026, 12, 21));
        assert_eq!(parse_date("2026/03/04"), d(2026, 3, 4));
        assert_eq!(parse_date("2026-03"), d(2026, 3, 1));
        assert_eq!(parse_date("2026"), d(2026, 1, 1));
        assert_eq!(parse_date("Mon, 21 Dec 2026 10:00:00 GMT"), d(2026, 12, 21));
        assert_eq!(parse_date("4 March 2025"), d(2025, 3, 4));
        assert_eq!(parse_date("yesterday"), None);
        assert_eq!(parse_date("2026-13-01"), None);
    }

    #[test]
    fn day_arithmetic_round_trips() {
        let date = Date {
            year: 2024,
            month: 2,
            day: 29,
        };
        assert_eq!(Date::from_millis(date.days() as u64 * 86_400_000), date);
    }
}
