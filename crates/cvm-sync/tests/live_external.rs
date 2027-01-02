//! Gerçek arXiv ve GitHub'a karşı SINIRLI duman testi (en çok ~15 istek). Ağ ister; varsayılan olarak ÇALIŞMAZ.
//!   cargo test -p cvm-sync --test live_external -- --ignored --nocapture --test-threads=1

use std::path::Path;
use std::sync::Arc;

use cvm_core::envelope::Locator;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};
use cvm_sync::http::NetTransport;
use cvm_sync::time::SystemClock;
use cvm_sync::{ExternalEngine, RunStatus, SourceConfig, SyncReport};

/// Örnek yapılandırmayı (isteğe bağlı değişikliklerle) iki kez çalıştırır.
fn twice(file: &str, edits: &[(&str, &str)]) -> (tempfile::TempDir, SyncReport, SyncReport) {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
    let mut text = std::fs::read_to_string(base.join(file)).unwrap();
    for (a, b) in edits {
        assert!(text.contains(a), "{a}");
        text = text.replace(a, b);
    }
    let SourceConfig::External(cfg) = SourceConfig::from_toml(&text, &base).unwrap() else {
        panic!()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut w = Writer::open(dir.path().join("viam.db")).unwrap();
    let engine = ExternalEngine::new(
        cfg,
        Arc::new(NetTransport::new()),
        Arc::new(SystemClock),
        "live-test",
    )
    .unwrap();
    let first = engine.run_once(&mut w).unwrap();
    eprintln!("first:  {first:?}");
    let second = engine.run_once(&mut w).unwrap();
    eprintln!("second: {second:?}");
    (dir, first, second)
}

#[test]
#[ignore = "network: a few requests to arXiv"]
fn arxiv_search_and_reconciliation_work_against_the_real_service() {
    let (dir, first, second) = twice(
        "arxiv.example.toml",
        &[
            (
                "# topics = [\"evaluation-and-agents\"]",
                "topics = [\"ai-ml-data-science\"] #",
            ),
            ("initial_days = 7", "initial_days = 3"),
            ("overlap_hours = 120", "overlap_hours = 72"),
        ],
    );
    assert_eq!(first.status, RunStatus::Published);
    assert!(first.works_mapped > 0, "three days of papers");
    assert!(first.requests + second.requests <= 15);
    assert!(
        matches!(second.status, RunStatus::NoChange | RunStatus::Published),
        "{second:?}"
    );
    let r = Reader::open(dir.path().join("viam.db")).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    for (w, rev) in r.members(p.id, &Scope::SharedOnly).unwrap() {
        let s = r.revision(&rev, &Scope::SharedOnly).unwrap().unwrap();
        let Locator::External { url, version, .. } = &s.locator else {
            panic!("{w}")
        };
        let v = version.as_deref().unwrap();
        assert!(
            url.starts_with("https://arxiv.org/abs/") && url.ends_with(v),
            "{url}"
        );
        assert!(!s.title.is_empty() && s.content.len() > 200, "{w}");
        assert_eq!(r.topics_of(p.id, &w).unwrap(), ["ai-ml-data-science"]);
    }
}

#[test]
#[ignore = "network: a few requests to GitHub"]
fn releases_are_read_once_and_then_answered_with_304() {
    let (dir, first, second) = twice("github-torchtitan.example.toml", &[]);
    assert_eq!(first.status, RunStatus::Published);
    assert!(first.works_mapped >= 7);
    assert_eq!(second.status, RunStatus::NoChange);
    assert!(first.requests + second.requests <= 15);
    let r = Reader::open(dir.path().join("viam.db")).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    for (w, rev) in r.members(p.id, &Scope::SharedOnly).unwrap() {
        let s = r.revision(&rev, &Scope::SharedOnly).unwrap().unwrap();
        assert!(!s.content.contains("Commit: unknown"), "{w}");
    }
}
