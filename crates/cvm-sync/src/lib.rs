//! Kaynak senkronizasyonu: iç Git deposu (M2), arXiv ve GitHub Releases (M4).
//!
//! Ortak alım yolu `pipeline`, dış adreslere çıkan tek kapı `http` modülündedir.
//!
//! Git akışı (tek koşu): kira al → mirror'ı getir → ref'i commit'e çöz → değişmemişse çık →
//! commit'in DEĞİŞMEZ ağacını tara (yol politikası) → dosyaları work'lere eşle → revision'ları
//! (idempotent) ve konumları depoya yaz → tek işlemde yayımla → koşuyu kaydet → kirayı bırak.
//!
//! Güvenlik: çalışma ağacı hiç oluşturulmaz (checkout yok → checkout hook'u yok); hook'lar kapalı;
//! submodule'lere girilmez; symlink, kapsam dışı yol, aşırı büyük ya da UTF-8 olmayan dosya reddedilir.

pub mod arxiv;
pub mod config;
pub mod external;
pub mod git;
pub mod http;
pub mod ingest;
pub mod mapping;
mod pipeline;
pub mod releases;
pub mod scan;
pub mod schedule;
mod text;
pub mod time;
pub mod webhook;

pub use config::SyncConfig;
pub use external::{Engine, ExternalConfig, ExternalEngine, SourceConfig};
pub use ingest::{RunStatus, SyncEngine, SyncReport};

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("config: {0}")]
    Config(String),
    #[error("git: {0}")]
    Git(String),
    #[error("{0}")]
    Provider(String),
    #[error("store: {0}")]
    Store(#[from] cvm_store::StoreError),
    #[error("time: {0}")]
    Time(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, SyncError>;
