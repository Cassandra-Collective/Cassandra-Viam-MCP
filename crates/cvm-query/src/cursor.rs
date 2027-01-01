//! Opak sayfalama cursor'ı: hangi YAYIN, hangi istek, kaçıncı sonuç.
//!
//! Yayın değişmez ve sıralama yalnızca yayından hesaplandığı için (`rank.rs`) bir ofset yeterlidir: arada kaç yenileme
//! olursa olsun sayfalar ne tekrar eder ne atlar.
//!
//! Sonek bir bütünlük özetidir, GÜVENLİK önlemi değildir: gizli anahtar yoktur, isteyen geçerli bir cursor üretebilir.
//! Bu bir yetki kazandırmaz; kapsam her istekte sunucudan alınıp yeniden uygulanır, eski yayınlar zaten `as_of` ile okunur.

use cvm_store::PublicationInfo;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{ErrorCode, QueryError};
use crate::rank::RANKING_VERSION;

const MAX_CURSOR_CHARS: usize = 600;
const CHECK_CHARS: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cursor {
    /// Sıralama sürümü: değişirse eski ofsetler anlamsızdır.
    r: String,
    /// Yayın kimliği ve zamanı. Zaman, başka bir veritabanındaki aynı numaralı yayını ayırt eder.
    p: i64,
    t: String,
    /// İstek özeti.
    f: String,
    /// Sonraki sonucun sırası.
    o: usize,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn check(body: &str) -> String {
    hex(&Sha256::digest(format!("cvm-cursor|{body}").as_bytes()))[..CHECK_CHARS].to_owned()
}

/// Sonuç kümesini belirleyen her şeyin özeti (`limit` dahil DEĞİL: sayfa boyu sayfalar arasında değişebilir).
pub(crate) fn fingerprint(parts: &impl Serialize) -> Result<String, QueryError> {
    let json = serde_json::to_string(parts).map_err(|e| QueryError::Internal(e.to_string()))?;
    Ok(hex(&Sha256::digest(json.as_bytes()))[..32].to_owned())
}

impl Cursor {
    pub fn new(publication: &PublicationInfo, fingerprint: &str, offset: usize) -> Self {
        Cursor {
            r: RANKING_VERSION.to_owned(),
            p: publication.id,
            t: publication.created_at.clone(),
            f: fingerprint.to_owned(),
            o: offset,
        }
    }

    pub fn encode(&self) -> Result<String, QueryError> {
        let json = serde_json::to_vec(self).map_err(|e| QueryError::Internal(e.to_string()))?;
        let body = hex(&json);
        Ok(format!("{body}{}", check(&body)))
    }

    pub fn decode(s: &str) -> Result<Self, QueryError> {
        let bad = || {
            QueryError::new(
                ErrorCode::InvalidCursor,
                "cursor is not valid; pass next_cursor exactly as returned, or omit it to start over",
            )
        };
        if s.len() > MAX_CURSOR_CHARS
            || s.len() <= CHECK_CHARS
            || !s.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(bad());
        }
        let (body, sum) = s.split_at(s.len() - CHECK_CHARS);
        if check(body) != sum || body.len() % 2 != 0 {
            return Err(bad());
        }
        let bytes: Vec<u8> = (0..body.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&body[i..i + 2], 16))
            .collect::<Result<_, _>>()
            .map_err(|_| bad())?;
        let c: Cursor = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        if c.r != RANKING_VERSION {
            return Err(QueryError::new(
                ErrorCode::InvalidCursor,
                "cursor was issued by an older ranking version; omit it to start over",
            ));
        }
        Ok(c)
    }

    pub fn publication_id(&self) -> i64 {
        self.p
    }

    pub fn offset(&self) -> usize {
        self.o
    }

    pub fn is_for(&self, publication: &PublicationInfo) -> bool {
        self.p == publication.id && self.t == publication.created_at
    }

    pub fn matches_request(&self, fingerprint: &str) -> bool {
        self.f == fingerprint
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor() -> Cursor {
        let p = PublicationInfo {
            id: 7,
            created_at: "2026-11-08T10:00:00Z".into(),
            watermark: "2026-11-08T10:00:00Z".into(),
            note: None,
        };
        Cursor::new(&p, "abc", 5)
    }

    #[test]
    fn a_cursor_roundtrips() {
        let c = cursor();
        assert_eq!(Cursor::decode(&c.encode().unwrap()).unwrap(), c);
    }

    #[test]
    fn any_single_changed_character_is_rejected() {
        let good = cursor().encode().unwrap();
        for i in 0..good.len() {
            let mut b = good.clone().into_bytes();
            b[i] = if b[i] == b'0' { b'1' } else { b'0' };
            let s = String::from_utf8(b).unwrap();
            assert!(Cursor::decode(&s).is_err(), "position {i}");
        }
    }

    #[test]
    fn garbage_never_panics() {
        for s in ["", "x", "ğüş", "00", "ffffffffffffff", &"a".repeat(5000)] {
            assert!(Cursor::decode(s).is_err(), "{s:.20}");
        }
    }
}
