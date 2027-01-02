//! GitHub Releases toplayıcısının davranışı: bellekteki sağlayıcı, elle yönetilen saat.

#[path = "common/provider.rs"]
mod provider;
use provider::*;

use cvm_core::envelope::{Freshness, Locator};
use cvm_core::ids::{SourceId, WorkId};
use cvm_core::search::Scope;
use cvm_store::{StoredRevision, WorkState};
use cvm_sync::time::{parse_epoch, Clock};
use cvm_sync::{RunStatus, SourceConfig};

const HOUR: i64 = 3600;
const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn wid(id: u64) -> WorkId {
    WorkId::parse(&format!("work:gh/release-{id}")).unwrap()
}
fn failed(s: &RunStatus) -> &str {
    match s {
        RunStatus::Failed(m) => m,
        other => panic!("expected a failure, got {other:?}"),
    }
}
/// İki sürümlü depo, ilk taraması yapılmış.
fn seeded() -> (Ext, cvm_sync::ExternalEngine) {
    let mut e = Ext::new();
    {
        let mut w = e.world();
        w.releases = vec![
            rel(2, "v2.0", "2026-12-20T10:00:00Z"),
            rel(1, "v1.0", "2026-11-20T10:00:00Z"),
        ];
        w.tags = [("v1.0", SHA_A), ("v2.0", SHA_B)]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .into();
    }
    let eng = e.github("");
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    e.take_log();
    e.clock.advance(4 * HOUR);
    (e, eng)
}
fn history(e: &Ext, id: u64) -> Vec<StoredRevision> {
    e.reader().history(&wid(id), &Scope::SharedOnly).unwrap()
}
fn current(e: &Ext, id: u64) -> StoredRevision {
    let r = e.reader();
    let p = r.current_publication().unwrap().unwrap();
    let (_, rev) = r
        .members(p.id, &Scope::SharedOnly)
        .unwrap()
        .into_iter()
        .find(|(w, _)| *w == wid(id))
        .expect("published");
    r.revision(&rev, &Scope::SharedOnly).unwrap().unwrap()
}

#[test]
fn a_release_is_stored_with_its_tag_commit_dates_and_topic() {
    let (e, _) = seeded();
    let r = current(&e, 2);
    assert_eq!(r.title, "r v2.0");
    assert_eq!(r.version_label.as_deref(), Some("v2.0"));
    assert_eq!(
        r.locator,
        Locator::External {
            external_id: "github:o/r/releases/2".into(),
            version: Some("v2.0".into()),
            url: "https://github.com/o/r/releases/tag/v2.0".into(),
            section: None
        }
    );
    for part in [
        "Repository: o/r",
        "Tag: v2.0",
        &format!("Commit: {SHA_B}"),
        "Target: main",
        "Prerelease: no",
        "Published: 2026-12-20T10:00:00Z",
        "Notes for v2.0.",
    ] {
        assert!(r.content.contains(part), "missing {part}:\n{}", r.content);
    }
    let p = e.reader().current_publication().unwrap().unwrap();
    assert_eq!(e.reader().topics_of(p.id, &wid(2)).unwrap(), ["topic-a"]);
}

#[test]
fn every_request_pins_the_api_version_and_sends_no_credentials_by_default() {
    let (mut e, eng) = seeded();
    e.run(&eng);
    for s in e.take_log() {
        let h = |n: &str| {
            s.headers
                .iter()
                .find(|(k, _)| k == n)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(h("x-github-api-version"), Some("2026-03-10"));
        assert_eq!(h("accept"), Some("application/vnd.github+json"));
        assert_eq!(h("authorization"), None);
    }
}

#[test]
fn an_unchanged_list_answers_304_and_counts_as_a_complete_check() {
    let (mut e, eng) = seeded();
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::NoChange);
    let log = e.take_log();
    assert_eq!(log.len(), 2, "releases and tags, conditional: {log:#?}");
    assert!(log
        .iter()
        .all(|s| s.headers.iter().any(|(k, _)| k == "if-none-match")));
    let cov = e
        .reader()
        .source_coverage(&Scope::SharedOnly, &e.clock.now())
        .unwrap();
    assert_eq!(cov[0].freshness, Freshness::Fresh);
    let t = e.reader().topic_coverage(&Scope::SharedOnly).unwrap();
    assert!(
        t[0].complete && t[0].covered_to.as_deref() > Some("2026-12-30T15:59:59Z"),
        "{t:?}"
    );
    assert_eq!(e.count("SELECT count(*) FROM publication"), 1);
}

#[test]
fn a_304_without_a_conditional_request_is_an_error() {
    let mut e = Ext::new();
    e.world().always = vec![("releases".into(), Ok(status(304, &[])))];
    let eng = e.github("");
    let rep = e.run(&eng);
    assert!(
        failed(&rep.status).contains("304 without a conditional"),
        "{rep:?}"
    );
    assert!(e.reader().current_publication().unwrap().is_none());
}

#[test]
fn edited_notes_become_a_new_revision_and_the_old_text_stays() {
    let (mut e, eng) = seeded();
    e.world().releases[0].body = "Corrected notes.".into();
    let rep = e.run(&eng);
    assert_eq!(
        (&rep.status, rep.revisions_added),
        (&RunStatus::Published, 1)
    );
    assert!(current(&e, 2).content.contains("Corrected notes."));
    let h = history(&e, 2);
    assert_eq!(h.len(), 2);
    assert!(h.iter().any(|r| r.content.contains("Notes for v2.0.")));
}

#[test]
fn a_moved_tag_is_seen_even_if_the_release_did_not_change() {
    let (mut e, eng) = seeded();
    e.world().tags.insert("v2.0".into(), "c".repeat(40));
    let rep = e.run(&eng);
    assert_eq!(rep.revisions_added, 1, "{rep:?}");
    assert!(current(&e, 2)
        .content
        .contains(&format!("Commit: {}", "c".repeat(40))));
}

#[test]
fn a_renamed_tag_is_the_same_release() {
    let (mut e, eng) = seeded();
    {
        let mut w = e.world();
        w.releases[0].tag = "v2.0.0".into();
        w.tags.insert("v2.0.0".into(), SHA_B.into());
    }
    e.run(&eng);
    assert_eq!(e.current().len(), 2);
    assert_eq!(e.current()["work:gh/release-2"].0, "v2.0.0");
}

#[test]
fn prereleases_are_labelled_and_drafts_are_ignored() {
    let (mut e, eng) = seeded();
    {
        let mut w = e.world();
        let mut rc = rel(3, "v3.0rc1", "2026-12-30T10:00:00Z");
        rc.prerelease = true;
        let mut draft = rel(4, "v4.0", "2026-12-30T10:00:00Z");
        draft.draft = true;
        w.releases.extend([rc, draft]);
    }
    let rep = e.run(&eng);
    assert!(
        rep.warnings.iter().any(|w| w.contains("no known commit")),
        "{rep:?}"
    );
    let r = current(&e, 3);
    assert_eq!(r.title, "r v3.0rc1 (prerelease)");
    assert!(r.content.contains("Prerelease: yes") && r.content.contains("Commit: unknown"));
    assert!(history(&e, 4).is_empty());

    // Ön sürüm tam sürüme çevrilir.
    e.world().releases[2].prerelease = false;
    e.run(&eng);
    assert_eq!(current(&e, 3).title, "r v3.0rc1");
}

#[test]
fn a_deleted_release_is_withdrawn_only_after_the_provider_confirms_it() {
    let (mut e, eng) = seeded();
    // Listede yok ama hâlâ var: korunur.
    e.world().releases[1].unlisted = true;
    let rep = e.run(&eng);
    assert!(rep.warnings[0].contains("still exists"), "{rep:?}");
    assert_eq!(e.current().len(), 2);

    let gone = e.world().releases.remove(1);
    e.world().releases[0].body = "touch".into();
    let rep = e.run(&eng);
    assert_eq!((rep.works_withdrawn, rep.works_retired), (1, 1), "{rep:?}");
    assert_eq!(e.current().len(), 1);
    assert_eq!(history(&e, 1).len(), 1, "evidence stays");
    assert_eq!(
        e.writer.work_status(&wid(1)).unwrap().unwrap().state,
        WorkState::Withdrawn
    );

    // Geri gelir.
    let mut back = gone;
    back.unlisted = false;
    e.world().releases.push(back);
    e.run(&eng);
    assert_eq!(e.current().len(), 2);
    assert_eq!(
        e.writer.work_status(&wid(1)).unwrap().unwrap().state,
        WorkState::Restored
    );
}

#[test]
fn an_empty_or_mass_deleted_list_does_not_wipe_the_source_at_once() {
    let mut e = Ext::new();
    e.world().releases = (1..=30)
        .map(|i| rel(i, &format!("v{i}"), "2026-12-20T10:00:00Z"))
        .collect();
    let eng = e.github("");
    e.run(&eng);
    e.world().releases.clear();
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Partial, "{rep:?}");
    assert_eq!(e.current().len(), 10, "only confirmed deletions");
    assert_eq!(e.run(&eng).status, RunStatus::Published);
    assert!(e.current().is_empty());
}

#[test]
fn pages_are_followed_and_a_page_limit_is_partial() {
    let mut e = Ext::new();
    {
        let mut w = e.world();
        w.per_page = 2;
        w.releases = (1..=5)
            .map(|i| rel(i, &format!("v{i}"), "2026-12-20T10:00:00Z"))
            .collect();
        w.tags = (1..=5).map(|i| (format!("v{i}"), SHA_A.into())).collect();
    }
    let small = e.github("max_pages = 2");
    let rep = e.run(&small);
    assert_eq!(rep.status, RunStatus::Partial, "{rep:?}");
    assert_eq!(e.current().len(), 4);
    let t = e.reader().topic_coverage(&Scope::SharedOnly).unwrap();
    assert!(!t[0].complete && t[0].covered_to.is_none(), "{t:?}");

    // Eksik taramadan sonra koşullu istek gönderilmez: 304, görülmemiş sayfaları gizlerdi.
    e.take_log();
    assert_eq!(e.run(&small).status, RunStatus::Partial);
    assert!(e
        .take_log()
        .iter()
        .all(|s| s.headers.iter().all(|(k, _)| k != "if-none-match")));

    let t = e.reader().topic_coverage(&Scope::SharedOnly).unwrap();
    assert!(t[0].covered_to.is_none(), "still never complete: {t:?}");

    let full = e.github("max_pages = 5");
    assert_eq!(e.run(&full).status, RunStatus::Published);
    assert_eq!(e.current().len(), 5);
    let src = SourceId::parse("src:gh").unwrap();
    assert_eq!(e.writer.published_complete(&src).unwrap(), Some(true));

    // Sonra yeniden eksik: daha önceki kapsam sınırı unutulmaz.
    let t = e.reader().topic_coverage(&Scope::SharedOnly).unwrap();
    let before = t[0].covered_to.clone();
    e.clock.advance(HOUR);
    e.take_log();
    e.run(&small);
    assert!(
        e.take_log().iter().all(|s| !s.url.contains("/releases/")),
        "a partial list says nothing about missing releases"
    );
    let t = e.reader().topic_coverage(&Scope::SharedOnly).unwrap();
    assert!(!t[0].complete);
    assert_eq!(t[0].covered_to, before);
    assert_eq!(
        e.current().len(),
        5,
        "a partial list retires nothing it did not see"
    );
}

#[test]
fn a_change_on_a_later_page_is_not_hidden_by_a_304_on_the_first() {
    let mut e = Ext::new();
    {
        let mut w = e.world();
        w.per_page = 2;
        w.releases = (1..=4)
            .map(|i| rel(i, &format!("v{i}"), "2026-12-20T10:00:00Z"))
            .collect();
    }
    let eng = e.github("");
    e.run(&eng);
    e.world().releases[3].body = "edited on page two".into();
    assert_eq!(e.run(&eng).status, RunStatus::Published);
    assert!(current(&e, 4).content.contains("edited on page two"));
}

#[test]
fn tag_pages_stop_once_every_release_is_resolved() {
    let mut e = Ext::new();
    {
        let mut w = e.world();
        w.per_page = 2;
        w.releases = vec![rel(1, "v1", "2026-12-20T10:00:00Z")];
        w.tags = (0..50)
            .map(|i| (format!("ci/{i:03}"), SHA_B.into()))
            .collect();
        w.tags.insert("v1".into(), SHA_A.into());
    }
    let eng = e.github("");
    let rep = e.run(&eng);
    assert_eq!(rep.status, RunStatus::Published, "not partial: {rep:?}");
    assert_eq!(rep.requests, 2);
    assert!(current(&e, 1).content.contains(SHA_A));
    assert_eq!(e.run(&eng).status, RunStatus::NoChange);
}

#[test]
fn changed_settings_ignore_old_validators() {
    let (mut e, _) = seeded();
    let bare = e.engine_from(
        "[source]\nid = \"src:gh\"\ndisplay_name = \"R releases\"\nlicense = \"MIT\"\nattribution = \"R\"\n\
         [github_release]\nrepo = \"o/r\"\ntopics_file = \"topics.json\"\n",
        "worker-1",
    );
    let rep = e.run(&bare);
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert!(!current(&e, 2).content.contains("Notes for"));
}

#[test]
fn rate_limits_stop_requests_until_the_time_the_provider_names() {
    let (mut e, eng) = seeded();
    let reset = parse_epoch(&e.clock.now()).unwrap() + 1800;
    e.world().script = vec![(
        "releases".into(),
        Ok(status(
            403,
            &[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", &reset.to_string()),
            ],
        )),
    )];
    let rep = e.run(&eng);
    assert!(failed(&rep.status).contains("rate limit"), "{rep:?}");
    assert_eq!(e.take_log().len(), 1);
    assert!(failed(&e.run(&eng).status).contains("asked us to wait"));
    assert!(e.take_log().is_empty());
    e.clock.advance(1801);
    assert_eq!(e.run(&eng).status, RunStatus::NoChange);
}

#[test]
fn a_successful_answer_that_spends_the_quota_is_used_and_then_waits() {
    let (mut e, eng) = seeded();
    let reset = (parse_epoch(&e.clock.now()).unwrap() + 600).to_string();
    let body = serde_json::json!([]).to_string();
    let mut last = ok(body);
    last.headers = vec![
        ("x-ratelimit-remaining".into(), "0".into()),
        ("x-ratelimit-reset".into(), reset),
    ];
    e.world().script = vec![("releases".into(), Ok(last))];
    let rep = e.run(&eng);
    assert!(
        failed(&rep.status).contains("asked us to wait"),
        "the next page must wait: {rep:?}"
    );
    assert_eq!(e.take_log().len(), 1);
    assert_eq!(e.current().len(), 2);
}

#[test]
fn missing_or_forbidden_repositories_are_failures_not_deletions() {
    for code in [401, 403, 404, 410, 451] {
        let (mut e, eng) = seeded();
        e.world().always = vec![("o/r".into(), Ok(status(code, &[])))];
        let rep = e.run(&eng);
        assert!(
            failed(&rep.status).contains(&format!("http {code}")),
            "{rep:?}"
        );
        assert_eq!(e.current().len(), 2);
    }
}

#[test]
fn hostile_or_broken_release_data_is_rejected() {
    for (body, needle) in [
        ("{\"message\":\"hi\"}", "unexpected response"),
        ("[{\"id\":1}]", "unexpected response"),
        ("[", "unexpected response"),
    ] {
        let mut e = Ext::new();
        e.world().always = vec![("releases".into(), Ok(ok(body)))];
        let eng = e.github("");
        let rep = e.run(&eng);
        assert!(failed(&rep.status).contains(needle), "{rep:?}");
    }
    let (mut e, eng) = seeded();
    {
        let mut w = e.world();
        for (i, url) in [
            "https://evil.example/o/r/releases/tag/x",
            "https://github.com/other/r/releases/tag/x",
            "https://github.com/o/r/releases/tag/x y",
            "javascript:alert(1)",
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = rel(10 + i as u64, "v9", "2026-12-20T10:00:00Z");
            r.url = Some(url.into());
            w.releases.push(r);
        }
        w.releases.push(rel(20, "v8", "sometime"));
    }
    let rep = e.run(&eng);
    assert_eq!(rep.rejections.len(), 5, "{rep:?}");
    assert_eq!(e.current().len(), 2);
}

#[test]
fn next_pages_and_redirects_stay_on_the_approved_host() {
    let mut e = Ext::new();
    let mut page = ok("[]");
    page.headers = vec![(
        "link".into(),
        "<https://evil.example/releases?page=2>; rel=\"next\"".into(),
    )];
    e.world().always = vec![("releases".into(), Ok(page))];
    let eng = e.github("");
    assert!(failed(&e.run(&eng).status).contains("unapproved address"));

    for (to, needle) in [
        ("https://evil.example/", "not approved"),
        (
            "http://api.github.com/repos/o/r/releases",
            "unsupported redirect",
        ),
        ("https://169.254.169.254/latest", "not approved"),
        ("", "unsupported redirect"),
    ] {
        let mut e = Ext::new();
        e.world().always = vec![("releases".into(), Ok(status(302, &[("location", to)])))];
        let eng = e.github("");
        let rep = e.run(&eng);
        assert!(failed(&rep.status).contains(needle), "{to}: {rep:?}");
        assert_eq!(e.take_log().len(), 1, "the target was never contacted");
    }

    // Kendine dönen yönlendirme sonsuza gitmez; onaylı adrese yapılan izlenir.
    let mut e = Ext::new();
    e.world().always = vec![(
        "releases".into(),
        Ok(status(301, &[("location", "/repos/o/r/releases?x")])),
    )];
    let eng = e.github("");
    assert!(failed(&e.run(&eng).status).contains("too many redirects"));
    assert_eq!(e.take_log().len(), 4);
    e.world().always.clear();
    e.world().script = vec![(
        "releases".into(),
        Ok(status(
            301,
            &[("location", "/repos/o/r/releases?per_page=100")],
        )),
    )];
    assert!(!matches!(e.run(&eng).status, RunStatus::Failed(_)));
}

#[test]
fn oversized_and_compressed_answers_are_refused() {
    let mut e = Ext::new();
    e.world().releases = vec![rel(1, "v1", "2026-12-20T10:00:00Z")];
    e.world().releases[0].body = "x".repeat(20_000);
    let eng = e.github("max_response_bytes = 10000");
    assert!(failed(&e.run(&eng).status).contains("larger than 10000 bytes"));

    let mut e = Ext::new();
    let mut r = ok("[]");
    r.headers = vec![("content-encoding".into(), "gzip".into())];
    e.world().always = vec![("releases".into(), Ok(r))];
    let eng = e.github("");
    assert!(failed(&e.run(&eng).status).contains("compressed"));
}

#[test]
fn two_sources_of_one_provider_share_the_rate_limit() {
    let (mut e, eng) = seeded();
    e.world().script = vec![(
        "releases".into(),
        Ok(status(429, &[("retry-after", "900")])),
    )];
    e.run(&eng);
    e.take_log();
    let other = e.engine_from(
        "[source]\nid = \"src:gh-two\"\ndisplay_name = \"R again\"\nlicense = \"MIT\"\nattribution = \"R\"\n\
         [github_release]\nrepo = \"o/r\"\n",
        "worker-2",
    );
    assert!(failed(&e.run(&other).status).contains("asked us to wait"));
    assert!(e.take_log().is_empty());
}

#[test]
fn configuration_mistakes_are_named() {
    let e = Ext::new();
    let src =
        "[source]\nid = \"src:x\"\ndisplay_name = \"X\"\nlicense = \"MIT\"\nattribution = \"X\"\n";
    let arxiv = "[arxiv]\ntopics_file = \"topics.json\"\n";
    for (toml, needle) in [
        (src.to_owned(), "exactly one of"),
        (
            format!("{src}{arxiv}[github_release]\nrepo = \"o/r\"\n"),
            "exactly one of",
        ),
        (format!("{src}[arxiv]\n"), "topics_file"),
        (
            format!("{src}[arxiv]\ntopics_file = \"no.json\"\n"),
            "no.json",
        ),
        (
            format!("{src}{arxiv}topics = [\"nope\"]\n"),
            "not in the catalog",
        ),
        (format!("{src}{arxiv}surprise = 1\n"), "surprise"),
        (format!("{src}{arxiv}overlap_hours = 1\n"), "overlap_hours"),
        (format!("{src}{arxiv}page_size = 5000\n"), "page_size"),
        (format!("{src}{arxiv}oai_sets = [\"cs&x=1\"]\n"), "oai_sets"),
        (
            format!("{src}{arxiv}max_response_bytes = 1\n"),
            "max_response_bytes",
        ),
        (format!("{src}{arxiv}timeout_secs = 0\n"), "timeout_secs"),
        (
            format!("{src}{arxiv}[schedule]\npoll_secs = 600\n"),
            "at least 3600",
        ),
        (
            format!("{src}[github_release]\nrepo = \"o/r\"\n[schedule]\npoll_secs = 60\n"),
            "at least 300",
        ),
        (
            format!("{src}[github_release]\nrepo = \"../r\"\n"),
            "owner/repo",
        ),
        (
            format!("{src}[github_release]\nrepo = \"o/r/x\"\n"),
            "owner/repo",
        ),
        (
            format!("{src}[github_release]\nrepo = \"o/r?x\"\n"),
            "owner/repo",
        ),
        (
            format!("{src}[github_release]\nrepo = \"o/r\"\nmax_pages = 0\n"),
            "max_pages",
        ),
        ("nonsense".into(), ""),
    ] {
        match SourceConfig::from_toml(&toml, e.dir.path()) {
            Err(err) => assert!(err.to_string().contains(needle), "{needle}: {err}"),
            Ok(_) => panic!("accepted: {toml}"),
        }
    }
    let ok = SourceConfig::from_toml(&format!("{src}{arxiv}"), e.dir.path()).unwrap();
    assert_eq!(ok.schedule().poll_secs, 12 * 3600);
    let ok = SourceConfig::from_toml(
        &format!("{src}[github_release]\nrepo = \"o/r\"\n"),
        e.dir.path(),
    )
    .unwrap();
    assert_eq!(ok.schedule().poll_secs, 4 * 3600);
}

#[test]
fn a_missing_token_variable_is_an_error_that_does_not_leak() {
    let e = Ext::new();
    let toml =
        "[source]\nid = \"src:x\"\ndisplay_name = \"X\"\nlicense = \"MIT\"\nattribution = \"X\"\n\
                [github_release]\nrepo = \"o/r\"\ntoken_env = \"CVM_TEST_TOKEN_THAT_IS_NOT_SET\"\n";
    let SourceConfig::External(cfg) = SourceConfig::from_toml(toml, e.dir.path()).unwrap() else {
        panic!()
    };
    let err = cvm_sync::ExternalEngine::new(cfg, e.fake.clone(), e.clock.clone(), "w")
        .err()
        .expect("must fail");
    assert!(err
        .to_string()
        .contains("CVM_TEST_TOKEN_THAT_IS_NOT_SET is not set"));
}

#[test]
fn the_shipped_example_configs_and_catalog_are_valid() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
    let mut external = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|x| x == "toml") {
            if let SourceConfig::External(c) =
                SourceConfig::load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            {
                assert!(!c.topics.is_empty(), "{}", path.display());
                external += 1;
            }
        }
    }
    assert!(external >= 2);
}
