//! arXiv toplayıcısının davranışı: bellekteki sağlayıcı, elle yönetilen saat.

#[path = "common/provider.rs"]
mod provider;
use provider::*;

use cvm_core::envelope::{Freshness, Locator};
use cvm_core::ids::WorkId;
use cvm_core::search::Scope;
use cvm_store::WorkState;
use cvm_sync::http::HttpError;
use cvm_sync::RunStatus;

const DAY: i64 = 86_400;

fn wid(id: &str) -> WorkId {
    WorkId::parse(&format!("work:arxiv/{id}")).unwrap()
}
fn failed(s: &RunStatus) -> &str {
    match s {
        RunStatus::Failed(m) => m,
        other => panic!("expected a failure, got {other:?}"),
    }
}
fn freshness(e: &Ext) -> Freshness {
    use cvm_sync::time::Clock;
    e.reader()
        .source_coverage(&Scope::SharedOnly, &e.clock.now())
        .unwrap()[0]
        .freshness
}

#[test]
fn a_cold_start_publishes_cited_metadata_with_separate_dates() {
    let mut e = Ext::new();
    let mut p = paper("2612.00001", "2026-12-28T09:00:00Z", &["alpha"]);
    p.version = 3;
    p.published = "2026-11-01T08:00:00Z".into();
    p.comment = "12 pages".into();
    e.world().papers = vec![
        p,
        paper("2612.00009", "2026-12-20T09:00:00Z", &["alpha"]), // pencereden eski
        paper("2612.00005", "2026-12-28T09:00:00Z", &["gamma"]), // konu dışı
    ];
    let eng = e.arxiv("reconcile_hours = 0");
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert_eq!(rep.revisions_added, 1);

    let r = e.reader();
    let rev = r
        .history(&wid("2612.00001"), &Scope::SharedOnly)
        .unwrap()
        .remove(0);
    assert_eq!(rev.version_label.as_deref(), Some("v3"));
    assert_eq!(
        rev.locator,
        Locator::External {
            external_id: "arXiv:2612.00001".into(),
            version: Some("v3".into()),
            url: "https://arxiv.org/abs/2612.00001v3".into(),
            section: None
        }
    );
    assert_eq!(
        rev.dates.published_at.as_deref(),
        Some("2026-11-01T08:00:00Z")
    );
    assert_eq!(
        rev.dates.source_updated_at.as_deref(),
        Some("2026-12-28T09:00:00Z")
    );
    assert_eq!(rev.dates.discovered_at.as_deref(), Some(NOW));
    for part in [
        "# Paper 2612.00001",
        "arXiv: 2612.00001v3",
        "Categories: cs.CL (primary), cs.LG",
        "Authors: Ada Example",
        "First submitted: 2026-11-01",
        "This version: 2026-12-28",
        "Comment: 12 pages",
        "Abstract of 2612.00001",
    ] {
        assert!(
            rev.content.contains(part),
            "missing {part} in {}",
            rev.content
        );
    }
    assert_eq!(e.current().len(), 1);
    assert_eq!(freshness(&e), Freshness::Fresh);
}

#[test]
fn replaying_an_overlapping_window_changes_nothing() {
    let mut e = Ext::new();
    e.world().papers = vec![paper("2612.00001", "2026-12-28T09:00:00Z", &["alpha"])];
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);
    let revisions = e.count("SELECT count(*) FROM source_revision");
    e.take_log();
    e.clock.advance(DAY / 2);

    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::NoChange, "{rep:?}");
    assert_eq!(
        rep.files_in_scope, 1,
        "the overlap does see the paper again"
    );
    assert_eq!(e.count("SELECT count(*) FROM source_revision"), revisions);
    assert_eq!(e.count("SELECT count(*) FROM publication"), 1);
    // Örtüşme: ikinci pencere, ilkinin bitişinden 120 saat önce başlar.
    assert!(
        e.take_log()[0]
            .url
            .contains("202612251200%20TO%20202612310000"),
        "window start"
    );
}

#[test]
fn a_paper_that_appears_days_after_its_submission_is_still_found() {
    let mut e = Ext::new();
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);
    e.clock.advance(DAY);
    // Gönderim tarihi önceki koşudan ESKİ, ama dizine yeni girdi.
    e.world().papers = vec![paper("2612.00001", "2026-12-27T18:00:00Z", &["alpha"])];
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Published);
    assert_eq!(e.current().len(), 1);
}

#[test]
fn a_new_version_supersedes_and_an_old_index_entry_cannot_roll_it_back() {
    let mut e = Ext::new();
    let v1 = paper("2612.00001", "2026-12-27T09:00:00Z", &["alpha"]);
    e.world().papers = vec![v1.clone()];
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);
    // Yalnızca dosyası değişmiş sürüm: başlık ve özet aynı.
    let mut v2 = v1.clone();
    v2.version = 2;
    v2.updated = "2026-12-29T09:00:00Z".into();
    e.world().papers = vec![v2];
    e.clock.advance(DAY / 2);
    assert_eq!(e.run(&eng).status, RunStatus::Published);
    assert_eq!(e.current()["work:arxiv/2612.00001"].0, "v2");
    let labels: Vec<_> = e
        .reader()
        .history(&wid("2612.00001"), &Scope::SharedOnly)
        .unwrap()
        .into_iter()
        .map(|r| r.version_label.unwrap())
        .collect();
    assert_eq!(labels.len(), 2, "both versions stay readable: {labels:?}");

    e.world().papers = vec![v1];
    e.clock.advance(DAY / 2);
    assert_eq!(e.run(&eng).status, RunStatus::NoChange);
    assert_eq!(e.current()["work:arxiv/2612.00001"].0, "v2");
}

#[test]
fn a_confirmed_withdrawal_retires_the_paper_but_keeps_the_evidence() {
    let mut e = Ext::new();
    let p = paper("2612.00001", "2026-12-27T09:00:00Z", &["alpha"]);
    e.world().papers = vec![p.clone()];
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);

    let mut w = p.clone();
    w.version = 2;
    w.updated = "2026-12-29T09:00:00Z".into();
    w.withdrawn = true;
    w.comment = "This paper has been withdrawn due to an error in Lemma 2".into();
    e.world().papers = vec![w.clone()];
    e.clock.advance(DAY / 2);
    e.take_log();
    let rep = e.run(&eng);
    assert_eq!((rep.works_withdrawn, rep.works_retired), (1, 1), "{rep:?}");
    assert!(e.current().is_empty());
    assert!(
        e.take_log()
            .iter()
            .any(|s| s.url.contains("verb=GetRecord")),
        "the claim was checked against the provider record"
    );
    let st = e.writer.work_status(&wid("2612.00001")).unwrap().unwrap();
    assert_eq!(st.state, WorkState::Withdrawn);
    assert_eq!(st.provider_version.as_deref(), Some("v2"));
    assert!(st.reason.unwrap().contains("Lemma 2"));
    assert_eq!(
        e.reader()
            .history(&wid("2612.00001"), &Scope::SharedOnly)
            .unwrap()
            .len(),
        1,
        "the old revision is still readable"
    );

    // Tekrar: yeni olay, yeni yayın ve yeni doğrulama isteği yok.
    e.clock.advance(DAY / 2);
    e.take_log();
    assert_eq!(e.run(&eng).status, RunStatus::NoChange);
    assert_eq!(e.count("SELECT count(*) FROM work_status_event"), 1);
    assert!(e.take_log().iter().all(|s| !s.url.contains("GetRecord")));

    // Yazar yeni bir sürümle geri gelir.
    let mut v3 = p;
    v3.version = 3;
    v3.updated = "2026-12-31T01:00:00Z".into();
    e.world().papers = vec![v3];
    e.clock.advance(DAY / 2);
    assert_eq!(e.run(&eng).status, RunStatus::Published);
    assert_eq!(e.current()["work:arxiv/2612.00001"].0, "v3");
    assert_eq!(
        e.writer
            .work_status(&wid("2612.00001"))
            .unwrap()
            .unwrap()
            .state,
        WorkState::Restored
    );
}

#[test]
fn the_word_withdrawn_alone_proves_nothing() {
    let mut e = Ext::new();
    // Yorumda geçiyor ama kayıt geri çekilmiş değil: olağan makaledir.
    let mut a = paper("2612.00001", "2026-12-27T09:00:00Z", &["alpha"]);
    a.comment = "Supersedes our withdrawn workshop paper".into();
    // Arama yeni sürümü gösteriyor, kayıt henüz göstermiyor: karar verilemez.
    let b = paper("2612.00002", "2026-12-27T09:00:00Z", &["alpha"]);
    e.world().papers = vec![a, b.clone()];
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);
    assert_eq!(e.current().len(), 2);

    let mut b2 = b.clone();
    b2.version = 2;
    b2.updated = "2026-12-29T09:00:00Z".into();
    b2.comment = "withdrawn by the author".into();
    {
        let mut w = e.world();
        w.papers[1] = b2;
        let old = oai("<error code=\"idDoesNotExist\">no</error>");
        w.always = vec![("GetRecord".into(), Ok(ok(old)))];
    }
    e.clock.advance(DAY / 2);
    let rep = e.run(&eng);
    assert_eq!(
        e.current()["work:arxiv/2612.00002"].0,
        "v1",
        "kept as it was"
    );
    assert!(
        rep.rejections[0].reason.contains("does not confirm"),
        "{rep:?}"
    );
}

#[test]
fn a_withdrawn_paper_we_never_had_is_not_added() {
    let mut e = Ext::new();
    let mut p = paper("2612.00001", "2026-12-27T09:00:00Z", &["alpha"]);
    p.withdrawn = true;
    p.comment = "Withdrawn".into();
    e.world().papers = vec![p];
    let eng = e.arxiv("");
    e.run(&eng);
    assert_eq!(e.count("SELECT count(*) FROM work"), 0);
}

#[test]
fn reconciliation_finds_what_the_search_missed() {
    let mut e = Ext::new();
    let known = paper("2612.00001", "2026-12-27T09:00:00Z", &["alpha"]);
    let gone = paper("2612.00002", "2026-12-27T09:00:00Z", &["alpha"]);
    let removed = paper("2612.00003", "2026-12-27T09:00:00Z", &["alpha"]);
    e.world().papers = vec![known.clone(), gone.clone(), removed.clone()];
    let eng = e.arxiv("");
    e.run(&eng);
    assert_eq!(e.current().len(), 3);

    let today = "2026-12-31";
    let mut v2 = known;
    (v2.version, v2.hidden, v2.datestamp) = (2, true, today.into());
    v2.updated = "2026-12-30T20:00:00Z".into();
    let mut gone = gone;
    (gone.version, gone.withdrawn, gone.hidden, gone.datestamp) = (2, true, true, today.into());
    let mut removed = removed;
    (removed.deleted, removed.datestamp) = (true, today.into());
    // Haftalarca moderasyonda kalmış: sürüm tarihi örtüşme penceresinden eski, kayıt tarihi bugün.
    let mut held = paper("2612.00004", "2026-12-10T09:00:00Z", &["alpha"]);
    held.datestamp = today.into();
    // Yıllar önceki makalenin üst verisi bugün düzeltildi: yeni sayılmaz.
    let mut old = paper("1801.00001", "2018-01-02T09:00:00Z", &["alpha"]);
    old.datestamp = today.into();
    // Konuya uymayan kayıt.
    let mut other = paper("2612.00005", "2026-12-30T09:00:00Z", &[]);
    (other.summary, other.datestamp) = ("Something else.".into(), today.into());
    // Dışlama sözcüğü.
    let mut banned = paper("2612.00006", "2026-12-30T09:00:00Z", &[]);
    (banned.summary, banned.datestamp) = ("alpha but banned".into(), today.into());
    e.world().papers = vec![v2, gone, removed, held, old, other, banned];
    e.world().oai_page = 2; // sayfalama

    e.clock.advance(DAY);
    e.take_log();
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    let now: Vec<String> = e.current().into_keys().collect();
    assert_eq!(now, ["work:arxiv/2612.00001", "work:arxiv/2612.00004"]);
    assert_eq!(e.current()["work:arxiv/2612.00001"].0, "v2");
    assert_eq!(rep.works_withdrawn, 2);
    assert_eq!(
        e.reader()
            .topics_of(rep.publication.unwrap(), &wid("2612.00004"))
            .unwrap(),
        ["topic-a"]
    );
    let log = e.take_log();
    assert!(
        log.iter()
            .filter(|s| s.url.contains("resumptionToken"))
            .count()
            >= 3,
        "{log:#?}"
    );
    // Kayıt tarihi, yayın tarihinden ayrı tutulur.
    assert_eq!(
        e.count("SELECT count(*) FROM provider_datestamp WHERE datestamp = '2026-12-31'"),
        3
    );
    assert_eq!(
        e.count("SELECT count(*) FROM source_revision WHERE published_at LIKE '2026-12-31%'"),
        0
    );

    // Aynı gün ikinci kez sorulmaz.
    e.clock.advance(3600);
    e.run(&eng);
    assert!(e.take_log().iter().all(|s| !s.url.contains("oaipmh")));
}

#[test]
fn reconciliation_catches_up_in_steps_after_an_outage() {
    let mut e = Ext::new();
    let eng = e.arxiv("reconcile_days = 2");
    e.run(&eng);
    e.clock.advance(10 * DAY);
    let mut windows = vec![];
    for _ in 0..8 {
        e.take_log();
        e.run(&eng);
        let log = e.take_log();
        if let Some(s) = log.iter().find(|s| s.url.contains("ListRecords")) {
            windows.push(s.url.split("&from=").nth(1).unwrap().to_owned());
        }
        e.clock.advance(3600);
    }
    assert_eq!(windows[0], "2026-12-30&until=2027-01-01", "{windows:?}");
    assert_eq!(windows[1], "2027-01-01&until=2027-01-03");
    assert_eq!(windows.last().unwrap(), "2027-01-07&until=2027-01-09");
    assert_eq!(windows.len(), 5, "then waits for the next day: {windows:?}");
}

#[test]
fn a_reconciliation_page_limit_is_partial_and_does_not_advance() {
    let mut e = Ext::new();
    e.world().papers = (1..=5)
        .map(|i| paper(&format!("2612.0000{i}"), "2026-12-30T09:00:00Z", &["alpha"]))
        .collect();
    e.world().oai_page = 1;
    let eng = e.arxiv("oai_max_pages = 2");
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Partial, "{rep:?}");
    assert!(rep.warnings[0].contains("oai reconciliation"), "{rep:?}");
    assert_eq!(
        e.current().len(),
        5,
        "the search results are still published"
    );
    assert_eq!(freshness(&e), Freshness::Unavailable);
    e.world().oai_page = 0;
    e.clock.advance(DAY);
    assert_ne!(e.run(&eng).status, RunStatus::Partial);
    assert_eq!(freshness(&e), Freshness::Fresh);
}

#[test]
fn an_unfinished_reconciliation_window_is_read_again_from_its_start() {
    let mut e = Ext::new();
    let eng = e.arxiv("oai_max_pages = 1");
    e.run(&eng);
    e.clock.advance(5 * DAY);
    e.world().papers = (1..=3)
        .map(|i| paper(&format!("2612.0000{i}"), "2026-12-31T09:00:00Z", &["alpha"]))
        .collect();
    e.world().oai_page = 1;
    for _ in 0..2 {
        e.take_log();
        assert_eq!(e.run(&eng).status, RunStatus::Partial);
        let log = e.take_log();
        assert!(
            log.iter().any(|s| s.url.contains("&from=2026-12-30&")),
            "{log:#?}"
        );
    }
}

#[test]
fn a_page_limit_is_reported_as_partial_and_the_next_run_continues() {
    let mut e = Ext::new();
    std::fs::write(e.dir.path().join("topics.json"), small_catalog(2)).unwrap();
    e.world().papers = (1..=9)
        .map(|i| {
            paper(
                &format!("2612.0000{i}"),
                &format!("2026-12-2{}T09:00:00Z", if i < 5 { 7 } else { 8 }),
                &["alpha"],
            )
        })
        .enumerate()
        .map(|(i, mut p)| {
            p.updated = format!("2026-12-27T0{i}:00:00Z");
            p
        })
        .collect();
    let eng = e.arxiv("reconcile_hours = 0\npage_size = 2");
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Partial, "{rep:?}");
    assert!(
        rep.warnings[0].contains("2026-12-27T03:00:00Z"),
        "the inspected range is recorded: {rep:?}"
    );
    assert_eq!(e.current().len(), 4, "what was read is published");
    assert_eq!(freshness(&e), Freshness::Unavailable, "never complete");
    let src = cvm_core::ids::SourceId::parse("src:arxiv").unwrap();
    assert_eq!(e.writer.published_complete(&src).unwrap(), Some(false));
    let t = e.reader().topic_coverage(&Scope::SharedOnly).unwrap();
    assert_eq!(
        t.iter()
            .map(|t| (t.topic.as_str(), t.complete, t.covered_to.is_some()))
            .collect::<Vec<_>>(),
        [("topic-a", false, false), ("topic-b", true, true)]
    );

    let mut runs = 1;
    while e.run(&eng).status == RunStatus::Partial {
        runs += 1;
        assert!(runs < 6, "must make progress");
    }
    assert_eq!(e.current().len(), 9, "nothing was skipped while resuming");
    assert_eq!(freshness(&e), Freshness::Fresh);
    assert_eq!(e.writer.published_complete(&src).unwrap(), Some(true));
}

#[test]
fn finishing_a_partial_scan_without_new_items_still_clears_the_partial_flag() {
    let mut e = Ext::new();
    std::fs::write(e.dir.path().join("topics.json"), small_catalog(1)).unwrap();
    e.world().papers = vec![
        paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"]),
        paper("2612.00002", "2026-12-27T02:00:00Z", &["alpha"]),
    ];
    let eng = e.arxiv("reconcile_hours = 0\npage_size = 1");
    assert_eq!(e.run(&eng).status, RunStatus::Partial);
    // İkinci makale bu arada konudan çıkar: sürdürülen pencere yalnızca bilinen makaleyi görür.
    e.world().papers.pop();
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    let src = cvm_core::ids::SourceId::parse("src:arxiv").unwrap();
    assert_eq!(e.writer.published_complete(&src).unwrap(), Some(true));
}

#[test]
fn a_failed_page_publishes_nothing_and_the_window_is_read_again() {
    let mut e = Ext::new();
    e.world().papers = vec![paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"])];
    let eng = e.arxiv("reconcile_hours = 0\npage_size = 1");
    e.run(&eng);
    e.world()
        .papers
        .push(paper("2612.00002", "2026-12-29T02:00:00Z", &["alpha"]));
    e.clock.advance(DAY / 2);
    e.world().always = vec![("start=1&".into(), Ok(status(503, &[])))];
    e.take_log();
    let rep = e.run(&eng);
    assert!(failed(&rep.status).contains("http 503"), "{rep:?}");
    assert_eq!(
        e.take_log()
            .iter()
            .filter(|s| s.url.contains("start=1&"))
            .count(),
        3,
        "one try and two retries"
    );
    assert_eq!(e.current().len(), 1, "the previous snapshot is unchanged");
    assert_eq!(e.count("SELECT count(*) FROM publication"), 1);

    e.world().always.clear();
    assert_eq!(e.run(&eng).status, RunStatus::Published);
    assert_eq!(e.current().len(), 2);
}

#[test]
fn a_temporary_error_is_retried_within_the_run() {
    let mut e = Ext::new();
    e.world().papers = vec![paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"])];
    e.world().script = vec![
        ("export".into(), Err(HttpError::Network("reset".into()))),
        ("export".into(), Ok(status(503, &[("retry-after", "0")]))),
    ];
    let eng = e.arxiv("reconcile_hours = 0");
    assert_eq!(e.run(&eng).status, RunStatus::Published);
}

#[test]
fn misleading_answers_are_failures_not_empty_results() {
    let eid = "<?xml version='1.0'?><feed xmlns=\"http://www.w3.org/2005/Atom\" xmlns:o=\"http://a9.com/-/spec/opensearch/1.1/\"><o:totalResults>1</o:totalResults><entry><id>https://arxiv.org/api/errors#x</id><summary>bad query</summary></entry></feed>";
    let old = paper("0212.00001", "2002-12-12T01:00:00Z", &[]);
    for (body, needle) in [
        (eid.to_owned(), "bad query"),
        (atom_feed(7, &[]), "empty page"),
        (atom_feed(1, &[&old]), "date filter was not applied"),
        ("<html><body>maintenance</body></html>".into(), "not <feed>"),
        ("<feed>".into(), "arxiv atom"),
        (String::new(), "arxiv atom"),
        (
            "<feed xmlns=\"http://www.w3.org/2005/Atom\"/>".into(),
            "totalResults",
        ),
        (
            "<!DOCTYPE f [<!ENTITY a \"b\">]><feed>&a;</feed>".into(),
            "arxiv atom",
        ),
    ] {
        let mut e = Ext::new();
        e.world().always = vec![("export".into(), Ok(ok(body)))];
        let eng = e.arxiv("reconcile_hours = 0");
        let rep = e.run(&eng);
        assert!(failed(&rep.status).contains(needle), "{needle}: {rep:?}");
        assert!(e.reader().current_publication().unwrap().is_none());
    }
    let mut e = Ext::new();
    e.world().always = vec![(
        "ListRecords".into(),
        Ok(ok(oai(
            "<error code=\"badResumptionToken\">expired</error>",
        ))),
    )];
    let eng = e.arxiv("");
    assert!(failed(&e.run(&eng).status).contains("badResumptionToken"));
}

#[test]
fn one_broken_entry_is_reported_and_the_rest_is_kept() {
    let mut e = Ext::new();
    let good = paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"]);
    let mut bad = paper("2612.00002", "2026-12-27T02:00:00Z", &["alpha"]);
    bad.published = "yesterday".into();
    e.world().papers = vec![good, bad];
    let eng = e.arxiv("reconcile_hours = 0");
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Published);
    assert_eq!(rep.rejections.len(), 1);
    assert!(rep.rejections[0].reason.contains("published"), "{rep:?}");
}

#[test]
fn identity_is_the_arxiv_id_not_the_title() {
    let mut e = Ext::new();
    let a = paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha", "beta"]);
    let mut twin = paper("2612.00002", "2026-12-27T02:00:00Z", &["alpha"]);
    twin.title.clone_from(&a.title);
    e.world().papers = vec![a, twin];
    let eng = e.arxiv("reconcile_hours = 0");
    let rep = e.run(&eng);
    assert_eq!(
        e.current().len(),
        2,
        "same title, different id: two records"
    );
    assert_eq!(rep.revisions_added, 2, "found by two topics: one record");
    let p = rep.publication.unwrap();
    let r = e.reader();
    assert_eq!(
        r.topics_of(p, &wid("2612.00001")).unwrap(),
        ["topic-a", "topic-b"]
    );
    assert_eq!(r.topics_of(p, &wid("2612.00002")).unwrap(), ["topic-a"]);
}

#[test]
fn requests_use_one_connection_and_stay_three_seconds_apart() {
    let mut e = Ext::new();
    e.world().latency = 2;
    e.world().papers = (1..=4)
        .map(|i| paper(&format!("2612.0000{i}"), "2026-12-29T01:00:00Z", &["alpha"]))
        .collect();
    let eng = e.arxiv("page_size = 1");
    e.run(&eng);
    let log = e.take_log();
    assert!(log.len() >= 6);
    assert!(Ext::smallest_gap(&log) >= 2 + 3, "latency + gap: {log:#?}");

    // Başka bir sürecin süren isteği: kapı kapalıyken istek gönderilmez.
    use cvm_sync::time::{add_secs, Clock};
    let now = add_secs(&e.clock.now(), 60).unwrap();
    e.clock.set(&now);
    let hold = add_secs(&now, 40).unwrap();
    let mut other = cvm_store::Writer::open(&e.db).unwrap();
    assert_eq!(other.begin_request("arxiv", &now, &hold).unwrap(), None);
    e.run(&eng);
    assert!(e.take_log()[0].at >= hold);
}

#[test]
fn a_provider_wait_is_honoured_across_runs_and_sources() {
    let mut e = Ext::new();
    let eng = e.arxiv("reconcile_hours = 0");
    e.world().script = vec![("export".into(), Ok(status(429, &[("retry-after", "7200")])))];
    let rep = e.run(&eng);
    assert!(failed(&rep.status).contains("rate limit"), "{rep:?}");
    assert_eq!(e.take_log().len(), 1, "no retry after 429");

    // Elle koşu da istek göndermez; zamanlayıcı koşuyu hiç başlatmaz.
    assert!(failed(&e.run(&eng).status).contains("asked us to wait"));
    e.clock.advance(3600);
    let runs = e.count("SELECT count(*) FROM sync_run");
    assert!(eng.run_if_due(&mut e.writer).unwrap().is_none());
    assert_eq!(e.count("SELECT count(*) FROM sync_run"), runs);
    assert!(e.take_log().is_empty());

    e.clock.advance(3600);
    let rep = eng.run_if_due(&mut e.writer).unwrap().unwrap();
    assert!(!matches!(rep.status, RunStatus::Failed(_)), "{rep:?}");
}

#[test]
fn an_absurd_wait_is_capped_at_one_day() {
    for v in [
        "999999999999",
        "9223372036854775807",
        "Fri, 01 Jan 2100 00:00:00 GMT",
    ] {
        let mut e = Ext::new();
        e.world().script = vec![("export".into(), Ok(status(429, &[("retry-after", v)])))];
        let eng = e.arxiv("reconcile_hours = 0");
        e.run(&eng);
        e.clock.advance(DAY + 60);
        assert!(
            eng.run_if_due(&mut e.writer).unwrap().is_some(),
            "{v}: asks again after a day"
        );
    }
}

#[test]
fn losing_the_lease_stops_the_publish_and_a_held_lease_stops_the_run() {
    let mut e = Ext::new();
    e.world().papers = vec![paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"])];
    let (db, clock) = (e.db.clone(), e.clock.clone());
    let eng = e
        .arxiv("reconcile_hours = 0")
        .with_before_publish_hook(move || {
            use cvm_sync::time::{add_secs, Clock};
            clock.advance(3600);
            let now = clock.now();
            let src = cvm_core::ids::SourceId::parse("src:arxiv").unwrap();
            assert!(cvm_store::Writer::open(&db)
                .unwrap()
                .acquire_lease(&src, "thief", &now, &add_secs(&now, 600).unwrap())
                .unwrap());
        });
    let rep = e.run(&eng);
    assert!(failed(&rep.status).contains("lease lost"), "{rep:?}");
    assert!(e.current().is_empty());

    let plain = e.arxiv("reconcile_hours = 0");
    assert_eq!(e.run(&plain).status, RunStatus::LeaseHeld);
    e.clock.advance(3600);
    assert_eq!(
        e.run(&plain).status,
        RunStatus::Published,
        "expired lease is taken over"
    );
}

#[test]
fn a_withdrawal_survives_a_failed_publish() {
    let mut e = Ext::new();
    let p = paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"]);
    e.world().papers = vec![p.clone()];
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);
    let mut w = p;
    (w.version, w.withdrawn, w.comment) = (2, true, "withdrawn".into());
    w.updated = "2026-12-29T01:00:00Z".into();
    e.world().papers = vec![w];
    let clock = e.clock.clone();
    let broken = e
        .arxiv("reconcile_hours = 0")
        .with_before_publish_hook(move || clock.advance(7200));
    assert!(matches!(e.run(&broken).status, RunStatus::Failed(_)));
    assert_eq!(e.current().len(), 1, "still published");
    let rep = e.run(&eng);
    assert_eq!((&rep.status, rep.works_retired), (&RunStatus::Published, 1));
    assert!(e.current().is_empty());
}

#[test]
fn a_changed_selector_reads_the_initial_window_again() {
    let mut e = Ext::new();
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);
    e.clock.advance(DAY);
    e.world().papers = vec![paper("2612.00001", "2026-12-25T01:00:00Z", &["delta"])];
    let changed = small_catalog(5).replace("alpha", "delta");
    std::fs::write(e.dir.path().join("topics.json"), changed).unwrap();
    let eng = e.arxiv("reconcile_hours = 0");
    assert_eq!(e.run(&eng).status, RunStatus::Published);
    assert_eq!(e.current().len(), 1);
}

#[test]
fn stored_fields_and_sizes_follow_the_source_rules() {
    let mut e = Ext::new();
    let mut p = paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"]);
    p.summary = format!("alpha\u{202e} {}", "ş".repeat(5000));
    e.world().papers = vec![p];
    let eng = e.arxiv("reconcile_hours = 0\nmax_item_bytes = 1000\nstore_authors = false");
    e.run(&eng);
    let c = e
        .reader()
        .history(&wid("2612.00001"), &Scope::SharedOnly)
        .unwrap()
        .remove(0)
        .content;
    assert!(c.len() <= 1000 && c.contains("truncated"), "{}", c.len());
    assert!(!c.contains("Ada") && !c.contains('\u{202e}'));

    let mut e = Ext::new();
    e.world().papers = vec![paper("2612.00001", "2026-12-27T01:00:00Z", &["alpha"])];
    let eng = e.arxiv("reconcile_hours = 0\nstore_abstract = false");
    e.run(&eng);
    let c = e
        .reader()
        .history(&wid("2612.00001"), &Scope::SharedOnly)
        .unwrap()
        .remove(0)
        .content;
    assert!(!c.contains("Abstract of"), "{c}");
}

#[test]
fn staleness_follows_the_last_complete_check() {
    let mut e = Ext::new();
    let eng = e.arxiv("reconcile_hours = 0");
    e.run(&eng);
    assert_eq!(freshness(&e), Freshness::Fresh);
    e.clock.advance(36 * 3600 + 3600);
    assert_eq!(freshness(&e), Freshness::Stale);
    e.world().always = vec![("export".into(), Ok(status(500, &[])))];
    e.run(&eng);
    assert_eq!(
        freshness(&e),
        Freshness::Stale,
        "a failed check proves nothing"
    );
    e.world().always.clear();
    e.run(&eng);
    assert_eq!(freshness(&e), Freshness::Fresh);
}
