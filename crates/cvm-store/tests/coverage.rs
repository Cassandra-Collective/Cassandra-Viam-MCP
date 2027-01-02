//! Migration 0004: yayın başına kaynak kapsamı ve eski veritabanlarının yükseltilmesi.

mod common;
use common::*;
use cvm_core::envelope::Visibility;
use cvm_core::ids::SourceId;
use cvm_core::search::Scope;
use cvm_store::migrate::{migrate, migrate_up_to};
use cvm_store::{validate_utc, PublishRequest, PublishingSource, Reader, Writer};
use rusqlite::Connection;

fn request(
    at: &str,
    set: Vec<(cvm_core::ids::WorkId, cvm_core::ids::RevisionId)>,
) -> PublishRequest {
    PublishRequest {
        created_at: at.into(),
        watermark: at.into(),
        note: None,
        set,
        retire: vec![],
    }
}

fn from(slug: &str, cursor: &str, at: &str, complete: bool) -> PublishingSource {
    PublishingSource {
        source_id: SourceId::parse(&format!("src:{slug}")).unwrap(),
        cursor: Some(cursor.into()),
        observed_at: at.into(),
        complete,
    }
}

#[test]
fn each_publication_records_every_sources_state_and_keeps_it() {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    for (slug, vis) in [
        ("alpha", Visibility::Shared),
        ("secret", Visibility::Project("p".into())),
    ] {
        w.upsert_source(&source(slug, vis)).unwrap();
    }
    let a = revision("alpha", "a", "A", "one", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    let t1 = "2026-11-03T00:00:00Z";
    let p1 = w
        .publish_from(
            &request(t1, vec![pair(&a)]),
            Some(&from("alpha", "c1", t1, true)),
        )
        .unwrap();
    // İkinci yayın başka bir kaynaktan ve eksik bir taramadan gelir.
    let s = revision("secret", "s", "S", "two", "2026-11-02T00:00:00Z");
    w.add_revision(&s).unwrap();
    let t2 = "2026-11-03T01:00:00Z";
    let p2 = w
        .publish_from(
            &request(t2, vec![pair(&s)]),
            Some(&from("secret", "c2", t2, false)),
        )
        .unwrap();

    let r = Reader::open(&db.path).unwrap();
    let all = Scope::Project("p".into());
    let find = |p: i64, slug: &str| {
        r.publication_sources(p, &all)
            .unwrap()
            .into_iter()
            .find(|x| x.source_id.as_str() == format!("src:{slug}"))
            .unwrap()
    };
    let first = find(p1, "alpha");
    assert_eq!(first.cursor.as_deref(), Some("c1"));
    assert_eq!(first.refreshed_at.as_deref(), Some(t1));
    assert_eq!(first.complete, Some(true));
    let carried = find(p2, "alpha");
    assert_eq!(carried.cursor.as_deref(), Some("c1"), "carried over");
    assert_eq!(carried.complete, Some(true));
    let partial = find(p2, "secret");
    assert_eq!(partial.complete, Some(false));
    assert_eq!(partial.refreshed_at, None, "never completely refreshed");

    let shared = r.publication_sources(p2, &Scope::SharedOnly).unwrap();
    assert_eq!(shared.len(), 1, "the private source is not listed");

    for sql in [
        "UPDATE publication_source SET complete = 1",
        "DELETE FROM publication_source",
    ] {
        let e = w.raw().execute(sql, []).unwrap_err().to_string();
        assert!(e.contains("immutable"), "{e}");
    }
}

/// M2'nin bıraktığı gerçek bir v3 veritabanı: veri korunur, eski yayın için kapsam uydurulmaz.
#[test]
fn a_v3_database_with_publications_upgrades_without_inventing_coverage() {
    let old = db();
    migrate_up_to(&mut Connection::open(&old.path).unwrap(), 3).unwrap();
    // v4 yazıcısıyla üretilmiş satırlar, ortak tablolar üzerinden v3 dosyasına taşınır.
    let (new, w) = seeded(&[("one", "One", "first body")]);
    drop(w);
    let conn = Connection::open(&old.path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    conn.execute("ATTACH ?1 AS n", [new.path.to_str().unwrap()])
        .unwrap();
    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM main.sqlite_schema WHERE type = 'table' AND name NOT LIKE '%fts%'
               AND name NOT LIKE 'sqlite_%' AND name <> 'schema_migrations'",
        )
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    for t in &tables {
        let cols: Vec<String> = conn
            .prepare(&format!("SELECT name FROM pragma_table_info('{t}')"))
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let cols = cols.join(", ");
        conn.execute_batch(&format!(
            "INSERT OR REPLACE INTO main.{t} ({cols}) SELECT {cols} FROM n.{t}"
        ))
        .unwrap_or_else(|e| panic!("{t}: {e}"));
    }
    drop(conn);

    let applied = migrate(&mut Connection::open(&old.path).unwrap()).unwrap();
    assert_eq!(applied, [4, 5]);
    let mut w = Writer::open(&old.path).unwrap();
    w.rebuild_fts().unwrap();
    let r = Reader::open(&old.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    assert_eq!(r.members(p.id, &Scope::SharedOnly).unwrap().len(), 1);
    assert!(
        r.publication_sources(p.id, &Scope::SharedOnly)
            .unwrap()
            .is_empty(),
        "nothing was recorded back then"
    );
}

#[test]
fn timestamps_must_be_real_calendar_dates() {
    for ok in [
        "2028-02-29T00:00:00Z",
        "2000-02-29T23:59:59Z",
        "2026-12-31T00:00:00Z",
        "2026-04-30T00:00:00Z",
    ] {
        assert!(validate_utc(ok).is_ok(), "{ok}");
    }
    for bad in [
        "2026-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-00-10T00:00:00Z",
        "2026-13-10T00:00:00Z",
        "2026-01-00T00:00:00Z",
        "2026-01-01T24:00:00Z",
        "2026-01-01 00:00:00Z",
        "2026-01-01T00:00:00+00",
    ] {
        assert!(validate_utc(bad).is_err(), "{bad}");
    }
}
