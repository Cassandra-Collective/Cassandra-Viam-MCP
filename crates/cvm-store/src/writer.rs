//! Tek yazıcı. Tüm yazmalar `BEGIN IMMEDIATE` işlemi içindedir; yayın tek işlemde görünür olur.

use std::collections::BTreeMap;
use std::path::Path;

use cvm_core::envelope::ReviewState;
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};

use crate::migrate::{self, LATEST_VERSION};
use crate::model::*;
use crate::{db, enum_str, validate_utc, Result, StoreError};

pub struct Writer {
    pub(crate) conn: Connection,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn kind_str(k: SourceKind) -> String {
    enum_str(&k)
}

impl Writer {
    /// Dosyayı açar (yoksa oluşturur) ve eksik migration'ları uygular.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut conn = db::open_writer(path.as_ref())?;
        migrate::migrate(&mut conn)?;
        Ok(Self { conn })
    }

    /// Yalnızca testler ve bakım araçları için: ham bağlantı (ör. değişmezlik tetikleyicilerini sınamak).
    #[doc(hidden)]
    pub fn raw(&self) -> &Connection {
        &self.conn
    }

    pub fn upsert_source(&mut self, s: &NewSource) -> Result<()> {
        validate_utc(&s.created_at)?;
        if s.stale_after_secs <= 0 {
            return Err(StoreError::Invalid(
                "stale_after_secs must be positive".into(),
            ));
        }
        let (scope, project) = match &s.visibility {
            cvm_core::envelope::Visibility::Shared => ("shared", None),
            cvm_core::envelope::Visibility::Project(p) => ("project", Some(p.as_str())),
        };
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO source (source_id, display_name, kind, license, attribution,
                                 visibility_scope, visibility_project, stale_after_secs, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(source_id) DO UPDATE SET
                 display_name = excluded.display_name,
                 kind = excluded.kind,
                 license = excluded.license,
                 attribution = excluded.attribution,
                 visibility_scope = excluded.visibility_scope,
                 visibility_project = excluded.visibility_project,
                 stale_after_secs = excluded.stale_after_secs",
            params![
                s.id.as_str(),
                s.display_name,
                kind_str(s.kind),
                s.license,
                s.attribution,
                scope,
                project,
                s.stale_after_secs,
                s.created_at
            ],
        )?; // görünürlük değişirse tetikleyici ABORT eder
        tx.execute(
            "INSERT OR IGNORE INTO source_health (source_id) VALUES (?1)",
            [s.id.as_str()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn start_sync_run(&mut self, source: &SourceId, started_at: &str) -> Result<i64> {
        validate_utc(started_at)?;
        self.conn.execute(
            "INSERT INTO sync_run (source_id, started_at, outcome) VALUES (?1, ?2, 'running')",
            params![source.as_str(), started_at],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Süren koşunun yapılandırma özetini kaydeder (bkz. `SyncStats::last_succeeded_config`).
    pub fn set_sync_run_config(&mut self, run_id: i64, digest: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE sync_run SET config_digest = ?2 WHERE sync_run_id = ?1 AND outcome = 'running'",
            params![run_id, digest],
        )?;
        if changed == 1 {
            Ok(())
        } else {
            Err(StoreError::Invalid(format!(
                "sync run {run_id} is not running"
            )))
        }
    }

    /// Koşuyu bitirir ve kaynak sağlığını AYNI işlemde günceller.
    /// Yalnızca `Succeeded` "son tam başarı"yı ilerletir; `Partial` ve `Failed` ilerletmez.
    pub fn finish_sync_run(&mut self, run_id: i64, f: &SyncFinish) -> Result<()> {
        validate_utc(&f.finished_at)?;
        let outcome = enum_str(&f.outcome);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source: String = tx
            .query_row(
                "SELECT source_id FROM sync_run WHERE sync_run_id = ?1 AND outcome = 'running'",
                [run_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::Invalid(format!("sync run {run_id} is not running")))?;
        tx.execute(
            "UPDATE sync_run SET finished_at = ?2, outcome = ?3, staging_cursor = ?4,
                                 items_seen = ?5, items_admitted = ?6, error = ?7, notes = ?8
             WHERE sync_run_id = ?1",
            params![
                run_id,
                f.finished_at,
                outcome,
                f.staging_cursor,
                f.items_seen,
                f.items_admitted,
                f.error,
                f.notes
            ],
        )?;
        tx.execute(
            "UPDATE source_health SET last_attempt_at = ?2, last_attempt_outcome = ?3,
                    last_success_at = CASE WHEN ?3 = 'succeeded' THEN ?2 ELSE last_success_at END
             WHERE source_id = ?1",
            params![source, f.finished_at, outcome],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Revision ekler. İdempotent: aynı `revision_id` + aynı içerik → `AlreadyPresent`.
    pub fn add_revision(&mut self, r: &NewRevision) -> Result<AddOutcome> {
        // Kimlik içerikten türetilir (M0 kuralı); uyuşmayan kimlik depoya girmez.
        let expected = RevisionId::from_content(&r.work_id, r.content.as_bytes());
        if expected != r.revision_id {
            return Err(StoreError::Invalid(format!(
                "revision_id {} does not match its content (expected {expected})",
                r.revision_id
            )));
        }
        if r.work_id.source_slug() != r.source_id.slug() {
            return Err(StoreError::Invalid(format!(
                "work {} does not belong to source {}",
                r.work_id, r.source_id
            )));
        }
        let discovered = r
            .dates
            .discovered_at
            .as_deref()
            .ok_or_else(|| StoreError::Invalid("discovered_at is required".into()))?;
        let admitted = r
            .dates
            .admitted_at
            .as_deref()
            .ok_or_else(|| StoreError::Invalid("admitted_at is required".into()))?;
        for ts in [
            Some(discovered),
            Some(admitted),
            r.dates.published_at.as_deref(),
            r.dates.source_updated_at.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            validate_utc(ts)?;
        }
        if discovered > admitted {
            return Err(StoreError::Invalid(
                "discovered_at must not be after admitted_at".into(),
            ));
        }
        let sha = sha256_hex(r.content.as_bytes());
        let kind = enum_str(&r.kind);
        let locator = serde_json::to_string(&r.locator)?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<String> = tx
            .query_row(
                "SELECT content_sha256 FROM source_revision WHERE revision_id = ?1",
                [r.revision_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(found) = existing {
            return if found == sha {
                Ok(AddOutcome::AlreadyPresent)
            } else {
                Err(StoreError::RevisionConflict(format!(
                    "{} already exists with different content (digest prefix collision?)",
                    r.revision_id
                )))
            };
        }

        let work: Option<(String, String)> = tx
            .query_row(
                "SELECT source_id, kind FROM work WHERE work_id = ?1",
                [r.work_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match work {
            Some((src, k)) if src != r.source_id.as_str() || k != kind => {
                return Err(StoreError::Invalid(format!(
                    "work {} already exists as ({src}, {k}); identity is frozen",
                    r.work_id
                )));
            }
            Some(_) => {}
            None => {
                tx.execute(
                    "INSERT INTO work (work_id, source_id, kind, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![r.work_id.as_str(), r.source_id.as_str(), kind, admitted],
                )?;
            }
        }

        tx.execute(
            "INSERT INTO source_revision
                 (revision_id, work_id, sync_run_id, version_label, content_sha256, title, body,
                  locator_json, published_at, source_updated_at, discovered_at, admitted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                r.revision_id.as_str(),
                r.work_id.as_str(),
                r.sync_run_id,
                r.version_label,
                sha,
                r.title,
                r.content,
                locator,
                r.dates.published_at,
                r.dates.source_updated_at,
                discovered,
                admitted
            ],
        )?;
        // İlk gözlenen konum; sonraki konumlar `add_location` ile eklenir.
        tx.execute(
            "INSERT INTO revision_location (revision_id, locator_json, observed_at, sync_run_id)
             VALUES (?1, ?2, ?3, ?4)",
            params![r.revision_id.as_str(), locator, admitted, r.sync_run_id],
        )?;
        tx.commit()?;
        Ok(AddOutcome::Inserted)
    }

    /// Mevcut bir revision'ın içeriğinin YENİ bir yerde (yol, commit, bölüm) gözlendiğini kaydeder.
    /// En son konumla aynıysa `AlreadyPresent`. Zaman geriye gidemez.
    pub fn add_location(
        &mut self,
        revision: &RevisionId,
        locator: &cvm_core::envelope::Locator,
        observed_at: &str,
        sync_run_id: Option<i64>,
    ) -> Result<AddOutcome> {
        validate_utc(observed_at)?;
        let json = serde_json::to_string(locator)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM source_revision WHERE revision_id = ?1)",
            [revision.as_str()],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(StoreError::Invalid(format!("unknown revision {revision}")));
        }
        let latest: Option<(String, String)> = tx
            .query_row(
                "SELECT locator_json, observed_at FROM revision_location WHERE revision_id = ?1
                 ORDER BY observed_at DESC, location_id DESC LIMIT 1",
                [revision.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((latest_json, latest_at)) = &latest {
            if latest_json == &json {
                return Ok(AddOutcome::AlreadyPresent);
            }
            if observed_at < latest_at.as_str() {
                return Err(StoreError::Invalid(format!(
                    "location observed_at {observed_at} is before the latest ({latest_at})"
                )));
            }
        }
        tx.execute(
            "INSERT INTO revision_location (revision_id, locator_json, observed_at, sync_run_id)
             VALUES (?1, ?2, ?3, ?4)",
            params![revision.as_str(), json, observed_at, sync_run_id],
        )?;
        tx.commit()?;
        Ok(AddOutcome::Inserted)
    }

    // ---- kira (lease) ve senkronizasyon isteği -------------------------------------------------

    /// Kaynak için kira almayı dener. Başarılı olursa `true`:
    /// kira yoksa, süresi dolmuşsa ya da zaten bu `holder`'a aitse.
    pub fn acquire_lease(
        &mut self,
        source: &SourceId,
        holder: &str,
        now: &str,
        expires_at: &str,
    ) -> Result<bool> {
        validate_utc(now)?;
        validate_utc(expires_at)?;
        let changed = self.conn.execute(
            "INSERT INTO source_lease (source_id, holder, acquired_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(source_id) DO UPDATE SET
                 holder = excluded.holder,
                 acquired_at = excluded.acquired_at,
                 expires_at = excluded.expires_at
             WHERE source_lease.expires_at <= ?3 OR source_lease.holder = excluded.holder",
            params![source.as_str(), holder, now, expires_at],
        )?;
        Ok(changed == 1)
    }

    /// Kirayı uzatır. Kira başkasına geçtiyse ya da süresi dolduysa `false` (işi bırakmak gerekir).
    pub fn renew_lease(
        &mut self,
        source: &SourceId,
        holder: &str,
        now: &str,
        expires_at: &str,
    ) -> Result<bool> {
        validate_utc(now)?;
        validate_utc(expires_at)?;
        let changed = self.conn.execute(
            "UPDATE source_lease SET expires_at = ?4
             WHERE source_id = ?1 AND holder = ?2 AND expires_at > ?3",
            params![source.as_str(), holder, now, expires_at],
        )?;
        Ok(changed == 1)
    }

    /// Kira hâlâ `holder`'da ve süresi dolmamış mı?
    pub fn holds_lease(&self, source: &SourceId, holder: &str, now: &str) -> Result<bool> {
        validate_utc(now)?;
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM source_lease
                            WHERE source_id = ?1 AND holder = ?2 AND expires_at > ?3)",
            params![source.as_str(), holder, now],
            |r| r.get(0),
        )?)
    }

    pub fn release_lease(&mut self, source: &SourceId, holder: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM source_lease WHERE source_id = ?1 AND holder = ?2",
            params![source.as_str(), holder],
        )?;
        Ok(())
    }

    /// "Bu kaynağı hemen kontrol et" isteği (ör. doğrulanmış webhook). Aynı kaynak için tek istek tutulur.
    pub fn enqueue_sync_request(
        &mut self,
        source: &SourceId,
        requested_at: &str,
        reason: &str,
    ) -> Result<()> {
        validate_utc(requested_at)?;
        self.conn.execute(
            "INSERT INTO sync_request (source_id, requested_at, reason) VALUES (?1, ?2, ?3)
             ON CONFLICT(source_id) DO NOTHING",
            params![source.as_str(), requested_at, reason],
        )?;
        Ok(())
    }

    /// Bekleyen isteği alır ve siler.
    pub fn take_sync_request(&mut self, source: &SourceId) -> Result<Option<(String, String)>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT requested_at, reason FROM sync_request WHERE source_id = ?1",
                [source.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if row.is_some() {
            tx.execute(
                "DELETE FROM sync_request WHERE source_id = ?1",
                [source.as_str()],
            )?;
        }
        tx.commit()?;
        Ok(row)
    }

    pub fn has_sync_request(&self, source: &SourceId) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM sync_request WHERE source_id = ?1)",
            [source.as_str()],
            |r| r.get(0),
        )?)
    }

    // ---- zamanlama girdileri ----------------------------------------------------------------

    pub fn sync_stats(&self, source: &SourceId) -> Result<SyncStats> {
        crate::ops::sync_stats(&self.conn, source)
    }

    /// Güncel yayındaki, bu kaynağa ait (work → revision) üyelik. Yayın yoksa boş.
    /// İç kullanım (kapsam filtresi YOK): yalnızca senkronizasyon işçisi için.
    pub fn current_members_of_source(
        &self,
        source: &SourceId,
    ) -> Result<Vec<(WorkId, RevisionId)>> {
        crate::ops::current_members_of_source(&self.conn, source)
    }

    /// Güncel üyelerden birinin, başarısız bir yayından askıda kalmış konumu var mı?
    pub fn has_unpublished_locations(&self, source: &SourceId) -> Result<bool> {
        crate::ops::has_unpublished_locations(&self.conn, source)
    }

    /// Güncel yayının watermark'ı; yayın yoksa `None`.
    pub fn current_watermark(&self) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT p.watermark FROM current_publication c JOIN publication p USING (publication_id)
                 WHERE c.singleton = 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Bir revision'ın en son bilinen konumu.
    pub fn latest_locator(
        &self,
        revision: &RevisionId,
    ) -> Result<Option<cvm_core::envelope::Locator>> {
        crate::ops::latest_locator(&self.conn, revision)
    }

    /// Ekle-yalnızca review olayı (M5 iş akışının temeli).
    pub fn record_review(
        &mut self,
        revision: &RevisionId,
        state: ReviewState,
        occurred_at: &str,
        reviewer: Option<&str>,
    ) -> Result<()> {
        validate_utc(occurred_at)?;
        // Aynı olay tekrar gelirse (replay) yeni satır eklenmez.
        self.conn.execute(
            "INSERT INTO review_event (revision_id, state, occurred_at, reviewer)
             SELECT ?1, ?2, ?3, ?4
             WHERE NOT EXISTS (
                 SELECT 1 FROM review_event
                 WHERE revision_id = ?1 AND state = ?2 AND occurred_at = ?3 AND reviewer IS ?4
             )",
            params![revision.as_str(), enum_str(&state), occurred_at, reviewer],
        )?;
        Ok(())
    }

    /// Yeni bir yayın oluşturur ve "güncel yayın" işaretçisini AYNI işlemde ilerletir.
    /// Herhangi bir doğrulama başarısız olursa hiçbir şey değişmez (önceki yayın okunabilir kalır).
    pub fn publish(&mut self, req: &PublishRequest) -> Result<i64> {
        self.publish_from(req, None)
    }

    /// `publish` ile aynı; ek olarak yayını üreten kaynağın durumunu kapsam kaydına işler. Diğer kaynakların
    /// kapsamı önceki yayından ve `source_health`'ten taşınır. Kapsam, yayınla AYNI işlemde yazılır.
    pub fn publish_from(
        &mut self,
        req: &PublishRequest,
        from: Option<&PublishingSource>,
    ) -> Result<i64> {
        validate_utc(&req.created_at)?;
        validate_utc(&req.watermark)?;
        if let Some(f) = from {
            validate_utc(&f.observed_at)?;
        }
        let reject = |m: String| StoreError::PublishRejected(m);

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let prev: Option<(i64, String, String)> = tx
            .query_row(
                "SELECT p.publication_id, p.created_at, p.watermark
                 FROM current_publication c JOIN publication p USING (publication_id)
                 WHERE c.singleton = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((_, prev_created, prev_mark)) = &prev {
            if req.created_at < *prev_created {
                return Err(reject(format!(
                    "created_at {} is before the current publication ({prev_created})",
                    req.created_at
                )));
            }
            if req.watermark < *prev_mark {
                return Err(reject(format!(
                    "watermark must not move backwards ({} < {prev_mark})",
                    req.watermark
                )));
            }
        }

        // Önceki üyelik (work → revision), ardından değişiklikler.
        let mut members: BTreeMap<String, String> = BTreeMap::new();
        if let Some((prev_id, _, _)) = &prev {
            let mut stmt = tx.prepare(
                "SELECT work_id, revision_id FROM publication_member WHERE publication_id = ?1",
            )?;
            let rows = stmt.query_map([prev_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (w, rev) = row?;
                members.insert(w, rev);
            }
        }

        let mut touched: Vec<&WorkId> = Vec::new();
        for w in &req.retire {
            if touched.contains(&w) {
                return Err(reject(format!("{w} appears more than once in the request")));
            }
            touched.push(w);
            if members.remove(w.as_str()).is_none() {
                return Err(reject(format!(
                    "cannot retire {w}: not in the current publication"
                )));
            }
        }
        let mut to_index: Vec<&RevisionId> = Vec::new();
        for (w, rev) in &req.set {
            if touched.contains(&w) {
                return Err(reject(format!("{w} appears more than once in the request")));
            }
            touched.push(w);
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT work_id, admitted_at FROM source_revision WHERE revision_id = ?1",
                    [rev.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (rev_work, admitted) =
                row.ok_or_else(|| reject(format!("unknown revision {rev}")))?;
            if rev_work != w.as_str() {
                return Err(reject(format!(
                    "revision {rev} belongs to {rev_work}, not {w}"
                )));
            }
            if admitted > req.created_at {
                return Err(reject(format!(
                    "revision {rev} was admitted at {admitted}, after this publication"
                )));
            }
            let seen: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM publication_member WHERE revision_id = ?1)",
                [rev.as_str()],
                |r| r.get(0),
            )?;
            if !seen && !to_index.contains(&rev) {
                to_index.push(rev);
            }
            members.insert(w.as_str().to_owned(), rev.as_str().to_owned());
        }

        // Aynı istek yeniden oynatılırsa (üyelik ve watermark değişmiyor) yeni yayın üretilmez.
        if let Some((prev_id, _, prev_mark)) = &prev {
            let mut before: BTreeMap<String, String> = BTreeMap::new();
            let mut stmt = tx.prepare(
                "SELECT work_id, revision_id FROM publication_member WHERE publication_id = ?1",
            )?;
            let rows = stmt.query_map([prev_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (w, rev) = row?;
                before.insert(w, rev);
            }
            // Kaynak yeni bir commit'i temsil ediyorsa istek tekrar değildir: kapsam kaydı değişecektir.
            let same_cursor = match from {
                None => true,
                Some(f) => {
                    let recorded: Option<(Option<String>, Option<bool>)> = tx
                        .query_row(
                            "SELECT cursor, complete FROM publication_source
                             WHERE publication_id = ?1 AND source_id = ?2",
                            params![prev_id, f.source_id.as_str()],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    recorded.is_some_and(|(c, done)| c == f.cursor && done == Some(f.complete))
                }
            };
            if before == members && *prev_mark == req.watermark && same_cursor {
                return Ok(*prev_id);
            }
        }

        tx.execute(
            "INSERT INTO publication (created_at, watermark, note) VALUES (?1, ?2, ?3)",
            params![req.created_at, req.watermark, req.note],
        )?;
        let pid = tx.last_insert_rowid();
        {
            let mut ins = tx.prepare(
                "INSERT INTO publication_member (publication_id, work_id, revision_id) VALUES (?1, ?2, ?3)",
            )?;
            for (w, rev) in &members {
                ins.execute(params![pid, w, rev])?;
            }
        }
        // Yayın anındaki kapsam. Yayından SONRA olmuş bir yenileme bu yayına atfedilmez (geçmiş tarihli aktarımlar).
        tx.execute(
            "INSERT INTO publication_source
                 (publication_id, source_id, cursor, refreshed_at, complete, stale_after_secs)
             SELECT ?1, s.source_id, prev.cursor,
                    CASE WHEN h.last_success_at <= ?2 THEN h.last_success_at END,
                    prev.complete, s.stale_after_secs
             FROM source s
             LEFT JOIN source_health h ON h.source_id = s.source_id
             LEFT JOIN publication_source prev ON prev.source_id = s.source_id AND prev.publication_id = ?3
             WHERE s.source_id IS NOT ?4",
            params![
                pid,
                req.created_at,
                prev.as_ref().map(|(id, _, _)| *id),
                from.map(|f| f.source_id.as_str())
            ],
        )?;
        if let Some(f) = from {
            let changed = tx.execute(
                "INSERT INTO publication_source
                     (publication_id, source_id, cursor, refreshed_at, complete, stale_after_secs)
                 SELECT ?1, s.source_id, ?3, CASE WHEN ?4 THEN ?5 ELSE h.last_success_at END, ?4, s.stale_after_secs
                 FROM source s LEFT JOIN source_health h ON h.source_id = s.source_id
                 WHERE s.source_id = ?2",
                params![pid, f.source_id.as_str(), f.cursor, f.complete, f.observed_at],
            )?;
            if changed != 1 {
                return Err(reject(format!("unknown source {}", f.source_id)));
            }
        }
        // İlk kez yayımlanan revision'lar dizine girer (yayımlanmamış içerik istatistiği etkilemez).
        for rev in &to_index {
            // Dizin, `rebuild` ile AYNI kaynaktan beslenir (katlanmış metin veren görünüm).
            tx.execute(
                "INSERT INTO revision_fts (rowid, title, body)
                 SELECT p.revision_pk, p.title, p.body
                 FROM published_revision p JOIN source_revision r ON r.revision_pk = p.revision_pk
                 WHERE r.revision_id = ?1",
                [rev.as_str()],
            )?;
        }
        tx.execute(
            "INSERT INTO current_publication (singleton, publication_id) VALUES (1, ?1)
             ON CONFLICT(singleton) DO UPDATE SET publication_id = excluded.publication_id",
            [pid],
        )?;
        tx.commit()?;
        Ok(pid)
    }

    /// Güncel işaretçiyi mevcut BİR yayına çeker (geri alma). Yeni yayın oluşturmaz.
    pub fn point_current_at(&mut self, publication_id: i64) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE current_publication SET publication_id = ?1
             WHERE singleton = 1 AND EXISTS (SELECT 1 FROM publication WHERE publication_id = ?1)",
            [publication_id],
        )?;
        if changed == 1 {
            Ok(())
        } else {
            Err(StoreError::PublishRejected(format!(
                "publication {publication_id} does not exist (or nothing is published yet)"
            )))
        }
    }

    /// FTS5 dizinini içerik tablosundan sıfırdan üretir.
    pub fn rebuild_fts(&mut self) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO revision_fts (revision_fts) VALUES ('rebuild')",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Bütünlük denetimi. Boş liste = sorun yok.
    pub fn verify(&mut self) -> Result<Vec<String>> {
        let mut problems = Vec::new();

        let ic: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if ic != "ok" {
            problems.push(format!("sqlite integrity_check: {ic}"));
        }
        let fk: i64 =
            self.conn
                .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                    r.get(0)
                })?;
        if fk > 0 {
            problems.push(format!("{fk} foreign key violation(s)"));
        }
        let version = migrate::schema_version(&self.conn)?;
        if version != LATEST_VERSION {
            problems.push(format!(
                "schema version {version}, expected {LATEST_VERSION}"
            ));
        }

        // FTS: dizin ile içerik tablosu uyumlu mu, ve yayımlanmış her revision dizinde mi?
        if let Err(e) = self.conn.execute(
            "INSERT INTO revision_fts (revision_fts, rank) VALUES ('integrity-check', 1)",
            [],
        ) {
            problems.push(format!("fts5 integrity-check: {e}"));
        }
        let indexed: i64 =
            self.conn
                .query_row("SELECT count(*) FROM revision_fts_docsize", [], |r| {
                    r.get(0)
                })?;
        let published: i64 =
            self.conn
                .query_row("SELECT count(*) FROM published_revision", [], |r| r.get(0))?;
        if indexed != published {
            problems.push(format!(
                "fts5 indexes {indexed} revision(s) but {published} are published"
            ));
        }

        let any_pub: bool =
            self.conn
                .query_row("SELECT EXISTS (SELECT 1 FROM publication)", [], |r| {
                    r.get(0)
                })?;
        let pointer: Option<i64> = self
            .conn
            .query_row(
                "SELECT publication_id FROM current_publication WHERE singleton = 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if any_pub && pointer.is_none() {
            problems.push("publications exist but none is current".into());
        }

        // Kimlik = içerik özeti: her revision yeniden hesaplanır.
        let mut stmt = self
            .conn
            .prepare("SELECT revision_id, work_id, body, content_sha256 FROM source_revision")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in rows {
            let (rev, work, body, sha) = row?;
            if sha256_hex(body.as_bytes()) != sha {
                problems.push(format!("{rev}: stored digest does not match its body"));
            }
            match WorkId::parse(&work) {
                Ok(w) if RevisionId::from_content(&w, body.as_bytes()).as_str() == rev => {}
                _ => problems.push(format!("{rev}: id does not match work/content")),
            }
        }
        Ok(problems)
    }
}
