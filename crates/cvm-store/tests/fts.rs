mod common;
use common::*;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};

fn corpus() -> (Db, Writer) {
    seeded(&[
        (
            "d1",
            "Context compaction",
            "compaction of long context improves recall",
        ),
        (
            "d2",
            "Retrieval notes",
            "retrieval latency stayed flat in the benchmark",
        ),
        (
            "d3",
            "Optimizer study",
            "learning rate warmup and schedule stability",
        ),
        (
            "d4",
            "Data mixture",
            "deduplication changes the effective data mixture",
        ),
        (
            "d5",
            "Harness report",
            "benchmark harness version pinned for reproducibility",
        ),
        (
            "d6",
            "Compaction follow-up",
            "follow-up on compaction ablations",
        ),
    ])
}

fn snapshot(db: &Db) -> Vec<(String, Vec<(String, u64)>)> {
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    [
        "compaction",
        "retrieval benchmark",
        "learning rate",
        "data mixture",
        "harness",
        "context recall latency",
    ]
    .iter()
    .map(|q| {
        let hits = r.search(p.id, &Scope::SharedOnly, q, 10).unwrap();
        (
            q.to_string(),
            hits.into_iter()
                .map(|h| (h.revision.work_id.to_string(), h.bm25.to_bits()))
                .collect(),
        )
    })
    .collect()
}

#[test]
fn rebuild_reproduces_the_incremental_index_exactly() {
    let (db, mut w) = corpus();
    let before = snapshot(&db);
    assert!(before.iter().any(|(_, hits)| !hits.is_empty()));
    w.rebuild_fts().unwrap();
    let after = snapshot(&db);
    assert_eq!(
        before, after,
        "rebuilt index must give bit-identical rankings"
    );
    assert!(w.verify().unwrap().is_empty());
}

#[test]
fn verify_catches_a_damaged_index_and_rebuild_repairs_it() {
    let (db, mut w) = corpus();
    assert!(w.verify().unwrap().is_empty());

    // d1'in girdilerini dizinden sil, içerik tablosuna dokunma → dizin ile içerik ayrışır.
    w.raw()
        .execute(
            "INSERT INTO revision_fts (revision_fts, rowid, title, body)
             SELECT 'delete', revision_pk, title, body FROM source_revision WHERE work_id = 'work:alpha/d1'",
            [],
        )
        .unwrap();
    let problems = w.verify().unwrap();
    assert!(problems.iter().any(|p| p.contains("fts5")), "{problems:?}");

    w.rebuild_fts().unwrap();
    assert!(w.verify().unwrap().is_empty());
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    assert!(!r
        .search(p.id, &Scope::SharedOnly, "compaction", 10)
        .unwrap()
        .is_empty());
}

#[test]
fn unpublished_content_never_reaches_the_index_or_its_statistics() {
    let (db, mut w) = corpus();
    let staged = revision(
        "alpha",
        "staged",
        "Staged",
        "compaction compaction compaction secretword",
        "2026-11-04T00:00:00Z",
    );
    w.add_revision(&staged).unwrap();

    let indexed: i64 = w
        .raw()
        .query_row("SELECT count(*) FROM revision_fts_docsize", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(indexed, 6, "only the 6 published revisions are indexed");
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    assert!(r
        .search(p.id, &Scope::SharedOnly, "secretword", 10)
        .unwrap()
        .is_empty());
    assert!(w.verify().unwrap().is_empty());

    // Yayımlanınca dizine girer.
    publish(&mut w, vec![pair(&staged)], "2026-11-05T00:00:00Z");
    let p = r.current_publication().unwrap().unwrap();
    assert_eq!(
        r.search(p.id, &Scope::SharedOnly, "secretword", 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn diacritics_and_case_are_folded() {
    let (db, _w) = seeded(&[("tr", "Türkçe not", "İstanbul'da çalışma belgesi")]);
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    for q in ["calisma", "ÇALIŞMA", "istanbul", "turkce"] {
        assert_eq!(
            r.search(p.id, &Scope::SharedOnly, q, 5).unwrap().len(),
            1,
            "{q}"
        );
    }
}

#[test]
fn the_fts_table_is_an_external_content_projection() {
    let (_db, w) = corpus();
    // İçerik tablosu bir görünümdür: yalnızca yayımlanmış revision'lar.
    let kind: String = w
        .raw()
        .query_row(
            "SELECT type FROM sqlite_master WHERE name = 'published_revision'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(kind, "view");
}
