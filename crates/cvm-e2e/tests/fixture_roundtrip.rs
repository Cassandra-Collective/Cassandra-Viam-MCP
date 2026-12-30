//! M0 fixture'ı  ↔  gerçek Git  ↔  M1 deposu  ↔  M2 senkronizasyonu.
//!
//! Anahtar fikir: revision kimliği İÇERİKTEN türetilir. Aynı metin M0 fixture'ında da, M2'nin okuduğu bir Git
//! deposunda da bulunuyorsa üç katman AYNI kimliği üretmelidir; yoksa katmanlar birbirinden habersiz demektir.

mod common;
use common::*;
use cvm_core::catalog;
use cvm_core::envelope::Locator;
use cvm_core::fixtures::Corpus;
use cvm_core::search::Scope;
use cvm_store::import::import_corpus;
use cvm_sync::RunStatus;

const CASS: &str = "src:cassandra-synthetic";
const PRIV: &str = "src:proj-alpha-private";

struct World {
    lab: Lab,
    corpus: Corpus,
    cass: Remote,
    private: Remote,
}

/// Dış (arXiv) veri M1 aktarıcısıyla; iç Cassandra ve özel not gerçek Git depolarından M2 ile gelir.
fn build() -> World {
    let corpus = Corpus::load_embedded().unwrap();
    let mut lab = Lab::new();
    import_corpus(&mut lab.writer, &corpus_only("src:arxiv-synthetic")).unwrap();

    let cass = Remote::new();
    assert_eq!(
        write_fixture_files(&cass, &corpus, CASS),
        3,
        "hypothesis, stage and ADR"
    );
    let private = Remote::new();
    assert_eq!(write_fixture_files(&private, &corpus, PRIV), 1);

    let rep = lab
        .engine(
            synthetic_cassandra_config(cass.path(), &lab.mirror("cass")),
            "w-cass",
        )
        .run_once(&mut lab.writer)
        .unwrap();
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert_eq!((rep.works_mapped, rep.revisions_added), (3, 3));
    let rep = lab
        .engine(
            synthetic_private_config(private.path(), &lab.mirror("priv")),
            "w-priv",
        )
        .run_once(&mut lab.writer)
        .unwrap();
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    World {
        lab,
        corpus,
        cass,
        private,
    }
}

#[test]
fn git_built_content_gets_the_same_revision_ids_as_the_m0_fixture() {
    let w = build();
    let r = w.lab.reader();
    let git_backed: Vec<_> = w
        .corpus
        .items
        .iter()
        .filter(|i| matches!(i.locator, Locator::Git { .. }) && i.current)
        .collect();
    assert_eq!(git_backed.len(), 4);
    for item in git_backed {
        let stored = r
            .revision(&item.revision_id, &scope_alpha())
            .unwrap()
            .unwrap_or_else(|| {
                panic!(
                    "{} was not produced by the sync under the SAME revision id",
                    item.revision_id
                )
            });
        assert_eq!(stored.work_id, item.work_id);
        assert_eq!(stored.kind, item.kind);
        assert_eq!(
            stored.content, item.content,
            "{} content differs",
            item.work_id
        );
        // Aynı yol, ama sahte commit yerine gerçek depodaki commit.
        let (
            Locator::Git {
                path: fixture_path,
                commit: fixture_commit,
                ..
            },
            Locator::Git { path, commit, .. },
        ) = (&item.locator, &stored.locator)
        else {
            panic!("not git locators")
        };
        assert_eq!(path, fixture_path);
        assert_ne!(
            commit, fixture_commit,
            "the fixture's placeholder commit must not survive"
        );
        let remote = if item.source_id.as_str() == CASS {
            &w.cass
        } else {
            &w.private
        };
        assert_eq!(commit, &remote.head());
        assert_citation_resolves(remote, &stored.locator, &stored.content);
    }
}

#[test]
fn every_m0_gate_question_is_answered_from_the_combined_store() {
    let w = build();
    let r = w.lab.reader();
    let p = r.current_publication().unwrap().unwrap();
    let mut seen = 0;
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
            seen += 1;
        }
    }
    assert_eq!(
        seen, 3,
        "cc-1 (hypothesis), cc-2 (ADR), cc-3 (internal stage + external preprint)"
    );
}

#[test]
fn the_internal_to_external_question_spans_git_synced_and_importer_provided_sources() {
    let w = build();
    let r = w.lab.reader();
    let p = r.current_publication().unwrap().unwrap();
    let hits = r
        .search(
            p.id,
            &Scope::SharedOnly,
            "Does the compaction preprint support the internal Stage 62 result?",
            5,
        )
        .unwrap();
    let by_source: std::collections::BTreeSet<String> = hits
        .iter()
        .map(|h| h.revision.source_id.to_string())
        .collect();
    assert!(
        by_source.contains(CASS) && by_source.contains("src:arxiv-synthetic"),
        "{by_source:?}"
    );
    // Aynı sonuç kümesinde: Git konumlu iç kanıt ve harici konumlu preprint; ikisi de atıf taşır.
    assert!(hits
        .iter()
        .any(|h| matches!(h.revision.locator, Locator::Git { .. })));
    assert!(hits
        .iter()
        .any(|h| matches!(h.revision.locator, Locator::External { .. })));
}

#[test]
fn private_evidence_stays_private_across_all_three_layers() {
    let w = build();
    let r = w.lab.reader();
    let p = r.current_publication().unwrap().unwrap();
    let q = "private evaluation customer dataset confidential";
    let names = |s: &Scope| {
        r.search(p.id, s, q, 10)
            .unwrap()
            .into_iter()
            .map(|h| h.revision.work_id.to_string())
            .collect::<Vec<_>>()
    };
    assert!(!names(&Scope::SharedOnly)
        .iter()
        .any(|n| n.contains("proj-alpha-private")));
    assert!(!names(&Scope::Project("proj-other".into()))
        .iter()
        .any(|n| n.contains("proj-alpha-private")));
    assert!(names(&scope_alpha())
        .iter()
        .any(|n| n == "work:proj-alpha-private/note-001"));
    // Kaynak kapsaması: özel kaynak paylaşımlı çağırana listelenmez.
    let cov = r
        .source_coverage(&Scope::SharedOnly, "2026-11-08T10:30:00Z")
        .unwrap();
    assert!(cov.iter().all(|c| c.source_id.as_str() != PRIV));
    assert!(r
        .source_coverage(&scope_alpha(), "2026-11-08T10:30:00Z")
        .unwrap()
        .iter()
        .any(|c| c.source_id.as_str() == PRIV));
}

/// Fixture M1 aktarıcısıyla yüklenmiş; ARDINDAN aynı içerik gerçek Git'ten senkronize edilir.
#[test]
fn syncing_git_content_identical_to_an_imported_fixture_adds_no_revisions_only_real_locations() {
    let corpus = Corpus::load_embedded().unwrap();
    let mut lab = Lab::new();
    import_corpus(&mut lab.writer, &corpus).unwrap();
    let before = lab.reader();
    let src = |s: &str| cvm_core::ids::SourceId::parse(s).unwrap();
    let members_of = |r: &cvm_store::Reader, s: &str| {
        let mut w = Writer2::of(r);
        w.members(&src(s))
    };
    let (arx_before, priv_before) = (
        members_of(&before, "src:arxiv-synthetic"),
        members_of(&before, PRIV),
    );
    let pubs_before = before.publication_count().unwrap();
    let import_pub = before.current_publication().unwrap().unwrap();
    drop(before);

    let cass = Remote::new();
    write_fixture_files(&cass, &corpus, CASS);
    let rep = lab
        .engine(
            synthetic_cassandra_config(cass.path(), &lab.mirror("cass")),
            "w",
        )
        .run_once(&mut lab.writer)
        .unwrap();

    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert_eq!(
        rep.revisions_added, 0,
        "content-addressed: the fixture already holds these exact revisions"
    );
    assert_eq!(
        rep.locations_updated, 3,
        "…but their location is now the real commit"
    );
    assert_eq!(rep.works_retired, 0);

    let r = lab.reader();
    assert_eq!(r.publication_count().unwrap(), pubs_before + 1);
    // Diğer kaynakların üyeliği DOKUNULMAMIŞ.
    assert_eq!(members_of(&r, "src:arxiv-synthetic"), arx_before);
    assert_eq!(members_of(&r, PRIV), priv_before);
    // Cassandra work'leri aynı revision kimlikleriyle duruyor.
    for item in corpus
        .items
        .iter()
        .filter(|i| i.source_id.as_str() == CASS && i.current)
    {
        assert!(members_of(&r, CASS).contains(&(item.work_id.clone(), item.revision_id.clone())));
        let now = r
            .revision(&item.revision_id, &Scope::SharedOnly)
            .unwrap()
            .unwrap();
        let Locator::Git { commit, .. } = &now.locator else {
            panic!()
        };
        assert_eq!(commit, &cass.head());
    }
    // Eski yayın (aktarım anı) hâlâ sahte commit'i gösterir; şimdiki yayın gerçeğini.
    let old = r
        .search(
            import_pub.id,
            &Scope::SharedOnly,
            "hypothesis 027 compaction",
            5,
        )
        .unwrap();
    let Locator::Git {
        commit: old_commit, ..
    } = &old
        .iter()
        .find(|h| h.revision.work_id.as_str().ends_with("hypothesis-027"))
        .unwrap()
        .revision
        .locator
    else {
        panic!()
    };
    assert_eq!(old_commit, "0123456789abcdef0123456789abcdef01234567");
    assert!(lab.writer.verify().unwrap().is_empty());
}

/// Küçük salt-okunur yardımcı: bir kaynağın güncel üyeliği (Writer olmadan, Reader üzerinden).
struct Writer2<'a>(&'a cvm_store::Reader);
impl<'a> Writer2<'a> {
    fn of(r: &'a cvm_store::Reader) -> Self {
        Writer2(r)
    }
    fn members(
        &mut self,
        source: &cvm_core::ids::SourceId,
    ) -> Vec<(cvm_core::ids::WorkId, cvm_core::ids::RevisionId)> {
        let p = self.0.current_publication().unwrap().unwrap();
        let all = self
            .0
            .members(p.id, &Scope::Project("proj-alpha".into()))
            .unwrap();
        all.into_iter()
            .filter(|(w, _)| w.source_slug() == source.slug())
            .collect()
    }
}
