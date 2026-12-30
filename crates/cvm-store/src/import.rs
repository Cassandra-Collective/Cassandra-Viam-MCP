//! M0 fixture korpusunu depoya aktarır (M0 → M1 köprüsü ve M1 çıkış kapısının veri kaynağı).
//!
//! Aktarım gerçek ingestion yolunu izler: kaynak → sync run → revision (idempotent) → review olayı → yayın.
//! Geçmişi olan work'ler (ör. v1 → v2 preprint) için İKİ yayın üretilir: eski durum ve güncel durum;
//! böylece `as_of` ve "güncel yayında yalnızca güncel revision" davranışı gerçek veriyle sınanır.

use std::collections::{BTreeMap, BTreeSet};

use cvm_core::envelope::{ReviewState, Visibility};
use cvm_core::fixtures::{Corpus, ItemRecord};
use cvm_core::ids::{RevisionId, WorkId};

use crate::{
    AddOutcome, NewRevision, NewSource, PublishRequest, Result, SourceKind, SyncFinish,
    SyncOutcome, Writer,
};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportReport {
    pub sources: usize,
    pub revisions_inserted: usize,
    pub revisions_already_present: usize,
    pub reviews_recorded: usize,
    pub publications: Vec<i64>,
}

fn kind_for(slug: &str) -> SourceKind {
    if slug.contains("arxiv") {
        SourceKind::Arxiv
    } else if slug.contains("release") {
        SourceKind::GithubRelease
    } else {
        SourceKind::Git
    }
}

pub fn import_corpus(w: &mut Writer, corpus: &Corpus) -> Result<ImportReport> {
    let mut report = ImportReport::default();
    let watermark = corpus.published_watermark.clone();

    let existing: i64 = w
        .raw()
        .query_row("SELECT count(*) FROM publication", [], |r| r.get(0))?;
    if existing > 0 {
        return Err(crate::StoreError::Invalid(
            "store already has publications; fixture import targets an empty store".into(),
        ));
    }

    for s in &corpus.sources {
        let kind = kind_for(s.id.slug());
        w.upsert_source(&NewSource {
            id: s.id.clone(),
            display_name: s.display_name.clone(),
            kind,
            license: s.license.clone(),
            attribution: s.attribution.clone(),
            visibility: s.visibility.clone(),
            stale_after_secs: kind.default_stale_after_secs(),
            created_at: watermark.clone(),
        })?;
        // Bir yenileme koşusu: fixture'daki "son başarılı yenileme" zamanında tamamlanmış.
        let at = s
            .last_successful_refresh
            .clone()
            .unwrap_or_else(|| watermark.clone());
        let run = w.start_sync_run(&s.id, &at)?;
        let admitted = corpus.items.iter().filter(|i| i.source_id == s.id).count() as u32;
        w.finish_sync_run(
            run,
            &SyncFinish {
                outcome: SyncOutcome::Succeeded,
                finished_at: at,
                staging_cursor: Some(watermark.clone()),
                items_seen: admitted,
                items_admitted: admitted,
                error: None,
                notes: None,
            },
        )?;
        report.sources += 1;
    }

    for item in &corpus.items {
        match w.add_revision(&to_new_revision(item))? {
            AddOutcome::Inserted => report.revisions_inserted += 1,
            AddOutcome::AlreadyPresent => report.revisions_already_present += 1,
        }
        if item.review_state != ReviewState::Discovered {
            let at = item
                .dates
                .reviewed_at
                .clone()
                .or_else(|| item.dates.admitted_at.clone());
            if let Some(at) = at {
                w.record_review(&item.revision_id, item.review_state, &at, Some("fixture"))?;
                report.reviews_recorded += 1;
            }
        }
    }

    // work → (current, non-current) revision'lar
    let mut by_work: BTreeMap<&WorkId, (Option<&ItemRecord>, Vec<&ItemRecord>)> = BTreeMap::new();
    for item in &corpus.items {
        let e = by_work.entry(&item.work_id).or_default();
        if item.current {
            e.0 = Some(item)
        } else {
            e.1.push(item)
        }
    }

    // Yayın 1 (yalnızca geçmişi olan work varsa): eski durum.
    let history_time = corpus
        .items
        .iter()
        .filter(|i| !i.current)
        .filter_map(|i| i.dates.admitted_at.clone())
        .max();
    let mut already: BTreeSet<&WorkId> = BTreeSet::new();
    if let Some(t) = history_time {
        let mut set: Vec<(WorkId, RevisionId)> = Vec::new();
        for (work, (current, older)) in &by_work {
            if let Some(old) = older.iter().max_by_key(|i| i.dates.admitted_at.clone()) {
                set.push(((*work).clone(), old.revision_id.clone()));
                already.insert(*work);
            } else if let Some(cur) = current {
                if cur
                    .dates
                    .admitted_at
                    .as_deref()
                    .is_some_and(|a| a <= t.as_str())
                {
                    set.push(((*work).clone(), cur.revision_id.clone()));
                    already.insert(*work);
                }
            }
        }
        report.publications.push(w.publish(&PublishRequest {
            created_at: t.clone(),
            watermark: t,
            note: Some("fixture import: history".into()),
            set,
            retire: vec![],
        })?);
    }

    // Yayın 2: güncel durum.
    let set: Vec<(WorkId, RevisionId)> = by_work
        .iter()
        .filter_map(|(work, (cur, _))| cur.map(|c| ((*work).clone(), c.revision_id.clone())))
        .collect();
    report.publications.push(w.publish(&PublishRequest {
        created_at: watermark.clone(),
        watermark,
        note: Some("fixture import: current".into()),
        set,
        retire: vec![],
    })?);
    Ok(report)
}

fn to_new_revision(i: &ItemRecord) -> NewRevision {
    NewRevision {
        revision_id: i.revision_id.clone(),
        work_id: i.work_id.clone(),
        source_id: i.source_id.clone(),
        kind: i.kind,
        sync_run_id: None,
        version_label: None,
        title: i.title.clone(),
        content: i.content.clone(),
        locator: i.locator.clone(),
        dates: cvm_core::envelope::SourceDates {
            reviewed_at: None,
            ..i.dates.clone()
        },
    }
}

#[allow(dead_code)]
fn _visibility_is_used(_: &Visibility) {}
