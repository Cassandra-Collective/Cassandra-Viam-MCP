//! Bütün kaynakların ortak alım yolu: kira → koşu kaydı → (kaynağa özgü iş) → yayın → koşu sonucu.
//! Git, arXiv ve GitHub Releases yalnızca ORTADAKİ adımda ayrılır; kira kaybı, eksik tarama, başarısızlık ve
//! yayın kuralları tek yerdedir.

use std::sync::Arc;

use cvm_core::envelope::Visibility;
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use cvm_store::{
    NewSource, PublishRequest, PublishingSource, SourceKind, SyncFinish, SyncOutcome, Writer,
};

use crate::config::ScheduleConfig;
use crate::ingest::{RunStatus, SyncReport};
use crate::schedule::{self, Due};
use crate::time::{add_secs, Clock};
use crate::{Result, SyncError};

pub(crate) enum RunError {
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

pub(crate) type RunResult<T> = std::result::Result<T, RunError>;

pub(crate) struct Done {
    pub cursor: Option<String>,
    pub partial: bool,
}

/// Depoya yazılmış ama henüz yayımlanmamış değişiklikler.
pub(crate) struct Staged {
    pub set: Vec<(WorkId, RevisionId)>,
    pub retire: Vec<WorkId>,
    /// Üyelik değişmese de yayın gerektiren değişiklik (yeni konum, yeni konu ataması).
    pub other_changes: bool,
    pub cursor: String,
    pub partial: bool,
    pub note: String,
}

pub(crate) struct Runner {
    pub source_id: SourceId,
    pub kind: SourceKind,
    pub display_name: String,
    pub license: String,
    pub attribution: String,
    pub visibility: Visibility,
    pub schedule: ScheduleConfig,
    pub clock: Arc<dyn Clock>,
    pub holder: String,
    pub before_publish: Option<Box<dyn Fn() + Send + Sync>>,
}

/// Süren bir koşu.
pub(crate) struct Run<'a> {
    pub runner: &'a Runner,
    pub id: i64,
    /// Koşunun başladığı an.
    pub now: String,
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

impl Runner {
    /// Bekleyen bir istek varsa ya da süre dolduysa `Some(istek_var_mı)`.
    pub fn due(&self, w: &Writer) -> Result<Option<bool>> {
        let stats = w.sync_stats(&self.source_id)?;
        let pending = w.has_sync_request(&self.source_id)?;
        let now = self.clock.now();
        Ok(
            match schedule::due(&self.schedule, &self.source_id, &stats, &now, pending)? {
                Due::No { .. } => None,
                Due::Yes(_) => Some(pending),
            },
        )
    }

    pub fn run(
        &self,
        w: &mut Writer,
        consume_request: bool,
        work: impl FnOnce(&mut Writer, &Run<'_>, &mut SyncReport) -> RunResult<Done>,
    ) -> Result<SyncReport> {
        let now = self.clock.now();
        w.upsert_source(&NewSource {
            id: self.source_id.clone(),
            display_name: self.display_name.clone(),
            kind: self.kind,
            license: self.license.clone(),
            attribution: self.attribution.clone(),
            visibility: self.visibility.clone(),
            stale_after_secs: self.kind.default_stale_after_secs(),
            created_at: now.clone(),
        })?;

        let ttl = self.schedule.lease_ttl_secs as i64;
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
        let run = Run {
            runner: self,
            id: run_id,
            now,
        };
        let (outcome, cursor, error) = match work(w, &run, &mut rep) {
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
                (SyncOutcome::Failed, None, Some(cap(msg, 2000)))
            }
        };
        let finish = SyncFinish {
            outcome,
            finished_at: self.clock.now(),
            staging_cursor: cursor,
            items_seen: rep.files_in_scope as u32,
            items_admitted: rep.works_mapped as u32,
            error,
            notes: Some(cap(rep.notes(), 8000)).filter(|n| !n.is_empty()),
        };
        w.finish_sync_run(run_id, &finish)?;
        let _ = w.release_lease(&self.source_id, &self.holder);
        Ok(rep)
    }
}

impl Run<'_> {
    /// Kirayı uzatır; kaybedildiyse koşu bırakılır.
    pub fn keep_lease(&self, w: &mut Writer) -> RunResult<()> {
        let t = self.runner.clock.now();
        let until = add_secs(&t, self.runner.schedule.lease_ttl_secs as i64)?;
        if w.renew_lease(&self.runner.source_id, &self.runner.holder, &t, &until)? {
            Ok(())
        } else {
            Err(RunError::LeaseLost)
        }
    }

    pub fn publish(&self, w: &mut Writer, rep: &mut SyncReport, s: Staged) -> RunResult<Done> {
        let source = &self.runner.source_id;
        let done = Done {
            cursor: Some(s.cursor.clone()),
            partial: s.partial,
        };
        // Yayındaki "tam / eksik" bilgisi artık doğru değilse içerik değişmese de yeni yayın gerekir; yoksa okuyucular
        // tamamlanmış bir taramayı eksik (ya da tersini) görmeye devam ederdi.
        let coverage_changed = w
            .published_complete(source)?
            .is_some_and(|complete| complete == s.partial);
        if s.set.is_empty() && s.retire.is_empty() && !s.other_changes && !coverage_changed {
            rep.status = RunStatus::NoChange;
            return Ok(done);
        }
        if let Some(hook) = &self.runner.before_publish {
            hook();
        }
        self.keep_lease(w)?;
        // Yayın zamanı koşunun BAŞI değil, yayın anıdır: bu koşu sürerken başka bir kaynak yayımlamış olabilir ve
        // yayın zamanları geriye gidemez. Watermark da (bütün kaynaklar için ortak) aynı nedenle geriye çekilmez.
        let watermark = match w.current_watermark()? {
            Some(current) if current > self.now => current,
            _ => self.now.clone(),
        };
        let pid = w.publish_from(
            &PublishRequest {
                created_at: self.runner.clock.now(),
                watermark,
                note: Some(s.note),
                set: s.set,
                retire: s.retire,
            },
            Some(&PublishingSource {
                source_id: source.clone(),
                cursor: Some(s.cursor),
                observed_at: self.now.clone(),
                complete: !s.partial,
            }),
        )?;
        rep.publication = Some(pid);
        rep.status = RunStatus::Published;
        Ok(done)
    }
}
