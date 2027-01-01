#![allow(dead_code)]
//! Ortak test altyapısı. cvm-sync'in gerçek-git altyapısı (Remote, ManualClock, atıf çözücü) YENİDEN KULLANILIR;
//! burada yalnızca çapraz-katman yardımcıları eklenir: fixture düzeni, depo → M0 zarfı adaptörü, kanonik döküm.

#[path = "../../../cvm-sync/tests/common/mod.rs"]
pub mod base;
pub use base::*;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cvm_core::envelope::{
    Citation, Coverage, Locator, ResponseEnvelope, ResultItem, Status, Visibility, SCHEMA_VERSION,
};
use cvm_core::fixtures::Corpus;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};
use cvm_sync::time::{Clock, ManualClock};
use cvm_sync::{SyncConfig, SyncEngine};

pub const SYNTHETIC_REPO: &str = "cassandra-collective/cassandra-synthetic";

/// Birden çok kaynağın aynı depoyu paylaştığı küçük laboratuvar.
pub struct Lab {
    pub dir: tempfile::TempDir,
    pub db_path: PathBuf,
    pub writer: Writer,
    pub clock: Arc<ManualClock>,
}

impl Lab {
    pub fn new() -> Self {
        Self::at(T0)
    }

    pub fn at(start: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("viam.db");
        let writer = Writer::open(&db_path).unwrap();
        Lab {
            dir,
            db_path,
            writer,
            clock: Arc::new(ManualClock::new(start)),
        }
    }

    pub fn reader(&self) -> Reader {
        Reader::open(&self.db_path).unwrap()
    }

    pub fn engine(&self, cfg: SyncConfig, holder: &str) -> SyncEngine {
        SyncEngine::new(cfg, self.clock.clone() as Arc<dyn Clock>, holder).unwrap()
    }

    pub fn mirror(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.git"))
    }
}

/// M0 fixture'ının Cassandra kaynağının düzenine uyan yapılandırma (`research/…`, `docs/adr/…`).
pub fn synthetic_cassandra_config(remote: &Path, mirror: &Path) -> SyncConfig {
    SyncConfig::from_toml(&format!(
        r###"
[source]
id = "src:cassandra-synthetic"
display_name = "Cassandra (synthetic fixture)"
license = "internal-only"
attribution = "Cassandra Collective (synthetic fixture)"

[git]
repo = "{SYNTHETIC_REPO}"
remote = "{remote}"
git_ref = "main"
mirror_dir = "{mirror}"
command_timeout_secs = 30

[policy]
max_bytes = 100000
[[policy.rules]]
prefix = "research/hypotheses/"
extensions = ["md"]
attribution = "x"
license = "internal-only"
[[policy.rules]]
prefix = "research/stages/"
extensions = ["md"]
attribution = "x"
license = "internal-only"
[[policy.rules]]
prefix = "docs/adr/"
extensions = ["md"]
attribution = "x"
license = "internal-only"

[[mapping]]
type = "numbered_files"
dir = "research/hypotheses/"
digits = 3
work_prefix = "hypothesis"
work_kind = "hypothesis"

[[mapping]]
type = "numbered_files"
dir = "research/stages/"
digits = 3
work_prefix = "stage"
work_kind = "stage"

[[mapping]]
type = "numbered_files"
dir = "docs/adr/"
digits = 4
work_prefix = "adr"
work_kind = "adr"

# M0 fixture'ında stage kimliği `stage-62` (sıfırsız); dosya adı `062-…`. Sahibi kararı sabitler.
[[overrides]]
path = "research/stages/062-context-compaction-eval.md"
work_slug = "stage-62"
"###,
        remote = toml_path(remote),
        mirror = toml_path(mirror),
    ))
    .unwrap()
}

/// Proje-özel not kaynağı (`proj-alpha/private`), fixture'daki gibi `project = proj-alpha`.
pub fn synthetic_private_config(remote: &Path, mirror: &Path) -> SyncConfig {
    SyncConfig::from_toml(&format!(
        r###"
[source]
id = "src:proj-alpha-private"
display_name = "proj-alpha private notes (synthetic fixture)"
license = "proprietary"
attribution = "proj-alpha team (synthetic fixture)"
scope = "project"
project = "proj-alpha"

[git]
repo = "proj-alpha/private"
remote = "{remote}"
git_ref = "main"
mirror_dir = "{mirror}"
command_timeout_secs = 30

[policy]
max_bytes = 100000
[[policy.rules]]
prefix = "notes/"
extensions = ["md"]
attribution = "x"
license = "proprietary"

[[mapping]]
type = "numbered_files"
dir = "notes/"
digits = 3
work_prefix = "note"
work_kind = "note"
"###,
        remote = toml_path(remote),
        mirror = toml_path(mirror),
    ))
    .unwrap()
}

/// Fixture'daki Git kaynaklı öğeleri, locator yollarında dosya olarak bir depoya yazar (içerik BİREBİR aynı).
pub fn write_fixture_files(remote: &Remote, corpus: &Corpus, source_id: &str) -> usize {
    let mut n = 0;
    for item in corpus
        .items
        .iter()
        .filter(|i| i.source_id.as_str() == source_id && i.current)
    {
        if let Locator::Git { path, .. } = &item.locator {
            remote.write(path, &item.content);
            n += 1;
        }
    }
    remote.commit("fixture content");
    n
}

/// Fixture'dan yalnızca bir kaynağı (ve öğelerini) içeren bütünlüğü geçerli bir korpus.
pub fn corpus_only(source_id: &str) -> Corpus {
    let mut v: serde_json::Value =
        serde_json::from_str(include_str!("../../../../fixtures/m0/corpus.json")).unwrap();
    v["sources"]
        .as_array_mut()
        .unwrap()
        .retain(|s| s["id"] == source_id);
    v["items"]
        .as_array_mut()
        .unwrap()
        .retain(|i| i["source_id"] == source_id);
    Corpus::from_json(&v.to_string()).unwrap()
}

/// Depo (M1) + Git verisi (M2) → M0'ın yanıt zarfı. M3'ün yapacağı dönüşümün test sürümü.
pub fn envelope_from_store(
    db: &Path,
    scope: &Scope,
    query: &str,
    limit: usize,
    now: &str,
) -> ResponseEnvelope {
    let r = Reader::open(db).unwrap();
    let Some(p) = r.current_publication().unwrap() else {
        return ResponseEnvelope {
            schema_version: SCHEMA_VERSION.into(),
            status: Status::Unavailable,
            query: query.into(),
            results: vec![],
            coverage: Coverage {
                published_watermark: String::new(),
                sources: vec![],
            },
            warnings: vec!["no snapshot has been published yet".into()],
        };
    };
    let mut results = Vec::new();
    let q = cvm_core::search::tokens(query);
    for (i, hit) in r
        .search(p.id, scope, query, limit)
        .unwrap()
        .into_iter()
        .enumerate()
    {
        let rev = hit.revision;
        // Atıf en iyi eşleşen SATIRA daraltılır (M0 davranışı). `best_line` içeriğe göre göreli sayar; bölüm work'lerinde
        // locator'ın satırları dosyaya göre mutlak olduğundan `line_start + göreli - 1` ile çevrilir.
        let (rel, snippet) = cvm_core::search::best_line(&rev.content, &q);
        let mut locator = rev.locator.clone();
        if let Locator::Git {
            line_start,
            line_end,
            ..
        } = &mut locator
        {
            let abs = line_start.unwrap_or(1) + rel - 1;
            *line_start = Some(abs);
            *line_end = Some(abs);
        }
        let (license, attribution): (String, String) = r
            .raw()
            .query_row(
                "SELECT license, attribution FROM source WHERE source_id = ?1",
                [rev.source_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        results.push(ResultItem {
            work_id: rev.work_id.clone(),
            kind: rev.kind,
            title: rev.title.clone(),
            snippet,
            score: (limit - i.min(limit - 1)) as u32, // ham bm25 ASLA dışarı verilmez (ADR 0001): yalnızca sıra
            review_state: rev.review_state,
            citations: vec![Citation {
                source_id: rev.source_id.clone(),
                work_id: rev.work_id.clone(),
                revision_id: rev.revision_id.clone(),
                locator,
                license,
                attribution,
                dates: rev.dates.clone(),
            }],
        });
    }
    ResponseEnvelope {
        schema_version: SCHEMA_VERSION.into(),
        status: if results.is_empty() {
            Status::InsufficientEvidence
        } else {
            Status::Ok
        },
        query: query.into(),
        results,
        coverage: Coverage {
            published_watermark: p.watermark.clone(),
            sources: r.source_coverage(scope, now).unwrap(),
        },
        warnings: vec![],
    }
}

/// Deponun anlamlı tüm durumunun kanonik, sıralı dökümü (iki depoyu bayt düzeyinde karşılaştırmak için).
pub fn dump(db: &Path) -> Vec<String> {
    let r = Reader::open(db).unwrap();
    let c = r.raw();
    let mut out = Vec::new();
    let mut table = |title: &str, sql: &str, cols: usize| {
        let mut st = c.prepare(sql).unwrap();
        let rows = st
            .query_map([], |row| {
                let mut parts = Vec::new();
                for i in 0..cols {
                    parts.push(
                        row.get::<_, rusqlite::types::Value>(i)
                            .map(|v| format!("{v:?}"))?,
                    );
                }
                Ok(parts.join(" | "))
            })
            .unwrap();
        for row in rows {
            out.push(format!("{title}: {}", row.unwrap()));
        }
    };
    table(
        "publication",
        "SELECT publication_id, created_at, watermark, note FROM publication ORDER BY 1",
        4,
    );
    table(
        "member",
        "SELECT publication_id, work_id, revision_id FROM publication_member ORDER BY 1, 2",
        3,
    );
    table(
        "revision",
        "SELECT revision_id, work_id, content_sha256, title, discovered_at, admitted_at, source_updated_at, version_label
         FROM source_revision ORDER BY revision_id",
        8,
    );
    table("location", "SELECT revision_id, locator_json, observed_at FROM revision_location ORDER BY revision_id, observed_at, location_id", 3);
    table("run", "SELECT outcome, staging_cursor, items_seen, items_admitted, error, notes, started_at, finished_at FROM sync_run ORDER BY sync_run_id", 8);
    table("source", "SELECT source_id, display_name, kind, license, attribution, visibility_scope, visibility_project FROM source ORDER BY source_id", 7);
    out
}

pub fn scope_alpha() -> Scope {
    Scope::Project("proj-alpha".into())
}

pub fn vis_is_shared(v: &Visibility) -> bool {
    matches!(v, Visibility::Shared)
}
