//! M0 kapı kontrolleri: izleme konusu kataloğu ve R1–R8 eşlemesi.
//!
//! İki ayrı liste vardır: `fixtures/m0/watch_topics.json` M0'ın sentetik korpusuna ait tek konudur; GERÇEK katalog
//! (`config/watch-topics.json`, altı konu) toplayıcıların seçicilerini ve konu başına soruları taşır.

use serde::Deserialize;

use crate::ids::WorkId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    Single,
    InternalExternal,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Question {
    pub id: String,
    pub kind: QuestionKind,
    pub text: String,
    pub expected_answer: String,
    pub expected_work_ids: Vec<WorkId>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WatchTopic {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub placeholder: bool,
    pub questions: Vec<Question>,
}

/// Gerçek izleme kataloğunun bir konusu: ne aranacağı, nerede aranacağı ve neyin sorulabileceği.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogTopic {
    pub id: String,
    pub title: String,
    /// arXiv kategorileri (ör. `cs.CL`); en az biri tutmalıdır.
    pub categories: Vec<String>,
    /// Başlıkta ya da özette aranan ifadeler; en az biri tutmalıdır.
    pub keywords: Vec<String>,
    /// Bu ifadelerden birini içeren kayıt alınmaz.
    #[serde(default)]
    pub exclusions: Vec<String>,
    /// Sürüm notları bu konuya ait sayılan depolar (`owner/repo`).
    #[serde(default)]
    pub release_repos: Vec<String>,
    /// Yoklama bütçesi: bir koşuda bu konu için en çok kaç arama sayfası.
    pub max_pages: u32,
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchCatalog {
    pub version: u32,
    pub topics: Vec<CatalogTopic>,
}

/// Küçük harf, harf/rakam dışı her şey tek boşluk, iki ucu boşluklu: ifade araması kelime sınırında olur.
fn phrase_form(s: &str) -> String {
    let mut out = String::from(" ");
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    if !out.ends_with(' ') {
        out.push(' ');
    }
    out
}

fn contains_phrase(text: &str, phrase: &str) -> bool {
    let p = phrase_form(phrase);
    let p = p.trim_end();
    // Sondaki `s`: sağlayıcının araması çoğulları aynı sayar.
    text.contains(&format!("{p} ")) || text.contains(&format!("{p}s "))
}

impl CatalogTopic {
    /// Sağlayıcı aramasının yerel karşılığı (arama dışı gelen kayıtlar için).
    pub fn matches(&self, title: &str, summary: &str, categories: &[String]) -> bool {
        let text = phrase_form(&format!("{title} | {summary}"));
        self.categories.iter().any(|c| categories.contains(c))
            && self.keywords.iter().any(|k| contains_phrase(&text, k))
            && !self.exclusions.iter().any(|k| contains_phrase(&text, k))
    }
}

impl WatchCatalog {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let c: WatchCatalog =
            serde_json::from_str(text).map_err(|e| format!("watch catalog: {e}"))?;
        let errs = c.check();
        if errs.is_empty() {
            Ok(c)
        } else {
            Err(format!("watch catalog: {}", errs.join("; ")))
        }
    }

    fn check(&self) -> Vec<String> {
        let mut errs = Vec::new();
        if self.version != 1 {
            errs.push(format!("unsupported version {}", self.version));
        }
        let word = |s: &str| {
            !s.trim().is_empty()
                && s.len() <= 80
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-'))
        };
        let mut ids = std::collections::BTreeSet::new();
        for t in &self.topics {
            let at = format!("topic `{}`", t.id);
            if t.id.is_empty()
                || t.id.len() > 64
                || !t
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                errs.push(format!("{at}: id must be lowercase letters, digits and -"));
            }
            if !ids.insert(&t.id) {
                errs.push(format!("{at}: duplicate id"));
            }
            if t.title.trim().is_empty() {
                errs.push(format!("{at}: empty title"));
            }
            if t.categories.is_empty()
                || !t.categories.iter().all(|c| {
                    c.split('.').count() <= 2
                        && c.split('.').all(|p| {
                            !p.is_empty() && p.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
                        })
                })
            {
                errs.push(format!("{at}: needs arXiv categories such as cs.CL"));
            }
            // İfadeler sorguya tırnak içinde yazılır: tırnak ya da işleç içeremezler.
            if !(1..=24).contains(&t.keywords.len()) || !t.keywords.iter().all(|k| word(k)) {
                errs.push(format!(
                    "{at}: needs 1-24 keywords made of ASCII letters, digits, spaces and -"
                ));
            }
            if t.exclusions.len() > 24 || !t.exclusions.iter().all(|k| word(k)) {
                errs.push(format!("{at}: invalid exclusions"));
            }
            if !(1..=20).contains(&t.max_pages) {
                errs.push(format!("{at}: max_pages must be 1-20"));
            }
            if t.release_repos.iter().any(|r| r.split('/').count() != 2) {
                errs.push(format!("{at}: release_repos must be owner/repo"));
            }
        }
        let as_m0: Vec<WatchTopic> = self
            .topics
            .iter()
            .map(|t| WatchTopic {
                id: t.id.clone(),
                title: t.title.clone(),
                placeholder: false,
                questions: t.questions.clone(),
            })
            .collect();
        errs.extend(check_watch_topics(&as_m0));
        errs
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Check {
    pub kind: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Requirement {
    pub id: String,
    pub title: String,
    pub milestones: Vec<String>,
    pub check: Check,
}

pub fn watch_topics() -> Result<Vec<WatchTopic>, String> {
    serde_json::from_str(include_str!("../../../fixtures/m0/watch_topics.json"))
        .map_err(|e| format!("watch_topics.json: {e}"))
}

pub fn requirements() -> Result<Vec<Requirement>, String> {
    serde_json::from_str(include_str!("../../../fixtures/m0/requirements.json"))
        .map_err(|e| format!("requirements.json: {e}"))
}

/// Her konu için ≥2 soru, ≥1 dahili-harici kanıt sorusu; her soruda beklenen cevap ve kaynak.
pub fn check_watch_topics(topics: &[WatchTopic]) -> Vec<String> {
    let mut errs = Vec::new();
    if topics.is_empty() {
        errs.push("catalog has no topics".to_owned());
    }
    for t in topics {
        if t.questions.len() < 2 {
            errs.push(format!("topic {}: needs at least 2 questions", t.id));
        }
        if !t
            .questions
            .iter()
            .any(|q| q.kind == QuestionKind::InternalExternal)
        {
            errs.push(format!(
                "topic {}: needs at least 1 internal-external evidence question",
                t.id
            ));
        }
        for q in &t.questions {
            if q.expected_answer.trim().is_empty() || q.expected_work_ids.is_empty() {
                errs.push(format!(
                    "question {}: missing expected answer or works",
                    q.id
                ));
            }
        }
    }
    errs
}

/// R1–R8'in her biri tam bir kez, bir milestone'a ve bir fixture/operasyonel kontrole bağlı olmalı.
pub fn check_requirements(reqs: &[Requirement]) -> Vec<String> {
    let mut errs = Vec::new();
    for n in 1..=8 {
        let id = format!("R{n}");
        match reqs.iter().filter(|r| r.id == id).count() {
            1 => {}
            c => errs.push(format!("{id}: expected exactly one entry, found {c}")),
        }
    }
    for r in reqs {
        if r.milestones.is_empty() || r.milestones.iter().any(|m| !is_milestone(m)) {
            errs.push(format!("{}: invalid milestones {:?}", r.id, r.milestones));
        }
        if !matches!(r.check.kind.as_str(), "fixture" | "operational") {
            errs.push(format!("{}: check kind must be fixture|operational", r.id));
        }
        if r.check.reference.trim().is_empty() {
            errs.push(format!("{}: empty check reference", r.id));
        }
        if !matches!(r.check.status.as_str(), "present" | "planned") {
            errs.push(format!("{}: check status must be present|planned", r.id));
        }
    }
    errs
}

fn is_milestone(m: &str) -> bool {
    m.len() == 2 && m.starts_with('M') && m.as_bytes()[1].is_ascii_digit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_satisfies_the_m0_rules() {
        let errs = check_watch_topics(&watch_topics().unwrap());
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn embedded_requirements_cover_r1_to_r8() {
        let errs = check_requirements(&requirements().unwrap());
        assert!(errs.is_empty(), "{errs:?}");
    }

    #[test]
    fn topic_without_internal_external_question_fails() {
        let mut topics = watch_topics().unwrap();
        topics[0]
            .questions
            .retain(|q| q.kind != QuestionKind::InternalExternal);
        assert!(!check_watch_topics(&topics).is_empty());
    }

    #[test]
    fn missing_requirement_fails() {
        let mut reqs = requirements().unwrap();
        reqs.retain(|r| r.id != "R5");
        assert!(!check_requirements(&reqs).is_empty());
    }
}
