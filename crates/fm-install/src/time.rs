//! Calendar arithmetic without a date crate: UTC dates from epoch seconds,
//! dated backup names, and the certificate expiry date `openssl` prints.

const DAY: u64 = 86_400;

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of a day count since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

fn parts(secs: u64) -> (i64, u32, u32, u64, u64, u64) {
    let (y, m, d) = civil_from_days((secs / DAY) as i64);
    let rem = secs % DAY;
    (y, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `2026-12-08`
pub fn date(secs: u64) -> String {
    let (y, m, d, ..) = parts(secs);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `2026-12-08T10:15:03Z`
pub fn iso(secs: u64) -> String {
    let (y, m, d, h, mi, s) = parts(secs);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// `2026-12-08T10-15-03Z`, safe in a file name (backups).
pub fn stamp(secs: u64) -> String {
    iso(secs).replace(':', "-")
}

/// Days since 1970-01-01 for `YYYY-MM-DD`.
pub fn parse_date(s: &str) -> Option<i64> {
    let mut it = s.trim().splitn(3, '-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let d: u32 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

/// Whole days from `now` (epoch seconds) until the start of `date`
/// (`YYYY-MM-DD`); negative once it has passed.
pub fn days_until(now: u64, date: &str) -> Option<i64> {
    Some(parse_date(date)? - (now / DAY) as i64)
}

/// `notAfter=Oct 25 12:00:00 2027 GMT` (from `openssl x509 -enddate`) as
/// `2027-10-25`.
pub fn parse_not_after(s: &str) -> Option<String> {
    let line = s.lines().find_map(|l| l.trim().strip_prefix("notAfter="))?;
    let mut w = line.split_whitespace();
    let mon = w.next()?;
    let day: u32 = w.next()?.parse().ok()?;
    let _time = w.next()?;
    let year: i64 = w.next()?.parse().ok()?;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m = MONTHS.iter().position(|x| *x == mon)? as u32 + 1;
    Some(format!("{year:04}-{m:02}-{day:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        for z in [-1000, 0, 59, 60, 365, 10_957, 20_795, 21_526, 50_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn formats() {
        // 2026-12-08T10:15:03Z
        let t = days_from_civil(2026, 12, 8) as u64 * DAY + 10 * 3600 + 15 * 60 + 3;
        assert_eq!(date(t), "2026-12-08");
        assert_eq!(iso(t), "2026-12-08T10:15:03Z");
        assert_eq!(stamp(t), "2026-12-08T10-15-03Z");
        assert_eq!(days_until(t, "2026-12-10"), Some(2));
        assert_eq!(days_until(t, "2026-12-07"), Some(-1));
        assert_eq!(parse_date("2027-13-01"), None);
    }

    #[test]
    fn openssl_dates() {
        assert_eq!(
            parse_not_after("notAfter=Oct 25 12:00:00 2027 GMT\n").as_deref(),
            Some("2027-10-25")
        );
        assert_eq!(
            parse_not_after("notAfter=Feb  5 01:02:03 2028 GMT").as_deref(),
            Some("2028-02-05")
        );
        assert_eq!(parse_not_after("garbage"), None);
    }
}
