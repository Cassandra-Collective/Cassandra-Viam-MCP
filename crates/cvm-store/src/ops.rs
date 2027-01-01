//! Reader ve Writer'ın paylaştığı salt-okunur sorgular.

use cvm_core::envelope::Locator;
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use rusqlite::{params, Connection, OptionalExtension};

use crate::model::SyncStats;
use crate::{Result, StoreError};

pub(crate) fn sync_stats(conn: &Connection, source: &SourceId) -> Result<SyncStats> {
    let last_attempt_at: Option<String> = conn
        .query_row(
            "SELECT finished_at FROM sync_run WHERE source_id = ?1 AND finished_at IS NOT NULL
             ORDER BY finished_at DESC, sync_run_id DESC LIMIT 1",
            [source.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    let runs: i64 = conn.query_row(
        "SELECT count(*) FROM sync_run WHERE source_id = ?1",
        [source.as_str()],
        |r| r.get(0),
    )?;
    let (last_succeeded_cursor, last_succeeded_config): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT staging_cursor, config_digest FROM sync_run
             WHERE source_id = ?1 AND outcome = 'succeeded'
             ORDER BY sync_run_id DESC LIMIT 1",
            [source.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or_default();

    // En sondan geriye: `failed` say; `partial` seriyi bozmaz ama saymaz; `succeeded` keser.
    let mut stmt = conn.prepare(
        "SELECT outcome FROM sync_run WHERE source_id = ?1 AND finished_at IS NOT NULL
         ORDER BY sync_run_id DESC LIMIT 64",
    )?;
    let outcomes = stmt.query_map([source.as_str()], |r| r.get::<_, String>(0))?;
    let mut consecutive_failures = 0u32;
    for o in outcomes {
        match o?.as_str() {
            "failed" => consecutive_failures += 1,
            "partial" => {}
            _ => break,
        }
    }
    Ok(SyncStats {
        last_attempt_at,
        consecutive_failures,
        runs: runs.max(0) as u64,
        last_succeeded_cursor,
        last_succeeded_config,
    })
}

pub(crate) fn current_members_of_source(
    conn: &Connection,
    source: &SourceId,
) -> Result<Vec<(WorkId, RevisionId)>> {
    let mut stmt = conn.prepare(
        "SELECT m.work_id, m.revision_id
         FROM current_publication c
         JOIN publication_member m ON m.publication_id = c.publication_id
         JOIN work w ON w.work_id = m.work_id
         WHERE c.singleton = 1 AND w.source_id = ?1
         ORDER BY m.work_id",
    )?;
    let rows = stmt.query_map(params![source.as_str()], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (w, rev) = row?;
        out.push((
            WorkId::parse(&w).map_err(|e| StoreError::Invalid(e.to_string()))?,
            RevisionId::parse(&rev).map_err(|e| StoreError::Invalid(e.to_string()))?,
        ));
    }
    Ok(out)
}

/// Güncel yayındaki bir üyenin, yayından SONRA gözlenmiş (dolayısıyla okuyucuların göremediği) konumu var mı?
/// Konumlar yayından önce ayrı işlemde yazılır; yayın başarısız olursa burada askıda kalırlar.
pub(crate) fn has_unpublished_locations(conn: &Connection, source: &SourceId) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (
             SELECT 1
             FROM current_publication c
             JOIN publication p ON p.publication_id = c.publication_id
             JOIN publication_member m ON m.publication_id = c.publication_id
             JOIN work w ON w.work_id = m.work_id
             JOIN revision_location l ON l.revision_id = m.revision_id
             WHERE c.singleton = 1 AND w.source_id = ?1 AND l.observed_at > p.created_at)",
        params![source.as_str()],
        |r| r.get(0),
    )?)
}

pub(crate) fn latest_locator(conn: &Connection, revision: &RevisionId) -> Result<Option<Locator>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT locator_json FROM revision_location WHERE revision_id = ?1
             ORDER BY observed_at DESC, location_id DESC LIMIT 1",
            [revision.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
}
