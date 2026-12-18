//! Timestamps as Unix milliseconds (UTC), parsed from and formatted to RFC 3339, without a
//! calendar dependency (proleptic Gregorian, Howard Hinnant's day algorithms).

/// Milliseconds per day.
pub const DAY_MS: i64 = 86_400_000;

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        _ => 28,
    }
}

fn num(s: &str, what: &str) -> Result<i64, String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad {what} {s:?}"));
    }
    s.parse::<i64>().map_err(|_| format!("bad {what} {s:?}"))
}

/// Parse a timestamp into Unix milliseconds. Accepted forms:
/// `2026-12-09`, `2026/12/09`, `2026-12-09T10:52`, `2026-12-09 10:52:07.250`,
/// `2026-12-09T10:52:07Z`, `2026-12-09T10:52:07+05:30` (or `+0530`), and the LongMemEval form
/// `2023/05/30 (Tue) 23:40`. A missing zone means UTC.
pub fn parse(input: &str) -> Result<i64, String> {
    let mut s = input.trim().to_string();
    if let (Some(a), Some(b)) = (s.find('('), s.find(')')) {
        if a < b {
            s.replace_range(a..=b, " ");
        }
    }
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let err = |e: String| format!("invalid timestamp {input:?}: {e}");
    let (date, rest) = match s.find(['T', 't', ' ']) {
        Some(i) => (&s[..i], s[i + 1..].trim()),
        None => (s.as_str(), ""),
    };
    let parts: Vec<&str> = date.split(['-', '/']).collect();
    if parts.len() != 3 || parts[0].len() != 4 {
        return Err(err("expected YYYY-MM-DD".into()));
    }
    let (y, m, d) = (
        num(parts[0], "year").map_err(err)?,
        num(parts[1], "month").map_err(err)?,
        num(parts[2], "day").map_err(err)?,
    );
    if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
        return Err(err("date out of range".into()));
    }
    let mut ms = days_from_civil(y, m, d) * DAY_MS;
    if rest.is_empty() {
        return Ok(ms);
    }
    let (clock, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let clock = clock.trim();
    let (hms, frac) = match clock.split_once('.') {
        Some((a, b)) => (a, b),
        None => (clock, ""),
    };
    let t: Vec<&str> = hms.split(':').collect();
    if !(2..=3).contains(&t.len()) {
        return Err(err("expected HH:MM[:SS]".into()));
    }
    let h = num(t[0], "hour").map_err(err)?;
    let mi = num(t[1], "minute").map_err(err)?;
    let sec = if t.len() == 3 {
        num(t[2], "second").map_err(err)?
    } else {
        0
    };
    if h > 23 || mi > 59 || sec > 60 {
        return Err(err("time out of range".into()));
    }
    let milli = if frac.is_empty() {
        0
    } else {
        let digits: String = frac.chars().take(3).collect();
        num(&digits, "fraction").map_err(err)? * 10i64.pow(3 - digits.len() as u32)
    };
    ms += ((h * 60 + mi) * 60 + sec) * 1000 + milli;
    let zone = zone.trim();
    if zone.is_empty() || zone.eq_ignore_ascii_case("z") {
        return Ok(ms);
    }
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    let z = zone[1..].replace(':', "");
    if z.len() != 4 {
        return Err(err("expected a zone like +05:30".into()));
    }
    let off =
        num(&z[..2], "zone hour").map_err(err)? * 60 + num(&z[2..], "zone minute").map_err(err)?;
    Ok(ms - sign * off * 60_000)
}

/// Format Unix milliseconds as RFC 3339 in UTC: `2026-12-09T10:52:07Z`, with `.250` when the
/// milliseconds are not zero.
pub fn format(ms: i64) -> String {
    let days = ms.div_euclid(DAY_MS);
    let rem = ms.rem_euclid(DAY_MS);
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s, milli) = (
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000,
    );
    if milli == 0 {
        format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
    } else {
        format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{milli:03}Z")
    }
}

/// The date part of [`format`]: `2026-12-09`.
pub fn format_date(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    format!("{y:04}-{m:02}-{d:02}")
}

/// The current time in Unix milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        assert_eq!(parse("1970-01-01").unwrap(), 0);
        assert_eq!(parse("1970-01-02T00:00:00Z").unwrap(), DAY_MS);
        let t = parse("2026-12-09T10:52:07.25Z").unwrap();
        assert_eq!(format(t), "2026-12-09T10:52:07.250Z");
        assert_eq!(
            parse("2026-12-09T16:22:07+05:30").unwrap(),
            parse("2026-12-09T10:52:07Z").unwrap()
        );
        assert_eq!(
            parse("2026-12-09 06:52:07-0400").unwrap(),
            parse("2026-12-09T10:52:07Z").unwrap()
        );
        assert_eq!(
            parse("2023/05/30 (Tue) 23:40").unwrap(),
            parse("2023-05-30T23:40:00Z").unwrap()
        );
        assert_eq!(format_date(parse("2024-02-29").unwrap()), "2024-02-29");
        assert_eq!(
            format(parse("1969-12-31T23:59:59Z").unwrap()),
            "1969-12-31T23:59:59Z"
        );
        for bad in [
            "",
            "2023-02-29",
            "2023-13-01",
            "12/05/2023",
            "2023-05-30T25:00",
            "2023-05-30T10:00+5",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(now_ms() > parse("2025-01-01").unwrap());
    }

    #[test]
    fn round_trips_across_many_days() {
        for day in (-700_000i64..2_900_000).step_by(997) {
            let ms = day * DAY_MS + 12_345;
            assert_eq!(parse(&format(ms)).unwrap(), ms);
        }
    }
}
