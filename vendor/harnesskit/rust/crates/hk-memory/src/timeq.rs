//! Time windows named in a query ("three weeks ago", "last month", "yesterday"), relative to
//! the time the question is asked. Deterministic; English only.

use hk_core::time::DAY_MS;
use regex::Regex;
use std::sync::LazyLock;

static REL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(\d+|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|a|an|a couple of|couple of|a few|few|several)\s+(day|week|month|year)s?\s+ago\b").expect("valid regex")
});
static LAST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:last|past|previous)\s+(day|week|month|year|weekend)\b")
        .expect("valid regex")
});
static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(yesterday|today|recently|this week|this month|this year)\b")
        .expect("valid regex")
});

fn count(word: &str) -> i64 {
    match word.to_lowercase().as_str() {
        "a" | "an" | "one" => 1,
        "two" | "a couple of" | "couple of" => 2,
        "three" | "a few" | "few" => 3,
        "four" | "several" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        n => n.parse().unwrap_or(1),
    }
}

fn unit_days(u: &str) -> i64 {
    match u.to_lowercase().as_str() {
        "day" => 1,
        "week" => 7,
        "month" => 30,
        _ => 365,
    }
}

/// The (start, end) window in Unix ms that `query` points at, relative to `now`, or None.
/// Relative spans get slack of a third of their length (at least three days) on each side,
/// because people round ("three weeks ago" is rarely exactly 21 days).
pub fn window(query: &str, now: i64) -> Option<(i64, i64)> {
    if let Some(c) = REL.captures(query) {
        let days = count(&c[1]).clamp(1, 1000) * unit_days(&c[2]);
        let slack = (days / 3).max(3);
        return Some((
            now - (days + slack) * DAY_MS,
            now - (days - slack).max(0) * DAY_MS,
        ));
    }
    if let Some(c) = LAST.captures(query) {
        let u = c[1].to_lowercase();
        let days = if u == "weekend" { 7 } else { unit_days(&u) };
        return Some((now - 2 * days * DAY_MS, now));
    }
    if let Some(c) = NAMED.captures(query) {
        let (a, b) = match c[1].to_lowercase().as_str() {
            "yesterday" => (2, 0),
            "today" => (1, 0),
            "recently" => (30, 0),
            "this week" => (7, 0),
            "this month" => (31, 0),
            _ => (366, 0),
        };
        return Some((now - a * DAY_MS, now - b * DAY_MS));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows() {
        let now = 100 * 365 * DAY_MS;
        let (a, b) = window("How many weeks ago did I attend? three weeks ago", now).unwrap();
        assert_eq!((now - a) / DAY_MS, 28);
        assert_eq!((now - b) / DAY_MS, 14);
        assert_eq!(
            window("what did I buy last month", now),
            Some((now - 60 * DAY_MS, now))
        );
        assert_eq!(
            window("yesterday's meeting", now),
            Some((now - 2 * DAY_MS, now))
        );
        assert_eq!(
            window("2 days ago", now).map(|w| (now - w.0) / DAY_MS),
            Some(5)
        );
        assert!(window("which happened first", now).is_none());
    }
}
