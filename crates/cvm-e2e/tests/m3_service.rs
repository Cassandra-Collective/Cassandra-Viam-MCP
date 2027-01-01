//! M3 sorgu servisi, GERÇEK hattın ürettiği depoya karşı: Git deposu → senkronizasyon → yayın → araç cevabı.
//! Birim testlerinin göremediği şeyler sınanır: arada yenileme olunca cursor, silinen kayıt, `as_of`, kapsam, replay.

mod common;
use common::*;

use cvm_core::envelope::{Freshness, Locator, ReviewState, Status, WorkKind};
use cvm_core::fixtures::Corpus;
use cvm_core::ids::{RevisionId, WorkId};
use cvm_core::search::Scope;
use cvm_query::{
    Direction, ErrorCode, EvidenceCitation, ItemRequest, ItemResponse, PublicationStatus,
    QueryError, Relationship, ScopeFilter, SearchRequest, SearchResponse, Service, StatusRequest,
};
use cvm_store::import::import_corpus;
use cvm_store::Writer;
use cvm_sync::time::Clock;
use cvm_sync::RunStatus;

const H027: &str = "work:cassandra/hypothesis-027";
const S62: &str = "work:cassandra/stage-62";
const A19: &str = "work:cassandra/adr-0019";
const H027_PATH: &str = "docs/hypotheses/027-context-utilization.md";

fn synced() -> Env {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
    });
    sync(&mut env);
    env
}

fn sync(env: &mut Env) {
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert!(!matches!(rep.status, RunStatus::Failed(_)), "{rep:?}");
}

/// Bir saat sonra, verilen değişiklikle yeni bir commit ve senkronizasyon.
fn change(env: &mut Env, f: impl FnOnce(&Remote)) {
    env.advance(3600);
    f(&env.remote);
    env.remote.commit("change");
    sync(env);
}

fn service(env: &Env) -> Service {
    Service::open(&env.db_path, Scope::SharedOnly)
        .unwrap()
        .at(env.clock.now())
}

fn query(q: &str) -> SearchRequest {
    SearchRequest {
        query: q.into(),
        ..Default::default()
    }
}

fn get(s: &Service, id: &str, as_of: Option<&str>) -> ItemResponse {
    s.item(&ItemRequest {
        item_id: id.into(),
        as_of: as_of.map(Into::into),
        ..Default::default()
    })
    .unwrap()
}

fn code<T: std::fmt::Debug>(r: Result<T, QueryError>) -> ErrorCode {
    let e = r.expect_err("expected an error");
    e.code()
        .unwrap_or_else(|| panic!("expected a correctable error, got {e}"))
}

fn ids(r: &SearchResponse) -> Vec<String> {
    r.results.iter().map(|x| x.work_id.to_string()).collect()
}

fn link<'a>(r: &'a ItemResponse, id: &str, d: Direction) -> &'a Relationship {
    r.relationships
        .iter()
        .find(|l| l.work_id.as_str() == id && l.direction == d)
        .unwrap_or_else(|| panic!("no {d:?} link to {id}: {:#?}", r.relationships))
}

/// Atıfın gösterdiği satırlar, verilen COMMIT'teki dosyadan okunur (atıfın kendi commit'inden değil).
fn read_at(remote: &Remote, commit: &str, c: &EvidenceCitation) -> String {
    let Locator::Git {
        path,
        line_start,
        line_end,
        ..
    } = &c.locator
    else {
        panic!("not a git locator")
    };
    let file = remote.show(commit, path);
    match (line_start, line_end) {
        (Some(a), Some(b)) => file
            .split('\n')
            .skip(*a as usize - 1)
            .take((b - a + 1) as usize)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => file,
    }
}

// ---- çıkış kriteri --------------------------------------------------------------------------------------

/// R1 / M3 çıkış kriteri: pilot mühendis soruyu sorar, hipotezi bulur, sonucuna ve karara bağlantılardan gider; her
/// adımdaki atıf TEK bir sabit commit'te çözülür ve bu, depo ilerledikten sonra da aynen tekrarlanabilir.
#[test]
fn r1_a_pilot_follows_hypothesis_to_stage_to_adr_with_citations_from_one_pinned_commit() {
    let mut env = synced();
    let pinned_commit = env.remote.head();

    let walk = |env: &Env, as_of: Option<&str>| {
        let s = service(env);
        let found = s
            .search(&SearchRequest {
                as_of: as_of.map(Into::into),
                ..query("What is hypothesis 027 about context utilization?")
            })
            .unwrap();
        assert_eq!(found.results[0].work_id.as_str(), H027);
        let as_of = found.as_of.clone().unwrap();

        let hypothesis = get(&s, H027, Some(&as_of));
        let to_stage = link(&hypothesis, S62, Direction::Outgoing).clone();
        assert_eq!(to_stage.evidence.matched_text, "Stage 62");
        let stage = get(&s, to_stage.work_id.as_str(), Some(&as_of));
        link(&stage, H027, Direction::Incoming);
        let to_adr = link(&hypothesis, A19, Direction::Outgoing).clone();
        let adr = get(&s, to_adr.work_id.as_str(), Some(&as_of));

        let mut read = Vec::new();
        for r in [&hypothesis, &stage, &adr] {
            assert_eq!(r.snapshot_id, found.snapshot_id.clone().unwrap());
            assert_eq!(
                r.snapshot.sources[0].source_version.as_deref(),
                Some(pinned_commit.as_str()),
                "the snapshot names the full commit it was read from"
            );
            let text = read_at(&env.remote, &pinned_commit, &r.item.citation);
            assert_eq!(text.trim_end(), r.item.content.trim_end());
            assert!(!r.item.content_truncated);
            read.push((r.item.revision_id.clone(), r.item.citation.clone()));
        }
        for l in [&to_stage, &to_adr] {
            let line = read_at(&env.remote, &pinned_commit, &l.evidence.citation);
            assert!(line.contains(&l.evidence.matched_text), "{line}");
        }
        read
    };

    let as_of = env.clock.now();
    let first = walk(&env, None);
    assert!(first[1].1.uri.contains(&format!(
        "/blob/{pinned_commit}/experiments/tiny_language_lab/RESULTS.md?plain=1#L8-L9"
    )));

    // Depo ilerler: hipotez taşınır ve düzenlenir, stage kayar, ADR silinir.
    change(&mut env, |r| {
        r.mv(H027_PATH, "docs/hypotheses/027-moved.md");
        r.write(
            "docs/hypotheses/027-moved.md",
            "# Hypothesis 027\n\nRewritten.\n",
        );
        r.write(
            "experiments/tiny_language_lab/RESULTS.md",
            &format!("# Results\n\nNew intro.\n{RESULTS_V1}"),
        );
        r.remove("docs/decisions/0019-window-limit.md");
    });
    assert_eq!(
        walk(&env, Some(&as_of)),
        first,
        "the pinned walk is unchanged"
    );
}

/// R3: yaş ve kaynak boşluğu görünür; eski ama son bilinen sonuç hâlâ okunur.
#[test]
fn r3_age_and_source_gaps_are_visible_in_every_answer() {
    let env = synced();
    let fresh = service(&env).search(&query("coherence")).unwrap();
    assert_eq!(fresh.status, Status::Ok);
    assert_eq!(fresh.coverage.sources[0].freshness, Freshness::Fresh);

    env.advance(2 * 3600 + 1); // Git eşiği 2 saat
    let s = service(&env);
    let stale = s.search(&query("coherence")).unwrap();
    assert_eq!(stale.status, Status::Stale);
    assert_eq!(
        ids(&stale),
        ids(&fresh),
        "the last known answer stays readable"
    );
    assert!(stale
        .warnings
        .iter()
        .any(|w| w.contains("src:cassandra is stale")));
    assert_eq!(
        stale.coverage.sources[0].last_successful_refresh.as_deref(),
        Some(T0)
    );
    assert_eq!(get(&s, H027, None).status, Status::Stale);
    let st = s.source_status(&StatusRequest::default()).unwrap();
    assert_eq!(st.status, Status::Stale);
    assert_eq!(st.sources[0].freshness, Freshness::Stale);

    // Geçmiş okuma bugünkü bayatlığı değil, yayına kaydedilen kapsamı bildirir.
    let past = s
        .search(&SearchRequest {
            as_of: Some(T0.into()),
            ..query("coherence")
        })
        .unwrap();
    assert_eq!(past.status, Status::Ok);
    assert_eq!(past.coverage.sources[0].freshness, Freshness::Fresh);
}

#[test]
fn a_failed_refresh_is_reported_without_leaking_the_error_text() {
    let mut env = synced();
    env.advance(600);
    let mut cfg = env.config(100, 100_000, "shared");
    cfg.git.remote = toml_path(&env.dir.path().join("secret-missing-remote"));
    let rep = env
        .engine_with(cfg, "worker-1")
        .run_once(&mut env.writer)
        .unwrap();
    assert!(matches!(rep.status, RunStatus::Failed(_)), "{rep:?}");

    let s = service(&env);
    let st = s.source_status(&StatusRequest::default()).unwrap();
    let src = &st.sources[0];
    assert_eq!(src.consecutive_failures, 1);
    assert_eq!(
        src.last_attempt_outcome,
        Some(cvm_query::AttemptOutcome::Failed)
    );
    assert_eq!(
        src.freshness,
        Freshness::Fresh,
        "judged by the last SUCCESS"
    );
    let found = s.search(&query("coherence")).unwrap();
    assert!(!found.results.is_empty());
    assert!(found.warnings.iter().any(|w| w.contains("latest refresh")));
    for json in [
        serde_json::to_string(&st).unwrap(),
        serde_json::to_string(&found).unwrap(),
    ] {
        assert!(!json.contains("secret-missing-remote"), "{json}");
    }
}

#[test]
fn a_truncated_scan_makes_answers_partial() {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
    });
    let cfg = env.config(2, 100_000, "shared"); // 4 dosyadan 2'si
    let rep = env
        .engine_with(cfg, "worker-1")
        .run_once(&mut env.writer)
        .unwrap();
    assert_eq!(rep.status, RunStatus::Partial);
    let r = service(&env).search(&query("coherence")).unwrap();
    assert_eq!(r.status, Status::Partial);
    assert_eq!(r.snapshot.unwrap().sources[0].complete, Some(false));
    assert!(r
        .warnings
        .iter()
        .any(|w| w.contains("items may be missing")));
}

#[test]
fn before_the_first_publication_every_tool_says_so() {
    let env = Env::new();
    let s = service(&env);
    let r = s.search(&query("anything")).unwrap();
    assert_eq!(r.status, Status::Unavailable);
    assert!(r.results.is_empty() && r.snapshot_id.is_none() && !r.warnings.is_empty());
    let item = s.item(&ItemRequest {
        item_id: H027.into(),
        ..Default::default()
    });
    assert_eq!(code(item), ErrorCode::NoSnapshot);
    let st = s.source_status(&StatusRequest::default()).unwrap();
    assert_eq!(st.status, Status::Unavailable);
}

#[test]
fn nothing_found_is_insufficient_evidence() {
    let r = service(&synced())
        .search(&query("xylophone quasar"))
        .unwrap();
    assert_eq!(r.status, Status::InsufficientEvidence);
    assert!(r
        .warnings
        .iter()
        .any(|w| w.contains("no matching evidence")));
}

// ---- cursor -----------------------------------------------------------------------------------------------

fn many_notes() -> Env {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
        for i in 100..123 {
            let body = "probe ".repeat(1 + (i * 7) % 5);
            r.write(
                &format!("docs/hypotheses/{i}-note.md"),
                &format!("# Hypothesis {i}\n\n{body}\n{}", "filler ".repeat(i % 11)),
            );
        }
        r.commit("notes");
    });
    sync(&mut env);
    env
}

/// Bütün sayfalar; `between` her sayfadan sonra çalışır.
fn all_pages(
    env: &mut Env,
    mut req: SearchRequest,
    mut between: impl FnMut(&mut Env),
) -> Vec<String> {
    let mut out = Vec::new();
    for _ in 0..50 {
        let r = service(env).search(&req).unwrap();
        out.extend(ids(&r));
        let Some(c) = r.next_cursor else { return out };
        req.cursor = Some(c);
        between(env);
    }
    panic!("pagination does not end")
}

#[test]
fn pages_neither_repeat_nor_skip_even_when_every_page_is_followed_by_a_refresh() {
    let mut env = many_notes();
    let req = SearchRequest {
        limit: Some(4),
        ..query("probe filler hypothesis")
    };
    let quiet = all_pages(&mut env, req.clone(), |_| {});
    assert!(quiet.len() > 20, "{}", quiet.len());
    let unique: std::collections::BTreeSet<_> = quiet.iter().collect();
    assert_eq!(unique.len(), quiet.len());

    // Her yenileme terim istatistiklerini değiştirir, bir kaydı siler ve yenisini ekler.
    let mut n = 0;
    let busy = all_pages(&mut env, req.clone(), |env| {
        n += 1;
        change(env, |r| {
            r.remove(&format!("docs/hypotheses/{}-note.md", 99 + n));
            r.write(
                &format!("docs/hypotheses/{}-new.md", 200 + n),
                &format!(
                    "# Hypothesis {}\n\n{}\n",
                    200 + n,
                    "filler probe ".repeat(40)
                ),
            );
        });
    });
    assert!(n >= 5, "refreshes must really interleave ({n})");
    assert_eq!(busy, quiet, "the cursor stays on its own snapshot");

    // Yeni bir arama ise yeni yayını görür.
    let now = all_pages(&mut env, req, |_| {});
    assert_ne!(now, quiet);
}

#[test]
fn a_cursor_says_when_its_snapshot_is_no_longer_current() {
    let mut env = many_notes();
    let first = service(&env).search(&query("probe")).unwrap();
    change(&mut env, |r| r.write("AGENT.md", "# Agent guide\n\nnew\n"));
    let second = service(&env)
        .search(&SearchRequest {
            cursor: first.next_cursor.clone(),
            ..query("probe")
        })
        .unwrap();
    assert_eq!(second.snapshot_id, first.snapshot_id);
    assert!(!second.snapshot.unwrap().is_current);
    assert!(second
        .warnings
        .iter()
        .any(|w| w.contains("not the current one")));
}

#[test]
fn a_cursor_only_works_for_the_request_scope_and_store_it_was_issued_for() {
    let env = many_notes();
    let s = service(&env);
    let base = query("probe");
    let cursor = s.search(&base).unwrap().next_cursor;
    assert!(cursor.is_some());
    let with = |r: SearchRequest| SearchRequest {
        cursor: cursor.clone(),
        ..r
    };
    // Kontrol: aynı istek, farklı sayfa boyu → geçerli.
    assert!(s
        .search(&with(SearchRequest {
            limit: Some(3),
            ..base.clone()
        }))
        .is_ok());

    for other in [
        query("probe filler"),
        SearchRequest {
            kinds: Some(vec![WorkKind::Hypothesis]),
            ..base.clone()
        },
        SearchRequest {
            source_id: Some("src:cassandra".into()),
            ..base.clone()
        },
        SearchRequest {
            scope: Some(ScopeFilter::Shared),
            ..base.clone()
        },
        SearchRequest {
            as_of: Some(T0.into()),
            ..base.clone()
        },
    ] {
        assert_eq!(code(s.search(&with(other))), ErrorCode::InvalidCursor);
    }
    let project = Service::open(&env.db_path, Scope::Project("p".into())).unwrap();
    assert_eq!(
        code(project.search(&with(base.clone()))),
        ErrorCode::InvalidCursor,
        "another authorization scope"
    );
    let mut broken = with(base.clone());
    broken.cursor = broken.cursor.map(|c| format!("0{c}"));
    assert_eq!(code(s.search(&broken)), ErrorCode::InvalidCursor);

    // Veritabanı yeniden kurulmuş: aynı numaralı yayın başka bir yayındır.
    let mut rebuilt = Env::with(|r| {
        seed_cassandra_like(r);
    });
    rebuilt.advance(60);
    sync(&mut rebuilt);
    assert_eq!(
        code(service(&rebuilt).search(&with(base.clone()))),
        ErrorCode::SnapshotUnavailable
    );
    assert_eq!(
        code(service(&Env::new()).search(&with(base))),
        ErrorCode::SnapshotUnavailable,
        "an empty store"
    );
}

// ---- as_of, sürümler, silme --------------------------------------------------------------------------------

#[test]
fn as_of_reads_the_old_revision_at_its_old_path() {
    let mut env = synced();
    change(&mut env, |r| {
        r.mv(H027_PATH, "docs/hypotheses/027-moved.md");
        r.write(
            "docs/hypotheses/027-moved.md",
            "# Hypothesis 027\n\nQuantum rewrite.\n",
        );
    });
    let s = service(&env);
    let at = |t: &str, q: &str| {
        s.search(&SearchRequest {
            as_of: Some(t.into()),
            ..query(q)
        })
    };
    // Aradaki her an bir önceki yayını görür.
    for t in [T0, "2026-11-08T10:59:59Z"] {
        assert!(ids(&at(t, "utilization").unwrap()).contains(&H027.to_owned()));
        assert_eq!(
            at(t, "quantum").unwrap().status,
            Status::InsufficientEvidence
        );
    }
    let after = at("2026-11-08T11:00:00Z", "quantum").unwrap();
    assert_eq!(ids(&after), [H027]);

    let old = get(&s, H027, Some(T0));
    assert_eq!(path_of(&old.item.citation.locator), H027_PATH);
    assert_eq!(old.item.publication_status, PublicationStatus::Current);
    assert_eq!(old.revisions.len(), 1, "later revisions did not exist yet");
    assert_eq!(old.as_of, T0);

    let new = get(&s, H027, None);
    assert_eq!(new.revisions.len(), 2);
    let previous = &new.revisions[1];
    assert_eq!(previous.publication_status, PublicationStatus::Superseded);
    let exact = s
        .item(&ItemRequest {
            item_id: H027.into(),
            revision_id: Some(previous.revision_id.to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(exact.item.publication_status, PublicationStatus::Superseded);
    assert_eq!(exact.item.content, old.item.content);
    assert_eq!(exact.item.citation, old.item.citation);
    assert!(exact
        .warnings
        .iter()
        .any(|w| w.contains(new.item.revision_id.as_str())));
    link(&exact, S62, Direction::Outgoing);
}

#[test]
fn as_of_outside_the_retained_window_is_an_explicit_error() {
    let env = synced();
    let s = service(&env);
    let search = |t: &str| {
        s.search(&SearchRequest {
            as_of: Some(t.into()),
            ..query("coherence")
        })
    };
    let e = search("2026-11-08T09:59:59Z").unwrap_err();
    assert_eq!(e.code(), Some(ErrorCode::AsOfOutOfRange));
    assert!(e.to_string().contains(T0), "names the oldest one: {e}");
    for t in ["2026-02-30T00:00:00Z", "2026-11-08", "yesterday", ""] {
        assert_eq!(code(search(t)), ErrorCode::InvalidArgument, "{t}");
    }
    let future = search("2030-01-01T00:00:00Z").unwrap();
    assert!(future.warnings.iter().any(|w| w.contains("future")));
}

#[test]
fn a_review_made_later_does_not_appear_in_the_past() {
    let mut env = synced();
    let rev = get(&service(&env), H027, None).item.revision_id;
    env.advance(3600);
    let reviewed_at = env.clock.now();
    env.writer
        .record_review(&rev, ReviewState::Reviewed, &reviewed_at, Some("r"))
        .unwrap();
    let s = service(&env);
    let now = get(&s, H027, None).item;
    assert_eq!(now.review_state, ReviewState::Reviewed);
    assert_eq!(now.citation.dates.reviewed_at, Some(reviewed_at.clone()));
    let past = get(&s, H027, Some(T0)).item;
    assert_eq!(past.review_state, ReviewState::Discovered);
    assert_eq!(past.citation.dates.reviewed_at, None);
    assert_eq!(
        get(&s, H027, Some(&reviewed_at)).item.review_state,
        ReviewState::Reviewed
    );
}

#[test]
fn a_deleted_item_leaves_search_but_is_readable_as_withdrawn() {
    let mut env = synced();
    let before = get(&service(&env), A19, None);
    change(&mut env, |r| {
        r.remove("docs/decisions/0019-window-limit.md")
    });
    let s = service(&env);
    assert!(!ids(&s.search(&query("ADR 0019 window limit")).unwrap()).contains(&A19.to_owned()));
    let hypothesis = get(&s, H027, None);
    assert!(
        hypothesis
            .relationships
            .iter()
            .all(|l| l.work_id.as_str() != A19),
        "no link to an item that is not in the snapshot"
    );

    let gone = get(&s, A19, None);
    assert_eq!(gone.item.publication_status, PublicationStatus::Withdrawn);
    assert_eq!(gone.item.content, before.item.content);
    assert_eq!(gone.item.citation, before.item.citation);
    assert_eq!(gone.snapshot_id, before.snapshot_id);
    assert!(gone
        .warnings
        .iter()
        .any(|w| w.contains("no longer published")));
    assert_eq!(
        get(&s, A19, Some(T0)).item.publication_status,
        PublicationStatus::Current,
        "it was current back then"
    );
}

#[test]
fn a_replayed_sync_changes_no_answer() {
    let mut env = synced();
    let snapshot = |env: &Env| {
        let s = service(env);
        serde_json::to_string(&(
            s.search(&query("context coherence stage")).unwrap(),
            get(&s, H027, None),
        ))
        .unwrap()
    };
    let before = snapshot(&env);
    for _ in 0..3 {
        sync(&mut env);
    }
    assert_eq!(snapshot(&env), before);
}

#[test]
fn a_revision_that_was_staged_but_never_published_cannot_be_read() {
    let mut env = synced();
    env.remote
        .write(H027_PATH, "# Hypothesis 027\n\nunpublished draft\n");
    env.remote.commit("edit");
    env.advance(60);
    let clock = env.clock.clone();
    let rep = env
        .engine()
        .with_before_publish_hook(move || clock.advance(901))
        .run_once(&mut env.writer)
        .unwrap();
    assert!(matches!(rep.status, RunStatus::Failed(_)));
    let staged = RevisionId::from_content(
        &WorkId::parse(H027).unwrap(),
        b"# Hypothesis 027\n\nunpublished draft\n",
    );
    assert!(
        env.reader()
            .revision(&staged, &Scope::SharedOnly)
            .unwrap()
            .is_some(),
        "control: it is in the store"
    );
    let s = service(&env);
    let r = s.item(&ItemRequest {
        item_id: H027.into(),
        revision_id: Some(staged.to_string()),
        ..Default::default()
    });
    assert_eq!(code(r), ErrorCode::NotFound);
    assert_eq!(get(&s, H027, None).revisions.len(), 1);
}

// ---- kapsam ------------------------------------------------------------------------------------------------

fn fixture_store() -> Lab {
    let mut lab = Lab::new();
    import_corpus(&mut lab.writer, &Corpus::load_embedded().unwrap()).unwrap();
    lab
}

#[test]
fn private_items_are_indistinguishable_from_missing_ones() {
    let lab = fixture_store();
    let note = "work:proj-alpha-private/note-001";
    let open = |scope| Service::open(&lab.db_path, scope).unwrap().at(T0);
    let item = |s: &Service, id: &str| {
        s.item(&ItemRequest {
            item_id: id.into(),
            ..Default::default()
        })
    };
    let alpha = open(scope_alpha());
    assert_eq!(item(&alpha, note).unwrap().item.work_id.as_str(), note);
    let only_mine = alpha
        .search(&SearchRequest {
            project: Some("proj-alpha".into()),
            ..query("confidential dataset context")
        })
        .unwrap();
    assert_eq!(ids(&only_mine), [note]);
    assert_eq!(only_mine.coverage.sources.len(), 1);

    for s in [
        open(Scope::SharedOnly),
        open(Scope::Project("proj-beta".into())),
    ] {
        let hidden = item(&s, note).unwrap_err().to_string();
        let missing = item(&s, "work:proj-alpha-private/note-999")
            .unwrap_err()
            .to_string();
        assert_eq!(hidden.replace("001", "999"), missing);

        let status = |id: &str| {
            s.source_status(&StatusRequest {
                source_id: Some(id.into()),
                ..Default::default()
            })
            .unwrap_err()
            .to_string()
        };
        assert_eq!(status("src:proj-alpha-private"), status("src:nope"));
        let by_project = |p: &str| {
            s.search(&SearchRequest {
                project: Some(p.into()),
                ..query("dataset")
            })
            .unwrap_err()
            .to_string()
        };
        assert_eq!(by_project("proj-alpha"), by_project("proj-nope"));

        let all = [
            serde_json::to_string(&s.search(&query("private confidential dataset")).unwrap()),
            serde_json::to_string(&s.source_status(&StatusRequest::default()).unwrap()),
        ];
        for json in all {
            assert!(!json.unwrap().contains("proj-alpha"));
        }
    }
}

/// ADR 0001'deki sızıntı (özel belgeler paylaşımlı çağıranın SIRASINI değiştirir) araç yüzeyinde yoktur.
#[test]
fn private_documents_do_not_change_what_a_shared_caller_sees() {
    let order = |private: usize| {
        let shared = Remote::new();
        for (n, body) in [
            (1, "rareterm"),
            (2, "otherterm"),
            (3, "filler"),
            (4, "filler"),
        ] {
            shared.write(
                &format!("docs/hypotheses/00{n}-x.md"),
                &format!("# Note\n\n{body}\n"),
            );
        }
        shared.commit("shared");
        let notes = Remote::new();
        for n in 0..private {
            notes.write(&format!("notes/{n:03}-p.md"), "# P\n\nrareterm\n");
        }
        notes.commit("private");

        let mut lab = Lab::new();
        let cfg = cvm_sync::SyncConfig::from_toml(&config_toml(
            shared.path(),
            &lab.mirror("shared"),
            100,
            100_000,
            "shared",
        ))
        .unwrap();
        lab.engine(cfg, "a").run_once(&mut lab.writer).unwrap();
        let cfg = synthetic_private_config(notes.path(), &lab.mirror("notes"));
        lab.engine(cfg, "b").run_once(&mut lab.writer).unwrap();
        let r = Service::open(&lab.db_path, Scope::SharedOnly)
            .unwrap()
            .at(T0)
            .search(&query("rareterm otherterm"))
            .unwrap();
        // Skorun girdileri de aynı olmalı: bu küçük örnekte sıranın tesadüfen aynı çıkması yetmez.
        let reader = lab.reader();
        let p = reader.current_publication().unwrap().unwrap();
        let stats = reader
            .corpus_stats(p.id, &Scope::SharedOnly, &cvm_store::Filter::default())
            .unwrap();
        (ids(&r), stats)
    };
    let without = order(0);
    assert_eq!(without.0.len(), 2);
    assert_eq!(order(6), without);
}

// ---- süzgeçler, girdi, sıralama ---------------------------------------------------------------------------

#[test]
fn filters_narrow_results_and_coverage() {
    let lab = fixture_store();
    let s = Service::open(&lab.db_path, scope_alpha()).unwrap().at(T0);
    let run = |r: SearchRequest| s.search(&r).unwrap();
    let base = || query("context compaction hypothesis stage decision");
    let all = run(SearchRequest {
        limit: Some(20),
        ..base()
    });
    let stages = run(SearchRequest {
        kinds: Some(vec![WorkKind::Stage, WorkKind::Adr, WorkKind::Stage]),
        limit: Some(20),
        ..base()
    });
    assert!(!stages.results.is_empty() && stages.results.len() < all.results.len());
    assert!(stages
        .results
        .iter()
        .all(|r| matches!(r.kind, WorkKind::Stage | WorkKind::Adr)));
    let shared = run(SearchRequest {
        scope: Some(ScopeFilter::Shared),
        limit: Some(20),
        ..base()
    });
    assert!(ids(&shared).iter().all(|i| !i.contains("proj-alpha")));
    assert_eq!(
        shared.coverage.sources.len(),
        all.coverage.sources.len() - 1
    );
    let one = run(SearchRequest {
        source_id: Some("src:cassandra-synthetic".into()),
        limit: Some(20),
        ..base()
    });
    assert!(!one.results.is_empty());
    assert!(ids(&one)
        .iter()
        .all(|i| i.starts_with("work:cassandra-synthetic/")));
    assert_eq!(one.coverage.sources.len(), 1);
}

#[test]
fn unusable_arguments_are_correctable_errors() {
    let env = synced();
    let s = service(&env);
    let ok = query("coherence");
    for bad in [
        query(""),
        query("  \n "),
        query("? ! x"),
        query(&"a".repeat(501)),
        SearchRequest {
            limit: Some(0),
            ..ok.clone()
        },
        SearchRequest {
            limit: Some(21),
            ..ok.clone()
        },
        SearchRequest {
            source_id: Some("cassandra".into()),
            ..ok.clone()
        },
        SearchRequest {
            source_id: Some("x".repeat(5000)),
            ..ok.clone()
        },
    ] {
        let e = s.search(&bad).unwrap_err();
        assert_eq!(e.code(), Some(ErrorCode::InvalidArgument), "{bad:?}");
        assert!(e.to_string().len() < 400);
    }
    assert!(
        s.search(&query(&"é".repeat(500))).is_ok(),
        "characters, not bytes"
    );

    let rev = get(&s, A19, None).item.revision_id.to_string();
    let item = |id: &str, rev: Option<&str>, as_of: Option<&str>| {
        s.item(&ItemRequest {
            item_id: id.into(),
            revision_id: rev.map(Into::into),
            as_of: as_of.map(Into::into),
        })
    };
    assert!(item(A19, Some(&rev), None).is_ok(), "control");
    assert_eq!(
        code(item("hypothesis 27", None, None)),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        code(item(H027, Some(&rev), None)),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        code(item(A19, Some("rev:x"), None)),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        code(item(A19, Some(&rev), Some(T0))),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        code(item("work:cassandra/hypothesis-999", None, None)),
        ErrorCode::NotFound
    );
}

/// FTS5 söz dizimi ve SQL, sorgudan geçemez.
#[test]
fn hostile_queries_are_just_words() {
    let env = synced(); // geçici değer olsaydı deposu satır sonunda silinirdi
    let s = service(&env);
    for q in [
        "\"unterminated",
        "title:secret OR NEAR(a b)",
        "'; DROP TABLE publication; --",
        "coherence* AND NOT -window",
        "\u{0}coherence\u{0}",
        "{col} : ^coherence",
    ] {
        s.search(&query(q)).unwrap_or_else(|e| panic!("{q}: {e}"));
    }
    assert!(!s.search(&query("coherence")).unwrap().results.is_empty());
}

/// Bölüm kayıtlarında (stage) satır numarası dosyaya göredir; içeriğe göre sayılırsa atıf komşu bölüme düşer.
#[test]
fn every_line_citation_shows_the_quoted_line_including_inside_sections() {
    let env = synced();
    let head = env.remote.head();
    let s = service(&env);
    let mut in_sections = 0;
    for q in ["probe outcome text", "baseline numbers", "coherence window"] {
        for r in s.search(&query(q)).unwrap().results {
            let c = &r.citations[0];
            assert_eq!(
                read_at(&env.remote, &head, c).trim(),
                r.snippet,
                "{}",
                r.work_id
            );
            in_sections += usize::from(r.kind == WorkKind::Stage);
        }
    }
    assert!(in_sections >= 2);
    for id in [H027, S62, A19] {
        for l in get(&s, id, None).relationships {
            let line = read_at(&env.remote, &head, &l.evidence.citation);
            assert_eq!(line.trim(), l.evidence.snippet, "{id} -> {}", l.work_id);
        }
    }
}

#[test]
fn a_citation_points_at_the_line_that_matches_even_with_turkish_letters() {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
        r.write(
            "docs/hypotheses/031-isi.md",
            "# Hypothesis 031\n\nGiriş.\n\nYÜKSEK ISI ÇALIŞMASI burada.\n",
        );
        r.commit("tr");
    });
    sync(&mut env);
    let r = service(&env).search(&query("ısı çalışması")).unwrap();
    let top = &r.results[0];
    assert_eq!(top.work_id.as_str(), "work:cassandra/hypothesis-031");
    assert_eq!(top.snippet, "YÜKSEK ISI ÇALIŞMASI burada.");
    let Locator::Git { line_start, .. } = &top.citations[0].locator else {
        panic!()
    };
    assert_eq!(*line_start, Some(5));
}

#[test]
fn the_watch_topic_questions_find_their_expected_works_in_the_top_5() {
    let lab = fixture_store();
    let s = Service::open(&lab.db_path, Scope::SharedOnly)
        .unwrap()
        .at(T0);
    for topic in cvm_core::catalog::watch_topics().unwrap() {
        for q in &topic.questions {
            let found = ids(&s.search(&query(&q.text)).unwrap());
            for expected in &q.expected_work_ids {
                assert!(found.contains(&expected.to_string()), "{}: {found:?}", q.id);
            }
        }
    }
}

// ---- bağlantılar ve geçiş ------------------------------------------------------------------------------------

#[test]
fn a_shared_number_gives_ambiguous_links_to_every_holder() {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
        r.write("docs/decisions/0010-first.md", "# ADR 0010\n\nOne.\n");
        r.write("docs/decisions/0010-second.md", "# ADR 0010\n\nTwo.\n");
        r.write(
            "docs/hypotheses/040-refs.md",
            "# Hypothesis 040\n\nADR 0010 applies; exactly [this](../decisions/0010-first.md).\n",
        );
        r.commit("dup");
    });
    sync(&mut env);
    let r = get(&service(&env), "work:cassandra/hypothesis-040", None);
    let first = link(&r, "work:cassandra/adr-0010-first", Direction::Outgoing);
    let second = link(&r, "work:cassandra/adr-0010-second", Direction::Outgoing);
    assert!(!first.ambiguous, "the file name settles it");
    assert!(second.ambiguous);
    assert_eq!(r.relationships.len(), 2);
}

/// 0004'ten önce yapılmış yayınlar: kapsam uydurulmaz, kaydedilmediği söylenir.
#[test]
fn snapshots_from_before_coverage_recording_say_so() {
    let env = synced();
    drop(env.writer);
    let raw = rusqlite::Connection::open(&env.db_path).unwrap();
    raw.execute_batch("DROP TRIGGER publication_source_no_delete; DELETE FROM publication_source;")
        .unwrap();
    let s = Service::open(&env.db_path, Scope::SharedOnly)
        .unwrap()
        .at(T0);
    let past = s
        .search(&SearchRequest {
            as_of: Some(T0.into()),
            ..query("coherence")
        })
        .unwrap();
    assert!(!past.results.is_empty());
    assert_eq!(past.status, Status::Partial);
    assert!(past.coverage.sources.is_empty());
    assert!(past.warnings.iter().any(|w| w.contains("not recorded")));
    // Güncel okuma bugünkü sağlığı bildirir, etkilenmez.
    assert_eq!(s.search(&query("coherence")).unwrap().status, Status::Ok);
}

#[test]
fn a_reader_is_not_blocked_by_and_does_not_see_an_open_write() {
    let env = synced();
    let w = Writer::open(&env.db_path).unwrap();
    w.raw()
        .execute_batch("BEGIN IMMEDIATE; UPDATE source SET display_name = 'half written';")
        .unwrap();
    let st = service(&env)
        .source_status(&StatusRequest::default())
        .unwrap();
    assert_eq!(st.sources[0].display_name, "Cassandra (test)");
    w.raw().execute_batch("ROLLBACK").unwrap();
}
