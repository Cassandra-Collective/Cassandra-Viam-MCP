//! M4: dış kaynak toplayıcılarının depo işlemleri (konular, geri çekilme, toplayıcı durumu, sağlayıcı kapısı).

use cvm_core::ids::{SourceId, WorkId};
use cvm_core::search::Scope;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::reader::{project_param, visible, Reader};
use crate::writer::Writer;
use crate::{enum_from, enum_str, validate_utc, Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkState {
    Withdrawn,
    Restored,
}

/// Sağlayıcıda gözlenen durum değişikliği.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkStatus {
    pub state: WorkState,
    /// Durumun bildirildiği sağlayıcı sürümü (ör. `v3`).
    pub provider_version: Option<String>,
    /// Sağlayıcının verdiği gerekçe. Güvenilmeyen kaynak metnidir.
    pub reason: Option<String>,
    pub observed_at: String,
}

/// Bir konunun bir kaynaktaki tarama kapsamı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicCoverage {
    pub source_id: SourceId,
    pub topic: String,
    pub title: String,
    pub covered_to: Option<String>,
    pub complete: bool,
    pub checked_at: String,
}

fn latest_status(
    conn: &Connection,
    work: &WorkId,
    until: Option<&str>,
) -> Result<Option<WorkStatus>> {
    conn.query_row(
        "SELECT state, provider_version, reason, observed_at FROM work_status_event
         WHERE work_id = ?1 AND (?2 IS NULL OR observed_at <= ?2) ORDER BY event_id DESC LIMIT 1",
        params![work.as_str(), until],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    )
    .optional()?
    .map(|(state, provider_version, reason, observed_at)| {
        Ok(WorkStatus {
            state: enum_from(&state)?,
            provider_version,
            reason,
            observed_at,
        })
    })
    .transpose()
}

impl Writer {
    /// Yeni atamaların sayısını döndürür; var olan atama yinelenmez.
    pub fn assign_topics(
        &mut self,
        work: &WorkId,
        topics: &[String],
        at: &str,
        run: Option<i64>,
    ) -> Result<usize> {
        validate_utc(at)?;
        let mut added = 0;
        for t in topics {
            added += self.conn.execute(
                "INSERT INTO work_topic (work_id, topic, assigned_at, sync_run_id) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(work_id, topic) DO NOTHING",
                params![work.as_str(), t, at, run],
            )?;
        }
        Ok(added)
    }

    /// Güncel üyelerden birinin, güncel yayından sonra yapılmış (okuyucuların göremediği) konu ataması var mı?
    pub fn has_unpublished_topics(&self, source: &SourceId) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM current_publication c
                 JOIN publication p ON p.publication_id = c.publication_id
                 JOIN publication_member m ON m.publication_id = c.publication_id
                 JOIN work w ON w.work_id = m.work_id
                 JOIN work_topic t ON t.work_id = m.work_id
                 WHERE c.singleton = 1 AND w.source_id = ?1 AND t.assigned_at > p.created_at)",
            [source.as_str()],
            |r| r.get(0),
        )?)
    }

    /// Kaynağın konu kapsamını verilen listeyle DEĞİŞTİRİR (katalogdan çıkarılan konu listede kalmaz).
    pub fn set_topic_coverage(
        &mut self,
        source: &SourceId,
        topics: &[TopicCoverage],
    ) -> Result<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM source_topic WHERE source_id = ?1",
            [source.as_str()],
        )?;
        for t in topics {
            validate_utc(&t.checked_at)?;
            if let Some(c) = &t.covered_to {
                validate_utc(c)?;
            }
            tx.execute(
                "INSERT INTO source_topic (source_id, topic, title, covered_to, complete, checked_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![source.as_str(), t.topic, t.title, t.covered_to, t.complete, t.checked_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Durum olayı ekler. Son durumla aynıysa (durum ve sürüm) yinelenmez; `true` = yeni olay.
    pub fn record_work_status(
        &mut self,
        work: &WorkId,
        s: &WorkStatus,
        run: Option<i64>,
    ) -> Result<bool> {
        validate_utc(&s.observed_at)?;
        if let Some(last) = latest_status(&self.conn, work, None)? {
            if last.state == s.state && last.provider_version == s.provider_version {
                return Ok(false);
            }
        }
        self.conn.execute(
            "INSERT INTO work_status_event (work_id, state, provider_version, reason, observed_at, sync_run_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                work.as_str(),
                enum_str(&s.state),
                s.provider_version,
                s.reason,
                s.observed_at,
                run
            ],
        )?;
        Ok(true)
    }

    pub fn work_status(&self, work: &WorkId) -> Result<Option<WorkStatus>> {
        latest_status(&self.conn, work, None)
    }

    /// Work'ün depodaki (yayımlanmış ya da hazırlanmış) bütün sürüm etiketleri. Boş = work bilinmiyor.
    pub fn version_labels(&self, work: &WorkId) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT DISTINCT version_label FROM source_revision
             WHERE work_id = ?1 AND version_label IS NOT NULL ORDER BY 1",
        )?;
        let rows = st.query_map([work.as_str()], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Bu kaynağın güncel yayındaki kapsam kaydı tam mıydı? Kayıt yoksa `None`.
    pub fn published_complete(&self, source: &SourceId) -> Result<Option<bool>> {
        Ok(self
            .conn
            .query_row(
                "SELECT ps.complete FROM current_publication c
                 JOIN publication_source ps ON ps.publication_id = c.publication_id
                 WHERE c.singleton = 1 AND ps.source_id = ?1",
                [source.as_str()],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn collector_state<T: serde::de::DeserializeOwned>(
        &self,
        source: &SourceId,
        key: &str,
    ) -> Result<Option<T>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT value_json FROM collector_state WHERE source_id = ?1 AND key = ?2",
                params![source.as_str(), key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn set_collector_state<T: Serialize>(
        &mut self,
        source: &SourceId,
        key: &str,
        value: &T,
        at: &str,
    ) -> Result<()> {
        validate_utc(at)?;
        self.conn.execute(
            "INSERT INTO collector_state (source_id, key, value_json, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(source_id, key) DO UPDATE SET
                 value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![source.as_str(), key, serde_json::to_string(value)?, at],
        )?;
        Ok(())
    }

    // ---- sağlayıcı kapısı -------------------------------------------------------------------------

    /// Bir istek hakkı almayı dener. `None`: hak alındı ve kapı `hold_until`'a kadar kapatıldı (istek bitince
    /// `finish_request` çağrılır; süreç ölürse kapı kendiliğinden açılır). `Some(t)`: `t`'den önce denenmemeli.
    pub fn begin_request(
        &mut self,
        provider: &str,
        now: &str,
        hold_until: &str,
    ) -> Result<Option<String>> {
        validate_utc(now)?;
        validate_utc(hold_until)?;
        let changed = self.conn.execute(
            "INSERT INTO provider_gate (provider, next_request_at) VALUES (?1, ?3)
             ON CONFLICT(provider) DO UPDATE SET next_request_at = excluded.next_request_at
             WHERE provider_gate.next_request_at <= ?2",
            params![provider, now, hold_until],
        )?;
        if changed == 1 {
            return Ok(None);
        }
        Ok(Some(self.conn.query_row(
            "SELECT next_request_at FROM provider_gate WHERE provider = ?1",
            [provider],
            |r| r.get(0),
        )?))
    }

    pub fn finish_request(&mut self, provider: &str, next_at: &str) -> Result<()> {
        validate_utc(next_at)?;
        self.conn.execute(
            "UPDATE provider_gate SET next_request_at = ?2 WHERE provider = ?1",
            params![provider, next_at],
        )?;
        Ok(())
    }

    /// Sağlayıcının istediği bekleme. Daha uzun bir bekleme varsa kısaltılmaz.
    pub fn block_provider(&mut self, provider: &str, until: &str, reason: &str) -> Result<()> {
        validate_utc(until)?;
        self.conn.execute(
            "INSERT INTO provider_gate (provider, next_request_at, blocked_until, reason) VALUES (?1, ?2, ?2, ?3)
             ON CONFLICT(provider) DO UPDATE SET blocked_until = excluded.blocked_until, reason = excluded.reason
             WHERE provider_gate.blocked_until IS NULL OR provider_gate.blocked_until < excluded.blocked_until",
            params![provider, until, reason],
        )?;
        Ok(())
    }

    /// Bekleme hâlâ sürüyorsa (bitiş, gerekçe).
    pub fn provider_block(&self, provider: &str, now: &str) -> Result<Option<(String, String)>> {
        validate_utc(now)?;
        Ok(self
            .conn
            .query_row(
                "SELECT blocked_until, COALESCE(reason, '') FROM provider_gate
                 WHERE provider = ?1 AND blocked_until > ?2",
                params![provider, now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// Sağlayıcının kayıt tarihi (OAI datestamp, `YYYY-MM-DD`).
    pub fn record_datestamp(
        &mut self,
        work: &WorkId,
        datestamp: &str,
        provider_version: Option<&str>,
        observed_at: &str,
    ) -> Result<()> {
        validate_utc(observed_at)?;
        self.conn.execute(
            "INSERT INTO provider_datestamp (work_id, datestamp, provider_version, observed_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(work_id) DO UPDATE SET datestamp = excluded.datestamp,
                 provider_version = excluded.provider_version, observed_at = excluded.observed_at",
            params![work.as_str(), datestamp, provider_version, observed_at],
        )?;
        Ok(())
    }
}

impl Reader {
    /// Work'ün bu yayında görünen konuları.
    pub fn topics_of(&self, publication_id: i64, work: &WorkId) -> Result<Vec<String>> {
        let mut st = self.conn.prepare(
            "SELECT topic FROM work_topic WHERE work_id = ?1
             AND assigned_at <= (SELECT created_at FROM publication WHERE publication_id = ?2) ORDER BY topic",
        )?;
        let rows = st.query_map(params![work.as_str(), publication_id], |r| r.get(0))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Work'ün `until` anındaki sağlayıcı durumu. Kapsam denetimi çağıranındır (görünmeyen work buraya gelmez).
    pub fn work_status_at(&self, work: &WorkId, until: &str) -> Result<Option<WorkStatus>> {
        latest_status(&self.conn, work, Some(until))
    }

    /// Görünür kaynakların izlediği konular ve kapsamları.
    pub fn topic_coverage(&self, scope: &Scope) -> Result<Vec<TopicCoverage>> {
        let sql = format!(
            "SELECT t.source_id, t.topic, t.title, t.covered_to, t.complete, t.checked_at
             FROM source_topic t JOIN source s ON s.source_id = t.source_id
             WHERE {} ORDER BY t.topic, t.source_id",
            visible(1)
        );
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map([project_param(scope)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?;
        rows.map(|row| {
            let (id, topic, title, covered_to, complete, checked_at) = row?;
            Ok(TopicCoverage {
                source_id: SourceId::parse(&id).map_err(|e| StoreError::Invalid(e.to_string()))?,
                topic,
                title,
                covered_to,
                complete,
                checked_at,
            })
        })
        .collect()
    }
}

impl Writer {
    /// Güncel yayında hâlâ duran ama son durumu "geri çekildi" olan work'ler. Durum kaydedilip yayın başarısız
    /// olduysa da bir sonraki koşu bunları buradan bulur.
    pub fn withdrawn_members(&self, source: &SourceId) -> Result<Vec<WorkId>> {
        let mut st = self.conn.prepare(
            "SELECT m.work_id FROM current_publication c
             JOIN publication_member m ON m.publication_id = c.publication_id
             JOIN work w ON w.work_id = m.work_id
             WHERE c.singleton = 1 AND w.source_id = ?1 AND 'withdrawn' = (
                 SELECT e.state FROM work_status_event e WHERE e.work_id = m.work_id
                 ORDER BY e.event_id DESC LIMIT 1)
             ORDER BY m.work_id",
        )?;
        let rows = st.query_map([source.as_str()], |r| r.get::<_, String>(0))?;
        rows.map(|r| WorkId::parse(&r?).map_err(|e| StoreError::Invalid(e.to_string())))
            .collect()
    }
}
