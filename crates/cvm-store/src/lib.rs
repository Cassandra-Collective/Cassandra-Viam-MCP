//! M1: depolama katmanı.
//!
//! * [`Writer`]: sürecin TEK yazıcısı (tek RW bağlantı, `BEGIN IMMEDIATE` işlemleri).
//! * [`Reader`]: salt okunur bağlantı (`SQLITE_OPEN_READ_ONLY` + `query_only`); migration çalıştırmaz.
//! * Revision'lar değişmezdir; "güncel" olan şey `publication_member` üyeliğidir.
//! * FTS5 dizini, yayımlanmış revision'lardan yeniden üretilebilen bir projeksiyondur.
//!
//! Alan tipleri (`WorkId`, `RevisionId`, `Locator`, `Visibility`...) `cvm-core`'dan gelir.

mod db;
mod external;
pub mod fts;
pub mod import;
pub mod migrate;
pub mod model;
mod ops;
mod reader;
mod serving;
mod writer;

pub use external::{TopicCoverage, WorkState, WorkStatus};
pub use model::*;
pub use reader::Reader;
pub use serving::*;
pub use writer::Writer;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("revision conflict: {0}")]
    RevisionConflict(String),
    #[error("publish rejected: {0}")]
    PublishRejected(String),
    #[error("migration: {0}")]
    Migration(String),
    #[error(
        "database schema version is {found}, this build needs {expected} (run `cvm-store migrate`)"
    )]
    SchemaMismatch { found: i64, expected: i64 },
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// `YYYY-MM-DDTHH:MM:SSZ` biçimini ve takvim aralıklarını doğrular.
pub fn validate_utc(ts: &str) -> Result<()> {
    let b = ts.as_bytes();
    let shape = b.len() == 20
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'Z'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18]
            .iter()
            .all(|&i| b[i].is_ascii_digit());
    if !shape {
        return Err(StoreError::Invalid(format!(
            "`{ts}` is not YYYY-MM-DDTHH:MM:SSZ"
        )));
    }
    let n = |r: std::ops::Range<usize>| ts[r].parse::<u32>().unwrap_or(u32::MAX);
    let (year, month) = (n(0..4), n(5..7));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    let ok = (1..=12).contains(&month)
        && (1..=days).contains(&n(8..10))
        && n(11..13) <= 23
        && n(14..16) <= 59
        && n(17..19) <= 59;
    if ok {
        Ok(())
    } else {
        Err(StoreError::Invalid(format!(
            "`{ts}` has out-of-range fields"
        )))
    }
}

pub(crate) fn enum_str<T: serde::Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

pub(crate) fn enum_from<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned()))
        .map_err(|e| StoreError::Invalid(format!("unknown value `{s}`: {e}")))
}
