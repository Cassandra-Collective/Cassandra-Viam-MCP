//! Bağımlılıksız UTC zaman aritmetiği ve saat soyutlaması (testler saati elle ilerletir).

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{Result, SyncError};

/// Howard Hinnant'ın `days_from_civil` algoritması (proleptik Gregoryen).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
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

/// `YYYY-MM-DDTHH:MM:SSZ` → Unix saniyesi.
pub fn parse_epoch(ts: &str) -> Result<i64> {
    cvm_store::validate_utc(ts).map_err(|e| SyncError::Time(e.to_string()))?;
    let n = |r: std::ops::Range<usize>| ts[r].parse::<i64>().unwrap_or(0);
    let days = days_from_civil(n(0..4), n(5..7), n(8..10));
    Ok(days * 86_400 + n(11..13) * 3600 + n(14..16) * 60 + n(17..19))
}

pub fn format_epoch(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub fn add_secs(ts: &str, secs: i64) -> Result<String> {
    Ok(format_epoch(parse_epoch(ts)? + secs))
}

/// RFC 1123 tarihi (`Mon, 12 Jun 2017 17:57:34 GMT`) → depo biçimi.
/// HTTP başlıkları ve arXivRaw sürüm tarihleri bu biçimdedir.
pub fn parse_http_date(s: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<&str> = s.split_whitespace().collect();
    let [_, day, month, year, time, "GMT" | "UTC"] = parts[..] else {
        return None;
    };
    let month = MONTHS.iter().position(|m| *m == month)? + 1;
    let day: u32 = day.parse().ok()?;
    let out = format!("{year}-{month:02}-{day:02}T{time}Z");
    cvm_store::validate_utc(&out).ok()?;
    Some(out)
}

pub trait Clock: Send + Sync {
    fn now(&self) -> String;
    /// Gerçek saatte bekler; elle yönetilen saatte saati ilerletir (testler beklemez).
    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> String {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        format_epoch(secs)
    }
}

/// Elle yönetilen saat (testler ve tekrar oynatma için).
pub struct ManualClock(AtomicI64);

impl ManualClock {
    pub fn new(ts: &str) -> Self {
        Self(AtomicI64::new(parse_epoch(ts).expect("valid timestamp")))
    }
    pub fn set(&self, ts: &str) {
        self.0
            .store(parse_epoch(ts).expect("valid timestamp"), Ordering::SeqCst);
    }
    pub fn advance(&self, secs: i64) {
        self.0.fetch_add(secs, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> String {
        format_epoch(self.0.load(Ordering::SeqCst))
    }
    fn sleep(&self, secs: u64) {
        self.advance(secs as i64);
    }
}

impl<T: Clock + ?Sized> Clock for std::sync::Arc<T> {
    fn now(&self) -> String {
        (**self).now()
    }
    fn sleep(&self, secs: u64) {
        (**self).sleep(secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_instants_round_trip() {
        // Değerler Python `calendar.timegm` ile üretildi.
        for (ts, epoch) in [
            ("1970-01-01T00:00:00Z", 0),
            ("2000-02-29T12:00:00Z", 951_825_600),
            ("2026-12-18T00:00:00Z", 1_797_552_000),
            ("2038-01-19T03:14:07Z", 2_147_483_647),
            ("1969-12-31T23:59:59Z", -1),
        ] {
            assert_eq!(parse_epoch(ts).unwrap(), epoch, "{ts}");
            assert_eq!(format_epoch(epoch), ts);
        }
    }

    #[test]
    fn arithmetic_crosses_month_year_and_leap_boundaries() {
        assert_eq!(
            add_secs("2026-12-31T23:59:59Z", 1).unwrap(),
            "2027-01-01T00:00:00Z"
        );
        assert_eq!(
            add_secs("2028-02-28T12:00:00Z", 86_400).unwrap(),
            "2028-02-29T12:00:00Z"
        );
        assert_eq!(
            add_secs("2027-02-28T12:00:00Z", 86_400).unwrap(),
            "2027-03-01T12:00:00Z"
        );
        assert_eq!(
            add_secs("2026-11-08T10:00:00Z", -3600).unwrap(),
            "2026-11-08T09:00:00Z"
        );
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(parse_epoch("yesterday").is_err());
        assert!(parse_epoch("2026-13-01T00:00:00Z").is_err());
    }

    #[test]
    fn manual_clock_moves_only_when_told() {
        let c = ManualClock::new("2026-11-08T10:00:00Z");
        assert_eq!(c.now(), "2026-11-08T10:00:00Z");
        c.advance(90);
        assert_eq!(c.now(), "2026-11-08T10:01:30Z");
        c.set("2026-11-09T00:00:00Z");
        assert_eq!(c.now(), "2026-11-09T00:00:00Z");
    }
}
