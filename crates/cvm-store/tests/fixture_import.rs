mod common;
use common::*;
use cvm_core::catalog;
use cvm_core::fixtures::Corpus;
use cvm_core::search::{search as core_search, Scope};
use cvm_store::import::import_corpus;
use cvm_store::{Reader, StoreError, Writer};

fn imported() -> (Db, Corpus) {
    let db = db();
    let corpus = Corpus::load_embedded().unwrap();
    let mut w = Writer::open(&db.path).unwrap();
    import_corpus(&mut w, &corpus).unwrap();
    (db, corpus)
}

#[test]
fn the_m0_corpus_imports_through_the_real_ingestion_path() {
    let db = db();
    let corpus = Corpus::load_embedded().unwrap();
    let mut w = Writer::open(&db.path).unwrap();
    let report = import_corpus(&mut w, &corpus).unwrap();
    assert_eq!(report.sources, 3);
    assert_eq!(report.revisions_inserted, 6);
    assert_eq!(report.revisions_already_present, 0);
    assert_eq!(report.reviews_recorded, 3);
    assert_eq!(report.publications.len(), 2, "history + current");
    assert!(w.verify().unwrap().is_empty());

    let c = Reader::open(&db.path).unwrap().counts().unwrap();
    assert_eq!(
        (
            c.sources,
            c.works,
            c.revisions,
            c.published_revisions,
            c.publications
        ),
        (3, 5, 6, 6, 2)
    );
}

#[test]
fn importing_into_a_populated_store_is_refused() {
    let (db, corpus) = imported();
    let mut w = Writer::open(&db.path).unwrap();
    assert!(
        matches!(import_corpus(&mut w, &corpus), Err(StoreError::Invalid(m)) if m.contains("empty store"))
    );
}

#[test]
fn every_m0_gate_question_still_finds_its_works_in_the_top_5() {
    let (db, _corpus) = imported();
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    for topic in catalog::watch_topics().unwrap() {
        for q in &topic.questions {
            let found: Vec<_> = r
                .search(p.id, &Scope::SharedOnly, &q.text, 5)
                .unwrap()
                .into_iter()
                .map(|h| h.revision.work_id)
                .collect();
            for expected in &q.expected_work_ids {
                assert!(
                    found.contains(expected),
                    "{}: {expected} missing from {found:?}",
                    q.id
                );
            }
        }
    }
}

#[test]
fn store_and_m0_core_agree_on_who_can_see_what() {
    let (db, corpus) = imported();
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    for scope in [
        Scope::SharedOnly,
        Scope::Project("proj-alpha".into()),
        Scope::Project("proj-other".into()),
    ] {
        let mut from_store: Vec<String> = r
            .search(p.id, &scope, "compaction", 50)
            .unwrap()
            .into_iter()
            .map(|h| h.revision.work_id.to_string())
            .collect();
        let mut from_core: Vec<String> = core_search(&corpus, &scope, "compaction", 20)
            .results
            .into_iter()
            .map(|x| x.work_id.to_string())
            .collect();
        from_store.sort();
        from_core.sort();
        assert_eq!(from_store, from_core, "visible sets differ for {scope:?}");
    }
}

#[test]
fn the_private_note_is_only_visible_to_its_project() {
    let (db, _c) = imported();
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let private = |s: &Scope| {
        r.search(p.id, s, "confidential customer", 10)
            .unwrap()
            .len()
    };
    assert_eq!(private(&Scope::SharedOnly), 0);
    assert_eq!(private(&Scope::Project("proj-other".into())), 0);
    assert_eq!(private(&Scope::Project("proj-alpha".into())), 1);
}

#[test]
fn the_versioned_preprint_has_two_revisions_and_as_of_selects_the_right_one() {
    let (db, corpus) = imported();
    let r = Reader::open(&db.path).unwrap();
    let work = cvm_core::ids::WorkId::parse("work:arxiv-synthetic/2699.00001").unwrap();
    let hist = r.history(&work, &Scope::SharedOnly).unwrap();
    assert_eq!(hist.len(), 2);

    let current = corpus
        .items
        .iter()
        .find(|i| i.work_id == work && i.current)
        .unwrap();
    let old = corpus
        .items
        .iter()
        .find(|i| i.work_id == work && !i.current)
        .unwrap();

    let now = r.current_publication().unwrap().unwrap();
    let in_current: Vec<_> = r
        .members(now.id, &Scope::SharedOnly)
        .unwrap()
        .into_iter()
        .filter(|(w, _)| *w == work)
        .collect();
    assert_eq!(in_current[0].1, current.revision_id);

    let then = r
        .publication_as_of(old.dates.admitted_at.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_ne!(then.id, now.id);
    let in_then: Vec<_> = r
        .members(then.id, &Scope::SharedOnly)
        .unwrap()
        .into_iter()
        .filter(|(w, _)| *w == work)
        .collect();
    assert_eq!(in_then[0].1, old.revision_id);
}

#[test]
fn imported_review_state_and_dates_round_trip() {
    let (db, corpus) = imported();
    let r = Reader::open(&db.path).unwrap();
    for item in &corpus.items {
        let stored = r
            .revision(&item.revision_id, &Scope::Project("proj-alpha".into()))
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.review_state, item.review_state,
            "{}",
            item.revision_id
        );
        assert_eq!(stored.dates.published_at, item.dates.published_at);
        assert_eq!(stored.dates.source_updated_at, item.dates.source_updated_at);
        assert_eq!(stored.dates.discovered_at, item.dates.discovered_at);
        assert_eq!(stored.dates.admitted_at, item.dates.admitted_at);
        assert_eq!(
            stored.dates.reviewed_at, item.dates.reviewed_at,
            "{}",
            item.revision_id
        );
        assert_eq!(stored.locator, item.locator);
        assert_eq!(stored.content, item.content);
    }
}

#[test]
fn coverage_is_fresh_at_the_watermark_and_goes_stale_later() {
    let (db, corpus) = imported();
    let r = Reader::open(&db.path).unwrap();
    let at = |now: &str, s: &Scope| r.source_coverage(s, now).unwrap();
    let fresh = at(
        &corpus.published_watermark,
        &Scope::Project("proj-alpha".into()),
    );
    assert_eq!(fresh.len(), 3);
    assert!(fresh
        .iter()
        .all(|c| format!("{:?}", c.freshness) == "Fresh"));
    let later = at("2026-12-01T00:00:00Z", &Scope::SharedOnly);
    assert_eq!(
        later.len(),
        2,
        "private source not listed for the shared scope"
    );
    assert!(later
        .iter()
        .all(|c| format!("{:?}", c.freshness) == "Stale"));
}
