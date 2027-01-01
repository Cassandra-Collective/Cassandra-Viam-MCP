//! Salt okunur okuyucu. Her sorguda kapsam (`Scope`) SQL içinde, sıralama ve LIMIT'ten ÖNCE uygulanır:
//! görünmeyen kayıt skorlanmaz, sayılmaz, kapsama listesinde yer almaz ve "var mı?" sorusuna
//! farklı cevap vermez (görünmeyen revision `None` döner, `Forbidden` değil).

use std::path::Path;

use cvm_core::envelope::{Freshness, Locator, ReviewState, SourceCoverage, SourceDates, WorkKind};
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use cvm_core::search::Scope;
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::model::*;
use crate::{db, enum_from, fts, validate_utc, Result, StoreError};

pub struct Reader {
    pub(crate) conn: Connection,
}

/// Kapsam koşulu; `?{n}` parametresi proje adıdır (SharedOnly için NULL → proje kaynakları görünmez).
const VISIBLE: &str = "(s.visibility_scope = 'shared' OR (s.visibility_scope = 'project' AND s.visibility_project = ?{n}))";

pub(crate) fn visible(n: usize) -> String {
    VISIBLE.replace("{n}", &n.to_string())
}

pub(crate) fn project_param(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::SharedOnly => None,
        Scope::Project(p) => Some(p.as_str()),
    }
}

/// Bir revision'ın gösterilecek konumu: `cutoff_sql` verilirse yalnızca o ana kadar gözlenenler
/// (geçmiş yayınlar o günkü yeri gösterir), verilmezse en son gözlenen. Konum yoksa ilk locator.
fn locator_expr(cutoff_sql: Option<&str>) -> String {
    let cutoff = cutoff_sql
        .map(|c| format!(" AND l.observed_at <= ({c})"))
        .unwrap_or_default();
    format!(
        "COALESCE((SELECT l.locator_json FROM revision_location l WHERE l.revision_id = r.revision_id{cutoff}
                   ORDER BY l.observed_at DESC, l.location_id DESC LIMIT 1), r.locator_json)"
    )
}

/// `r`, `w`, `s` takma adlarıyla birlikte kullanılır.
fn revision_columns(cutoff_sql: Option<&str>) -> String {
    revision_columns_at(cutoff_sql, None)
}

/// `review_cutoff_sql`: NULL olmayan bir değere açılırsa yalnızca o ana kadarki review olayları sayılır
/// (`as_of` okuması, o gün henüz yapılmamış bir incelemeyi göstermez).
pub(crate) fn revision_columns_at(
    cutoff_sql: Option<&str>,
    review_cutoff_sql: Option<&str>,
) -> String {
    let review = review_cutoff_sql
        .map(|c| format!(" AND e.occurred_at <= COALESCE({c}, e.occurred_at)"))
        .unwrap_or_default();
    format!(
        "r.revision_id, r.work_id, w.source_id, w.kind, r.title, r.body, {},
    r.version_label, r.content_sha256, r.published_at, r.source_updated_at, r.discovered_at, r.admitted_at,
    (SELECT e.state FROM review_event e WHERE e.revision_id = r.revision_id{review}
        ORDER BY e.occurred_at DESC, e.review_event_id DESC LIMIT 1),
    (SELECT e.occurred_at FROM review_event e WHERE e.revision_id = r.revision_id AND e.state = 'reviewed'{review}
        ORDER BY e.occurred_at DESC, e.review_event_id DESC LIMIT 1)",
        locator_expr(cutoff_sql)
    )
}

pub(crate) fn conv<E: std::error::Error + Send + Sync + 'static>(
    i: usize,
    e: E,
) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
}

#[derive(Debug)]
pub(crate) struct Bad(pub(crate) String);
impl std::fmt::Display for Bad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Bad {}

pub(crate) fn map_revision(r: &Row<'_>) -> rusqlite::Result<StoredRevision> {
    let id: String = r.get(0)?;
    let work: String = r.get(1)?;
    let source: String = r.get(2)?;
    let kind: String = r.get(3)?;
    let locator: String = r.get(6)?;
    let review: Option<String> = r.get(13)?;
    Ok(StoredRevision {
        revision_id: RevisionId::parse(&id).map_err(|e| conv(0, Bad(e.to_string())))?,
        work_id: WorkId::parse(&work).map_err(|e| conv(1, Bad(e.to_string())))?,
        source_id: SourceId::parse(&source).map_err(|e| conv(2, Bad(e.to_string())))?,
        kind: enum_from::<WorkKind>(&kind).map_err(|e| conv(3, Bad(e.to_string())))?,
        title: r.get(4)?,
        content: r.get(5)?,
        locator: serde_json::from_str::<Locator>(&locator).map_err(|e| conv(6, e))?,
        version_label: r.get(7)?,
        content_sha256: r.get(8)?,
        review_state: match review {
            Some(s) => enum_from::<ReviewState>(&s).map_err(|e| conv(13, Bad(e.to_string())))?,
            None => ReviewState::Discovered,
        },
        dates: SourceDates {
            published_at: r.get(9)?,
            source_updated_at: r.get(10)?,
            discovered_at: r.get(11)?,
            admitted_at: r.get(12)?,
            reviewed_at: r.get(14)?,
        },
    })
}

impl Reader {
    /// Salt okunur açar. Şema sürümü uyuşmuyorsa `SchemaMismatch` (okuyucu migration çalıştırmaz).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            conn: db::open_reader(path.as_ref())?,
        })
    }

    #[doc(hidden)]
    pub fn raw(&self) -> &Connection {
        &self.conn
    }

    pub fn current_publication(&self) -> Result<Option<PublicationInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT p.publication_id, p.created_at, p.watermark, p.note
                 FROM current_publication c JOIN publication p USING (publication_id) WHERE c.singleton = 1",
                [],
                |r| Ok(PublicationInfo { id: r.get(0)?, created_at: r.get(1)?, watermark: r.get(2)?, note: r.get(3)? }),
            )
            .optional()?)
    }

    /// `as_of` okumaları: verilen ana kadar oluşturulmuş EN SON yayın.
    pub fn publication_as_of(&self, as_of: &str) -> Result<Option<PublicationInfo>> {
        validate_utc(as_of)?;
        Ok(self
            .conn
            .query_row(
                "SELECT publication_id, created_at, watermark, note FROM publication
                 WHERE created_at <= ?1 ORDER BY created_at DESC, publication_id DESC LIMIT 1",
                [as_of],
                |r| {
                    Ok(PublicationInfo {
                        id: r.get(0)?,
                        created_at: r.get(1)?,
                        watermark: r.get(2)?,
                        note: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn publication_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM publication", [], |r| r.get(0))?)
    }

    /// Bir yayının üyeliği (kapsam filtreli): work → revision.
    pub fn members(&self, publication_id: i64, scope: &Scope) -> Result<Vec<(WorkId, RevisionId)>> {
        let sql = format!(
            "SELECT m.work_id, m.revision_id
             FROM publication_member m
             JOIN work w ON w.work_id = m.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE m.publication_id = ?1 AND {}
             ORDER BY m.work_id",
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![publication_id, project_param(scope)], |r| {
            let w: String = r.get(0)?;
            let rev: String = r.get(1)?;
            Ok((
                WorkId::parse(&w).map_err(|e| conv(0, Bad(e.to_string())))?,
                RevisionId::parse(&rev).map_err(|e| conv(1, Bad(e.to_string())))?,
            ))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Tam metin arama. Yalnızca `publication_id` yayınının üyesi revision'lar döner;
    /// kapsam dışı kayıtlar sıralamaya ve LIMIT'e hiç girmez.
    pub fn search(
        &self,
        publication_id: i64,
        scope: &Scope,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Hit>> {
        let Some(expr) = fts::match_expression(query) else {
            return Ok(Vec::new());
        };
        let limit = limit.clamp(1, 50) as i64;
        let cols = revision_columns(Some(
            "SELECT created_at FROM publication WHERE publication_id = ?2",
        ));
        let sql = format!(
            "SELECT {cols}, bm25(revision_fts, 4.0, 1.0) AS rank
             FROM revision_fts
             JOIN source_revision r ON r.revision_pk = revision_fts.rowid
             JOIN publication_member m ON m.revision_id = r.revision_id AND m.publication_id = ?2
             JOIN work w ON w.work_id = r.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE revision_fts MATCH ?1 AND {}
             ORDER BY rank ASC, r.work_id ASC
             LIMIT ?4",
            visible(3)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![expr, publication_id, project_param(scope), limit],
            |r| {
                Ok(Hit {
                    revision: map_revision(r)?,
                    bm25: r.get(15)?,
                })
            },
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Kapsam kontrollü tek revision. Görünmeyen ile var olmayan aynı cevabı (`None`) verir.
    pub fn revision(&self, id: &RevisionId, scope: &Scope) -> Result<Option<StoredRevision>> {
        let cols = revision_columns(None);
        let sql = format!(
            "SELECT {cols}
             FROM source_revision r
             JOIN work w ON w.work_id = r.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE r.revision_id = ?1 AND {}",
            visible(2)
        );
        Ok(self
            .conn
            .query_row(
                &sql,
                params![id.as_str(), project_param(scope)],
                map_revision,
            )
            .optional()?)
    }

    /// Bir work'ün tüm revision'ları, kabul sırasıyla (değişiklik geçmişi).
    pub fn history(&self, work: &WorkId, scope: &Scope) -> Result<Vec<StoredRevision>> {
        let cols = revision_columns(None);
        let sql = format!(
            "SELECT {cols}
             FROM source_revision r
             JOIN work w ON w.work_id = r.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE r.work_id = ?1 AND {}
             ORDER BY r.admitted_at ASC, r.revision_pk ASC",
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![work.as_str(), project_param(scope)], map_revision)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Kapsama listesi: yalnızca çağıranın görebildiği kaynaklar. Bayatlık `now` ile hesaplanır
    /// (son TAM başarı yoksa `Unavailable`, eşik aşıldıysa `Stale`).
    pub fn source_coverage(&self, scope: &Scope, now: &str) -> Result<Vec<SourceCoverage>> {
        validate_utc(now)?;
        let sql = format!(
            "SELECT s.source_id, s.display_name, h.last_success_at,
                    CASE WHEN h.last_success_at IS NULL THEN 'unavailable'
                         WHEN unixepoch(?1) - unixepoch(h.last_success_at) > s.stale_after_secs THEN 'stale'
                         ELSE 'fresh' END
             FROM source s LEFT JOIN source_health h ON h.source_id = s.source_id
             WHERE {}
             ORDER BY s.source_id",
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![now, project_param(scope)], |r| {
            let id: String = r.get(0)?;
            let fresh: String = r.get(3)?;
            Ok(SourceCoverage {
                source_id: SourceId::parse(&id).map_err(|e| conv(0, Bad(e.to_string())))?,
                display_name: r.get(1)?,
                freshness: enum_from::<Freshness>(&fresh)
                    .map_err(|e| conv(3, Bad(e.to_string())))?,
                last_successful_refresh: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Zamanlama girdileri (son deneme, art arda hata, toplam koşu, son başarılı cursor).
    pub fn sync_stats(&self, source: &SourceId) -> Result<SyncStats> {
        crate::ops::sync_stats(&self.conn, source)
    }

    /// Yayında işaretli revision sayıları: (revision, ilk kez yayımlanmış revision, FTS belge sayısı).
    pub fn counts(&self) -> Result<StoreCounts> {
        let q = |sql: &str| -> Result<i64> { Ok(self.conn.query_row(sql, [], |r| r.get(0))?) };
        Ok(StoreCounts {
            sources: q("SELECT count(*) FROM source")?,
            works: q("SELECT count(*) FROM work")?,
            revisions: q("SELECT count(*) FROM source_revision")?,
            published_revisions: q("SELECT count(*) FROM published_revision")?,
            publications: q("SELECT count(*) FROM publication")?,
            sync_runs: q("SELECT count(*) FROM sync_run")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreCounts {
    pub sources: i64,
    pub works: i64,
    pub revisions: i64,
    pub published_revisions: i64,
    pub publications: i64,
    pub sync_runs: i64,
}

#[allow(dead_code)]
fn _assert_error_type(_: StoreError) {}
