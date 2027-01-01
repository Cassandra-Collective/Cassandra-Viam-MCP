//! Metindeki anmalardan kayıtlar arası bağlantı: "Stage 62", "H027", "ADR 0019", `0019-window-limit.md`.
//!
//! Bağlantı yalnızca "bu metin şu kaydı ANIYOR" der; destekleme ya da çelişme iddiası M5'in işidir. Her bağlantı, anmanın
//! geçtiği satırı kanıt olarak taşır. Hedefler yalnızca AYNI yayının ve aynı kaynağın üyeleridir (numaralar kaynağa özeldir).

use std::collections::{BTreeMap, HashMap};

use cvm_core::envelope::{Locator, WorkKind};
use cvm_core::ids::WorkId;
use cvm_store::StoredRevision;

use crate::response::Direction;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Target {
    /// `number`: baştaki sıfırlar atılmış, varsa tek harfli ekle ("9b").
    Numbered {
        kind: &'static str,
        number: String,
    },
    File(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mention {
    pub target: Target,
    pub text: String,
    /// İçeriğe göre göreli, 1 tabanlı.
    pub line: u32,
}

struct Word {
    text: &'static str,
    kind: &'static str,
    plural: bool,
    /// Kabul edilen rakam sayısı. Hipotez ve ADR numaraları sabit genişliktedir; "Hypothesis 1" gibi bir metin içi
    /// sıralamayı kayıt sanmamak için daha kısası kabul edilmez.
    digits: (usize, usize),
}

const WORDS: [Word; 6] = [
    Word {
        text: "hypotheses",
        kind: "hypothesis",
        plural: true,
        digits: (3, 3),
    },
    Word {
        text: "hypothesis",
        kind: "hypothesis",
        plural: false,
        digits: (3, 3),
    },
    Word {
        text: "stages",
        kind: "stage",
        plural: true,
        digits: (1, 4),
    },
    Word {
        text: "stage",
        kind: "stage",
        plural: false,
        digits: (1, 4),
    },
    Word {
        text: "adrs",
        kind: "adr",
        plural: true,
        digits: (4, 4),
    },
    Word {
        text: "adr",
        kind: "adr",
        plural: false,
        digits: (4, 4),
    },
];

fn kind_name(k: WorkKind) -> Option<&'static str> {
    match k {
        WorkKind::Hypothesis => Some("hypothesis"),
        WorkKind::Stage => Some("stage"),
        WorkKind::Adr => Some("adr"),
        _ => None,
    }
}

fn normalize(digits: &str, suffix: Option<u8>) -> String {
    let d = digits.trim_start_matches('0');
    let mut out = if d.is_empty() { "0" } else { d }.to_owned();
    if let Some(s) = suffix {
        out.push(char::from(s.to_ascii_lowercase()));
    }
    out
}

fn is_word(b: Option<&u8>) -> bool {
    // ASCII dışı baytlar da kelimenin parçasıdır ("étape" içindeki "tape" gibi).
    b.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || !b.is_ascii())
}

/// `at`'ten başlayan "062" / "62b": (numara, bittiği yer).
fn number_at(line: &str, at: usize, digits: (usize, usize)) -> Option<(String, usize)> {
    let b = line.as_bytes();
    let n = b[at..].iter().take_while(|c| c.is_ascii_digit()).count();
    if n < digits.0 || n > digits.1 {
        return None;
    }
    let mut end = at + n;
    let suffix = b
        .get(end)
        .copied()
        .filter(|c| c.is_ascii_alphabetic() && !is_word(b.get(end + 1)));
    if suffix.is_some() {
        end += 1;
    }
    (!is_word(b.get(end))).then(|| (normalize(&line[at..at + n], suffix), end))
}

/// Çoğul anmadaki ayraç ("61, 62 and 63"): sonraki numaranın başladığı yer.
fn next_in_list(line: &str, from: usize) -> Option<usize> {
    let rest = &line[from..];
    let mut s = rest.trim_start();
    let mut separated = false;
    for sep in [",", "/", "&", "+", "–", "-"] {
        if let Some(r) = s.strip_prefix(sep) {
            s = r.trim_start();
            separated = true;
            break;
        }
    }
    for word in ["and ", "through ", "to "] {
        if let Some(r) = s.strip_prefix(word) {
            s = r.trim_start();
            separated = true;
            break;
        }
    }
    (separated && s.starts_with(|c: char| c.is_ascii_digit())).then(|| line.len() - s.len())
}

fn scan_line(line: &str, mut found: impl FnMut(Target, &str)) {
    let b = line.as_bytes();
    let lower = line.to_ascii_lowercase();
    let mut i = 0;
    while i < b.len() {
        if !line.is_char_boundary(i) || (i > 0 && is_word(b.get(i - 1))) {
            i += 1;
            continue;
        }
        // H027 / H-027 (büyük H: "h2" gibi başlık düzeyleriyle karışmasın)
        if b[i] == b'H' {
            let at = if b.get(i + 1) == Some(&b'-') {
                i + 2
            } else {
                i + 1
            };
            if at < b.len() {
                if let Some((number, end)) = number_at(line, at, (3, 3)) {
                    found(
                        Target::Numbered {
                            kind: "hypothesis",
                            number,
                        },
                        &line[i..end],
                    );
                    i = end;
                    continue;
                }
            }
        }
        if let Some(w) = WORDS.iter().find(|w| lower[i..].starts_with(w.text)) {
            let mut at = i + w.text.len();
            let gap = b[at..]
                .iter()
                .take(3)
                .take_while(|c| matches!(c, b' ' | b'-' | b'#' | b'_'))
                .count();
            at += gap;
            if gap > 0 && at < b.len() {
                let mut start = i;
                let mut next = number_at(line, at, w.digits);
                while let Some((number, end)) = next {
                    found(
                        Target::Numbered {
                            kind: w.kind,
                            number,
                        },
                        &line[start..end],
                    );
                    i = end;
                    next = if w.plural {
                        next_in_list(line, end).and_then(|n| {
                            start = n;
                            number_at(line, n, w.digits)
                        })
                    } else {
                        None
                    };
                }
            }
        }
        i += 1;
    }
    for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    {
        let token = token.trim_matches('.');
        if token.len() > 3 && token.ends_with(".md") {
            found(Target::File(token.to_owned()), token);
        }
    }
}

/// Her hedefin metindeki İLK anması.
pub(crate) fn mentions(content: &str) -> Vec<Mention> {
    let mut first: BTreeMap<Target, Mention> = BTreeMap::new();
    for (n, line) in content.lines().enumerate() {
        scan_line(line, |target, text| {
            first.entry(target.clone()).or_insert_with(|| Mention {
                target,
                text: text.to_owned(),
                line: n as u32 + 1,
            });
        });
    }
    let mut out: Vec<Mention> = first.into_values().collect();
    out.sort_by_key(|m| m.line);
    out
}

fn base_name(r: &StoredRevision) -> Option<&str> {
    match &r.locator {
        Locator::Git { path, .. } => path.rsplit('/').next(),
        Locator::External { .. } => None,
    }
}

/// Kaydın anılabileceği adlar: türü + numarası ve (bütün dosyaysa) dosya adı.
fn names(r: &StoredRevision) -> Vec<Target> {
    let mut out = Vec::new();
    if let Some(kind) = kind_name(r.kind) {
        // `stage-62`, `adr-0010-confirmation-report`; kimlik sabitlenmişse numara dosya adından okunur.
        let slug = r.work_id.as_str().rsplit('/').next().unwrap_or_default();
        let from_slug = slug.split('-').nth(1);
        let from_file = match &r.locator {
            Locator::Git { section: None, .. } => base_name(r).and_then(|n| n.split('-').next()),
            _ => None,
        };
        let number = [from_slug, from_file]
            .into_iter()
            .flatten()
            .find_map(|t| number_at(t, 0, (1, 6)).filter(|(_, end)| *end == t.len()));
        if let Some((number, _)) = number {
            out.push(Target::Numbered { kind, number });
        }
    }
    if let Locator::Git { section: None, .. } = &r.locator {
        out.extend(base_name(r).map(|n| Target::File(n.to_owned())));
    }
    out
}

pub(crate) struct Link<'a> {
    pub direction: Direction,
    pub other: &'a StoredRevision,
    pub ambiguous: bool,
    pub mention: Mention,
}

/// `item`'ın `members` içindeki bağlantıları. Kesin olanlar önce; sonra yön, tür ve kimlik sırası.
pub(crate) fn links<'a>(item: &StoredRevision, members: &'a [StoredRevision]) -> Vec<Link<'a>> {
    let mut index: HashMap<Target, Vec<&'a StoredRevision>> = HashMap::new();
    for m in members {
        for name in names(m) {
            index.entry(name).or_default().push(m);
        }
    }
    let resolve = |t: &Target| -> &[&'a StoredRevision] {
        match index.get(t) {
            // Aynı adlı birden çok dosya (README.md) hiçbirini göstermez; paylaşılan numara ise hepsini (belirsiz) gösterir.
            Some(v) if v.len() > 1 && matches!(t, Target::File(_)) => &[],
            Some(v) => v,
            None => &[],
        }
    };

    let mut out: BTreeMap<(bool, Direction, String, WorkId), Link<'a>> = BTreeMap::new();
    let mut add = |link: Link<'a>| {
        let key = (
            link.ambiguous,
            link.direction,
            format!("{:?}", link.other.kind),
            link.other.work_id.clone(),
        );
        out.entry(key).or_insert(link);
    };
    for mention in mentions(&item.content) {
        let group = resolve(&mention.target);
        if group.iter().any(|m| m.work_id == item.work_id) {
            continue; // kendi adı
        }
        for other in group {
            add(Link {
                direction: Direction::Outgoing,
                other,
                ambiguous: group.len() > 1,
                mention: mention.clone(),
            });
        }
    }
    for other in members.iter().filter(|m| m.work_id != item.work_id) {
        for mention in mentions(&other.content) {
            let group = resolve(&mention.target);
            if group.iter().any(|m| m.work_id == item.work_id)
                && !group.iter().any(|m| m.work_id == other.work_id)
            {
                add(Link {
                    direction: Direction::Incoming,
                    other,
                    ambiguous: group.len() > 1,
                    mention,
                });
            }
        }
    }
    // Aynı çift hem kesin hem belirsiz anılmışsa kesin olan yeter.
    let certain: Vec<(Direction, WorkId)> = out
        .keys()
        .filter(|k| !k.0)
        .map(|k| (k.1, k.3.clone()))
        .collect();
    out.into_iter()
        .filter(|(k, _)| !k.0 || !certain.contains(&(k.1, k.3.clone())))
        .map(|(_, l)| l)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<String> {
        mentions(text)
            .into_iter()
            .map(|m| match m.target {
                Target::Numbered { kind, number } => format!("{kind}:{number}"),
                Target::File(f) => format!("file:{f}"),
            })
            .collect()
    }

    #[test]
    fn the_usual_spellings_are_recognised() {
        assert_eq!(
            found("See Stage 62 and ADR-0019; tests H027."),
            ["adr:19", "hypothesis:27", "stage:62"]
        );
        assert_eq!(
            found("hypothesis 009b, stage-62"),
            ["hypothesis:9b", "stage:62"]
        );
        assert_eq!(
            found("[window](../decisions/0019-window-limit.md)."),
            ["file:0019-window-limit.md"]
        );
    }

    #[test]
    fn plural_lists_name_every_item() {
        assert_eq!(
            found("Stages 61, 62 and 63 but not 64x"),
            ["stage:61", "stage:62", "stage:63"]
        );
        assert_eq!(
            found("Stage 61, 62 people"),
            ["stage:61"],
            "singular takes one"
        );
    }

    #[test]
    fn lookalikes_are_not_mentions() {
        for text in [
            "Hypothesis 1 of this note",
            "H1 heading, H2 heading, H0274",
            "backstage 62",
            "adr 19",
            "stage62",
            "Stage 62nd",
            "multistage-62",
            "étage 62",
            "",
            "H",
            "ADR ",
            "Stages 6, ",
        ] {
            let f = found(text);
            assert!(
                f.is_empty() || (text == "Stages 6, " && f == ["stage:6"]),
                "{text}: {f:?}"
            );
        }
    }

    #[test]
    fn the_first_mention_and_its_line_are_kept() {
        let m = mentions("intro\nStage 62 first\nstage 62 again");
        assert_eq!((m.len(), m[0].line, m[0].text.as_str()), (1, 2, "Stage 62"));
    }
}
