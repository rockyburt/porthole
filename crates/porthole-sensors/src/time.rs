//! Timestamps as HA's `timestamp` device class wants them: ISO 8601 in UTC, e.g. `2026-11-09T14:30:00+00:00`.
//! HA shows them in the person's own time zone and format.

/// The civil date for a count of days since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Seconds since the Unix epoch as an ISO 8601 UTC timestamp.
pub fn iso8601(unix: i64) -> String {
    let (y, m, d) = civil(unix.div_euclid(86_400));
    let s = unix.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// Days since 1970-01-01 for a civil date (Howard Hinnant's `days_from_civil`).
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// HA's timestamps (`2026-11-09T14:50:00.123456+00:00`, `...Z`, any offset) as seconds since the epoch.
pub fn parse_iso8601(text: &str) -> Option<i64> {
    let t = text.trim();
    let (date, rest) = t.split_once('T')?;
    let mut d = date.split('-');
    let (y, m, day): (i64, i64, i64) = (
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
        d.next()?.parse().ok()?,
    );
    let zone_at = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
    let (clock, zone) = rest.split_at(zone_at);
    let clock = clock.split('.').next()?;
    let mut c = clock.split(':');
    let (h, min, s): (i64, i64, i64) = (
        c.next()?.parse().ok()?,
        c.next()?.parse().ok()?,
        c.next().unwrap_or("0").parse().ok()?,
    );
    let offset = match zone {
        "" | "Z" => 0,
        z => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let z = z[1..].replace(':', "");
            let (zh, zm): (i64, i64) = (
                z.get(..2)?.parse().ok()?,
                z.get(2..4).unwrap_or("00").parse().ok()?,
            );
            sign * (zh * 3600 + zm * 60)
        }
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days(y, m, day) * 86_400 + h * 3600 + min * 60 + s - offset)
}

/// How long ago, for people: "just now", "4 min ago", "3 h ago", "2 days ago".
pub fn ago(seconds: i64) -> String {
    match seconds {
        s if s < 60 => "just now".into(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s if s < 2 * 86_400 => "1 day ago".into(),
        s => format!("{} days ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(iso8601(951_782_400), "2000-02-29T00:00:00+00:00");
        assert_eq!(iso8601(1_794_235_800), "2026-11-09T14:50:00+00:00");
        assert_eq!(iso8601(-1), "1969-12-31T23:59:59+00:00");
    }

    #[test]
    fn parses_ha_timestamps() {
        assert_eq!(
            parse_iso8601("2026-11-09T14:50:00+00:00"),
            Some(1_794_235_800)
        );
        assert_eq!(
            parse_iso8601("2026-11-09T14:50:00.123456+00:00"),
            Some(1_794_235_800)
        );
        assert_eq!(parse_iso8601("2026-11-09T14:50:00Z"), Some(1_794_235_800));
        assert_eq!(
            parse_iso8601("2026-11-09T11:20:00-03:30"),
            Some(1_794_235_800),
            "Newfoundland"
        );
        assert_eq!(
            parse_iso8601("2000-02-29T00:00:00+00:00"),
            Some(951_782_400)
        );
        for unix in [0, 951_782_400, 1_794_235_800] {
            assert_eq!(parse_iso8601(&iso8601(unix)), Some(unix));
        }
        assert_eq!(parse_iso8601("yesterday"), None);
        assert_eq!(parse_iso8601("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn ages() {
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(250), "4 min ago");
        assert_eq!(ago(3 * 3600 + 5), "3 h ago");
        assert_eq!(ago(90_000), "1 day ago");
        assert_eq!(ago(5 * 86_400), "5 days ago");
    }
}
