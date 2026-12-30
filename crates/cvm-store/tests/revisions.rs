mod common;
use common::*;
use cvm_core::envelope::{ReviewState, Visibility, WorkKind};
use cvm_core::search::Scope;
use cvm_store::{AddOutcome, Reader, StoreError, Writer};

fn writer() -> (Db, Writer) {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("alpha", Visibility::Shared))
        .unwrap();
    (db, w)
}

#[test]
fn adding_the_same_revision_twice_is_a_safe_replay() {
    let (_db, mut w) = writer();
    let r = revision(
        "alpha",
        "doc-1",
        "Title",
        "body text",
        "2026-11-02T00:00:00Z",
    );
    assert_eq!(w.add_revision(&r).unwrap(), AddOutcome::Inserted);
    assert_eq!(w.add_revision(&r).unwrap(), AddOutcome::AlreadyPresent);
    let n: i64 = w
        .raw()
        .query_row("SELECT count(*) FROM source_revision", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn revision_id_must_be_derived_from_the_content() {
    let (_db, mut w) = writer();
    let mut r = revision(
        "alpha",
        "doc-1",
        "Title",
        "body text",
        "2026-11-02T00:00:00Z",
    );
    r.content = "different body".into();
    match w.add_revision(&r) {
        Err(StoreError::Invalid(m)) => assert!(m.contains("does not match its content"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn work_must_belong_to_the_declared_source() {
    let (_db, mut w) = writer();
    let mut r = revision("alpha", "doc-1", "T", "b", "2026-11-02T00:00:00Z");
    r.source_id = cvm_core::ids::SourceId::parse("src:other").unwrap();
    assert!(matches!(w.add_revision(&r), Err(StoreError::Invalid(_))));
}

#[test]
fn work_identity_is_frozen_after_the_first_revision() {
    let (_db, mut w) = writer();
    let a = revision("alpha", "doc-1", "T", "first", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    let mut b = revision("alpha", "doc-1", "T", "second", "2026-11-03T00:00:00Z");
    b.kind = WorkKind::Adr;
    assert!(
        matches!(w.add_revision(&b), Err(StoreError::Invalid(m)) if m.contains("identity is frozen"))
    );
}

#[test]
fn revisions_cannot_be_updated_or_deleted() {
    let (_db, mut w) = writer();
    let r = revision("alpha", "doc-1", "T", "body", "2026-11-02T00:00:00Z");
    w.add_revision(&r).unwrap();
    let upd = w
        .raw()
        .execute("UPDATE source_revision SET title = 'x'", [])
        .unwrap_err()
        .to_string();
    assert!(upd.contains("immutable"), "{upd}");
    let del = w
        .raw()
        .execute("DELETE FROM source_revision", [])
        .unwrap_err()
        .to_string();
    assert!(del.contains("immutable"), "{del}");
}

#[test]
fn date_rules_are_enforced() {
    let (_db, mut w) = writer();

    let mut missing = revision("alpha", "d1", "T", "b1", "2026-11-02T00:00:00Z");
    missing.dates.admitted_at = None;
    assert!(
        matches!(w.add_revision(&missing), Err(StoreError::Invalid(m)) if m.contains("admitted_at"))
    );

    let mut backwards = revision("alpha", "d2", "T", "b2", "2026-11-02T00:00:00Z");
    backwards.dates.discovered_at = Some("2026-11-03T00:00:00Z".into());
    assert!(
        matches!(w.add_revision(&backwards), Err(StoreError::Invalid(m)) if m.contains("after admitted_at"))
    );

    let mut sloppy = revision("alpha", "d3", "T", "b3", "2026-11-02T00:00:00Z");
    sloppy.dates.published_at = Some("2026-11-02 00:00:00".into());
    assert!(matches!(
        w.add_revision(&sloppy),
        Err(StoreError::Invalid(_))
    ));

    let mut impossible = revision("alpha", "d4", "T", "b4", "2026-11-02T00:00:00Z");
    impossible.dates.source_updated_at = Some("2026-13-40T25:61:61Z".into());
    assert!(matches!(
        w.add_revision(&impossible),
        Err(StoreError::Invalid(_))
    ));
}

#[test]
fn the_five_dates_are_stored_separately() {
    let (db, mut w) = writer();
    let mut r = revision("alpha", "doc-1", "T", "body", "2026-11-05T06:10:00Z");
    r.dates.published_at = Some("2026-10-20T00:00:00Z".into());
    r.dates.source_updated_at = Some("2026-10-28T00:00:00Z".into());
    r.dates.discovered_at = Some("2026-11-05T06:00:00Z".into());
    w.add_revision(&r).unwrap();
    w.record_review(
        &r.revision_id,
        ReviewState::Reviewed,
        "2026-11-06T09:00:00Z",
        Some("alice"),
    )
    .unwrap();
    publish(&mut w, vec![pair(&r)], "2026-11-07T00:00:00Z");

    let stored = Reader::open(&db.path)
        .unwrap()
        .revision(&r.revision_id, &Scope::SharedOnly)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.dates.published_at.as_deref(),
        Some("2026-10-20T00:00:00Z")
    );
    assert_eq!(
        stored.dates.source_updated_at.as_deref(),
        Some("2026-10-28T00:00:00Z")
    );
    assert_eq!(
        stored.dates.discovered_at.as_deref(),
        Some("2026-11-05T06:00:00Z")
    );
    assert_eq!(
        stored.dates.admitted_at.as_deref(),
        Some("2026-11-05T06:10:00Z")
    );
    assert_eq!(
        stored.dates.reviewed_at.as_deref(),
        Some("2026-11-06T09:00:00Z")
    );
}

#[test]
fn review_history_is_append_only_and_latest_event_wins() {
    let (db, mut w) = writer();
    let r = revision("alpha", "doc-1", "T", "body", "2026-11-02T00:00:00Z");
    w.add_revision(&r).unwrap();
    let read = |db: &Db| {
        Reader::open(&db.path)
            .unwrap()
            .revision(&r.revision_id, &Scope::SharedOnly)
            .unwrap()
            .unwrap()
    };

    assert_eq!(
        read(&db).review_state,
        ReviewState::Discovered,
        "no event yet"
    );
    w.record_review(
        &r.revision_id,
        ReviewState::Reviewed,
        "2026-11-03T00:00:00Z",
        None,
    )
    .unwrap();
    w.record_review(
        &r.revision_id,
        ReviewState::Reviewed,
        "2026-11-03T00:00:00Z",
        None,
    )
    .unwrap(); // replay
    let n: i64 = w
        .raw()
        .query_row("SELECT count(*) FROM review_event", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "identical event must not be duplicated");

    w.record_review(
        &r.revision_id,
        ReviewState::NeedsReview,
        "2026-11-09T00:00:00Z",
        None,
    )
    .unwrap();
    let now = read(&db);
    assert_eq!(now.review_state, ReviewState::NeedsReview);
    assert_eq!(
        now.dates.reviewed_at.as_deref(),
        Some("2026-11-03T00:00:00Z"),
        "last time it WAS reviewed"
    );

    let err = w
        .raw()
        .execute("DELETE FROM review_event", [])
        .unwrap_err()
        .to_string();
    assert!(err.contains("append-only"), "{err}");
}

#[test]
fn source_visibility_cannot_be_changed_afterwards() {
    let (_db, mut w) = writer();
    let widened = source("alpha", Visibility::Project("proj-x".into()));
    let err = w.upsert_source(&widened).unwrap_err().to_string();
    assert!(err.contains("visibility is frozen"), "{err}");
    // görünürlük dışı alanlar güncellenebilir
    let mut renamed = source("alpha", Visibility::Shared);
    renamed.display_name = "Renamed".into();
    w.upsert_source(&renamed).unwrap();
}

#[test]
fn project_sources_need_a_project_and_shared_sources_must_not_have_one() {
    let (_db, w) = writer();
    let bad = w.raw().execute(
        "INSERT INTO source (source_id, display_name, kind, license, attribution, visibility_scope,
                             visibility_project, stale_after_secs, created_at)
         VALUES ('src:bad', 'x', 'git', 'l', 'a', 'project', NULL, 60, '2026-11-01T00:00:00Z')",
        [],
    );
    assert!(bad.is_err());
}
