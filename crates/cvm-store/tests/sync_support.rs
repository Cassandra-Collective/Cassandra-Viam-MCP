mod common;
use common::*;
use cvm_core::envelope::{Locator, Visibility};
use cvm_core::ids::SourceId;
use cvm_core::search::Scope;
use cvm_store::migrate::migrate_up_to;
use cvm_store::{AddOutcome, Reader, StoreError, SyncFinish, SyncOutcome, Writer};
use rusqlite::Connection;

fn git_locator(path: &str, commit: &str) -> Locator {
    Locator::Git {
        repo: "owner/repo".into(),
        git_ref: "main".into(),
        commit: commit.into(),
        path: path.into(),
        section: None,
        line_start: None,
        line_end: None,
    }
}

fn path_of(l: &Locator) -> String {
    match l {
        Locator::Git { path, .. } => path.clone(),
        _ => panic!("not a git locator"),
    }
}

const C1: &str = "1111111111111111111111111111111111111111";
const C2: &str = "2222222222222222222222222222222222222222";

fn writer() -> (Db, Writer) {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("alpha", Visibility::Shared))
        .unwrap();
    (db, w)
}

fn finish(outcome: SyncOutcome, at: &str, cursor: Option<&str>) -> SyncFinish {
    SyncFinish {
        outcome,
        finished_at: at.into(),
        staging_cursor: cursor.map(str::to_owned),
        items_seen: 0,
        items_admitted: 0,
        error: None,
        notes: None,
    }
}

// ---- revision_location --------------------------------------------------------------------------

#[test]
fn upgrading_a_v2_database_backfills_one_location_per_revision() {
    let db = db();
    {
        let mut conn = Connection::open(&db.path).unwrap();
        migrate_up_to(&mut conn, 2).unwrap();
        let sha = "a".repeat(64);
        conn.execute_batch(&format!(
            "INSERT INTO source (source_id, display_name, kind, license, attribution, visibility_scope,
                                 stale_after_secs, created_at)
             VALUES ('src:alpha', 'A', 'git', 'l', 'a', 'shared', 7200, '2026-11-01T00:00:00Z');
             INSERT INTO work (work_id, source_id, kind, created_at)
             VALUES ('work:alpha/doc-1', 'src:alpha', 'note', '2026-11-02T00:00:00Z');
             INSERT INTO source_revision (revision_id, work_id, content_sha256, title, body, locator_json,
                                          discovered_at, admitted_at)
             VALUES ('rev:alpha/doc-1@0000000000000000', 'work:alpha/doc-1', '{sha}', 'T', 'b',
                     '{{\"type\":\"git\",\"repo\":\"o/r\",\"git_ref\":\"main\",\"commit\":\"{C1}\",\"path\":\"docs/doc-1.md\"}}',
                     '2026-11-02T00:00:00Z', '2026-11-02T00:00:00Z');"
        ))
        .unwrap();
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);
    }
    let w = Writer::open(&db.path).unwrap(); // 0003 uygulanır
    let n: i64 = w
        .raw()
        .query_row("SELECT count(*) FROM revision_location", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    let rev = cvm_core::ids::RevisionId::parse("rev:alpha/doc-1@0000000000000000").unwrap();
    assert_eq!(
        path_of(&w.latest_locator(&rev).unwrap().unwrap()),
        "docs/doc-1.md"
    );
}

#[test]
fn a_new_location_replaces_the_old_one_for_current_reads_and_history_is_kept() {
    let (db, mut w) = writer();
    let mut r = revision("alpha", "doc-1", "T", "body text", "2026-11-02T00:00:00Z");
    r.locator = git_locator("docs/a.md", C1);
    w.add_revision(&r).unwrap();

    let moved = git_locator("docs/b.md", C2);
    assert_eq!(
        w.add_location(&r.revision_id, &moved, "2026-11-05T00:00:00Z", None)
            .unwrap(),
        AddOutcome::Inserted
    );
    assert_eq!(
        w.add_location(&r.revision_id, &moved, "2026-11-06T00:00:00Z", None)
            .unwrap(),
        AddOutcome::AlreadyPresent,
        "same place again is a no-op"
    );

    let rd = Reader::open(&db.path).unwrap();
    let got = rd
        .revision(&r.revision_id, &Scope::SharedOnly)
        .unwrap()
        .unwrap();
    assert_eq!(path_of(&got.locator), "docs/b.md");
    let n: i64 = w
        .raw()
        .query_row("SELECT count(*) FROM revision_location", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2, "initial + moved");
}

#[test]
fn location_rules_and_append_only_triggers() {
    let (_db, mut w) = writer();
    let r = revision("alpha", "doc-1", "T", "body", "2026-11-02T00:00:00Z");
    w.add_revision(&r).unwrap();
    w.add_location(
        &r.revision_id,
        &git_locator("docs/b.md", C2),
        "2026-11-05T00:00:00Z",
        None,
    )
    .unwrap();

    let early = w.add_location(
        &r.revision_id,
        &git_locator("docs/c.md", C2),
        "2026-11-04T00:00:00Z",
        None,
    );
    assert!(matches!(early, Err(StoreError::Invalid(m)) if m.contains("before the latest")));

    let ghost = cvm_core::ids::RevisionId::parse("rev:alpha/ghost@0000000000000000").unwrap();
    assert!(matches!(
        w.add_location(&ghost, &git_locator("x.md", C1), "2026-11-05T00:00:00Z", None),
        Err(StoreError::Invalid(m)) if m.contains("unknown revision")
    ));

    for sql in [
        "UPDATE revision_location SET observed_at = observed_at",
        "DELETE FROM revision_location",
    ] {
        let err = w.raw().execute(sql, []).unwrap_err().to_string();
        assert!(err.contains("append-only"), "{sql}: {err}");
    }
}

#[test]
fn a_historical_publication_shows_the_location_it_had_at_the_time() {
    let (db, mut w) = writer();
    let mut r = revision(
        "alpha",
        "doc-1",
        "Renamed doc",
        "wombat habits",
        "2026-11-02T00:00:00Z",
    );
    r.locator = git_locator("docs/old-name.md", C1);
    w.add_revision(&r).unwrap();
    let p1 = publish(&mut w, vec![pair(&r)], "2026-11-03T00:00:00Z");

    // içerik aynı, dosya yeniden adlandırıldı → yeni konum + (watermark ilerlediği için) yeni yayın
    w.add_location(
        &r.revision_id,
        &git_locator("docs/new-name.md", C2),
        "2026-11-06T00:00:00Z",
        None,
    )
    .unwrap();
    let p2 = publish(&mut w, vec![], "2026-11-07T00:00:00Z");
    assert_ne!(p1, p2);

    let rd = Reader::open(&db.path).unwrap();
    let path_in = |p: i64| {
        let hits = rd.search(p, &Scope::SharedOnly, "wombat", 5).unwrap();
        assert_eq!(hits.len(), 1);
        path_of(&hits[0].revision.locator)
    };
    assert_eq!(
        path_in(p1),
        "docs/old-name.md",
        "as_of the first publication the old path was current"
    );
    assert_eq!(
        path_in(p2),
        "docs/new-name.md",
        "the current publication cites the new path"
    );
}

// ---- kira ---------------------------------------------------------------------------------------

#[test]
fn only_one_holder_at_a_time_and_expired_leases_can_be_taken_over() {
    let (_db, mut w) = writer();
    let src = SourceId::parse("src:alpha").unwrap();
    let t0 = "2026-11-08T10:00:00Z";
    let t_exp = "2026-11-08T10:15:00Z";

    assert!(w.acquire_lease(&src, "worker-a", t0, t_exp).unwrap());
    assert!(
        !w.acquire_lease(
            &src,
            "worker-b",
            "2026-11-08T10:05:00Z",
            "2026-11-08T10:20:00Z"
        )
        .unwrap(),
        "held"
    );
    assert!(
        w.acquire_lease(
            &src,
            "worker-a",
            "2026-11-08T10:05:00Z",
            "2026-11-08T10:20:00Z"
        )
        .unwrap(),
        "re-entrant for the holder"
    );

    // süre doldu (10:20) → başkası alabilir
    assert!(w
        .holds_lease(&src, "worker-a", "2026-11-08T10:19:59Z")
        .unwrap());
    assert!(
        !w.holds_lease(&src, "worker-a", "2026-11-08T10:20:00Z")
            .unwrap(),
        "expires_at is exclusive"
    );
    assert!(w
        .acquire_lease(
            &src,
            "worker-b",
            "2026-11-08T10:20:00Z",
            "2026-11-08T10:35:00Z"
        )
        .unwrap());
    assert!(
        !w.holds_lease(&src, "worker-a", "2026-11-08T10:21:00Z")
            .unwrap(),
        "previous holder lost it"
    );
}

#[test]
fn renew_and_release_respect_ownership_and_expiry() {
    let (_db, mut w) = writer();
    let src = SourceId::parse("src:alpha").unwrap();
    assert!(w
        .acquire_lease(&src, "a", "2026-11-08T10:00:00Z", "2026-11-08T10:10:00Z")
        .unwrap());

    assert!(
        !w.renew_lease(&src, "b", "2026-11-08T10:01:00Z", "2026-11-08T10:30:00Z")
            .unwrap(),
        "not the holder"
    );
    assert!(w
        .renew_lease(&src, "a", "2026-11-08T10:05:00Z", "2026-11-08T10:30:00Z")
        .unwrap());
    assert!(
        !w.renew_lease(&src, "a", "2026-11-08T10:30:00Z", "2026-11-08T11:00:00Z")
            .unwrap(),
        "expired leases cannot be renewed"
    );

    w.release_lease(&src, "b").unwrap(); // başkasının kirasını bırakamaz
    assert!(w.holds_lease(&src, "a", "2026-11-08T10:06:00Z").unwrap());
    w.release_lease(&src, "a").unwrap();
    assert!(!w.holds_lease(&src, "a", "2026-11-08T10:06:00Z").unwrap());
    assert!(w
        .acquire_lease(&src, "b", "2026-11-08T10:06:00Z", "2026-11-08T10:20:00Z")
        .unwrap());
}

#[test]
fn sync_requests_are_deduplicated_and_consumed_once() {
    let (_db, mut w) = writer();
    let src = SourceId::parse("src:alpha").unwrap();
    assert_eq!(w.take_sync_request(&src).unwrap(), None);
    w.enqueue_sync_request(&src, "2026-11-08T10:00:00Z", "webhook push")
        .unwrap();
    w.enqueue_sync_request(&src, "2026-11-08T10:00:05Z", "webhook push again")
        .unwrap();
    assert!(w.has_sync_request(&src).unwrap());
    assert_eq!(
        w.take_sync_request(&src).unwrap(),
        Some(("2026-11-08T10:00:00Z".into(), "webhook push".into()))
    );
    assert!(!w.has_sync_request(&src).unwrap());
    assert_eq!(w.take_sync_request(&src).unwrap(), None);
}

// ---- zamanlama girdileri ------------------------------------------------------------------------

#[test]
fn sync_stats_count_trailing_failures_and_remember_the_last_good_cursor() {
    let (_db, mut w) = writer();
    let src = SourceId::parse("src:alpha").unwrap();
    assert_eq!(w.sync_stats(&src).unwrap(), Default::default());

    let run = |w: &mut Writer, started: &str, f: SyncFinish| {
        let id = w.start_sync_run(&src, started).unwrap();
        w.finish_sync_run(id, &f).unwrap();
    };
    run(
        &mut w,
        "2026-11-08T01:00:00Z",
        finish(SyncOutcome::Succeeded, "2026-11-08T01:01:00Z", Some("c1")),
    );
    run(
        &mut w,
        "2026-11-08T02:00:00Z",
        finish(SyncOutcome::Failed, "2026-11-08T02:01:00Z", None),
    );
    run(
        &mut w,
        "2026-11-08T03:00:00Z",
        finish(SyncOutcome::Partial, "2026-11-08T03:01:00Z", None),
    );
    run(
        &mut w,
        "2026-11-08T04:00:00Z",
        finish(SyncOutcome::Failed, "2026-11-08T04:01:00Z", None),
    );

    let s = w.sync_stats(&src).unwrap();
    assert_eq!(
        s.consecutive_failures, 2,
        "partial does not reset or add to the streak"
    );
    assert_eq!(s.runs, 4);
    assert_eq!(s.last_attempt_at.as_deref(), Some("2026-11-08T04:01:00Z"));
    assert_eq!(
        s.last_succeeded_cursor.as_deref(),
        Some("c1"),
        "failed and partial runs never move the cursor"
    );

    run(
        &mut w,
        "2026-11-08T05:00:00Z",
        finish(SyncOutcome::Succeeded, "2026-11-08T05:01:00Z", Some("c2")),
    );
    let s = w.sync_stats(&src).unwrap();
    assert_eq!(
        (s.consecutive_failures, s.last_succeeded_cursor.as_deref()),
        (0, Some("c2"))
    );

    // Reader aynı sayıları verir
    let rd = Reader::open(&w.raw().path().map(std::path::PathBuf::from).unwrap()).unwrap();
    assert_eq!(rd.sync_stats(&src).unwrap(), s);
}

#[test]
fn current_members_of_source_ignores_other_sources_and_unpublished_state() {
    let (_db, mut w) = writer();
    w.upsert_source(&source("beta", Visibility::Shared))
        .unwrap();
    let src_a = SourceId::parse("src:alpha").unwrap();
    assert!(
        w.current_members_of_source(&src_a).unwrap().is_empty(),
        "no publication yet"
    );

    let a = revision("alpha", "a1", "A", "alpha body", "2026-11-02T00:00:00Z");
    let b = revision("beta", "b1", "B", "beta body", "2026-11-02T00:00:00Z");
    w.add_revision(&a).unwrap();
    w.add_revision(&b).unwrap();
    publish(&mut w, vec![pair(&a), pair(&b)], "2026-11-03T00:00:00Z");

    let mine = w.current_members_of_source(&src_a).unwrap();
    assert_eq!(mine, vec![pair(&a)]);
}

#[test]
fn sync_run_notes_and_error_are_persisted_separately() {
    let (_db, mut w) = writer();
    let src = SourceId::parse("src:alpha").unwrap();
    let id = w.start_sync_run(&src, "2026-11-08T01:00:00Z").unwrap();
    let mut f = finish(SyncOutcome::Failed, "2026-11-08T01:01:00Z", None);
    f.error = Some("boom".into());
    f.notes = Some("warning: something\nrejected x: symlink".into());
    w.finish_sync_run(id, &f).unwrap();
    let (err, notes): (Option<String>, Option<String>) = w
        .raw()
        .query_row(
            "SELECT error, notes FROM sync_run WHERE sync_run_id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(err.as_deref(), Some("boom"));
    assert_eq!(
        notes.as_deref(),
        Some("warning: something\nrejected x: symlink")
    );
}
