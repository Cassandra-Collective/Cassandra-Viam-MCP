//! M4 depo işlemleri: konular, geri çekilme, sağlayıcı kapısı ve 4 → 5 yükseltmesi.

mod common;
use common::*;

use cvm_core::envelope::Visibility;
use cvm_core::ids::SourceId;
use cvm_core::search::Scope;
use cvm_store::migrate::migrate_up_to;
use cvm_store::{Reader, TopicCoverage, WorkState, WorkStatus, Writer};

const T: [&str; 4] = [
    "2026-11-04T00:00:00Z",
    "2026-11-05T00:00:00Z",
    "2026-11-06T00:00:00Z",
    "2026-11-07T00:00:00Z",
];

#[test]
fn a_topic_is_visible_only_from_the_publication_after_its_assignment() {
    let (db, mut w) = seeded(&[("one", "One", "alpha text")]);
    let r = Reader::open(&db.path).unwrap();
    let first = r.current_publication().unwrap().unwrap().id;
    let work = revision("alpha", "one", "One", "alpha text", T[0]).work_id;
    let topics = ["b".to_owned(), "a".to_owned()];
    assert_eq!(w.assign_topics(&work, &topics, T[0], None).unwrap(), 2);
    assert_eq!(w.assign_topics(&work, &topics, T[1], None).unwrap(), 0);
    assert!(r.topics_of(first, &work).unwrap().is_empty());
    let src = SourceId::parse("src:alpha").unwrap();
    assert!(w.has_unpublished_topics(&src).unwrap());

    let two = revision("alpha", "two", "Two", "more", T[1]);
    w.add_revision(&two).unwrap();
    let second = publish(&mut w, vec![pair(&two)], T[2]);
    assert_eq!(r.topics_of(second, &work).unwrap(), ["a", "b"]);
    assert!(
        r.topics_of(first, &work).unwrap().is_empty(),
        "history does not change"
    );
    assert!(!w.has_unpublished_topics(&src).unwrap());
}

#[test]
fn status_events_are_ordered_deduplicated_and_append_only() {
    let (db, mut w) = seeded(&[("one", "One", "alpha text")]);
    let work = revision("alpha", "one", "One", "alpha text", T[0]).work_id;
    let src = SourceId::parse("src:alpha").unwrap();
    let st = |state, v: &str, at: &str| WorkStatus {
        state,
        provider_version: Some(v.into()),
        reason: Some("why".into()),
        observed_at: at.into(),
    };
    assert!(w
        .record_work_status(&work, &st(WorkState::Withdrawn, "v2", T[1]), None)
        .unwrap());
    assert!(!w
        .record_work_status(&work, &st(WorkState::Withdrawn, "v2", T[2]), None)
        .unwrap());
    assert_eq!(
        w.withdrawn_members(&src).unwrap(),
        std::slice::from_ref(&work)
    );
    assert!(w
        .record_work_status(&work, &st(WorkState::Restored, "v3", T[2]), None)
        .unwrap());
    assert!(w.withdrawn_members(&src).unwrap().is_empty());

    let r = Reader::open(&db.path).unwrap();
    assert!(r.work_status_at(&work, T[0]).unwrap().is_none());
    assert_eq!(
        r.work_status_at(&work, T[1]).unwrap().unwrap().state,
        WorkState::Withdrawn
    );
    assert_eq!(
        r.work_status_at(&work, T[3]).unwrap().unwrap().state,
        WorkState::Restored
    );
    w.assign_topics(&work, &["t".into()], T[0], None).unwrap();
    for sql in [
        "UPDATE work_status_event SET state = 'restored'",
        "DELETE FROM work_status_event",
        "UPDATE work_topic SET topic = 'x'",
        "DELETE FROM work_topic",
    ] {
        let e = w.raw().execute(sql, []).unwrap_err().to_string();
        assert!(e.contains("append-only"), "{sql}: {e}");
    }
}

#[test]
fn topic_coverage_is_replaced_and_hides_private_sources() {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("open", Visibility::Shared))
        .unwrap();
    w.upsert_source(&source("closed", Visibility::Project("p1".into())))
        .unwrap();
    for s in ["src:open", "src:closed"] {
        let id = SourceId::parse(s).unwrap();
        let row = |t: &str| TopicCoverage {
            source_id: id.clone(),
            topic: t.into(),
            title: t.into(),
            covered_to: None,
            complete: false,
            checked_at: T[0].into(),
        };
        w.set_topic_coverage(&id, &[row("old"), row("keep")])
            .unwrap();
        w.set_topic_coverage(&id, &[row("keep")]).unwrap();
    }
    let r = Reader::open(&db.path).unwrap();
    let see = |s: &Scope| {
        r.topic_coverage(s)
            .unwrap()
            .into_iter()
            .map(|t| format!("{} {}", t.source_id, t.topic))
            .collect::<Vec<_>>()
    };
    assert_eq!(see(&Scope::SharedOnly), ["src:open keep"]);
    assert_eq!(see(&Scope::Project("p1".into())).len(), 2);
    assert_eq!(see(&Scope::Project("p2".into())), ["src:open keep"]);
}

#[test]
fn only_one_of_many_workers_gets_the_request_slot() {
    let db = db();
    drop(Writer::open(&db.path).unwrap());
    let won: usize = std::thread::scope(|s| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    let mut w = Writer::open(&db.path).unwrap();
                    usize::from(w.begin_request("p", T[0], T[1]).unwrap().is_none())
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(won, 1);
    let mut w = Writer::open(&db.path).unwrap();
    assert_eq!(
        w.begin_request("p", T[0], T[2]).unwrap().as_deref(),
        Some(T[1])
    );
    // Ölen sürecin tuttuğu kapı süresi dolunca açılır.
    assert_eq!(w.begin_request("p", T[1], T[2]).unwrap(), None);
    assert_eq!(w.begin_request("other", T[0], T[1]).unwrap(), None);

    w.block_provider("p", T[3], "http 429").unwrap();
    w.block_provider("p", T[2], "shorter").unwrap();
    assert_eq!(
        w.provider_block("p", T[2]).unwrap(),
        Some((T[3].into(), "http 429".into()))
    );
    assert_eq!(w.provider_block("p", T[3]).unwrap(), None);
}

#[test]
fn a_version_four_database_upgrades_without_touching_its_data() {
    let db = db();
    {
        let mut c = rusqlite::Connection::open(&db.path).unwrap();
        assert_eq!(migrate_up_to(&mut c, 4).unwrap(), [1, 2, 3, 4]);
        c.execute_batch(
            "INSERT INTO source (source_id, display_name, kind, license, attribution, visibility_scope, stale_after_secs, created_at)
             VALUES ('src:old', 'Old', 'git', 'x', 'x', 'shared', 7200, '2026-11-01T00:00:00Z');",
        )
        .unwrap();
    }
    assert!(Reader::open(&db.path).is_err(), "a reader never migrates");
    let mut w = Writer::open(&db.path).unwrap();
    let r = revision("old", "one", "One", "alpha text", T[0]);
    w.add_revision(&r).unwrap();
    let p = publish(&mut w, vec![pair(&r)], T[1]);
    let reader = Reader::open(&db.path).unwrap();
    assert_eq!(reader.members(p, &Scope::SharedOnly).unwrap().len(), 1);
    assert!(reader.topics_of(p, &r.work_id).unwrap().is_empty());
}
