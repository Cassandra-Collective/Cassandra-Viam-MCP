//! Gerçek (herkese açık) Cassandra deposuna karşı duman testi. Ağ ister; varsayılan olarak ÇALIŞMAZ.
//!   cargo test -p cvm-sync --test live_cassandra -- --ignored --nocapture

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;

use cvm_core::envelope::Locator;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};
use cvm_sync::time::SystemClock;
use cvm_sync::{RunStatus, SyncConfig, SyncEngine};

#[test]
#[ignore = "network: clones the real public Cassandra repository"]
fn the_real_cassandra_repo_syncs_and_every_citation_resolves() {
    let dir = tempfile::tempdir().unwrap();
    let mirror = dir.path().join("mirror.git");
    let text = include_str!("../../../config/cassandra.example.toml")
        // TOML dizgesinde `\` kaçış karakteridir (Windows yolları).
        .replace(
            "var/mirrors/cassandra.git",
            &mirror.display().to_string().replace('\\', "/"),
        );
    let cfg = SyncConfig::from_toml(&text).unwrap();
    let db = dir.path().join("viam.db");
    let mut w = Writer::open(&db).unwrap();

    let engine = SyncEngine::new(cfg, Arc::new(SystemClock), "live-test").unwrap();
    let rep = engine.run_once(&mut w).unwrap();
    eprintln!("status: {:?}", rep.status);
    eprintln!("commit: {:?}", rep.commit);
    eprintln!(
        "files in scope: {}, skipped: {}, works: {}, new revisions: {}",
        rep.files_in_scope, rep.skipped, rep.works_mapped, rep.revisions_added
    );
    for x in &rep.warnings {
        eprintln!("warning: {x}");
    }
    for x in &rep.rejections {
        eprintln!("rejected: {} ({})", x.path, x.reason);
    }
    eprintln!("unmapped ({}): {:?}", rep.unmapped.len(), rep.unmapped);
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");

    let r = Reader::open(&db).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let members = r.members(p.id, &Scope::SharedOnly).unwrap();
    let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for (work, _) in &members {
        let kind = work
            .as_str()
            .rsplit('/')
            .next()
            .unwrap()
            .split('-')
            .next()
            .unwrap()
            .to_owned();
        *by_kind.entry(kind).or_default() += 1;
    }
    eprintln!("works by kind: {by_kind:?}");
    for expected in ["hypothesis-027", "adr-0019", "stage-62", "agent-guide"] {
        assert!(
            members.iter().any(|(w, _)| w.as_str().ends_with(expected)),
            "{expected} missing"
        );
    }

    // Her atıf, mirror'daki commit:yol (+ satır aralığı) ile saklanan içeriği birebir verir.
    let mut checked = 0;
    for (_, rev) in &members {
        let s = r.revision(rev, &Scope::SharedOnly).unwrap().unwrap();
        let Locator::Git {
            commit,
            path,
            line_start,
            line_end,
            ..
        } = &s.locator
        else {
            unreachable!()
        };
        let out = Command::new("git")
            .args([
                "--git-dir",
                mirror.to_str().unwrap(),
                "show",
                &format!("{commit}:{path}"),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "cannot read {commit}:{path}");
        let file = String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n");
        let resolved = match (line_start, line_end) {
            (Some(a), Some(b)) => file
                .split('\n')
                .skip(*a as usize - 1)
                .take((*b - *a + 1) as usize)
                .collect::<Vec<_>>()
                .join("\n"),
            _ => file,
        };
        assert_eq!(
            resolved.trim_end(),
            s.content.trim_end(),
            "{} does not resolve",
            s.work_id
        );
        checked += 1;
    }
    eprintln!("citations verified against the mirror: {checked}");

    // İkinci koşu aynı commit'te hiçbir şey değiştirmez.
    let again = engine.run_once(&mut w).unwrap();
    assert_eq!(again.status, RunStatus::NoChange);
    assert_eq!(r.publication_count().unwrap(), 1);
}
