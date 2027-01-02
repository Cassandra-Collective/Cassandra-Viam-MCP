//! Gömülü, sürümlü, sağlama toplamlı migration çalıştırıcısı.
//!
//! * Uygulanmış migration'lar bilinen listenin ÖNEKİ olmalı ve sağlama toplamları eşleşmeli;
//!   aksi halde çalıştırıcı reddeder (düzenlenmiş geçmiş migration'a karşı koruma).
//! * Veritabanı bu binary'nin bilmediği bir sürümdeyse reddeder (geri sürüm düşürme koruması).
//! * Her çalıştırma tek `BEGIN IMMEDIATE` işlemidir: ya hepsi uygulanır ya hiçbiri.

use rusqlite::{params, Connection, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::{Result, StoreError};

pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial_schema",
        sql: include_str!("../migrations/0001_initial_schema.sql"),
    },
    Migration {
        version: 2,
        name: "fts_projection",
        sql: include_str!("../migrations/0002_fts_projection.sql"),
    },
    Migration {
        version: 3,
        name: "sync_support",
        sql: include_str!("../migrations/0003_sync_support.sql"),
    },
    Migration {
        version: 4,
        name: "publication_coverage",
        sql: include_str!("../migrations/0004_publication_coverage.sql"),
    },
    Migration {
        version: 5,
        name: "external_sources",
        sql: include_str!("../migrations/0005_external_sources.sql"),
    },
];

pub const LATEST_VERSION: i64 = 5;

/// CRLF → LF normalize edilir: Windows'ta `autocrlf` ile çıkarılan dosya aynı sağlama toplamını verir.
pub fn checksum(sql: &str) -> String {
    let normalized = sql.replace("\r\n", "\n");
    Sha256::digest(normalized.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Eksik migration'ları uygular; yeni uygulananların sürüm numaralarını döndürür.
pub fn migrate(conn: &mut Connection) -> Result<Vec<i64>> {
    migrate_up_to(conn, LATEST_VERSION)
}

/// `max_version`'a kadar uygular (yükseltme yollarını sınamak için). Normal kod `migrate` kullanır.
pub fn migrate_up_to(conn: &mut Connection, max_version: i64) -> Result<Vec<i64>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version    INTEGER PRIMARY KEY,
             name       TEXT NOT NULL,
             sha256     TEXT NOT NULL,
             applied_at TEXT NOT NULL
         ) STRICT;",
    )?;

    let applied: Vec<(i64, String)> = {
        let mut stmt =
            tx.prepare("SELECT version, sha256 FROM schema_migrations ORDER BY version")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<std::result::Result<_, _>>()?
    };

    for (i, (version, sum)) in applied.iter().enumerate() {
        let known = MIGRATIONS.get(i).ok_or_else(|| {
            StoreError::Migration(format!(
                "database has migration {version} which this build does not know (newer database?)"
            ))
        })?;
        if known.version != *version {
            return Err(StoreError::Migration(format!(
                "applied migrations are not a prefix of the known list (found {version}, expected {})",
                known.version
            )));
        }
        if &checksum(known.sql) != sum {
            return Err(StoreError::Migration(format!(
                "migration {} ({}) was edited after it was applied; add a new migration instead",
                known.version, known.name
            )));
        }
    }

    let mut newly = Vec::new();
    for m in MIGRATIONS[applied.len()..]
        .iter()
        .filter(|m| m.version <= max_version)
    {
        tx.execute_batch(m.sql).map_err(|e| {
            StoreError::Migration(format!("migration {} ({}) failed: {e}", m.version, m.name))
        })?;
        tx.execute(
            "INSERT INTO schema_migrations (version, name, sha256, applied_at)
             VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))",
            params![m.version, m.name, checksum(m.sql)],
        )?;
        newly.push(m.version);
    }
    let reached = applied.len() as i64 + newly.len() as i64;
    tx.execute_batch(&format!("PRAGMA user_version = {reached};"))?;
    tx.commit()?;
    Ok(newly)
}

pub fn schema_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}
