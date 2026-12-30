mod common;
use cvm_store::migrate::{checksum, migrate, LATEST_VERSION, MIGRATIONS};
use cvm_store::{Reader, StoreError, Writer};
use rusqlite::Connection;

#[test]
fn fresh_database_migrates_to_latest_and_rerun_is_a_noop() {
    let db = common::db();
    let w = Writer::open(&db.path).unwrap();
    let v: i64 = w
        .raw()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, LATEST_VERSION);
    assert_eq!(LATEST_VERSION as usize, MIGRATIONS.len());
    drop(w);

    let mut conn = Connection::open(&db.path).unwrap();
    assert!(
        migrate(&mut conn).unwrap().is_empty(),
        "second run must apply nothing"
    );
}

#[test]
fn edited_historical_migration_is_refused() {
    let db = common::db();
    drop(Writer::open(&db.path).unwrap());
    let conn = Connection::open(&db.path).unwrap();
    conn.execute(
        "UPDATE schema_migrations SET sha256 = 'deadbeef' WHERE version = 1",
        [],
    )
    .unwrap();
    drop(conn);
    match Writer::open(&db.path) {
        Err(StoreError::Migration(m)) => assert!(m.contains("edited after it was applied"), "{m}"),
        other => panic!("expected a migration error, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn database_from_the_future_is_refused() {
    let db = common::db();
    drop(Writer::open(&db.path).unwrap());
    let conn = Connection::open(&db.path).unwrap();
    conn.execute(
        "INSERT INTO schema_migrations (version, name, sha256, applied_at) VALUES (99, 'later', 'x', 'now')",
        [],
    )
    .unwrap();
    drop(conn);
    match Writer::open(&db.path) {
        Err(StoreError::Migration(m)) => assert!(m.contains("does not know"), "{m}"),
        other => panic!("expected a migration error, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn reader_never_migrates_and_refuses_an_unmigrated_file() {
    let db = common::db();
    drop(Connection::open(&db.path).unwrap()); // boş dosya, user_version = 0
    match Reader::open(&db.path) {
        Err(StoreError::SchemaMismatch { found: 0, expected }) => {
            assert_eq!(expected, LATEST_VERSION)
        }
        other => panic!("expected SchemaMismatch, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn reader_connection_cannot_write() {
    let db = common::db();
    drop(Writer::open(&db.path).unwrap());
    let r = Reader::open(&db.path).unwrap();
    let err = r
        .raw()
        .execute(
            "INSERT INTO publication (created_at, watermark) VALUES ('2026-11-01T00:00:00Z', 'x')",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("readonly") || err.contains("read-only") || err.contains("query_only"),
        "{err}"
    );
}

#[test]
fn checksum_ignores_line_endings() {
    assert_eq!(checksum("a\r\nb\r\n"), checksum("a\nb\n"));
    assert_ne!(checksum("a\nb"), checksum("a\nc"));
}

#[test]
fn every_migration_is_nonempty_and_versions_are_consecutive() {
    for (i, m) in MIGRATIONS.iter().enumerate() {
        assert_eq!(m.version, i as i64 + 1);
        assert!(m.sql.trim().len() > 20, "{} is empty", m.name);
    }
}
