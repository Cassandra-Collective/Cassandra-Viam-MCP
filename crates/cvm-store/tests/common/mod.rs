#![allow(dead_code)]
use std::path::PathBuf;

use cvm_core::envelope::{Locator, SourceDates, Visibility, WorkKind};
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use cvm_store::{NewRevision, NewSource, PublishRequest, SourceKind, Writer};

pub struct Db {
    pub _dir: tempfile::TempDir,
    pub path: PathBuf,
}

pub fn db() -> Db {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("viam.db");
    Db { _dir: dir, path }
}

pub fn source(slug: &str, vis: Visibility) -> NewSource {
    NewSource {
        id: SourceId::parse(&format!("src:{slug}")).unwrap(),
        display_name: format!("Source {slug}"),
        kind: SourceKind::Git,
        license: "internal-only".into(),
        attribution: "test".into(),
        visibility: vis,
        stale_after_secs: 7200,
        created_at: "2026-11-01T00:00:00Z".into(),
    }
}

pub fn revision(source: &str, doc: &str, title: &str, body: &str, admitted: &str) -> NewRevision {
    let work_id = WorkId::parse(&format!("work:{source}/{doc}")).unwrap();
    NewRevision {
        revision_id: RevisionId::from_content(&work_id, body.as_bytes()),
        work_id,
        source_id: SourceId::parse(&format!("src:{source}")).unwrap(),
        kind: WorkKind::Note,
        sync_run_id: None,
        version_label: None,
        title: title.into(),
        content: body.into(),
        locator: Locator::Git {
            repo: "owner/repo".into(),
            git_ref: "main".into(),
            commit: "0123456789abcdef0123456789abcdef01234567".into(),
            path: format!("docs/{doc}.md"),
            section: None,
            line_start: None,
            line_end: None,
        },
        dates: SourceDates {
            discovered_at: Some(admitted.into()),
            admitted_at: Some(admitted.into()),
            ..SourceDates::default()
        },
    }
}

pub fn pair(r: &NewRevision) -> (WorkId, RevisionId) {
    (r.work_id.clone(), r.revision_id.clone())
}

pub fn publish(w: &mut Writer, set: Vec<(WorkId, RevisionId)>, at: &str) -> i64 {
    w.publish(&PublishRequest {
        created_at: at.into(),
        watermark: at.into(),
        note: None,
        set,
        retire: vec![],
    })
    .expect("publish")
}

/// Paylaşımlı kaynak + dokümanları ekleyip tek yayında yayımlar.
pub fn seeded(docs: &[(&str, &str, &str)]) -> (Db, Writer) {
    let db = db();
    let mut w = Writer::open(&db.path).unwrap();
    w.upsert_source(&source("alpha", Visibility::Shared))
        .unwrap();
    let mut set = Vec::new();
    for (doc, title, body) in docs {
        let r = revision("alpha", doc, title, body, "2026-11-02T00:00:00Z");
        w.add_revision(&r).unwrap();
        set.push(pair(&r));
    }
    publish(&mut w, set, "2026-11-03T00:00:00Z");
    (db, w)
}
