//! M3'ün gerçek (herkese açık) Cassandra deposuna karşı duman testi. Ağ ister; varsayılan olarak ÇALIŞMAZ.
//!   cargo test -p cvm-e2e --test m3_live -- --ignored --nocapture

use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use cvm_core::envelope::{Locator, Status};
use cvm_core::search::Scope;
use cvm_query::{
    Direction, EvidenceCitation, ItemRequest, ItemResponse, SearchRequest, Service, StatusRequest,
};
use cvm_store::{Reader, Writer};
use cvm_sync::time::SystemClock;
use cvm_sync::{RunStatus, SyncConfig, SyncEngine};

#[test]
#[ignore = "network: clones the real public Cassandra repository"]
fn a_pilot_can_follow_hypothesis_027_to_its_result_in_the_real_repository() {
    let dir = tempfile::tempdir().unwrap();
    let mirror = dir.path().join("mirror.git");
    let text = include_str!("../../../config/cassandra.example.toml").replace(
        "var/mirrors/cassandra.git",
        &mirror.display().to_string().replace('\\', "/"),
    );
    let db = dir.path().join("viam.db");
    let mut w = Writer::open(&db).unwrap();
    let rep = SyncEngine::new(
        SyncConfig::from_toml(&text).unwrap(),
        Arc::new(SystemClock),
        "live",
    )
    .unwrap()
    .run_once(&mut w)
    .unwrap();
    assert_eq!(rep.status, RunStatus::Published, "{rep:?}");
    let commit = rep.commit.unwrap();

    let show = |c: &EvidenceCitation| -> String {
        let Locator::Git {
            path,
            line_start,
            line_end,
            ..
        } = &c.locator
        else {
            panic!("not git")
        };
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&mirror)
            .args(["show", &format!("{commit}:{path}")])
            .output()
            .unwrap();
        assert!(out.status.success(), "{path} at {commit}");
        let file = String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n");
        match (line_start, line_end) {
            (Some(a), Some(b)) => file
                .split('\n')
                .skip(*a as usize - 1)
                .take((b - a + 1) as usize)
                .collect::<Vec<_>>()
                .join("\n"),
            _ => file,
        }
    };

    let s = Service::open(&db, Scope::SharedOnly).unwrap();
    let t = Instant::now();
    let found = s
        .search(&SearchRequest {
            query: "What is hypothesis 027 about context utilization?".into(),
            ..Default::default()
        })
        .unwrap();
    eprintln!("search: {:?}", t.elapsed());
    for r in &found.results {
        eprintln!("  {} | {} | {}", r.work_id, r.title, r.snippet);
        // Kısaltılmış bir parça da o satırın içinden gelmelidir.
        let line = show(&r.citations[0]);
        assert!(line.contains(r.snippet.trim_matches('…').trim()), "{line}");
    }
    assert_eq!(found.status, Status::Ok, "{:?}", found.warnings);
    // Ölçüt, izleme kataloğundaki gibi ilk 5'tir. Gerçek depoda ADR 0019 (hipotezi defalarca anar) birinci,
    // hipotezin kendisi ikinci gelir; sıralama kalitesi M6'nın konusudur.
    let hypothesis = found
        .results
        .iter()
        .find(|r| r.work_id.as_str().ends_with("/hypothesis-027"))
        .expect("hypothesis 027 is in the top 5");
    let as_of = found.as_of.clone().unwrap();
    let get = |id: &str| -> ItemResponse {
        s.item(&ItemRequest {
            item_id: id.into(),
            as_of: Some(as_of.clone()),
            ..Default::default()
        })
        .unwrap()
    };

    let t = Instant::now();
    let h = get(hypothesis.work_id.as_str());
    eprintln!("get_item: {:?}", t.elapsed());
    for l in &h.relationships {
        eprintln!(
            "  {:?}{} {} via `{}`: {}",
            l.direction,
            if l.ambiguous { " (ambiguous)" } else { "" },
            l.work_id,
            l.evidence.matched_text,
            l.evidence.snippet
        );
    }
    assert!(
        h.relationships
            .iter()
            .any(|l| l.work_id.as_str().ends_with("/stage-62")),
        "H027 is linked to Stage 62"
    );

    // Depodaki HER kayıt okunur; kendisinin ve bağlantılarının atıfları yayının commit'inde çözülür.
    let r = Reader::open(&db).unwrap();
    let p = r.current_publication().unwrap().unwrap();
    let (mut items, mut links, mut isolated, mut longest) = (0, 0, 0, 0);
    let t = Instant::now();
    for (work, _) in r.members(p.id, &Scope::SharedOnly).unwrap() {
        let i = get(work.as_str());
        let text = show(&i.item.citation);
        if i.item.content_truncated {
            eprintln!("truncated: {work}");
            assert!(text.starts_with(&i.item.content));
        } else {
            assert_eq!(text.trim_end(), i.item.content.trim_end(), "{work}");
        }
        longest = longest.max(text.chars().count());
        items += 1;
        isolated += usize::from(i.relationships.is_empty());
        for l in i
            .relationships
            .iter()
            .filter(|l| l.direction == Direction::Outgoing)
        {
            let line = show(&l.evidence.citation);
            assert!(line.contains(&l.evidence.matched_text), "{work}: {line}");
            links += 1;
        }
    }
    eprintln!(
        "{items} items, {links} outgoing links, {isolated} without links, longest {longest} chars, {:?}",
        t.elapsed()
    );
    let st = s.source_status(&StatusRequest::default()).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&st).unwrap());
    assert_eq!(st.status, Status::Ok);
}
