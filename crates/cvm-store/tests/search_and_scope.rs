mod common;
use common::*;
use cvm_core::envelope::Visibility;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};

/// Paylaşımlı kaynak + proje-özel kaynak; özel not, "marmoset" için en güçlü eşleşmedir.
fn two_scope_store() -> (Db, Writer, cvm_store::NewRevision, cvm_store::NewRevision) {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("alpha", Visibility::Shared))
        .unwrap();
    w.upsert_source(&source("vault", Visibility::Project("proj-a".into())))
        .unwrap();
    let public = revision(
        "alpha",
        "pub-1",
        "Primates overview",
        "marmoset notes and other monkeys",
        "2026-11-02T00:00:00Z",
    );
    let secret = revision(
        "vault",
        "sec-1",
        "Marmoset marmoset marmoset",
        "marmoset marmoset confidential",
        "2026-11-02T00:00:00Z",
    );
    w.add_revision(&public).unwrap();
    w.add_revision(&secret).unwrap();
    publish(
        &mut w,
        vec![pair(&public), pair(&secret)],
        "2026-11-03T00:00:00Z",
    );
    (db, w, public, secret)
}

fn names(hits: &[cvm_store::Hit]) -> Vec<String> {
    hits.iter()
        .map(|h| h.revision.work_id.to_string())
        .collect()
}

#[test]
fn private_evidence_is_invisible_outside_its_project_everywhere() {
    let (db, _w, public, secret) = two_scope_store();
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let shared = Scope::SharedOnly;
    let other = Scope::Project("proj-b".into());
    let mine = Scope::Project("proj-a".into());

    for scope in [&shared, &other] {
        assert_eq!(
            names(&r.search(p.id, scope, "marmoset", 10).unwrap()),
            vec!["work:alpha/pub-1"]
        );
        assert_eq!(r.members(p.id, scope).unwrap().len(), 1);
        assert!(r.revision(&secret.revision_id, scope).unwrap().is_none());
        assert!(r.history(&secret.work_id, scope).unwrap().is_empty());
        let cov = r.source_coverage(scope, "2026-11-03T00:00:00Z").unwrap();
        assert_eq!(cov.len(), 1, "the private source must not even be listed");
        assert_eq!(cov[0].source_id.as_str(), "src:alpha");
    }
    assert_eq!(r.search(p.id, &mine, "marmoset", 10).unwrap().len(), 2);
    assert_eq!(r.members(p.id, &mine).unwrap().len(), 2);
    assert!(r.revision(&secret.revision_id, &mine).unwrap().is_some());
    assert!(r.revision(&public.revision_id, &shared).unwrap().is_some());
}

#[test]
fn hidden_and_nonexistent_revisions_are_indistinguishable() {
    let (db, _w, _public, secret) = two_scope_store();
    let r = Reader::open(&db.path).unwrap();
    let ghost = cvm_core::ids::RevisionId::parse("rev:vault/ghost@0000000000000000").unwrap();
    assert_eq!(
        r.revision(&secret.revision_id, &Scope::SharedOnly).unwrap(),
        r.revision(&ghost, &Scope::SharedOnly).unwrap()
    );
}

#[test]
fn scope_is_applied_before_the_limit() {
    // Özel not sıralamada ilk gelir; LIMIT 1 ile paylaşımlı çağıran yine de görünür sonucu almalı.
    let (db, _w, _public, _secret) = two_scope_store();
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let mine = r
        .search(p.id, &Scope::Project("proj-a".into()), "marmoset", 1)
        .unwrap();
    assert_eq!(
        names(&mine),
        vec!["work:vault/sec-1"],
        "private note really is the top hit for its owner"
    );
    let shared = r.search(p.id, &Scope::SharedOnly, "marmoset", 1).unwrap();
    assert_eq!(
        names(&shared),
        vec!["work:alpha/pub-1"],
        "LIMIT must not be consumed by invisible rows"
    );
}

#[test]
fn hostile_queries_never_error_and_never_widen_the_result() {
    let (db, _w, _p, _s) = two_scope_store();
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let long_a = "a ".repeat(5000);
    let long_m = "marmoset ".repeat(500);
    for q in [
        "\"",
        "\"\"",
        "*",
        "marmoset*",
        "NEAR(marmoset monkeys)",
        "marmoset AND",
        "OR OR OR",
        "-marmoset",
        "title:marmoset",
        "body:confidential",
        "{title}: confidential",
        "(",
        ")))",
        "'; DROP TABLE source; --",
        "marmoset\u{0}",
        "İstanbul ÇÖĞŞ",
        long_a.as_str(),
        long_m.as_str(),
    ] {
        let hits = r
            .search(p.id, &Scope::SharedOnly, q, 10)
            .unwrap_or_else(|e| panic!("{q:?} errored: {e}"));
        assert!(
            hits.iter()
                .all(|h| h.revision.source_id.as_str() == "src:alpha"),
            "{q:?} leaked private evidence"
        );
    }
    assert!(
        r.counts().unwrap().sources == 2,
        "the injection attempt must not have changed anything"
    );
}

#[test]
fn empty_and_whitespace_queries_return_nothing() {
    let (db, _w, _p, _s) = two_scope_store();
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    for q in ["", "   ", "?!", "a"] {
        assert!(
            r.search(p.id, &Scope::SharedOnly, q, 10)
                .unwrap()
                .is_empty(),
            "{q:?}"
        );
    }
}

#[test]
fn title_matches_outrank_body_only_matches() {
    // IDF'nin anlamlı olması için yeterince belge: terim az belgede geçmeli.
    let mut docs: Vec<(String, String, String)> = (0..8)
        .map(|i| {
            (
                format!("filler-{i}"),
                format!("Filler {i}"),
                format!("unrelated words about topic number {i}"),
            )
        })
        .collect();
    docs.push((
        "body-only".into(),
        "Notes".into(),
        "we mention quokka once in passing".into(),
    ));
    docs.push((
        "in-title".into(),
        "Quokka handbook".into(),
        "a short body".into(),
    ));
    let refs: Vec<(&str, &str, &str)> = docs
        .iter()
        .map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str()))
        .collect();
    let (db, _w) = seeded(&refs);
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let hits = r.search(p.id, &Scope::SharedOnly, "quokka", 5).unwrap();
    assert_eq!(
        names(&hits),
        vec!["work:alpha/in-title", "work:alpha/body-only"]
    );
    assert!(hits[0].bm25 < hits[1].bm25, "bm25: smaller is better");
}

#[test]
fn ties_break_deterministically_on_work_id_and_limit_is_clamped() {
    let docs: Vec<(String, String, String)> = (0..6)
        .map(|i| {
            (
                format!("same-{i}"),
                "Same title".into(),
                "identical body text".into(),
            )
        })
        .collect();
    let refs: Vec<(&str, &str, &str)> = docs
        .iter()
        .map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str()))
        .collect();
    let (db, _w) = seeded(&refs);
    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let a = names(&r.search(p.id, &Scope::SharedOnly, "identical", 10).unwrap());
    let b = names(&r.search(p.id, &Scope::SharedOnly, "identical", 10).unwrap());
    assert_eq!(a, b);
    let mut sorted = a.clone();
    sorted.sort();
    assert_eq!(a, sorted, "equal scores order by work_id");
    assert_eq!(
        r.search(p.id, &Scope::SharedOnly, "identical", 0)
            .unwrap()
            .len(),
        1,
        "limit 0 clamps to 1"
    );
    assert_eq!(
        r.search(p.id, &Scope::SharedOnly, "identical", 10_000)
            .unwrap()
            .len(),
        6
    );
}
