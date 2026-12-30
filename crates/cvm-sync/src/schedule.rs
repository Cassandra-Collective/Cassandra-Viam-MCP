//! Zamanlama: yedek yoklama aralığı, üstel geri çekilme (backoff) ve belirlenimci jitter.
//! Saf fonksiyonlar: saat dışarıdan verilir, rastgelelik yoktur (testler birebir tekrarlanabilir).

use cvm_core::ids::SourceId;
use cvm_store::SyncStats;
use sha2::{Digest, Sha256};

use crate::config::ScheduleConfig;
use crate::time::{add_secs, parse_epoch};
use crate::Result;

/// Başarısızlık sayısına göre taban gecikme: 0 hata → yoklama aralığı; n hata → `base * 2^(n-1)`, tavanla sınırlı.
pub fn base_delay_secs(cfg: &ScheduleConfig, consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        return cfg.poll_secs;
    }
    let shift = (consecutive_failures - 1).min(32);
    cfg.backoff_base_secs
        .saturating_mul(1u64 << shift)
        .min(cfg.backoff_cap_secs)
}

/// `[-jitter%, +jitter%]` aralığında, (kaynak, sıra) çiftinden türetilen sabit sapma.
/// Aynı kaynak her seferinde farklı, farklı kaynaklar farklı gecikme alır (sürü etkisini kırar).
pub fn jittered(base: u64, jitter_percent: u64, source: &SourceId, seq: u64) -> u64 {
    if jitter_percent == 0 || base == 0 {
        return base;
    }
    let digest = Sha256::digest(format!("{}:{seq}", source.as_str()).as_bytes());
    let n = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"));
    let frac = (n as f64) / (u64::MAX as f64); // [0, 1]
    let span = (base as f64) * (jitter_percent as f64) / 100.0;
    let delta = (frac * 2.0 - 1.0) * span;
    ((base as f64) + delta).round().max(1.0) as u64
}

/// Son denemeden sonraki bekleme süresi.
pub fn delay_secs(cfg: &ScheduleConfig, source: &SourceId, stats: &SyncStats) -> u64 {
    jittered(
        base_delay_secs(cfg, stats.consecutive_failures),
        cfg.jitter_percent,
        source,
        stats.runs,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Due {
    /// Çalışma zamanı geldi.
    Yes(DueReason),
    /// Henüz değil; bir sonraki deneme zamanı.
    No { next_at: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DueReason {
    /// Hiç koşu yok (soğuk başlangıç).
    ColdStart,
    /// Bekleyen istek (ör. doğrulanmış webhook): yoklama aralığı beklenmez.
    Requested,
    /// Yoklama aralığı ya da geri çekilme süresi doldu.
    Scheduled,
}

pub fn due(
    cfg: &ScheduleConfig,
    source: &SourceId,
    stats: &SyncStats,
    now: &str,
    request_pending: bool,
) -> Result<Due> {
    if request_pending {
        return Ok(Due::Yes(DueReason::Requested));
    }
    let Some(last) = &stats.last_attempt_at else {
        return Ok(Due::Yes(DueReason::ColdStart));
    };
    let next_at = add_secs(last, delay_secs(cfg, source, stats) as i64)?;
    if parse_epoch(now)? >= parse_epoch(&next_at)? {
        Ok(Due::Yes(DueReason::Scheduled))
    } else {
        Ok(Due::No { next_at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ScheduleConfig {
        ScheduleConfig {
            poll_secs: 1800,
            jitter_percent: 10,
            backoff_base_secs: 60,
            backoff_cap_secs: 3600,
            lease_ttl_secs: 900,
        }
    }
    fn src(s: &str) -> SourceId {
        SourceId::parse(s).unwrap()
    }

    #[test]
    fn backoff_doubles_then_stops_at_the_cap() {
        let c = cfg();
        let got: Vec<u64> = (0..9).map(|n| base_delay_secs(&c, n)).collect();
        assert_eq!(got, vec![1800, 60, 120, 240, 480, 960, 1920, 3600, 3600]);
        assert_eq!(
            base_delay_secs(&c, 10_000),
            3600,
            "no overflow for absurd failure counts"
        );
    }

    #[test]
    fn jitter_is_bounded_deterministic_and_spreads_sources() {
        let a = src("src:a");
        let b = src("src:b");
        for seq in 0..500 {
            let d = jittered(1000, 10, &a, seq);
            assert!((900..=1100).contains(&d), "{d}");
            assert_eq!(d, jittered(1000, 10, &a, seq), "same inputs, same output");
        }
        let spread: std::collections::BTreeSet<u64> =
            (0..200).map(|s| jittered(1000, 10, &a, s)).collect();
        assert!(spread.len() > 50, "values actually vary: {}", spread.len());
        assert!(
            (0..50).any(|s| jittered(1000, 10, &a, s) != jittered(1000, 10, &b, s)),
            "sources differ"
        );
        assert_eq!(jittered(1000, 0, &a, 7), 1000);
    }

    #[test]
    fn cold_start_and_requests_are_due_immediately() {
        let c = cfg();
        let s = src("src:a");
        let none = SyncStats::default();
        assert_eq!(
            due(&c, &s, &none, "2026-11-08T10:00:00Z", false).unwrap(),
            Due::Yes(DueReason::ColdStart)
        );
        let recent = SyncStats {
            last_attempt_at: Some("2026-11-08T10:00:00Z".into()),
            runs: 1,
            ..Default::default()
        };
        assert_eq!(
            due(&c, &s, &recent, "2026-11-08T10:00:05Z", true).unwrap(),
            Due::Yes(DueReason::Requested)
        );
    }

    #[test]
    fn not_due_until_the_jittered_interval_has_passed() {
        let c = cfg();
        let s = src("src:a");
        let stats = SyncStats {
            last_attempt_at: Some("2026-11-08T10:00:00Z".into()),
            runs: 3,
            ..Default::default()
        };
        let Due::No { next_at } = due(&c, &s, &stats, "2026-11-08T10:05:00Z", false).unwrap()
        else {
            panic!("should not be due")
        };
        let delay = parse_epoch(&next_at).unwrap() - parse_epoch("2026-11-08T10:00:00Z").unwrap();
        assert!((1620..=1980).contains(&delay), "30 min ±10%: {delay}");
        assert_eq!(
            due(&c, &s, &stats, &next_at, false).unwrap(),
            Due::Yes(DueReason::Scheduled),
            "due exactly at next_at"
        );
    }

    #[test]
    fn failures_shorten_the_wait_to_the_backoff_not_the_poll_interval() {
        let c = cfg();
        let s = src("src:a");
        let stats = SyncStats {
            last_attempt_at: Some("2026-11-08T10:00:00Z".into()),
            consecutive_failures: 2,
            runs: 2,
            ..Default::default()
        };
        let Due::No { next_at } = due(&c, &s, &stats, "2026-11-08T10:00:01Z", false).unwrap()
        else {
            panic!()
        };
        let delay = parse_epoch(&next_at).unwrap() - parse_epoch("2026-11-08T10:00:00Z").unwrap();
        assert!((108..=132).contains(&delay), "120 s ±10%: {delay}");
    }
}
