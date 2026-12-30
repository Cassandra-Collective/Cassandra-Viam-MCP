//! Bilinen açık: FTS5 sıralama istatistikleri kapsamlar arası paylaşılır.
//! Karar kaydı: docs/decisions/0001-fts-ranking-and-scope-isolation.md (M7'de kapatılır).
//!
//! İstenen özellik: paylaşımlı kapsamdaki bir çağıranın gördüğü sıralama, proje-özel belgelerin
//! varlığından bağımsız olmalıdır. Bugün bu geçmez; M7 kabul testi olarak `#[ignore]` ile durur.
//! Çalıştırmak için: `cargo test -p cvm-store --test scope_isolation -- --ignored`

mod common;
use common::*;
use cvm_core::envelope::Visibility;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};

/// Paylaşımlı çağıranın "rareterm otherterm" için gördüğü work sırası.
/// `private_docs` kadar proje-özel belge de depoda bulunur ve "rareterm" içerir.
fn shared_order(private_docs: usize) -> Vec<String> {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("alpha", Visibility::Shared))
        .unwrap();
    w.upsert_source(&source("vault", Visibility::Project("proj-a".into())))
        .unwrap();

    let mut set = Vec::new();
    let mut add = |w: &mut Writer, src: &str, doc: &str, body: &str| {
        let r = revision(src, doc, "Note", body, "2026-11-02T00:00:00Z");
        w.add_revision(&r).unwrap();
        set.push(pair(&r));
    };
    add(&mut w, "alpha", "s1", "rareterm");
    add(&mut w, "alpha", "s2", "otherterm");
    for i in 0..6 {
        add(
            &mut w,
            "alpha",
            &format!("filler-{i}"),
            &format!("unrelated filler number {i}"),
        );
    }
    for i in 0..private_docs {
        add(&mut w, "vault", &format!("p{i}"), "rareterm confidential");
    }
    publish(&mut w, set, "2026-11-03T00:00:00Z");

    let r = Reader::open(&db.path).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    r.search(p.id, &Scope::SharedOnly, "rareterm otherterm", 10)
        .unwrap()
        .into_iter()
        .map(|h| h.revision.work_id.to_string())
        .collect()
}

#[test]
fn the_comparison_itself_is_sound_without_private_docs() {
    // Kontrol: özel belge yokken sıra deterministiktir (iki terim eşit IDF → work_id sırası).
    assert_eq!(shared_order(0), vec!["work:alpha/s1", "work:alpha/s2"]);
    assert_eq!(shared_order(0), shared_order(0));
}

#[test]
#[ignore = "known gap, closes in M7: docs/decisions/0001-fts-ranking-and-scope-isolation.md"]
fn shared_ranking_is_independent_of_private_documents() {
    assert_eq!(
        shared_order(0),
        shared_order(3),
        "private documents changed what a shared-scope caller sees"
    );
}
