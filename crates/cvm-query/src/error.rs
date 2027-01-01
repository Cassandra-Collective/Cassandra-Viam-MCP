use cvm_store::StoreError;
use serde::Serialize;

/// Makine tarafından okunabilir hata türü. İstemci metne değil buna göre davranır.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Bir argüman geçersiz ya da argümanlar birlikte kullanılamaz.
    InvalidArgument,
    /// Cursor bozuk ya da başka bir sorgu/süzgeç/kapsam için üretilmiş.
    InvalidCursor,
    /// Cursor'ın yayını artık yok; sayfalama baştan başlamalı.
    SnapshotUnavailable,
    /// `as_of`, saklanan en eski yayından önce.
    AsOfOutOfRange,
    /// Görünür böyle bir kayıt yok. Yetki dışı kayıt ile var olmayan kayıt AYNI cevabı alır.
    NotFound,
    /// Henüz hiç yayın yok.
    NoSnapshot,
}

#[derive(Debug, thiserror::Error)]
pub enum QueryError {
    /// Çağıranın düzeltebileceği hata (MCP'de `isError`).
    #[error("{message}")]
    Correctable { code: ErrorCode, message: String },
    /// Sunucu hatası. Metin günlüğe yazılır, istemciye GİTMEZ (dosya yolu içerebilir).
    #[error("internal: {0}")]
    Internal(String),
}

impl QueryError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        QueryError::Correctable {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            QueryError::Correctable { code, .. } => Some(*code),
            QueryError::Internal(_) => None,
        }
    }
}

impl From<StoreError> for QueryError {
    fn from(e: StoreError) -> Self {
        QueryError::Internal(e.to_string())
    }
}
