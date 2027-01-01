mod common;
use common::*;
use cvm_core::envelope::Visibility;
use cvm_core::search::Scope;
use cvm_store::{PublishRequest, Reader, StoreError, SyncFinish, SyncOutcome, Writer};

fn writer() -> (Db, Writer) {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("alpha", Visibility::Shared))
        .unwrap();
    (db, w)
}

fn works(db: &Db, query: &str) -> Vec<String> {
    let r = Reader::open(&db.path).unwrap();
    let Some(p) = r.current_publication().unwrap() else {
        return vec![];
    };
    r.search(p.id, &Scope::SharedOnly, query, 10)
        .unwrap()
        .into_iter()
        .map(|h| h.revision.work_id.to_string())
        .collect()
}

#[test]
fn staged_revisions_are_invisible_until_published() {
    let (db, mut w) = writer();
    let r = revision(
        "alpha",
        "doc-1",
        "Staged note",
        "zebra stripes",
        "2026-11-02T00:00:00Z",
    );
    w.add_revision(&r).unwrap();
    assert!(Reader::open(&db.path)
        .unwrap()
        .current_publication()
        .unwrap()
        .is_none());
    assert!(
        works(&db, "zebra").is_empty(),
        "nothing is searchable before the first publication"
    );

    publish(&mut w, vec![pair(&r)], "2026-11-03T00:00:00Z");
    assert_eq!(works(&db, "zebra"), vec!["work:alpha/doc-1"]);
}

#[test]
fn a_rejected_publish_changes_nothing() {
    let (db, mut w) = writer();
    let a = revision(
        "alpha",
        "doc-1",
        "Alpha",
        "giraffe neck",
        "2026-11-02T00:00:00Z",
    );
    let b = revision(
        "alpha",
        "doc-2",
        "Beta",
        "okapi legs",
        "2026-11-02T00:00:00Z",
    );
    w.add_revision(&a).unwrap();
    w.add_revision(&b).unwrap();
    let first = publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");

    // geçerli bir değişiklik + var olmayan revision → bütün istek reddedilir
    let ghost = cvm_core::ids::RevisionId::parse("rev:alpha/ghost@0000000000000000").unwrap();
    let err = w
        .publish(&PublishRequest {
            created_at: "2026-11-04T00:00:00Z".into(),
            watermark: "2026-11-04T00:00:00Z".into(),
            note: None,
            set: vec![pair(&b), (b.work_id.clone(), ghost)],
            retire: vec![],
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::PublishRejected(_)), "{err:?}");

    let r = Reader::open(&db.path).unwrap();
    assert_eq!(r.current_publication().unwrap().unwrap().id, first);
    assert_eq!(r.publication_count().unwrap(), 1);
    assert!(
        works(&db, "okapi").is_empty(),
        "b must not have leaked into the index"
    );
    assert_eq!(works(&db, "giraffe"), vec!["work:alpha/doc-1"]);
    assert!(w.verify().unwrap().is_empty());
}

#[test]
fn untouched_works_are_carried_forward() {
    let (db, mut w) = writer();
    let a = revision(
        "alpha",
        "doc-1",
        "Alpha",
        "giraffe neck",
        "2026-11-02T00:00:00Z",
    );
    let b = revision(
        "alpha",
        "doc-2",
        "Beta",
        "okapi legs",
        "2026-11-02T00:00:00Z",
    );
    w.add_revision(&a).unwrap();
    w.add_revision(&b).unwrap();
    publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");
    let second = publish(&mut w, vec![pair(&b)], "2026-11-04T00:00:00Z");

    let r = Reader::open(&db.path).unwrap();
    let members = r.members(second, &Scope::SharedOnly).unwrap();
    assert_eq!(members.len(), 2);
    assert_eq!(works(&db, "giraffe"), vec!["work:alpha/doc-1"]);
    assert_eq!(works(&db, "okapi"), vec!["work:alpha/doc-2"]);
}

#[test]
fn a_newer_revision_replaces_the_old_one_in_current_but_history_stays_readable() {
    let (db, mut w) = writer();
    let v1 = revision(
        "alpha",
        "doc-1",
        "Paper",
        "abstract v1 mentions lemur",
        "2026-11-02T00:00:00Z",
    );
    let v2 = revision(
        "alpha",
        "doc-1",
        "Paper",
        "abstract v2 mentions tapir",
        "2026-11-05T00:00:00Z",
    );
    w.add_revision(&v1).unwrap();
    w.add_revision(&v2).unwrap();
    let p1 = publish(&mut w, vec![pair(&v1)], "2026-11-03T00:00:00Z");
    let p2 = publish(&mut w, vec![pair(&v2)], "2026-11-06T00:00:00Z");
    assert_ne!(p1, p2);

    // güncel: yalnızca v2
    assert!(works(&db, "lemur").is_empty());
    assert_eq!(works(&db, "tapir"), vec!["work:alpha/doc-1"]);

    let r = Reader::open(&db.path).unwrap();
    // as_of: v1 dönemindeki yayın hâlâ v1'i gösterir
    let then = r
        .publication_as_of("2026-11-04T00:00:00Z")
        .unwrap()
        .unwrap();
    assert_eq!(then.id, p1);
    let hits = r.search(then.id, &Scope::SharedOnly, "lemur", 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].revision.revision_id, v1.revision_id);
    assert!(r
        .search(then.id, &Scope::SharedOnly, "tapir", 5)
        .unwrap()
        .is_empty());

    // iki revision de geçmişte, kabul sırasıyla
    let hist = r.history(&v1.work_id, &Scope::SharedOnly).unwrap();
    assert_eq!(
        hist.iter()
            .map(|h| h.revision_id.clone())
            .collect::<Vec<_>>(),
        vec![v1.revision_id, v2.revision_id]
    );
    assert!(
        r.publication_as_of("2026-11-01T00:00:00Z")
            .unwrap()
            .is_none(),
        "before the first publication"
    );
}

#[test]
fn retiring_a_work_removes_it_from_current_search_only() {
    let (db, mut w) = writer();
    let a = revision(
        "alpha",
        "doc-1",
        "Alpha",
        "giraffe neck",
        "2026-11-02T00:00:00Z",
    );
    w.add_revision(&a).unwrap();
    let p1 = publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");
    w.publish(&PublishRequest {
        created_at: "2026-11-04T00:00:00Z".into(),
        watermark: "2026-11-04T00:00:00Z".into(),
        note: Some("withdrawn upstream".into()),
        set: vec![],
        retire: vec![a.work_id.clone()],
    })
    .unwrap();
    assert!(works(&db, "giraffe").is_empty());
    let r = Reader::open(&db.path).unwrap();
    assert_eq!(
        r.search(p1, &Scope::SharedOnly, "giraffe", 5)
            .unwrap()
            .len(),
        1,
        "history is untouched"
    );
    assert!(r
        .revision(&a.revision_id, &Scope::SharedOnly)
        .unwrap()
        .is_some());
}

#[test]
fn request_validation() {
    let (_db, mut w) = writer();
    let a = revision("alpha", "doc-1", "Alpha", "giraffe", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    publish(&mut w, vec![pair(&a)], "2026-11-05T00:00:00Z");
    let req = |created: &str, mark: &str| PublishRequest {
        created_at: created.into(),
        watermark: mark.into(),
        note: None,
        set: vec![],
        retire: vec![],
    };
    assert!(
        matches!(w.publish(&req("2026-11-04T00:00:00Z", "2026-11-06T00:00:00Z")), Err(StoreError::PublishRejected(m)) if m.contains("before the current"))
    );
    assert!(
        matches!(w.publish(&req("2026-11-06T00:00:00Z", "2026-11-04T00:00:00Z")), Err(StoreError::PublishRejected(m)) if m.contains("backwards"))
    );
    assert!(matches!(
        w.publish(&req("yesterday", "2026-11-06T00:00:00Z")),
        Err(StoreError::Invalid(_))
    ));

    // aynı work iki kez
    let dup = PublishRequest {
        set: vec![pair(&a), pair(&a)],
        ..req("2026-11-06T00:00:00Z", "2026-11-06T00:00:00Z")
    };
    assert!(
        matches!(w.publish(&dup), Err(StoreError::PublishRejected(m)) if m.contains("more than once"))
    );

    // yayında olmayan work'ü geri çekme
    let stray = PublishRequest {
        retire: vec![cvm_core::ids::WorkId::parse("work:alpha/nope").unwrap()],
        ..req("2026-11-06T00:00:00Z", "2026-11-06T00:00:00Z")
    };
    assert!(
        matches!(w.publish(&stray), Err(StoreError::PublishRejected(m)) if m.contains("not in the current"))
    );
}

#[test]
fn a_revision_cannot_be_published_before_it_was_admitted() {
    let (_db, mut w) = writer();
    let late = revision("alpha", "doc-1", "Alpha", "giraffe", "2026-11-10T00:00:00Z");
    w.add_revision(&late).unwrap();
    let err = w
        .publish(&PublishRequest {
            created_at: "2026-11-05T00:00:00Z".into(),
            watermark: "2026-11-05T00:00:00Z".into(),
            note: None,
            set: vec![pair(&late)],
            retire: vec![],
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::PublishRejected(m) if m.contains("admitted at")));
}

#[test]
fn replaying_an_identical_publish_creates_no_new_publication() {
    let (db, mut w) = writer();
    let a = revision("alpha", "doc-1", "Alpha", "giraffe", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    let p1 = publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");
    let p2 = publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");
    assert_eq!(p1, p2);
    assert_eq!(
        Reader::open(&db.path).unwrap().publication_count().unwrap(),
        1
    );

    // watermark ilerliyorsa (içerik aynı olsa da) yeni yayın: "kontrol ettik, değişmedi" bilgisidir.
    let p3 = publish(&mut w, vec![], "2026-11-04T00:00:00Z");
    assert_ne!(p3, p1);
}

#[test]
fn membership_must_pair_a_revision_with_its_own_work() {
    let (_db, mut w) = writer();
    let a = revision("alpha", "doc-1", "Alpha", "giraffe", "2026-11-02T00:00:00Z");
    let b = revision("alpha", "doc-2", "Beta", "okapi", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    w.add_revision(&b).unwrap();
    let p = publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");
    let err = w
        .raw()
        .execute(
            "INSERT INTO publication_member (publication_id, work_id, revision_id) VALUES (?1, 'work:alpha/doc-2', ?2)",
            rusqlite::params![p, a.revision_id.as_str()],
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not belong to work"), "{err}");
}

#[test]
fn publications_and_memberships_are_immutable() {
    let (_db, mut w) = writer();
    let a = revision("alpha", "doc-1", "Alpha", "giraffe", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");
    for sql in [
        "UPDATE publication SET watermark = 'x'",
        "DELETE FROM publication",
        "UPDATE publication_member SET revision_id = revision_id",
        "DELETE FROM publication_member",
    ] {
        let err = w.raw().execute(sql, []).unwrap_err().to_string();
        assert!(err.contains("immutable"), "{sql}: {err}");
    }
}

#[test]
fn the_current_pointer_can_be_rolled_back_to_a_known_good_publication() {
    let (db, mut w) = writer();
    let v1 = revision("alpha", "doc-1", "Paper", "lemur", "2026-11-02T00:00:00Z");
    let v2 = revision("alpha", "doc-1", "Paper", "tapir", "2026-11-05T00:00:00Z");
    w.add_revision(&v1).unwrap();
    w.add_revision(&v2).unwrap();
    let p1 = publish(&mut w, vec![pair(&v1)], "2026-11-03T00:00:00Z");
    publish(&mut w, vec![pair(&v2)], "2026-11-06T00:00:00Z");
    assert_eq!(works(&db, "tapir").len(), 1);

    w.point_current_at(p1).unwrap();
    assert!(works(&db, "tapir").is_empty());
    assert_eq!(works(&db, "lemur").len(), 1);
    assert!(matches!(
        w.point_current_at(999),
        Err(StoreError::PublishRejected(_))
    ));
}

#[test]
fn sync_runs_track_the_last_complete_success_separately_from_attempts() {
    let (db, mut w) = writer();
    let src = cvm_core::ids::SourceId::parse("src:alpha").unwrap();
    let finish = |outcome, at: &str| SyncFinish {
        outcome,
        finished_at: at.into(),
        staging_cursor: Some("cursor-1".into()),
        items_seen: 3,
        items_admitted: 2,
        error: None,
        notes: None,
    };
    let cov = |now: &str| {
        Reader::open(&db.path)
            .unwrap()
            .source_coverage(&Scope::SharedOnly, now)
            .unwrap()
    };

    // hiç başarı yok → unavailable
    let run = w.start_sync_run(&src, "2026-11-08T00:00:00Z").unwrap();
    w.finish_sync_run(run, &finish(SyncOutcome::Failed, "2026-11-08T00:01:00Z"))
        .unwrap();
    assert_eq!(
        format!("{:?}", cov("2026-11-08T00:02:00Z")[0].freshness),
        "Unavailable"
    );

    // kısmi koşu başarı sayılmaz
    let run = w.start_sync_run(&src, "2026-11-08T01:00:00Z").unwrap();
    w.finish_sync_run(run, &finish(SyncOutcome::Partial, "2026-11-08T01:01:00Z"))
        .unwrap();
    assert_eq!(
        format!("{:?}", cov("2026-11-08T01:02:00Z")[0].freshness),
        "Unavailable"
    );

    // tam başarı → fresh; eşikten (2 sa) sonra stale; sonraki başarısız deneme son başarıyı silmez
    let run = w.start_sync_run(&src, "2026-11-08T02:00:00Z").unwrap();
    w.finish_sync_run(run, &finish(SyncOutcome::Succeeded, "2026-11-08T02:01:00Z"))
        .unwrap();
    let c = cov("2026-11-08T03:00:00Z");
    assert_eq!(format!("{:?}", c[0].freshness), "Fresh");
    assert_eq!(
        c[0].last_successful_refresh.as_deref(),
        Some("2026-11-08T02:01:00Z")
    );

    let run = w.start_sync_run(&src, "2026-11-08T05:00:00Z").unwrap();
    w.finish_sync_run(run, &finish(SyncOutcome::Failed, "2026-11-08T05:01:00Z"))
        .unwrap();
    let c = cov("2026-11-08T05:02:00Z");
    assert_eq!(format!("{:?}", c[0].freshness), "Stale");
    assert_eq!(
        c[0].last_successful_refresh.as_deref(),
        Some("2026-11-08T02:01:00Z")
    );

    // bitmiş koşu tekrar bitirilemez
    assert!(matches!(
        w.finish_sync_run(run, &finish(SyncOutcome::Succeeded, "2026-11-08T06:00:00Z")),
        Err(StoreError::Invalid(_))
    ));
}

/// Bir araç cevabının bütün sorguları aynı ana bakmalı: arada yayın olsa da okuyucu onu görmez.
#[test]
fn a_reader_snapshot_does_not_move_when_a_publication_lands() {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("alpha", Visibility::Shared))
        .unwrap();
    let a = revision("alpha", "one", "One", "first", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    publish(&mut w, vec![pair(&a)], "2026-11-03T00:00:00Z");

    let pinned = Reader::open(&db.path).unwrap();
    pinned.begin_snapshot().unwrap();
    let b = revision("alpha", "two", "Two", "second", "2026-11-02T00:00:00Z");
    w.add_revision(&b).unwrap();
    publish(&mut w, vec![pair(&b)], "2026-11-04T00:00:00Z");
    assert_eq!(pinned.publication_count().unwrap(), 1);
    assert_eq!(
        Reader::open(&db.path).unwrap().publication_count().unwrap(),
        2
    );
}
