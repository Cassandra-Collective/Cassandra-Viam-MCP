//! Depo giriş/çıkış tipleri.

use cvm_core::envelope::{Locator, ReviewState, SourceDates, Visibility, WorkKind};
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Git,
    Arxiv,
    GithubRelease,
    Other,
}

impl SourceKind {
    /// Spec varsayılanları: Git 2 sa, release 12 sa, arXiv 36 sa bayatlık eşiği.
    pub fn default_stale_after_secs(self) -> i64 {
        match self {
            SourceKind::Git => 2 * 3600,
            SourceKind::GithubRelease => 12 * 3600,
            SourceKind::Arxiv => 36 * 3600,
            SourceKind::Other => 24 * 3600,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSource {
    pub id: SourceId,
    pub display_name: String,
    pub kind: SourceKind,
    pub license: String,
    pub attribution: String,
    pub visibility: Visibility,
    pub stale_after_secs: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOutcome {
    Succeeded,
    Partial,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncFinish {
    pub outcome: SyncOutcome,
    pub finished_at: String,
    pub staging_cursor: Option<String>,
    pub items_seen: u32,
    pub items_admitted: u32,
    pub error: Option<String>,
    /// Hata olmayan bilgi: uyarılar, reddedilen yollar, geçmiş yeniden yazımı vb.
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRevision {
    pub revision_id: RevisionId,
    pub work_id: WorkId,
    pub source_id: SourceId,
    pub kind: WorkKind,
    pub sync_run_id: Option<i64>,
    pub version_label: Option<String>,
    pub title: String,
    pub content: String,
    pub locator: Locator,
    /// `discovered_at` ve `admitted_at` zorunlu; `reviewed_at` burada YOKTUR (review olaylarındadır).
    pub dates: SourceDates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Inserted,
    /// Aynı revision daha önce eklenmişti (replay güvenli).
    AlreadyPresent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishRequest {
    pub created_at: String,
    /// Yayımlanan verinin tazelik işareti. Geriye gidemez.
    pub watermark: String,
    pub note: Option<String>,
    /// work → artık güncel olacak revision.
    pub set: Vec<(WorkId, RevisionId)>,
    /// Güncel yayından çıkarılacak work'ler (ör. geri çekilme).
    pub retire: Vec<WorkId>,
}

/// Yayını üreten kaynağın durumu. Kendi koşusu yayın anında henüz bitmediği için `source_health`'ten okunamaz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishingSource {
    pub source_id: SourceId,
    /// Okunan sağlayıcı durumu (Git: tam commit).
    pub cursor: Option<String>,
    /// Taramanın temsil ettiği an.
    pub observed_at: String,
    /// `false`: tarama eksik kaldı; "son tam yenileme" ilerlemez.
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationInfo {
    pub id: i64,
    pub created_at: String,
    pub watermark: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRevision {
    pub revision_id: RevisionId,
    pub work_id: WorkId,
    pub source_id: SourceId,
    pub kind: WorkKind,
    pub title: String,
    pub content: String,
    pub locator: Locator,
    pub version_label: Option<String>,
    pub content_sha256: String,
    pub review_state: ReviewState,
    /// `published_at`, `source_updated_at`, `discovered_at`, `admitted_at` revision'dan;
    /// `reviewed_at` en son `reviewed` olayından gelir.
    pub dates: SourceDates,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub revision: StoredRevision,
    /// bm25 (SQLite): DAHA KÜÇÜK = daha iyi; mutlak değer korpus istatistiğine bağlıdır.
    pub bm25: f64,
}

/// Bir kaynağın senkronizasyon geçmişinden türetilen zamanlama girdileri.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncStats {
    /// Bitmiş en son koşunun bitiş zamanı (başarılı ya da değil).
    pub last_attempt_at: Option<String>,
    /// En sondan geriye doğru art arda `failed` koşu sayısı (`partial` seriyi bozmaz ama saymaz).
    pub consecutive_failures: u32,
    /// Toplam koşu sayısı (jitter tohumu).
    pub runs: u64,
    /// En son `succeeded` koşunun staging cursor'ı (ör. işlenen commit).
    pub last_succeeded_cursor: Option<String>,
    /// Aynı koşunun yapılandırma özeti; kaydedilmemişse `None`.
    pub last_succeeded_config: Option<String>,
}
