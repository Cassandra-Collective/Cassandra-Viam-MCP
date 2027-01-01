mod common;
use common::*;
use cvm_core::envelope::Freshness;
use cvm_core::ids::SourceId;
use cvm_core::search::Scope;
use cvm_store::Writer;
use cvm_sync::time::{add_secs, format_epoch, Clock};
use cvm_sync::webhook::{hmac_sha256, WebhookGate, WebhookOutcome};
use cvm_sync::{RunStatus, SyncEngine};
use std::sync::Arc;

fn src() -> SourceId {
    SourceId::parse("src:cassandra").unwrap()
}

fn seeded() -> Env {
    Env::with(|r| {
        seed_cassandra_like(r);
    })
}

fn pub_count(env: &Env) -> i64 {
    env.reader().publication_count().unwrap()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---- R1: hipotez → stage → ADR, aynı commit, çözülen atıflar -----------------------------------

#[test]
fn first_sync_links_hypothesis_stage_and_adr_at_one_commit_and_every_citation_resolves() {
    let mut env = seeded();
    let head = env.remote.head();
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert_eq!(rep.commit.as_deref(), Some(head.as_str()));
    assert_eq!(
        (rep.files_in_scope, rep.works_mapped, rep.revisions_added),
        (4, 5, 5)
    );
    assert!(
        rep.rejections.is_empty() && rep.warnings.is_empty(),
        "{rep:?}"
    );

    let r = env.reader();
    let p = r.current_publication().unwrap().unwrap();
    assert_eq!(p.watermark, T0);
    let members = r.members(p.id, &Scope::SharedOnly).unwrap();
    let names: Vec<String> = members.iter().map(|(w, _)| w.to_string()).collect();
    assert_eq!(
        names,
        vec![
            "work:cassandra/adr-0019",
            "work:cassandra/agent-guide",
            "work:cassandra/hypothesis-027",
            "work:cassandra/stage-61",
            "work:cassandra/stage-62"
        ]
    );
    // Her atıf: aynı commit'e işaret eder ve commit + yol (+ satır aralığı) saklanan içeriği BİREBİR verir.
    for (_, rev) in &members {
        let s = r.revision(rev, &Scope::SharedOnly).unwrap().unwrap();
        assert_eq!(commit_of(&s.locator), head);
        assert_citation_resolves(&env.remote, &s.locator, &s.content);
    }
    // Tek bir soru, zincirin üç halkasını da bulur: hipotez, stage sonucu, ADR.
    let found: Vec<String> = env
        .hits("context utilization coherence probe")
        .into_iter()
        .map(|h| h.0)
        .collect();
    for expected in [
        "work:cassandra/hypothesis-027",
        "work:cassandra/stage-62",
        "work:cassandra/adr-0019",
    ] {
        assert!(
            found.iter().any(|f| f == expected),
            "{expected} not in {found:?}"
        );
    }
    // Stage bölümünün locator'ı bölüm ve satır aralığını taşır.
    let (_, rev62) = members
        .iter()
        .find(|(w, _)| w.as_str().ends_with("stage-62"))
        .unwrap();
    let s62 = r.revision(rev62, &Scope::SharedOnly).unwrap().unwrap();
    match &s62.locator {
        cvm_core::envelope::Locator::Git {
            section,
            line_start,
            line_end,
            repo,
            git_ref,
            ..
        } => {
            assert_eq!(
                section.as_deref(),
                Some("stage-62---h027-context-utilization-probe")
            );
            assert_eq!((*line_start, *line_end), (Some(8), Some(9)));
            assert_eq!(
                (repo.as_str(), git_ref.as_str()),
                ("Cassandra-Collective/CASSANDRA", "main")
            );
        }
        other => panic!("{other:?}"),
    }
    // Tarihler: kaynağın söylediği güncelleme = dosyayı son değiştiren commit'in zamanı; keşif/kabul = koşu zamanı.
    assert_eq!(
        s62.dates.source_updated_at.as_deref(),
        Some(format_epoch(1_793_003_600).as_str())
    );
    assert_eq!(s62.dates.discovered_at.as_deref(), Some(T0));
    assert_eq!(s62.dates.admitted_at.as_deref(), Some(T0));

    // Koşu kaydı: staging cursor = işlenen commit; sağlık yenilendi; sayımlar ve notlar yazıldı.
    assert_eq!(env.run_outcomes(), vec!["succeeded"]);
    let stats = env.writer.sync_stats(&src()).unwrap();
    assert_eq!(stats.last_succeeded_cursor.as_deref(), Some(head.as_str()));
    let cov = r.source_coverage(&Scope::SharedOnly, T0).unwrap();
    assert_eq!(
        (cov[0].freshness, cov[0].last_successful_refresh.as_deref()),
        (Freshness::Fresh, Some(T0))
    );
    let notes = env.notes_of_last_run().unwrap();
    assert!(
        notes.contains(&format!("commit {head}")) && notes.contains("skipped 2 out-of-scope paths"),
        "{notes}"
    );
}

#[test]
fn a_second_run_on_the_same_commit_changes_nothing_but_renews_health() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();
    env.advance(7200);
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(rep.status, RunStatus::NoChange);
    assert_eq!(pub_count(&env), 1, "no new publication bloat");
    assert_eq!(env.run_outcomes(), vec!["succeeded", "succeeded"]);
    let cov = env
        .reader()
        .source_coverage(&Scope::SharedOnly, "2026-11-08T12:00:00Z")
        .unwrap();
    assert_eq!(
        (cov[0].freshness, cov[0].last_successful_refresh.as_deref()),
        (Freshness::Fresh, Some("2026-11-08T12:00:00Z"))
    );
}

#[test]
fn editing_a_file_adds_a_revision_and_the_old_publication_keeps_the_old_content() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();
    let p1 = env.reader().current_publication().unwrap().unwrap();

    env.remote.write(
        "docs/hypotheses/027-context-utilization.md",
        "# Hypothesis 027\n\nRevised wording about marmots.\n",
    );
    env.remote.commit("edit hypothesis");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(rep.status, RunStatus::Published);
    assert_eq!(
        (
            rep.revisions_added,
            rep.locations_updated,
            rep.works_retired
        ),
        (1, 0, 0)
    );
    assert!(env
        .hits("marmots")
        .iter()
        .any(|h| h.0.ends_with("hypothesis-027")));
    assert!(
        env.hits("coherence")
            .iter()
            .all(|h| !h.0.ends_with("hypothesis-027")),
        "old wording left current search"
    );

    let r = env.reader();
    let old = r
        .search(p1.id, &Scope::SharedOnly, "coherence", 20)
        .unwrap();
    assert!(
        old.iter()
            .any(|h| h.revision.work_id.as_str().ends_with("hypothesis-027")),
        "as_of the first publication"
    );
    let hist = r
        .history(
            &cvm_core::ids::WorkId::parse("work:cassandra/hypothesis-027").unwrap(),
            &Scope::SharedOnly,
        )
        .unwrap();
    assert_eq!(hist.len(), 2);
}

#[test]
fn a_line_shift_alone_publishes_a_new_location_without_a_new_revision() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();
    let p1 = env.reader().current_publication().unwrap().unwrap();

    // Stage 61'e bir satır eklenir: stage-61 yeni revision, stage-62 AYNI içerik ama bir satır aşağıda.
    env.remote.write(
        "experiments/tiny_language_lab/RESULTS.md",
        &RESULTS_V1.replace("baseline numbers\n", "baseline numbers\nextra line\n"),
    );
    let c2 = env.remote.commit("grow stage 61");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(rep.status, RunStatus::Published);
    assert_eq!(
        (rep.revisions_added, rep.locations_updated),
        (1, 1),
        "{rep:?}"
    );

    let r = env.reader();
    let lines = |pid: i64| match &r
        .search(pid, &Scope::SharedOnly, "probe outcome", 5)
        .unwrap()[0]
        .revision
        .locator
    {
        cvm_core::envelope::Locator::Git {
            line_start,
            line_end,
            ..
        } => (line_start.unwrap(), line_end.unwrap()),
        _ => unreachable!(),
    };
    let now = r.current_publication().unwrap().unwrap();
    assert_eq!(
        lines(p1.id),
        (8, 9),
        "the first publication still cites the old lines"
    );
    assert_eq!(
        lines(now.id),
        (9, 10),
        "the current publication cites the shifted lines"
    );
    let hit = &r
        .search(now.id, &Scope::SharedOnly, "probe outcome", 5)
        .unwrap()[0]
        .revision;
    assert_eq!(commit_of(&hit.locator), c2);
    assert_citation_resolves(&env.remote, &hit.locator, &hit.content);
}

#[test]
fn a_pure_rename_keeps_the_work_and_moves_the_citation_to_the_new_path() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();
    let p1 = env.reader().current_publication().unwrap().unwrap();

    env.remote.mv(
        "docs/hypotheses/027-context-utilization.md",
        "docs/hypotheses/027-context-and-coherence.md",
    );
    env.remote.commit("rename hypothesis file");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(
        rep.status,
        RunStatus::Published,
        "a rename alone must still publish"
    );
    assert_eq!(
        (
            rep.revisions_added,
            rep.locations_updated,
            rep.works_retired
        ),
        (0, 1, 0)
    );
    let now = env.hits("hypothesis utilization");
    assert!(
        now.contains(&(
            "work:cassandra/hypothesis-027".into(),
            "docs/hypotheses/027-context-and-coherence.md".into()
        )),
        "{now:?}"
    );
    assert!(
        now.iter()
            .all(|(_, p)| p != "docs/hypotheses/027-context-utilization.md"),
        "former path retired from current search"
    );

    let r = env.reader();
    let then = r
        .search(p1.id, &Scope::SharedOnly, "hypothesis utilization", 20)
        .unwrap();
    assert!(
        then.iter()
            .any(|h| path_of(&h.revision.locator) == "docs/hypotheses/027-context-utilization.md"),
        "as_of the old publication"
    );
}

#[test]
fn a_deleted_file_retires_its_work_but_history_stays_readable() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();
    let p1 = env.reader().current_publication().unwrap().unwrap();
    let rev = env
        .reader()
        .members(p1.id, &Scope::SharedOnly)
        .unwrap()
        .into_iter()
        .find(|(w, _)| w.as_str().ends_with("adr-0019"))
        .unwrap()
        .1;

    env.remote.remove("docs/decisions/0019-window-limit.md");
    env.remote.commit("drop ADR");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(
        (rep.status.clone(), rep.works_retired),
        (RunStatus::Published, 1)
    );
    assert!(
        env.hits("window limit").is_empty(),
        "gone from current search"
    );
    let r = env.reader();
    assert_eq!(
        r.search(p1.id, &Scope::SharedOnly, "window limit", 5)
            .unwrap()
            .len(),
        1,
        "still there as_of the first publication"
    );
    assert!(
        r.revision(&rev, &Scope::SharedOnly).unwrap().is_some(),
        "the revision itself is immutable history"
    );
}

// ---- güvenlik: reddedilenler ---------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn unsafe_entries_are_rejected_and_reported_never_ingested() {
    let mut env = seeded();
    env.remote
        .symlink("docs/hypotheses/028-link.md", "../../AGENT.md");
    env.remote
        .write("docs/decisions/0020-big.md", &"x".repeat(5000));
    env.remote
        .write_bytes("docs/hypotheses/029-bin.md", b"abc\0def");
    env.remote
        .write_bytes("docs/hypotheses/030-latin1.md", &[0xff, 0xfe, b'a']);
    env.remote
        .write("docs/hypotheses/figure.png", "not markdown");
    env.remote
        .write("docs/decisions/0021-x.codex-draft.md", "# draft\n");
    env.remote.gitlink("docs/decisions/vendor-sub");
    env.remote.commit("add hostile entries");

    let rep = env
        .engine_with(env.config(100, 2000, "shared"), "w")
        .run_once(&mut env.writer)
        .unwrap();

    assert_eq!(
        rep.status,
        RunStatus::Published,
        "policy rejections are not failures: {rep:?}"
    );
    let reasons: Vec<String> = rep
        .rejections
        .iter()
        .map(|r| format!("{}: {}", r.path, r.reason))
        .collect();
    for needle in [
        "docs/hypotheses/028-link.md: symlink",
        "docs/decisions/0020-big.md: too large",
        "docs/hypotheses/029-bin.md: binary content",
        "docs/hypotheses/030-latin1.md: content is not valid UTF-8",
        "docs/decisions/vendor-sub: submodule",
    ] {
        assert!(
            reasons.iter().any(|r| r.starts_with(needle)),
            "missing `{needle}` in {reasons:#?}"
        );
    }
    assert_eq!(
        rep.rejections.len(),
        5,
        "png and draft are skipped/unmapped, not rejections: {reasons:#?}"
    );
    assert!(
        rep.excluded
            .contains(&"docs/decisions/0021-x.codex-draft.md".to_string()),
        "{:?}",
        rep.excluded
    );

    let r = env.reader();
    let p = r.current_publication().unwrap().unwrap();
    let names: Vec<String> = r
        .members(p.id, &Scope::SharedOnly)
        .unwrap()
        .iter()
        .map(|(w, _)| w.to_string())
        .collect();
    assert_eq!(names.len(), 5, "only the original five works: {names:?}");
    for bad in [
        "hypothesis-028",
        "adr-0020",
        "hypothesis-029",
        "hypothesis-030",
        "adr-0021",
    ] {
        assert!(
            names.iter().all(|n| !n.ends_with(bad)),
            "{bad} must not exist"
        );
    }
    // Symlink hedefinin içeriği (AGENT.md) başka bir work altında İKİNCİ KEZ görünmez.
    assert_eq!(env.hits("agents work").len(), 1);
    let notes = env.notes_of_last_run().unwrap();
    assert!(
        notes.contains("rejected docs/hypotheses/028-link.md: symlink"),
        "{notes}"
    );
}

#[cfg(unix)]
#[test]
fn a_tracked_file_that_becomes_a_symlink_is_retired_not_followed() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();

    env.remote.remove("AGENT.md");
    env.remote.symlink("AGENT.md", "docs/other.md");
    env.remote.commit("AGENT.md -> symlink");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(
        (rep.status.clone(), rep.works_retired),
        (RunStatus::Published, 1)
    );
    assert!(rep
        .rejections
        .iter()
        .any(|r| r.path == "AGENT.md" && r.reason == "symlink"));
    assert!(env.hits("agents work").is_empty());
    assert!(
        env.hits("not in scope").is_empty(),
        "the symlink target was never read"
    );
}

#[cfg(unix)]
#[test]
fn hooks_planted_in_the_mirror_never_run() {
    use std::os::unix::fs::PermissionsExt;
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();

    let mirror = env.mirror_dir();
    let marker = env.dir.path().join("HOOK_RAN");
    std::fs::create_dir_all(mirror.join("hooks")).unwrap();
    let hook = mirror.join("hooks/reference-transaction");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Kontrol: sertleştirme OLMADAN aynı hook çalışır (test anlamlı).
    let head = env.remote.head();
    let ok = std::process::Command::new("git")
        .args([
            "--git-dir",
            mirror.to_str().unwrap(),
            "update-ref",
            "refs/control",
            &head,
        ])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .unwrap();
    if !(ok.success() && marker.exists()) {
        // Bu ortamdaki git hook'ları yok sayıyor (ör. korumalı sandbox): kontrol kanıtlanamaz, test anlamsız olur.
        // Sessizce geçmek yerine açıkça belirtilir. GitHub Actions (ubuntu) hook'ları çalıştırır, orada test anlamlıdır.
        eprintln!("INCONCLUSIVE: plain git did not run the planted hook here; cannot prove the sync hardening");
        return;
    }
    std::fs::remove_file(&marker).unwrap();

    env.remote.write("AGENT.md", "# Agent guide\n\nchanged\n");
    env.remote.commit("trigger a ref update in the mirror");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published);
    assert!(
        !marker.exists(),
        "the sync's git calls must not execute hooks"
    );
}

// ---- R3: tazelik ve başarısızlık davranışı ---------------------------------------------------------

#[test]
fn a_cap_hit_is_partial_publishes_only_what_it_read_retires_nothing_and_does_not_advance_the_cursor(
) {
    let mut env = seeded();
    let c1 = env.remote.head();
    env.engine().run_once(&mut env.writer).unwrap();

    env.remote
        .write("AGENT.md", "# Agent guide\n\nchanged wording\n");
    env.remote.write(
        "experiments/tiny_language_lab/RESULTS.md",
        &RESULTS_V1.replace("probe outcome text", "new probe text"),
    );
    let c2 = env.remote.commit("edit two files");
    env.advance(3600);

    // 4 izinli dosya var, sınır 2: yola göre ilk ikisi (AGENT.md, 0019) okunur.
    let rep = env
        .engine_with(env.config(2, 100_000, "shared"), "w")
        .run_once(&mut env.writer)
        .unwrap();
    assert_eq!(rep.status, RunStatus::Partial, "{rep:?}");
    assert!(rep.warnings.iter().any(|w| w.contains("scan truncated")));
    assert_eq!(
        rep.works_retired, 0,
        "an incomplete scan never retires anything"
    );
    assert!(
        rep.publication.is_some(),
        "what was read is still published"
    );

    let r = env.reader();
    let p = r.current_publication().unwrap().unwrap();
    assert_eq!(
        r.members(p.id, &Scope::SharedOnly).unwrap().len(),
        5,
        "unread works stay current"
    );
    assert!(
        !env.hits("changed wording").is_empty(),
        "inspected file was updated"
    );
    assert!(
        !env.hits("probe outcome text").is_empty(),
        "uninspected section still shows its previous content"
    );
    let stats = env.writer.sync_stats(&src()).unwrap();
    assert_eq!(
        stats.last_succeeded_cursor.as_deref(),
        Some(c1.as_str()),
        "partial must not advance the cursor"
    );
    assert_eq!(env.run_outcomes(), vec!["succeeded", "partial"]);

    // Sınır yeterli olunca aynı commit baştan taranır ve tamamlanır.
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published);
    assert!(!env.hits("new probe text").is_empty());
    assert_eq!(
        env.writer
            .sync_stats(&src())
            .unwrap()
            .last_succeeded_cursor
            .as_deref(),
        Some(c2.as_str())
    );
}

#[test]
fn a_failed_fetch_is_recorded_keeps_the_snapshot_backs_off_and_recovers() {
    let mut env = seeded();
    let engine = env.engine();
    engine.run_once(&mut env.writer).unwrap();
    let p1 = env.reader().current_publication().unwrap().unwrap();

    // Uzak depo erişilemez olur.
    let git_dir = env.remote.path().join(".git");
    let off = env.remote.path().join(".git.off");
    std::fs::rename(&git_dir, &off).unwrap();

    env.advance(1800);
    let rep = engine.run_once(&mut env.writer).unwrap();
    assert!(
        matches!(&rep.status, RunStatus::Failed(m) if m.contains("git fetch")),
        "{:?}",
        rep.status
    );
    assert_eq!(
        env.reader().current_publication().unwrap().unwrap().id,
        p1.id,
        "previous snapshot untouched"
    );
    assert!(!env.hits("coherence").is_empty(), "and still readable");
    let stats = env.writer.sync_stats(&src()).unwrap();
    assert_eq!(stats.consecutive_failures, 1);
    let cov = env
        .reader()
        .source_coverage(&Scope::SharedOnly, "2026-11-08T10:30:00Z")
        .unwrap();
    assert_eq!(
        cov[0].last_successful_refresh.as_deref(),
        Some(T0),
        "a failure never renews the success time"
    );
    let err: Option<String> = env
        .writer
        .raw()
        .query_row(
            "SELECT error FROM sync_run ORDER BY sync_run_id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(err.unwrap().contains("git fetch"));

    // Geri çekilme: 60 sn ±%10 → 30 sn sonra henüz değil, 120 sn sonra evet.
    env.advance(30);
    assert!(engine.run_if_due(&mut env.writer).unwrap().is_none());
    env.advance(90);
    let again = engine
        .run_if_due(&mut env.writer)
        .unwrap()
        .expect("due after the backoff");
    assert!(matches!(again.status, RunStatus::Failed(_)));
    assert_eq!(
        env.writer.sync_stats(&src()).unwrap().consecutive_failures,
        2
    );
    env.advance(60);
    assert!(
        engine.run_if_due(&mut env.writer).unwrap().is_none(),
        "second failure waits ~120 s, not 60"
    );

    // Depo geri gelir → başarı, hata serisi sıfırlanır, sağlık yenilenir.
    std::fs::rename(&off, &git_dir).unwrap();
    env.advance(120);
    let ok = engine.run_if_due(&mut env.writer).unwrap().expect("due");
    assert_eq!(ok.status, RunStatus::NoChange);
    let stats = env.writer.sync_stats(&src()).unwrap();
    assert_eq!(stats.consecutive_failures, 0);
    let cov = env
        .reader()
        .source_coverage(&Scope::SharedOnly, &env.clock.now())
        .unwrap();
    assert_eq!(cov[0].freshness, Freshness::Fresh);
}

#[test]
fn a_failed_publish_leaves_the_previous_snapshot_and_a_retry_completes_idempotently() {
    let mut env = seeded();
    let c1 = env.remote.head();
    env.engine().run_once(&mut env.writer).unwrap();

    env.remote.write(
        "docs/hypotheses/027-context-utilization.md",
        "# Hypothesis 027\n\nRevised wording about marmots.\n",
    );
    env.remote.commit("edit");
    // Saat geriye gider → yayın reddedilir ("created_at yayın zamanından önce").
    env.clock.set("2026-11-08T09:00:00Z");
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert!(
        matches!(&rep.status, RunStatus::Failed(m) if m.contains("before the current publication")),
        "{:?}",
        rep.status
    );
    assert_eq!(pub_count(&env), 1);
    assert!(
        env.hits("marmots").is_empty() && !env.hits("coherence").is_empty(),
        "old content still served"
    );
    let staged: i64 = env
        .writer
        .raw()
        .query_row("SELECT count(*) FROM source_revision", [], |r| r.get(0))
        .unwrap();
    assert_eq!(staged, 6, "the new revision was staged but not published");
    assert_eq!(
        env.writer
            .sync_stats(&src())
            .unwrap()
            .last_succeeded_cursor
            .as_deref(),
        Some(c1.as_str())
    );
    assert!(env.writer.verify().unwrap().is_empty());

    env.clock.set("2026-11-08T11:00:00Z");
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published);
    assert_eq!(
        rep.revisions_added, 0,
        "already staged by the failed run: replay is idempotent"
    );
    assert!(!env.hits("marmots").is_empty());
    let after: i64 = env
        .writer
        .raw()
        .query_row("SELECT count(*) FROM source_revision", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, 6);
}

#[test]
fn a_cold_start_with_nothing_in_scope_succeeds_without_inventing_a_snapshot() {
    let mut env = Env::with(|r| {
        r.write("src/main.rs", "fn main() {}\n");
        r.commit("only code");
    });
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::NoChange);
    assert!(
        env.reader().current_publication().unwrap().is_none(),
        "no snapshot exists"
    );
    let cov = env
        .reader()
        .source_coverage(&Scope::SharedOnly, T0)
        .unwrap();
    assert_eq!(
        cov[0].freshness,
        Freshness::Fresh,
        "the check itself succeeded"
    );
    assert!(env.hits("anything").is_empty());
}

#[test]
fn a_missing_branch_fails_cleanly_and_the_source_reports_unavailable() {
    let mut env = seeded();
    let mut cfg = env.config(100, 100_000, "shared");
    cfg.git.git_ref = "does-not-exist".into();
    let rep = env.engine_with(cfg, "w").run_once(&mut env.writer).unwrap();
    assert!(matches!(rep.status, RunStatus::Failed(_)));
    assert!(env.reader().current_publication().unwrap().is_none());
    let cov = env
        .reader()
        .source_coverage(&Scope::SharedOnly, T0)
        .unwrap();
    assert_eq!(cov[0].freshness, Freshness::Unavailable);
}

// ---- kira (lease) ---------------------------------------------------------------------------------

#[test]
fn a_held_lease_blocks_the_run_and_an_expired_one_is_taken_over() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();

    env.advance(60);
    let now = env.clock.now();
    assert!(env
        .writer
        .acquire_lease(&src(), "other-worker", &now, &add_secs(&now, 900).unwrap())
        .unwrap());

    env.advance(60);
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::LeaseHeld);
    assert_eq!(
        env.run_outcomes(),
        vec!["succeeded"],
        "a blocked attempt records nothing"
    );

    env.advance(900); // 'other-worker' kirasının süresi doldu
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::NoChange);
    assert!(
        !env.writer
            .holds_lease(&src(), "worker-1", &env.clock.now())
            .unwrap(),
        "released after the run"
    );
    assert!(!env
        .writer
        .holds_lease(&src(), "other-worker", &env.clock.now())
        .unwrap());
}

#[test]
fn a_worker_that_loses_its_lease_before_publishing_cannot_publish() {
    let mut env = seeded();
    let (db_path, clock) = (env.db_path.clone(), env.clock.clone());
    let engine = SyncEngine::new(
        env.config(100, 100_000, "shared"),
        env.clock.clone() as Arc<dyn Clock>,
        "worker-a",
    )
    .unwrap()
    .with_before_publish_hook(move || {
        // Bu işçi takılır; kira süresi dolar ve başka bir işçi kaynağı devralır.
        clock.advance(901);
        let mut other = Writer::open(&db_path).unwrap();
        let now = clock.now();
        assert!(other
            .acquire_lease(&src(), "worker-b", &now, &add_secs(&now, 900).unwrap())
            .unwrap());
    });

    let rep = engine.run_once(&mut env.writer).unwrap();
    assert!(
        matches!(&rep.status, RunStatus::Failed(m) if m.contains("lease lost")),
        "{:?}",
        rep.status
    );
    assert!(
        env.reader().current_publication().unwrap().is_none(),
        "the stale worker published nothing"
    );
    assert!(
        env.writer
            .holds_lease(&src(), "worker-b", &env.clock.now())
            .unwrap(),
        "and did not steal the lease back"
    );
}

// ---- geçmiş yeniden yazımı, çakışmalar, biçim ---------------------------------------------------------

#[test]
fn a_force_push_is_detected_and_citations_on_dropped_commits_are_refreshed() {
    let mut env = seeded();
    let c1 = env.remote.head();
    env.engine().run_once(&mut env.writer).unwrap();

    // c2 yeni bir dosya ekler; senkronize edilir (konumu c2).
    let new_file = "# Hypothesis 028\n\nAdded on a commit that will be dropped.\n";
    env.remote.write("docs/hypotheses/028-dropped.md", new_file);
    let c2 = env.remote.commit("c2");
    env.advance(3600);
    env.engine().run_once(&mut env.writer).unwrap(); // cursor = c2

    // c2 geçmişten silinir; c3, c1'in başka bir çocuğudur ve AYNI dosyayı AYNI içerikle yeniden ekler.
    env.remote.git(&["reset", "-q", "--hard", &c1]);
    env.remote.write("docs/hypotheses/028-dropped.md", new_file);
    env.remote
        .write("AGENT.md", "# Agent guide\n\nedited after the force push\n");
    let c3 = env.remote.commit("c3");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();

    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert!(rep.history_rewritten);
    assert!(
        rep.warnings.iter().any(|w| w.contains("history rewritten")),
        "{:?}",
        rep.warnings
    );
    assert_eq!(
        rep.revisions_added, 1,
        "only AGENT.md changed; 028 is the same content as before"
    );
    assert_eq!(
        rep.locations_updated, 1,
        "028's only location was the dropped commit: {rep:?}"
    );

    let r = env.reader();
    let p = r.current_publication().unwrap().unwrap();
    for (_, rev) in r.members(p.id, &Scope::SharedOnly).unwrap() {
        let s = r.revision(&rev, &Scope::SharedOnly).unwrap().unwrap();
        let commit = commit_of(&s.locator);
        assert_ne!(commit, c2, "{} still cites the dropped commit", s.work_id);
        assert!(
            commit == c1 || commit == c3,
            "{}: unexpected commit {commit}",
            s.work_id
        );
        env.remote
            .git(&["merge-base", "--is-ancestor", &commit, "HEAD"]); // erişilebilir
        assert_citation_resolves(&env.remote, &s.locator, &s.content);
    }
    let dropped = r
        .history(
            &cvm_core::ids::WorkId::parse("work:cassandra/hypothesis-028").unwrap(),
            &Scope::SharedOnly,
        )
        .unwrap();
    assert_eq!(dropped.len(), 1, "same content, one revision");
    assert_eq!(commit_of(&dropped[0].locator), c3);
    assert!(env
        .notes_of_last_run()
        .unwrap()
        .contains("history rewritten"));
}

#[test]
fn duplicate_adr_numbers_become_distinct_works_with_a_recorded_warning() {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
        r.write(
            "docs/decisions/0010-confirmation-report.md",
            "# ADR 0010 confirmation\n\nfirst\n",
        );
        r.write(
            "docs/decisions/0010-phase-2-review.md",
            "# ADR 0010 phase 2\n\nsecond\n",
        );
        r.commit("two files, one number");
    });
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published);
    assert_eq!(rep.warnings.len(), 1, "{:?}", rep.warnings);
    let names: Vec<String> = env.hits("ADR 0010").into_iter().map(|h| h.0).collect();
    assert!(
        names.contains(&"work:cassandra/adr-0010-confirmation-report".to_string())
            && names.contains(&"work:cassandra/adr-0010-phase-2-review".to_string()),
        "{names:?}"
    );
    assert!(env
        .notes_of_last_run()
        .unwrap()
        .contains("warning: `adr-0010` is shared by 2 records"));
}

#[test]
fn line_ending_differences_do_not_create_revisions() {
    let mut env = Env::with(|r| {
        r.write(
            "docs/hypotheses/027-context-utilization.md",
            "# Hypothesis 027\r\n\r\nWindows style text.\r\n",
        );
        r.commit("crlf");
    });
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published);
    let r = env.reader();
    let p = r.current_publication().unwrap().unwrap();
    let (_, rev) = r.members(p.id, &Scope::SharedOnly).unwrap().remove(0);
    assert!(!r
        .revision(&rev, &Scope::SharedOnly)
        .unwrap()
        .unwrap()
        .content
        .contains('\r'));

    env.remote.write(
        "docs/hypotheses/027-context-utilization.md",
        "# Hypothesis 027\n\nWindows style text.\n",
    );
    env.remote.commit("convert to LF");
    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!((rep.status, rep.revisions_added), (RunStatus::NoChange, 0));
}

#[test]
fn a_project_scoped_source_is_invisible_to_the_shared_scope() {
    let mut env = seeded();
    let cfg = env.config(100, 100_000, "proj-x");
    env.engine_with(cfg, "w").run_once(&mut env.writer).unwrap();

    let r = env.reader();
    let p = r.current_publication().unwrap().unwrap();
    assert!(r
        .search(p.id, &Scope::SharedOnly, "coherence", 5)
        .unwrap()
        .is_empty());
    assert!(r
        .search(p.id, &Scope::Project("proj-other".into()), "coherence", 5)
        .unwrap()
        .is_empty());
    assert!(!r
        .search(p.id, &Scope::Project("proj-x".into()), "coherence", 5)
        .unwrap()
        .is_empty());
    assert!(r
        .source_coverage(&Scope::SharedOnly, T0)
        .unwrap()
        .is_empty());
}

// ---- zamanlama + webhook ----------------------------------------------------------------------------

#[test]
fn scheduling_and_signed_webhooks_drive_runs_without_bypassing_the_lease() {
    let mut env = seeded();
    let engine = env.engine();

    assert!(
        engine.run_if_due(&mut env.writer).unwrap().is_some(),
        "cold start runs immediately"
    );
    assert!(
        engine.run_if_due(&mut env.writer).unwrap().is_none(),
        "not due again right away"
    );
    env.advance(1000);
    assert!(
        engine.run_if_due(&mut env.writer).unwrap().is_none(),
        "30 min ±10% has not passed"
    );

    // İmzalı webhook: onaylı kaynak için istek kuyruğa alınır ve yoklama aralığı beklenmeden çalışır.
    let gate = WebhookGate::from_config(b"s3cret".to_vec(), engine.config()).unwrap();
    let body = br#"{"ref":"refs/heads/main","after":"0123456789abcdef","repository":{"full_name":"cassandra-collective/cassandra"}}"#;
    let sig = format!("sha256={}", hex(&hmac_sha256(b"s3cret", body)));
    let WebhookOutcome::Enqueue { source, reason } = gate.handle("push", Some(&sig), body).unwrap()
    else {
        panic!("expected enqueue")
    };
    assert_eq!(source, src());
    env.writer
        .enqueue_sync_request(&source, &env.clock.now(), &reason)
        .unwrap();

    let rep = engine
        .run_if_due(&mut env.writer)
        .unwrap()
        .expect("a pending request makes it due");
    assert_eq!(rep.status, RunStatus::NoChange);
    assert!(
        !env.writer.has_sync_request(&src()).unwrap(),
        "request consumed"
    );
    assert!(engine.run_if_due(&mut env.writer).unwrap().is_none());

    // Kira başkasındaysa istek KAYBOLMAZ.
    let now = env.clock.now();
    assert!(env
        .writer
        .acquire_lease(&src(), "other", &now, &add_secs(&now, 900).unwrap())
        .unwrap());
    env.writer
        .enqueue_sync_request(&src(), &now, "webhook push")
        .unwrap();
    let rep = engine.run_if_due(&mut env.writer).unwrap().expect("due");
    assert_eq!(rep.status, RunStatus::LeaseHeld);
    assert!(
        env.writer.has_sync_request(&src()).unwrap(),
        "the request waits for the lease"
    );

    // Sahte imza hiçbir şey kuyruğa almaz.
    assert!(gate.handle("push", Some("sha256=00"), body).is_err());
}

// ---- M3 öncesi incelemede bulunan hataların regresyon testleri ----------------------------------------

#[test]
fn a_rename_observed_by_a_run_that_failed_to_publish_is_published_by_the_next_run() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();

    env.remote.mv(
        "docs/hypotheses/027-context-utilization.md",
        "docs/hypotheses/027-renamed.md",
    );
    env.remote.commit("rename");
    env.advance(3600);
    // Konum hazırlama sırasında kaydedilir, ama yayın kira kaybı yüzünden olmaz.
    let clock = env.clock.clone();
    let rep = env
        .engine()
        .with_before_publish_hook(move || clock.advance(901))
        .run_once(&mut env.writer)
        .unwrap();
    assert!(matches!(rep.status, RunStatus::Failed(_)), "{rep:?}");

    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert_eq!(
        env.hits("coherence utilization")[0].1,
        "docs/hypotheses/027-renamed.md",
        "the old path must leave current results (R1)"
    );

    env.advance(3600);
    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::NoChange, "and only once");
}

#[test]
fn two_sources_syncing_at_the_same_time_both_publish() {
    let mut env = seeded();
    let other_remote = Remote::new();
    other_remote.write("AGENT.md", "# Other guide\n\nSecond source.\n");
    other_remote.commit("seed");
    let mut other_cfg = env.config(100, 100_000, "shared");
    other_cfg.source.id = "src:other".into();
    other_cfg.git.remote = toml_path(other_remote.path());
    other_cfg.git.mirror_dir = env.dir.path().join("other.git");
    let other = env.engine_with(other_cfg, "worker-2");

    // İlk kaynak çalışırken ikincisi 5 sn sonra başlar ve ÖNCE yayımlar.
    let (db_path, clock) = (env.db_path.clone(), env.clock.clone());
    let rep = env
        .engine()
        .with_before_publish_hook(move || {
            clock.advance(5);
            let mut w = Writer::open(&db_path).unwrap();
            let rep = other.run_once(&mut w).unwrap();
            assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
        })
        .run_once(&mut env.writer)
        .unwrap();
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");

    let r = env.reader();
    let p = r.current_publication().unwrap().unwrap();
    let works = r.members(p.id, &Scope::SharedOnly).unwrap();
    for w in [
        "work:cassandra/hypothesis-027",
        "work:cassandra/agent-guide",
        "work:other/agent-guide",
    ] {
        assert!(works.iter().any(|(id, _)| id.as_str() == w), "{w} missing");
    }
}

#[test]
fn a_mapping_change_applies_without_waiting_for_a_new_commit() {
    let mut env = seeded();
    env.engine().run_once(&mut env.writer).unwrap();

    // Sahibi ADR'leri artık istemiyor; depo değişmedi.
    let mut cfg = env.config(100, 100_000, "shared");
    cfg.mapping.retain(
        |m| !matches!(m, cvm_sync::config::MappingRule::NumberedFiles { work_prefix, .. } if work_prefix == "adr"),
    );
    env.advance(3600);
    let engine = env.engine_with(cfg, "worker-1");
    let rep = engine.run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    assert_eq!(rep.works_retired, 1);

    env.advance(3600);
    let rep = engine.run_once(&mut env.writer).unwrap();
    assert_eq!(rep.status, RunStatus::NoChange, "same commit, same config");
}
