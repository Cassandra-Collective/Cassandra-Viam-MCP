//! M3: sunum okumaları. Hepsi tek bir YAYINA bağlıdır: hazırlanmış ama hiç yayımlanmamış bir revision, adı bilinse
//! bile buradan okunamaz; konumlar yayının, review durumu istenirse `as_of` anının gerisinde kalır.
//! Kapsam kuralı `reader.rs` ile aynıdır: görünmeyen kayıt "yok" gibi davranır.

use cvm_core::envelope::{Freshness, Visibility, WorkKind};
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use cvm_core::search::Scope;
use rusqlite::{params, OptionalExtension, Row};

use crate::model::*;
use crate::reader::{conv, map_revision, project_param, revision_columns_at, visible, Bad, Reader};
use crate::{enum_from, enum_str, fts, validate_utc, Result};

/// Çağıranın kapsamını yalnızca DARALTABİLEN süzgeçler.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Boş = hepsi.
    pub kinds: Vec<WorkKind>,
    pub source: Option<SourceId>,
    pub project: Option<String>,
    pub visibility: Option<VisibilityFilter>,
    /// Yalnızca bu izleme konusuna atanmış work'ler.
    pub topic: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibilityFilter {
    Shared,
    Project,
}

impl VisibilityFilter {
    fn as_str(self) -> &'static str {
        match self {
            VisibilityFilter::Shared => "shared",
            VisibilityFilter::Project => "project",
        }
    }
}

/// Bir yayında, kapsam ve süzgeç içindeki belgelerin sayısı ve toplam gövde uzunluğu (karakter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorpusStats {
    pub documents: u64,
    pub characters: u64,
}

/// Bir work'ün yayımlanmış revision'larından biri ve hangi yayınlarda yer aldığı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionSpan {
    pub revision_id: RevisionId,
    pub title: String,
    pub admitted_at: String,
    pub first_publication: i64,
    pub first_published_at: String,
    pub last_publication: i64,
    pub last_published_at: String,
}

/// Yayın oluşturulduğu anda kaydedilen kaynak kapsamı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedSource {
    pub source_id: SourceId,
    pub display_name: String,
    /// Yayındaki içeriğin okunduğu sağlayıcı durumu (Git: commit).
    pub cursor: Option<String>,
    pub refreshed_at: Option<String>,
    pub complete: Option<bool>,
    /// Yayın anındaki tazelik.
    pub freshness: Freshness,
}

/// Bir kaynağın bugünkü durumu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub source_id: SourceId,
    pub display_name: String,
    pub kind: SourceKind,
    pub license: String,
    pub attribution: String,
    pub visibility: Visibility,
    pub stale_after_secs: i64,
    pub freshness: Freshness,
    pub last_success_at: Option<String>,
    pub last_attempt_at: Option<String>,
    pub last_attempt_outcome: Option<SyncOutcome>,
}

const FRESHNESS: &str = "CASE WHEN {at} IS NULL THEN 'unavailable'
     WHEN unixepoch({now}) - unixepoch({at}) > {limit} THEN 'stale' ELSE 'fresh' END";

fn freshness_sql(now: &str, at: &str, limit: &str) -> String {
    FRESHNESS
        .replace("{now}", now)
        .replace("{at}", at)
        .replace("{limit}", limit)
}

/// Süzgeç koşulu: parametreler `kinds` (JSON dizi ya da NULL), `source`, `project`, `visibility`, `topic` sırasıyla `?n`'den başlar.
fn filter_sql(n: usize) -> String {
    format!(
        "(?{n} IS NULL OR w.kind IN (SELECT value FROM json_each(?{n})))
         AND (?{} IS NULL OR s.source_id = ?{})
         AND (?{} IS NULL OR s.visibility_project = ?{})
         AND (?{} IS NULL OR s.visibility_scope = ?{})
         AND (?{} IS NULL OR EXISTS (
             SELECT 1 FROM work_topic t WHERE t.work_id = w.work_id AND t.topic = ?{}
             AND t.assigned_at <= (SELECT created_at FROM publication WHERE publication_id = m.publication_id)))",
        n + 1,
        n + 1,
        n + 2,
        n + 2,
        n + 3,
        n + 3,
        n + 4,
        n + 4
    )
}

fn kinds_json(f: &Filter) -> Option<String> {
    (!f.kinds.is_empty()).then(|| {
        serde_json::Value::from(f.kinds.iter().map(enum_str).collect::<Vec<_>>()).to_string()
    })
}

fn parse_source(r: &Row<'_>, i: usize) -> rusqlite::Result<SourceId> {
    let id: String = r.get(i)?;
    SourceId::parse(&id).map_err(|e| conv(i, e))
}

fn parse_enum<T: serde::de::DeserializeOwned>(r: &Row<'_>, i: usize) -> rusqlite::Result<T> {
    let v: String = r.get(i)?;
    enum_from::<T>(&v).map_err(|e| conv(i, Bad(e.to_string())))
}

fn publication_row(r: &Row<'_>) -> rusqlite::Result<PublicationInfo> {
    Ok(PublicationInfo {
        id: r.get(0)?,
        created_at: r.get(1)?,
        watermark: r.get(2)?,
        note: r.get(3)?,
    })
}

/// Yayın `?{n}`'in oluşturulma anı (konum kesme noktası).
fn publication_time(n: usize) -> String {
    format!("SELECT created_at FROM publication WHERE publication_id = ?{n}")
}

impl Reader {
    /// Bu okuyucunun bundan sonraki BÜTÜN sorgularını tek bir veritabanı anına sabitler. Bir araç cevabı birden çok
    /// sorgudan oluşur; aralarında yazıcı araya girerse sonuçlar ile kapsama farklı anlara ait olurdu.
    /// Okuyucu kapatılınca biter; uzun süre açık tutulmamalıdır (WAL büyür).
    pub fn begin_snapshot(&self) -> Result<()> {
        // İlk okuma anı sabitler; BEGIN tek başına sabitlemez.
        self.conn.execute_batch("BEGIN DEFERRED")?;
        self.conn
            .query_row("SELECT count(*) FROM schema_migrations", [], |r| {
                r.get::<_, i64>(0)
            })?;
        Ok(())
    }

    /// Sistem saati, depo biçiminde.
    pub fn now(&self) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now')", [], |r| {
                r.get(0)
            })?)
    }

    pub fn publication(&self, id: i64) -> Result<Option<PublicationInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT publication_id, created_at, watermark, note FROM publication WHERE publication_id = ?1",
                [id],
                publication_row,
            )
            .optional()?)
    }

    /// Saklanan en eski yayın (`as_of` için alt sınır).
    pub fn earliest_publication(&self) -> Result<Option<PublicationInfo>> {
        Ok(self
            .conn
            .query_row(
                "SELECT publication_id, created_at, watermark, note FROM publication
                 ORDER BY created_at, publication_id LIMIT 1",
                [],
                publication_row,
            )
            .optional()?)
    }

    /// Sorgu terimlerinden en az birini içeren üyeler, work kimliği sırasıyla. SIRALAMA YAPMAZ: bm25 istatistikleri
    /// bütün dizine bağlıdır ve sonraki yayınlarla değişir; skoru çağıran, yayının kendisinden hesaplar.
    pub fn candidates(
        &self,
        publication_id: i64,
        scope: &Scope,
        filter: &Filter,
        query: &str,
        review_cutoff: Option<&str>,
    ) -> Result<Vec<StoredRevision>> {
        let Some(expr) = fts::match_expression(query) else {
            return Ok(Vec::new());
        };
        let sql = format!(
            "SELECT {}
             FROM revision_fts
             JOIN source_revision r ON r.revision_pk = revision_fts.rowid
             JOIN publication_member m ON m.revision_id = r.revision_id AND m.publication_id = ?2
             JOIN work w ON w.work_id = r.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE revision_fts MATCH ?1 AND {} AND {}
             ORDER BY r.work_id",
            revision_columns_at(Some(&publication_time(2)), Some("?4")),
            visible(3),
            filter_sql(5)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![
                expr,
                publication_id,
                project_param(scope),
                review_cutoff,
                kinds_json(filter),
                filter.source.as_ref().map(SourceId::as_str),
                filter.project,
                filter.visibility.map(VisibilityFilter::as_str),
                filter.topic
            ],
            map_revision,
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn corpus_stats(
        &self,
        publication_id: i64,
        scope: &Scope,
        filter: &Filter,
    ) -> Result<CorpusStats> {
        let sql = format!(
            "SELECT count(*), COALESCE(sum(length(r.body)), 0)
             FROM publication_member m
             JOIN source_revision r ON r.revision_id = m.revision_id
             JOIN work w ON w.work_id = m.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE m.publication_id = ?1 AND {} AND {}",
            visible(2),
            filter_sql(3)
        );
        Ok(self.conn.query_row(
            &sql,
            params![
                publication_id,
                project_param(scope),
                kinds_json(filter),
                filter.source.as_ref().map(SourceId::as_str),
                filter.project,
                filter.visibility.map(VisibilityFilter::as_str),
                filter.topic
            ],
            |r| {
                Ok(CorpusStats {
                    documents: r.get::<_, i64>(0)?.max(0) as u64,
                    characters: r.get::<_, i64>(1)?.max(0) as u64,
                })
            },
        )?)
    }

    /// Work'ün bu yayındaki revision'ı.
    pub fn member(
        &self,
        publication_id: i64,
        scope: &Scope,
        work: &WorkId,
        review_cutoff: Option<&str>,
    ) -> Result<Option<StoredRevision>> {
        Ok(self
            .members_where(
                publication_id,
                scope,
                review_cutoff,
                "w.work_id",
                work.as_str(),
            )?
            .pop())
    }

    /// Bir kaynağın bu yayındaki bütün üyeleri (içerikleriyle), work kimliği sırasıyla.
    pub fn members_of_source(
        &self,
        publication_id: i64,
        scope: &Scope,
        source: &SourceId,
        review_cutoff: Option<&str>,
    ) -> Result<Vec<StoredRevision>> {
        self.members_where(
            publication_id,
            scope,
            review_cutoff,
            "w.source_id",
            source.as_str(),
        )
    }

    /// `column` yalnızca bu dosyadaki sabitlerden gelir.
    fn members_where(
        &self,
        publication_id: i64,
        scope: &Scope,
        review_cutoff: Option<&str>,
        column: &'static str,
        value: &str,
    ) -> Result<Vec<StoredRevision>> {
        let sql = format!(
            "SELECT {}
             FROM publication_member m
             JOIN source_revision r ON r.revision_id = m.revision_id
             JOIN work w ON w.work_id = m.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE m.publication_id = ?1 AND {} AND {column} = ?4
             ORDER BY m.work_id",
            revision_columns_at(Some(&publication_time(1)), Some("?3")),
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![publication_id, project_param(scope), review_cutoff, value],
            map_revision,
        )?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Work'ün `up_to` yayınına kadar yayımlanmış revision'ları, ilk yayın sırasıyla. Görünmüyorsa boş.
    pub fn revision_spans(
        &self,
        scope: &Scope,
        work: &WorkId,
        up_to: i64,
    ) -> Result<Vec<RevisionSpan>> {
        let sql = format!(
            "SELECT x.revision_id, r.title, r.admitted_at, x.a, pa.created_at, x.b, pb.created_at
             FROM (SELECT revision_id, min(publication_id) AS a, max(publication_id) AS b
                   FROM publication_member WHERE work_id = ?1 AND publication_id <= ?3
                   GROUP BY revision_id) x
             JOIN source_revision r ON r.revision_id = x.revision_id
             JOIN publication pa ON pa.publication_id = x.a
             JOIN publication pb ON pb.publication_id = x.b
             JOIN work w ON w.work_id = r.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE {}
             ORDER BY x.a, x.b",
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![work.as_str(), project_param(scope), up_to], |r| {
            let id: String = r.get(0)?;
            Ok(RevisionSpan {
                revision_id: RevisionId::parse(&id).map_err(|e| conv(0, e))?,
                title: r.get(1)?,
                admitted_at: r.get(2)?,
                first_publication: r.get(3)?,
                first_published_at: r.get(4)?,
                last_publication: r.get(5)?,
                last_published_at: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Yayın anında kaydedilmiş kapsam. Boş liste: bu yayın için kaydedilmemiş (0004 öncesi) ya da görünür kaynak yok.
    pub fn publication_sources(
        &self,
        publication_id: i64,
        scope: &Scope,
    ) -> Result<Vec<PublishedSource>> {
        let sql = format!(
            "SELECT ps.source_id, s.display_name, ps.cursor, ps.refreshed_at, ps.complete, {}
             FROM publication_source ps
             JOIN publication p ON p.publication_id = ps.publication_id
             JOIN source s ON s.source_id = ps.source_id
             WHERE ps.publication_id = ?1 AND {}
             ORDER BY ps.source_id",
            freshness_sql("p.created_at", "ps.refreshed_at", "ps.stale_after_secs"),
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![publication_id, project_param(scope)], |r| {
            Ok(PublishedSource {
                source_id: parse_source(r, 0)?,
                display_name: r.get(1)?,
                cursor: r.get(2)?,
                refreshed_at: r.get(3)?,
                complete: r.get(4)?,
                freshness: parse_enum(r, 5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Görünür kaynaklar ve bugünkü sağlıkları. Hata METNİ bilerek dönmez (yol ve adres içerebilir).
    pub fn source_infos(&self, scope: &Scope, now: &str) -> Result<Vec<SourceInfo>> {
        validate_utc(now)?;
        let sql = format!(
            "SELECT s.source_id, s.display_name, s.kind, s.license, s.attribution, s.visibility_project,
                    s.stale_after_secs, {}, h.last_success_at, h.last_attempt_at, h.last_attempt_outcome
             FROM source s LEFT JOIN source_health h ON h.source_id = s.source_id
             WHERE {}
             ORDER BY s.source_id",
            freshness_sql("?1", "h.last_success_at", "s.stale_after_secs"),
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![now, project_param(scope)], |r| {
            let project: Option<String> = r.get(5)?;
            let outcome: Option<String> = r.get(10)?;
            Ok(SourceInfo {
                source_id: parse_source(r, 0)?,
                display_name: r.get(1)?,
                kind: parse_enum(r, 2)?,
                license: r.get(3)?,
                attribution: r.get(4)?,
                visibility: project.map_or(Visibility::Shared, Visibility::Project),
                stale_after_secs: r.get(6)?,
                freshness: parse_enum(r, 7)?,
                last_success_at: r.get(8)?,
                last_attempt_at: r.get(9)?,
                last_attempt_outcome: outcome
                    .map(|o| enum_from(&o).map_err(|e| conv(10, Bad(e.to_string()))))
                    .transpose()?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Yayındaki üye sayısı, (kaynak, tür) başına; kapsam filtreli.
    pub fn member_counts(
        &self,
        publication_id: i64,
        scope: &Scope,
    ) -> Result<Vec<(SourceId, WorkKind, u32)>> {
        let sql = format!(
            "SELECT w.source_id, w.kind, count(*)
             FROM publication_member m
             JOIN work w ON w.work_id = m.work_id
             JOIN source s ON s.source_id = w.source_id
             WHERE m.publication_id = ?1 AND {}
             GROUP BY w.source_id, w.kind ORDER BY w.source_id, w.kind",
            visible(2)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![publication_id, project_param(scope)], |r| {
            Ok((parse_source(r, 0)?, parse_enum(r, 1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}
