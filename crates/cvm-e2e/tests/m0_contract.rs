//! M0'ın yanıt sözleşmesi (zarf + doğrulayıcı) ↔ M1 deposu ↔ M2'nin yayımladığı gerçek Git verisi.
//! "Sunucu, sözleşmeyi ihlal eden bir zarfı ASLA istemciye göndermez" kuralı, gerçek hattın çıktısı için sınanır.

mod common;
use common::*;
use cvm_core::catalog;
use cvm_core::envelope::{Freshness, Locator, ResponseEnvelope, ReviewState, Status};
use cvm_core::fixtures::Corpus;
use cvm_core::search::{search, Scope};
use cvm_core::validate::validate;
use cvm_store::import::import_corpus;
use cvm_store::Reader;

fn synced() -> Env {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
    });
    env.engine().run_once(&mut env.writer).unwrap();
    env
}

const QUESTIONS: [&str; 5] = [
    "context utilization coherence probe",
    "What was decided about the window limit in ADR 0019?",
    "Stage 62 probe outcome",
    "agent guide",
    "hypothesis 027",
];

#[test]
fn everything_the_git_pipeline_publishes_satisfies_the_m0_envelope_contract() {
    let env = synced();
    for q in QUESTIONS {
        let e = envelope_from_store(&env.db_path, &Scope::SharedOnly, q, 10, T0);
        assert_eq!(validate(&e), Vec::<String>::new(), "query `{q}`");
        assert_eq!(e.status, Status::Ok, "`{q}` must find something");
        assert_eq!(e.coverage.published_watermark, T0);
        assert!(e
            .coverage
            .sources
            .iter()
            .all(|s| s.freshness == Freshness::Fresh));
        for r in &e.results {
            assert!(matches!(r.citations[0].locator, Locator::Git { .. }));
            assert_eq!(
                r.review_state,
                ReviewState::Discovered,
                "nothing is reviewed until M5"
            );
        }
        // Sözleşme JSON olarak da kararlı: serileştir → ayrıştır → aynı zarf.
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<ResponseEnvelope>(&json).unwrap(), e);
    }
}

#[test]
fn the_validator_catches_real_tampering_so_the_positive_results_mean_something() {
    let env = synced();
    let good = envelope_from_store(
        &env.db_path,
        &Scope::SharedOnly,
        "context utilization coherence probe",
        10,
        T0,
    );
    assert!(validate(&good).is_empty() && !good.results.is_empty());

    let expect = |mut e: ResponseEnvelope, needle: &str, tamper: &dyn Fn(&mut ResponseEnvelope)| {
        tamper(&mut e);
        let errs = validate(&e);
        assert!(
            errs.iter().any(|m| m.contains(needle)),
            "expected `{needle}` in {errs:?}"
        );
    };
    expect(
        good.clone(),
        "commit must be a 40-char lowercase hex sha",
        &|e| {
            if let Locator::Git { commit, .. } = &mut e.results[0].citations[0].locator {
                *commit = "abc".into();
            }
        },
    );
    expect(good.clone(), "result without citations", &|e| {
        e.results[0].citations.clear()
    });
    expect(good.clone(), "empty license", &|e| {
        e.results[0].citations[0].license = " ".into()
    });
    expect(good.clone(), "empty attribution", &|e| {
        e.results[0].citations[0].attribution.clear()
    });
    expect(good.clone(), "reviewed result without reviewed_at", &|e| {
        e.results[0].review_state = ReviewState::Reviewed
    });
    expect(good.clone(), "invalid path", &|e| {
        if let Locator::Git { path, .. } = &mut e.results[0].citations[0].locator {
            *path = "../escape.md".into();
        }
    });
    expect(good.clone(), "does not belong", &|e| {
        let other = e.results[1].citations[0].revision_id.clone();
        e.results[0].citations[0].revision_id = other;
    });
    expect(good, "schema_version", &|e| {
        e.schema_version = "cvm.v0".into()
    });
}

/// Satır-hassas atıf, GERÇEK dosyadaki o satırı göstermeli. Stage bölümlerinde locator'ın satırları dosyaya göre mutlaktır,
/// M0'ın `best_line` sayısı ise içeriğe göre göreli: çeviri yanlışsa atıf komşu satıra (ya da başka bir bölüme) işaret eder.
#[test]
fn line_precise_citations_point_at_the_matching_line_of_the_real_file_including_section_works() {
    let env = synced();
    let mut section_checked = 0;
    let extra = [
        "probe outcome text",
        "baseline numbers",
        "Stage 61 baseline",
    ];
    for q in QUESTIONS.iter().chain(extra.iter()) {
        let e = envelope_from_store(&env.db_path, &Scope::SharedOnly, q, 10, T0);
        assert!(validate(&e).is_empty(), "`{q}`");
        for r in &e.results {
            let c = &r.citations[0];
            let Locator::Git {
                commit,
                path,
                line_start: Some(n),
                line_end: Some(m),
                ..
            } = &c.locator
            else {
                panic!("no line range")
            };
            assert_eq!(n, m, "a precise citation names one line");
            let file = env.remote.show(commit, path);
            let line = file
                .split('\n')
                .nth(*n as usize - 1)
                .unwrap_or_else(|| panic!("line {n} is past the end of {path}"));
            assert_eq!(
                line.trim().chars().take(240).collect::<String>(),
                r.snippet,
                "`{q}`: {} cites line {n} of {path}",
                r.work_id
            );

            // Bölüm work'lerinde satır, revision'ın kendi aralığının İÇİNDE olmalı.
            let stored = Reader::open(&env.db_path)
                .unwrap()
                .revision(&c.revision_id, &Scope::SharedOnly)
                .unwrap()
                .unwrap();
            if let Locator::Git {
                line_start: Some(a),
                line_end: Some(b),
                ..
            } = &stored.locator
            {
                assert!(
                    (a..=b).contains(&n),
                    "{}: line {n} is outside its section {a}..={b}",
                    r.work_id
                );
                section_checked += 1;
            }
        }
    }
    assert!(
        section_checked >= 3,
        "section works must actually be exercised (got {section_checked})"
    );
}

#[test]
fn a_cold_start_is_an_explicit_unavailable_envelope_not_an_empty_success() {
    let env = Env::new(); // hiç koşu yok → yayın yok
    let e = envelope_from_store(&env.db_path, &Scope::SharedOnly, "anything", 5, T0);
    assert_eq!(e.status, Status::Unavailable);
    assert!(e.results.is_empty() && !e.warnings.is_empty());
    assert!(validate(&e).is_empty());
}

#[test]
fn nothing_found_is_insufficient_evidence_not_unavailable() {
    let env = synced();
    let e = envelope_from_store(&env.db_path, &Scope::SharedOnly, "xylophone quasar", 5, T0);
    assert_eq!(e.status, Status::InsufficientEvidence);
    assert!(validate(&e).is_empty());
}

/// Fixture yalnızca M1 aktarıcısıyla yüklenir: depo destekli zarf, M0'ın referans aramasıyla aynı atıfları üretmeli.
#[test]
fn the_store_backed_envelope_matches_the_m0_reference_search_citation_for_citation() {
    let corpus = Corpus::load_embedded().unwrap();
    let lab = {
        let mut lab = Lab::new();
        import_corpus(&mut lab.writer, &corpus).unwrap();
        lab
    };
    let now = &corpus.published_watermark;
    let mut compared = 0;
    for scope in [Scope::SharedOnly, scope_alpha()] {
        for topic in catalog::watch_topics().unwrap() {
            for q in &topic.questions {
                let reference = search(&corpus, &scope, &q.text, 20);
                let stored = envelope_from_store(&lab.db_path, &scope, &q.text, 20, now);
                assert!(
                    validate(&reference).is_empty() && validate(&stored).is_empty(),
                    "{}",
                    q.id
                );

                for expected in &q.expected_work_ids {
                    for (name, env) in [("reference", &reference), ("store", &stored)] {
                        assert!(
                            env.results.iter().any(|r| &r.work_id == expected),
                            "{}: {expected} missing from the {name} envelope",
                            q.id
                        );
                    }
                }
                // Her iki zarfta da bulunan work'ler için atıf (kimlikler, locator, lisans, atıf, tarihler) BİREBİR aynı.
                for r in &reference.results {
                    if let Some(s) = stored.results.iter().find(|s| s.work_id == r.work_id) {
                        assert_eq!(
                            s.citations, r.citations,
                            "{}: citations differ for {}",
                            q.id, r.work_id
                        );
                        assert_eq!(s.kind, r.kind);
                        assert_eq!(s.review_state, r.review_state);
                        compared += 1;
                    }
                }
                // Kapsam sızıntısı yok: paylaşımlı çağıran özel kaynağı iki zarfta da görmez.
                if scope == Scope::SharedOnly {
                    for env in [&reference, &stored] {
                        assert!(env
                            .results
                            .iter()
                            .all(|r| !r.work_id.as_str().contains("proj-alpha-private")));
                        assert!(env
                            .coverage
                            .sources
                            .iter()
                            .all(|s| s.source_id.as_str() != "src:proj-alpha-private"));
                    }
                }
            }
        }
    }
    assert!(
        compared >= 9,
        "the comparison must actually compare something (got {compared})"
    );
}
