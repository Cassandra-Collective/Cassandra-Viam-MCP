//! Tek senkronizasyon koşusu ve zamanlama sürücüsü.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use cvm_core::envelope::{Locator, SourceDates};
use cvm_core::ids::{RevisionId, WorkId};
use cvm_store::{
    AddOutcome, NewRevision, NewSource, PublishRequest, PublishingSource, SourceKind, SyncFinish,
    SyncOutcome, Writer,
};

use sha2::Digest;

use crate::config::SyncConfig;
use crate::git::GitMirror;
use crate::mapping::map_files;
use crate::scan::{scan_commit, Rejection};
use crate::schedule::{self, Due};
use crate::time::{add_secs, format_epoch, Clock};
use crate::{Result, SyncError};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RunStatus {
    /// Yeni bir yayın oluşturuldu.
    Published,
    /// Commit ya da içerik değişmedi; yayın üretilmedi (sağlık yenilendi).
    #[default]
    NoChange,
    /// Tarama eksik kaldı (sınır aşıldı); yapılabilen güncellemeler yayımlandı, hiçbir work geri çekilmedi.
    Partial,
    /// Koşu başarısız; önceki yayın olduğu gibi okunabilir.
    Failed(String),
    /// Kira başkasında; hiçbir koşu kaydedilmedi.
    LeaseHeld,
}

#[derive(Debug, Clone, Default)]
pub struct SyncReport {
    pub status: RunStatus,
    pub run_id: Option<i64>,
    pub commit: Option<String>,
    pub publication: Option<i64>,
    pub files_in_scope: usize,
    pub works_mapped: usize,
    pub revisions_added: usize,
    pub locations_updated: usize,
    pub works_retired: usize,
    pub skipped: usize,
    pub rejections: Vec<Rejection>,
    pub warnings: Vec<String>,
    pub unmapped: Vec<String>,
    pub excluded: Vec<String>,
    pub history_rewritten: bool,
}

enum RunError {
    Fail(String),
    LeaseLost,
}

impl From<SyncError> for RunError {
    fn from(e: SyncError) -> Self {
        RunError::Fail(e.to_string())
    }
}
impl From<cvm_store::StoreError> for RunError {
    fn from(e: cvm_store::StoreError) -> Self {
        RunError::Fail(e.to_string())
    }
}

struct Done {
    cursor: Option<String>,
    partial: bool,
}

pub struct SyncEngine {
    cfg: SyncConfig,
    source_id: cvm_core::ids::SourceId,
    mirror: GitMirror,
    clock: Arc<dyn Clock>,
    holder: String,
    before_publish: Option<Box<dyn Fn() + Send + Sync>>,
}

/// Aynı yer mi? (yol, bölüm, satır aralığı). Commit burada KARŞILAŞTIRILMAZ: commit'in hâlâ erişilebilir olup
/// olmadığı ayrıca sorulur (bir dosya değişmedikçe eski commit'i göstermeye devam etmesi doğrudur).
fn same_place(a: &Locator, b: &Locator) -> bool {
    match (a, b) {
        (
            Locator::Git {
                path: p1,
                section: s1,
                line_start: a1,
                line_end: e1,
                ..
            },
            Locator::Git {
                path: p2,
                section: s2,
                line_start: a2,
                line_end: e2,
                ..
            },
        ) => p1 == p2 && s1 == s2 && a1 == a2 && e1 == e2,
        _ => false,
    }
}

fn cap(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push_str("\n… (truncated)");
    }
    s
}

impl SyncEngine {
    pub fn new(cfg: SyncConfig, clock: Arc<dyn Clock>, holder: impl Into<String>) -> Result<Self> {
        let source_id = cfg.source_id()?;
        let mirror = GitMirror::new(
            cfg.git.mirror_dir.clone(),
            cfg.remote_url()?,
            cfg.git.command_timeout_secs,
        );
        Ok(Self {
            cfg,
            source_id,
            mirror,
            clock,
            holder: holder.into(),
            before_publish: None,
        })
    }

    /// Yalnızca testler: kira doğrulamasından hemen önce çalışır (kira kaybı senaryosu için).
    #[doc(hidden)]
    pub fn with_before_publish_hook(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.before_publish = Some(Box::new(f));
        self
    }

    pub fn source_id(&self) -> &cvm_core::ids::SourceId {
        &self.source_id
    }

    pub fn config(&self) -> &SyncConfig {
        &self.cfg
    }

    /// Zamanı geldiyse (ya da bekleyen istek varsa) bir koşu yapar; değilse `None`.
    pub fn run_if_due(&self, w: &mut Writer) -> Result<Option<SyncReport>> {
        let stats = w.sync_stats(&self.source_id)?;
        let pending = w.has_sync_request(&self.source_id)?;
        match schedule::due(
            &self.cfg.schedule,
            &self.source_id,
            &stats,
            &self.clock.now(),
            pending,
        )? {
            Due::No { .. } => Ok(None),
            Due::Yes(_) => Ok(Some(self.run_inner(w, pending)?)),
        }
    }

    /// Zamanlamaya bakmadan bir koşu yapar.
    pub fn run_once(&self, w: &mut Writer) -> Result<SyncReport> {
        self.run_inner(w, false)
    }

    fn run_inner(&self, w: &mut Writer, consume_request: bool) -> Result<SyncReport> {
        let now = self.clock.now();
        w.upsert_source(&NewSource {
            id: self.source_id.clone(),
            display_name: self.cfg.source.display_name.clone(),
            kind: SourceKind::Git,
            license: self.cfg.source.license.clone(),
            attribution: self.cfg.source.attribution.clone(),
            visibility: self.cfg.visibility()?,
            stale_after_secs: SourceKind::Git.default_stale_after_secs(),
            created_at: now.clone(),
        })?;

        let ttl = self.cfg.schedule.lease_ttl_secs as i64;
        if !w.acquire_lease(&self.source_id, &self.holder, &now, &add_secs(&now, ttl)?)? {
            return Ok(SyncReport {
                status: RunStatus::LeaseHeld,
                ..Default::default()
            });
        }
        if consume_request {
            w.take_sync_request(&self.source_id)?;
        }
        let run_id = w.start_sync_run(&self.source_id, &now)?;
        let mut rep = SyncReport {
            run_id: Some(run_id),
            ..Default::default()
        };

        let result = self.execute(w, run_id, &now, &mut rep);
        let (outcome, cursor, error) = match result {
            Ok(Done { cursor, partial }) => {
                if partial {
                    rep.status = RunStatus::Partial;
                    (SyncOutcome::Partial, None, None)
                } else {
                    (SyncOutcome::Succeeded, cursor, None)
                }
            }
            Err(e) => {
                let msg = match e {
                    RunError::Fail(m) => m,
                    RunError::LeaseLost => {
                        "lease lost before publish; another worker owns this source".into()
                    }
                };
                rep.status = RunStatus::Failed(msg.clone());
                (SyncOutcome::Failed, None, Some(msg))
            }
        };
        let finish = SyncFinish {
            outcome,
            finished_at: self.clock.now(),
            staging_cursor: cursor,
            items_seen: rep.files_in_scope as u32,
            items_admitted: rep.works_mapped as u32,
            error,
            notes: Some(cap(self.notes(&rep), 8000)).filter(|n| !n.is_empty()),
        };
        w.finish_sync_run(run_id, &finish)?;
        let _ = w.release_lease(&self.source_id, &self.holder);
        Ok(rep)
    }

    /// Aynı commit'ten farklı sonuç çıkarabilecek her ayarın özeti. Biçim değişirse (ör. yeni alan) tek sonucu
    /// bir kez fazladan taramadır.
    fn config_digest(&self) -> String {
        let c = &self.cfg;
        let raw = format!(
            "{:?}|{:?}|{:?}|{}|{}|{}",
            c.policy, c.mapping, c.overrides, c.git.repo, c.git.git_ref, c.git.max_files
        );
        sha2::Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn notes(&self, rep: &SyncReport) -> String {
        let mut lines = Vec::new();
        if let Some(c) = &rep.commit {
            lines.push(format!("commit {c}"));
        }
        for w in &rep.warnings {
            lines.push(format!("warning: {w}"));
        }
        for r in &rep.rejections {
            lines.push(format!("rejected {}: {}", r.path, r.reason));
        }
        if !rep.unmapped.is_empty() {
            let shown: Vec<&str> = rep.unmapped.iter().take(10).map(String::as_str).collect();
            lines.push(format!(
                "unmapped ({}): {}",
                rep.unmapped.len(),
                shown.join(", ")
            ));
        }
        if !rep.excluded.is_empty() {
            let shown: Vec<&str> = rep.excluded.iter().take(10).map(String::as_str).collect();
            lines.push(format!(
                "excluded by rule ({}): {}",
                rep.excluded.len(),
                shown.join(", ")
            ));
        }
        if rep.skipped > 0 {
            lines.push(format!("skipped {} out-of-scope paths", rep.skipped));
        }
        lines.join("\n")
    }

    fn execute(
        &self,
        w: &mut Writer,
        run_id: i64,
        now: &str,
        rep: &mut SyncReport,
    ) -> std::result::Result<Done, RunError> {
        let git_ref = self.cfg.git.git_ref.as_str();

        self.mirror.fetch(git_ref)?;
        let commit = self.mirror.resolve(git_ref)?;
        rep.commit = Some(commit.clone());

        let stats = w.sync_stats(&self.source_id)?;
        let digest = self.config_digest();
        w.set_sync_run_config(run_id, &digest)?;
        // Kısa yol yalnızca hem commit hem de eşleme/politika aynıysa geçerlidir.
        if stats.last_succeeded_cursor.as_deref() == Some(commit.as_str())
            && stats.last_succeeded_config.as_deref() == Some(digest.as_str())
        {
            rep.status = RunStatus::NoChange;
            return Ok(Done {
                cursor: Some(commit),
                partial: false,
            });
        }

        // Geçmiş yeniden yazıldı mı? (önceki işlenen commit artık yeni commit'in atası değil)
        if let Some(prev) = &stats.last_succeeded_cursor {
            // Commit kimliği olmayan bir cursor (başka bir yazıcıdan, ör. fixture aktarımı) "önceki durum bilinmiyor"
            // demektir: atalık sorulamaz, geçmiş yeniden yazımı iddia edilmez.
            if crate::git::is_commit_id(prev) && !self.mirror.is_ancestor(prev, &commit)? {
                rep.history_rewritten = true;
                rep.warnings.push(format!(
                    "history rewritten: previously processed commit {prev} is not an ancestor of {commit}; citations on unreachable commits are refreshed"
                ));
            }
        }

        let scan = scan_commit(
            &self.mirror,
            &commit,
            &self.cfg.policy,
            self.cfg.git.max_files,
        )?;
        rep.files_in_scope = scan.in_scope_total;
        rep.skipped = scan.skipped;
        rep.rejections = scan.rejections.clone();
        if scan.truncated {
            rep.warnings.push(format!(
                "scan truncated: {} in-scope files, limit {}; the first {} (by path) were read and nothing was retired",
                scan.in_scope_total, self.cfg.git.max_files, self.cfg.git.max_files
            ));
        }

        let mapped = map_files(&self.cfg, self.source_id.slug(), &scan.files);
        rep.warnings.extend(mapped.warnings.iter().cloned());
        rep.unmapped = mapped.unmapped.clone();
        rep.excluded = mapped.excluded.clone();
        rep.works_mapped = mapped.works.len();

        // ---- hazırlama (staging): revision ve konumlar ----
        let current: BTreeMap<WorkId, RevisionId> = w
            .current_members_of_source(&self.source_id)?
            .into_iter()
            .collect();
        let mut set: Vec<(WorkId, RevisionId)> = Vec::new();
        let mut seen: BTreeSet<WorkId> = BTreeSet::new();
        // Bir konumdaki commit yeni commit'in atası (ya da kendisi) mı? Commit başına BİR kez sorulur.
        let mut reachable: std::collections::HashMap<String, bool> =
            std::collections::HashMap::new();

        for m in &mapped.works {
            let rev = RevisionId::from_content(&m.work, m.content.as_bytes());
            let locator = Locator::Git {
                repo: self.cfg.git.repo.clone(),
                git_ref: git_ref.to_owned(),
                commit: commit.clone(),
                path: m.path.clone(),
                section: m.section.clone(),
                line_start: m.line_start,
                line_end: m.line_end,
            };
            match w.latest_locator(&rev)? {
                None => {
                    let updated = self
                        .mirror
                        .last_change_time(&commit, &m.path)?
                        .map(format_epoch);
                    let outcome = w.add_revision(&NewRevision {
                        revision_id: rev.clone(),
                        work_id: m.work.clone(),
                        source_id: self.source_id.clone(),
                        kind: m.kind,
                        sync_run_id: Some(run_id),
                        version_label: Some(commit.clone()),
                        title: m.title.clone(),
                        content: m.content.clone(),
                        locator,
                        dates: SourceDates {
                            published_at: None,
                            source_updated_at: updated,
                            discovered_at: Some(now.to_owned()),
                            admitted_at: Some(now.to_owned()),
                            reviewed_at: None,
                        },
                    })?;
                    if outcome == AddOutcome::Inserted {
                        rep.revisions_added += 1;
                    }
                }
                Some(prev) => {
                    let commit_is_gone = match &prev {
                        Locator::Git { commit: old, .. } => {
                            !*reachable.entry(old.clone()).or_insert_with(|| {
                                self.mirror.is_ancestor(old, &commit).unwrap_or(false)
                            })
                        }
                        _ => true,
                    };
                    if !same_place(&prev, &locator) || commit_is_gone {
                        w.add_location(&rev, &locator, now, Some(run_id))?;
                        rep.locations_updated += 1;
                    }
                }
            }
            seen.insert(m.work.clone());
            if current.get(&m.work) != Some(&rev) {
                set.push((m.work.clone(), rev));
            }
        }

        // Yalnızca TAM taramada geri çekme yapılır; eksik taramada "görmediğimiz" şey silinmiş sayılmaz.
        let retire: Vec<WorkId> = if scan.truncated {
            Vec::new()
        } else {
            current
                .keys()
                .filter(|k| !seen.contains(*k))
                .cloned()
                .collect()
        };
        rep.works_retired = retire.len();
        let partial = scan.truncated;

        // Önceki bir koşu konumları kaydedip yayımlayamamış olabilir (kira kaybı, çökme): o konumlar
        // `same_place` ile "değişmemiş" görünür ama okuyucular hâlâ eski yolu görür.
        let pending = rep.locations_updated > 0 || w.has_unpublished_locations(&self.source_id)?;
        if set.is_empty() && retire.is_empty() && !pending {
            rep.status = RunStatus::NoChange;
            return Ok(Done {
                cursor: Some(commit),
                partial,
            });
        }

        // ---- yayın ----
        if let Some(hook) = &self.before_publish {
            hook();
        }
        let t = self.clock.now();
        if !w.renew_lease(
            &self.source_id,
            &self.holder,
            &t,
            &add_secs(&t, self.cfg.schedule.lease_ttl_secs as i64)?,
        )? {
            return Err(RunError::LeaseLost);
        }
        let short: String = commit.chars().take(12).collect();
        // Yayın zamanı koşunun BAŞI değil, yayın anıdır: bu koşu sürerken başka bir kaynak yayımlamış olabilir ve
        // yayın zamanları geriye gidemez. Watermark da (bütün kaynaklar için ortak) aynı nedenle geriye çekilmez.
        let watermark = match w.current_watermark()? {
            Some(current) if current.as_str() > now => current,
            _ => now.to_owned(),
        };
        let pid = w.publish_from(
            &PublishRequest {
                created_at: t,
                watermark,
                note: Some(format!("git {short} {git_ref}")),
                set,
                retire,
            },
            Some(&PublishingSource {
                source_id: self.source_id.clone(),
                cursor: Some(commit.clone()),
                observed_at: now.to_owned(),
                complete: !partial,
            }),
        )?;
        rep.publication = Some(pid);
        rep.status = RunStatus::Published;
        Ok(Done {
            cursor: Some(commit),
            partial,
        })
    }
}
