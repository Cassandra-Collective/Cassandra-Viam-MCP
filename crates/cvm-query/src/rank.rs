//! Sıralama: BM25, ama istatistikler FTS5 dizininden değil, YAYININ çağırana görünür üyelerinden hesaplanır.
//!
//! Neden FTS5'in `bm25()` işlevi değil:
//!  * O istatistikler bütün dizine aittir ve her yayında değişir. Aynı yayının 2. sayfası, arada bir yenileme olunca
//!    farklı sıralanır; cursor sonuç tekrarlar ya da atlar. ARCHITECTURE.md skorların yayın için sabit kalmasını ister.
//!  * Çağıranın göremediği belgeler sıralamayı etkilerdi (ADR 0001'deki sızıntı).
//!
//! Bedel: eşleşen bütün adayların metni her sorguda okunur. Yüzlerce kayıt için önemsizdir; on binlerce kayıtta
//! (M6) ölçülmeli.

use std::collections::HashMap;

use cvm_core::search::token_list;
use cvm_store::{CorpusStats, StoredRevision};

/// Formül, ağırlık ya da terimleştirme değişirse artırılır (eski cursor'ları geçersiz kılar).
pub(crate) const RANKING_VERSION: &str = "bm25-pub.1";

const K1: f64 = 1.2;
const B: f64 = 0.75;
/// Başlıktaki bir geçiş, gövdedeki kaç geçişe bedel.
const TITLE_WEIGHT: f64 = 4.0;
/// `cvm_store::fts` ile aynı üst sınır.
const MAX_TERMS: usize = 16;

/// Sorgu terimleri: sırayla, tekil, sınırlı.
pub(crate) fn query_terms(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in token_list(query) {
        if !out.contains(&t) {
            out.push(t);
        }
        if out.len() == MAX_TERMS {
            break;
        }
    }
    out
}

/// En iyiden kötüye. Eşitlik work kimliğiyle bozulur: sıra tamamen belirlenimcidir.
pub(crate) fn rank(
    candidates: Vec<StoredRevision>,
    terms: &[String],
    stats: CorpusStats,
) -> Vec<StoredRevision> {
    let index: HashMap<&str, usize> = terms
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i))
        .collect();
    let mut tf: Vec<Vec<f64>> = Vec::with_capacity(candidates.len());
    let mut df = vec![0u64; terms.len()];
    for c in &candidates {
        let mut f = vec![0f64; terms.len()];
        for (text, weight) in [(&c.title, TITLE_WEIGHT), (&c.content, 1.0)] {
            for t in token_list(text) {
                if let Some(i) = index.get(t.as_str()) {
                    f[*i] += weight;
                }
            }
        }
        for (i, n) in f.iter().enumerate() {
            df[i] += u64::from(*n > 0.0);
        }
        tf.push(f);
    }

    let n = stats.documents.max(1) as f64;
    let average = (stats.characters as f64 / n).max(1.0);
    let idf: Vec<f64> = df
        .iter()
        .map(|d| (1.0 + (n - *d as f64 + 0.5) / (*d as f64 + 0.5)).ln())
        .collect();

    let mut scored: Vec<(f64, StoredRevision)> = candidates
        .into_iter()
        .zip(tf)
        .map(|(c, f)| {
            let length = c.content.chars().count() as f64 / average;
            let norm = K1 * (1.0 - B + B * length);
            let score = f
                .iter()
                .zip(&idf)
                .map(|(f, idf)| idf * f * (K1 + 1.0) / (f + norm))
                .sum::<f64>();
            (score, c)
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.work_id.cmp(&b.1.work_id))
    });
    scored.into_iter().map(|(_, c)| c).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cvm_core::envelope::{Locator, ReviewState, SourceDates, WorkKind};
    use cvm_core::ids::{RevisionId, WorkId};

    fn doc(slug: &str, title: &str, content: &str) -> StoredRevision {
        let work_id = WorkId::parse(&format!("work:s/{slug}")).unwrap();
        StoredRevision {
            revision_id: RevisionId::from_content(&work_id, content.as_bytes()),
            source_id: cvm_core::ids::SourceId::parse("src:s").unwrap(),
            work_id,
            kind: WorkKind::Note,
            title: title.into(),
            content: content.into(),
            locator: Locator::External {
                external_id: "x".into(),
                version: None,
                url: "https://example.invalid".into(),
                section: None,
            },
            version_label: None,
            content_sha256: String::new(),
            review_state: ReviewState::Discovered,
            dates: SourceDates::default(),
        }
    }

    fn order(docs: Vec<StoredRevision>, query: &str) -> Vec<String> {
        let stats = CorpusStats {
            documents: 10,
            characters: 200,
        };
        rank(docs, &query_terms(query), stats)
            .into_iter()
            .map(|d| d.work_id.as_str()["work:s/".len()..].to_owned())
            .collect()
    }

    #[test]
    fn a_title_match_beats_a_body_match() {
        let docs = vec![
            doc("a", "other", "window other text"),
            doc("b", "window", "other other text"),
        ];
        assert_eq!(order(docs, "window"), ["b", "a"]);
    }

    #[test]
    fn rare_terms_count_more_and_ties_follow_the_id() {
        let docs = vec![
            doc("c", "t", "common rare"),
            doc("b", "t", "common xxxx"),
            doc("a", "t", "common yyyy"),
        ];
        assert_eq!(order(docs, "common rare"), ["c", "a", "b"]);
        let rare = vec![
            doc("a", "t", "common 1111"),
            doc("b", "t", "common 2222"),
            doc("c", "t", "rare 333333"),
        ];
        assert_eq!(order(rare, "common rare")[0], "c");
    }
}
