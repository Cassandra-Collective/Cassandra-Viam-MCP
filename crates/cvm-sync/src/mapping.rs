//! Taranmış dosyaları work'lere eşler: numaralı dosyalar, tek dosyalar, başlık bölümleri.
//!
//! Kimlikler numaraya bağlıdır (`hypothesis-027`, `adr-0019`, `stage-62`), yola değil: dosya yeniden
//! adlandırılınca work aynı kalır, yalnızca konumu değişir.
//!
//! Aynı numarayı paylaşan birden çok kayıt varsa (gerçek veride: ADR 0010 iki dosya, Stage 58 yirmi sekiz
//! bölüm) HEPSİ numaranın yanına kendi betimleyici parçasını alır: `stage-58-mixture-step-5000-checkpoint`,
//! `adr-0010-confirmation-report`. Sıra numarası (`-2`, `-3`) KULLANILMAZ: ortaya bir bölüm eklenince
//! sonrakilerin kimliği sessizce kayardı. Bedel: bir numara tekilken çoğul olursa mevcut kaydın kimliği bir kez
//! değişir (eski work geri çekilir, yenisi oluşur). Sahibi `[[overrides]]` ile kimliği kalıcı sabitleyebilir.

use std::collections::{BTreeMap, HashMap};

use sha2::Digest;

use cvm_core::envelope::WorkKind;
use cvm_core::ids::WorkId;

use crate::config::{MappingRule, SyncConfig};
use crate::scan::ScannedFile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapped {
    pub work: WorkId,
    pub kind: WorkKind,
    pub title: String,
    pub content: String,
    pub path: String,
    pub section: Option<String>,
    pub line_start: Option<u32>,
    pub line_end: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapOutcome {
    pub works: Vec<Mapped>,
    pub warnings: Vec<String>,
    /// Politikadan geçip hiçbir eşleme kuralına uymayan dosyalar.
    pub unmapped: Vec<String>,
    /// Bir kuralın `exclude_suffixes` ile bilerek dışarıda bıraktığı dosyalar (ör. taslaklar).
    pub excluded: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Heading {
    line: usize, // 1 tabanlı
    level: usize,
    text: String,
    anchor: String,
}

/// GitHub'ın başlık bağlantı kuralı: küçük harf, harf/rakam/`-`/`_` kalır, boşluk → `-`, gerisi silinir.
pub fn github_anchor(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if c == ' ' || c == '-' {
            out.push('-');
        } else if c == '_' {
            out.push('_');
        }
    }
    out
}

/// Kod çitleri (``` / ~~~) dışındaki başlıklar, GitHub'daki gibi tekilleştirilmiş bağlantılarla.
fn headings(lines: &[&str]) -> Vec<Heading> {
    let mut out = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut fenced = false;
    for (i, raw) in lines.iter().enumerate() {
        let t = raw.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let level = raw.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&level) && raw.chars().nth(level) == Some(' ') {
            let text = raw[level..].trim().trim_end_matches('#').trim().to_owned();
            let base = github_anchor(&text);
            let n = seen.entry(base.clone()).or_insert(0);
            let anchor = if *n == 0 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            *n += 1;
            out.push(Heading {
                line: i + 1,
                level,
                text,
                anchor,
            });
        }
    }
    out
}

fn first_h1(lines: &[&str], hs: &[Heading], fallback: &str) -> String {
    let _ = lines;
    hs.iter()
        .find(|h| h.level == 1)
        .map(|h| h.text.clone())
        .unwrap_or_else(|| fallback.to_owned())
}

fn file_stem(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name).to_owned()
}

/// Betimleyici parça: küçük harf ASCII slug, en çok 40 karakter. Kısaltılırsa ya da boşsa tam girdinin
/// özetinden 6 haneli bir ek alır (farklı uzun başlıklar aynı kesilmiş parçada çakışmasın).
fn descriptor(raw: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for c in raw.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    let hash = || {
        let d = sha2::Sha256::digest(raw.as_bytes());
        format!("{:02x}{:02x}{:02x}", d[0], d[1], d[2])
    };
    if slug.is_empty() {
        return hash();
    }
    if slug.len() > 40 {
        let cut = slug[..40].trim_end_matches('-');
        return format!("{cut}-{}", hash());
    }
    slug
}

/// Kimliği atanmamış eşleme.
struct Draft {
    base: String,
    descriptor: String,
    pinned: Option<String>,
    origin: String,
    kind: WorkKind,
    title: String,
    content: String,
    path: String,
    section: Option<String>,
    line_start: Option<u32>,
    line_end: Option<u32>,
}

pub fn map_files(cfg: &SyncConfig, source_slug: &str, files: &[ScannedFile]) -> MapOutcome {
    let mut files: Vec<&ScannedFile> = files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let overrides: BTreeMap<&str, &str> = cfg
        .overrides
        .iter()
        .map(|o| (o.path.as_str(), o.work_slug.as_str()))
        .collect();

    let mut drafts: Vec<Draft> = Vec::new();
    let mut out = MapOutcome::default();

    for f in files {
        let lines: Vec<&str> = f.text.split('\n').collect();
        let mut matched = false;
        for rule in &cfg.mapping {
            match rule {
                MappingRule::SingleFile {
                    path,
                    work_slug,
                    work_kind,
                } if *path == f.path => {
                    matched = true;
                    let hs = headings(&lines);
                    drafts.push(Draft {
                        base: work_slug.clone(),
                        descriptor: descriptor(&f.path),
                        pinned: overrides.get(f.path.as_str()).map(|s| (*s).to_owned()),
                        origin: f.path.clone(),
                        kind: *work_kind,
                        title: first_h1(&lines, &hs, &file_stem(&f.path)),
                        content: f.text.clone(),
                        path: f.path.clone(),
                        section: None,
                        line_start: None,
                        line_end: None,
                    });
                }
                MappingRule::NumberedFiles {
                    dir,
                    digits,
                    work_prefix,
                    work_kind,
                    exclude_suffixes,
                } => {
                    let Some(name) = f.path.strip_prefix(dir.as_str()) else {
                        continue;
                    };
                    if name.contains('/') {
                        continue;
                    }
                    // NNN veya NNN + tek küçük harf ("009b"), ardından '-'.
                    let b = name.as_bytes();
                    if b.len() <= *digits || !b[..*digits].iter().all(u8::is_ascii_digit) {
                        continue;
                    }
                    let id_len = if b[*digits].is_ascii_lowercase() {
                        *digits + 1
                    } else {
                        *digits
                    };
                    if b.len() <= id_len || b[id_len] != b'-' {
                        continue;
                    }
                    if exclude_suffixes.iter().any(|s| name.ends_with(s.as_str())) {
                        matched = true;
                        out.excluded.push(f.path.clone());
                        break;
                    }
                    matched = true;
                    let hs = headings(&lines);
                    let rest = name[id_len + 1..]
                        .strip_suffix(".md")
                        .unwrap_or(&name[id_len + 1..]);
                    drafts.push(Draft {
                        base: format!("{work_prefix}-{}", &name[..id_len]),
                        descriptor: descriptor(rest),
                        pinned: overrides.get(f.path.as_str()).map(|s| (*s).to_owned()),
                        origin: f.path.clone(),
                        kind: *work_kind,
                        title: first_h1(&lines, &hs, &file_stem(&f.path)),
                        content: f.text.clone(),
                        path: f.path.clone(),
                        section: None,
                        line_start: None,
                        line_end: None,
                    });
                }
                MappingRule::HeadingSections {
                    path,
                    heading_prefix,
                    work_prefix,
                    work_kind,
                } if *path == f.path => {
                    matched = true;
                    let hs = headings(&lines);
                    for (idx, h) in hs.iter().enumerate() {
                        let raw = lines[h.line - 1];
                        if h.level != 2 || !raw.starts_with(heading_prefix.as_str()) {
                            continue;
                        }
                        let token: String = raw[heading_prefix.len()..]
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric())
                            .collect::<String>()
                            .to_lowercase();
                        if token.is_empty() {
                            out.warnings.push(format!(
                                "{}:{}: heading `{}` has no id token; skipped",
                                f.path, h.line, h.text
                            ));
                            continue;
                        }
                        // Bölüm, bir sonraki H1/H2'ye kadar sürer; sondaki boş satırlar atılır.
                        let next = hs[idx + 1..]
                            .iter()
                            .find(|n| n.level <= 2)
                            .map(|n| n.line - 1)
                            .unwrap_or(lines.len());
                        let mut end = next;
                        while end > h.line && lines[end - 1].trim().is_empty() {
                            end -= 1;
                        }
                        // Betimleyici: bağlantıdan "<önek>-<jeton>" kısmı atılır ("stage-58-mixture-x" → "mixture-x").
                        let lead = format!(
                            "{}-{token}",
                            github_anchor(heading_prefix.trim_start_matches("## ").trim())
                        );
                        let tail = h.anchor.strip_prefix(lead.as_str()).unwrap_or(&h.anchor);
                        drafts.push(Draft {
                            base: format!("{work_prefix}-{token}"),
                            descriptor: descriptor(if tail.is_empty() { &h.anchor } else { tail }),
                            pinned: None,
                            origin: format!("{}#{}", f.path, h.anchor),
                            kind: *work_kind,
                            title: h.text.clone(),
                            content: lines[h.line - 1..end].join("\n"),
                            path: f.path.clone(),
                            section: Some(h.anchor.clone()),
                            line_start: Some(h.line as u32),
                            line_end: Some(end as u32),
                        });
                    }
                }
                _ => {}
            }
            if matched {
                break;
            }
        }
        if !matched {
            out.unmapped.push(f.path.clone());
        }
    }

    // ---- kimlik ataması: sabitlenmiş > tekil numara > numara + betimleyici ----
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for d in drafts.iter().filter(|d| d.pinned.is_none()) {
        *counts.entry(d.base.as_str()).or_insert(0) += 1;
    }
    let mut groups: Vec<(&str, usize)> = counts
        .iter()
        .filter(|(_, n)| **n > 1)
        .map(|(b, n)| (*b, *n))
        .collect();
    groups.sort();
    for (base, n) in groups {
        out.warnings.push(format!(
            "`{base}` is shared by {n} records; each id carries its own descriptor (`{base}-<descriptor>`). Pin ids with [[overrides]] to make them permanent"
        ));
    }

    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut ids: Vec<String> = Vec::with_capacity(drafts.len());
    for d in &drafts {
        let mut slug = match (&d.pinned, counts.get(d.base.as_str()).copied().unwrap_or(1)) {
            (Some(p), _) => p.clone(),
            (None, 1) => d.base.clone(),
            (None, _) => format!("{}-{}", d.base, d.descriptor),
        };
        // Son çare: hâlâ çakışıyorsa (aynı betimleyici) sayı eki; bu durum uyarıyla görünür kalır.
        if used.contains(&slug) {
            let mut n = 2;
            while used.contains(&format!("{slug}-{n}")) {
                n += 1;
            }
            out.warnings.push(format!(
                "{}: id `{slug}` was already taken; using `{slug}-{n}`",
                d.origin
            ));
            slug = format!("{slug}-{n}");
        }
        used.insert(slug.clone());
        ids.push(slug);
    }

    for (d, slug) in drafts.into_iter().zip(ids) {
        match WorkId::parse(&format!("work:{source_slug}/{slug}")) {
            Ok(work) => out.works.push(Mapped {
                work,
                kind: d.kind,
                title: d.title,
                content: d.content,
                path: d.path,
                section: d.section,
                line_start: d.line_start,
                line_end: d.line_end,
            }),
            Err(e) => out.warnings.push(format!(
                "{}: cannot form a work id from `{slug}`: {e}",
                d.origin
            )),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r###"
[source]
id = "src:cassandra"
display_name = "Cassandra"
license = "internal-only"
attribution = "Collective"

[git]
repo = "Cassandra-Collective/CASSANDRA"
remote = "https://example.invalid/x.git"
mirror_dir = "/tmp/unused"

[policy]
max_bytes = 100000
[[policy.rules]]
prefix = "AGENT.md"
extensions = ["md"]
attribution = "a"
license = "l"
[[policy.rules]]
prefix = "docs/hypotheses/"
extensions = ["md"]
attribution = "a"
license = "l"
[[policy.rules]]
prefix = "docs/decisions/"
extensions = ["md"]
attribution = "a"
license = "l"
[[policy.rules]]
prefix = "experiments/RESULTS.md"
extensions = ["md"]
attribution = "a"
license = "l"

[[mapping]]
type = "single_file"
path = "AGENT.md"
work_slug = "agent-guide"
work_kind = "note"

[[mapping]]
type = "numbered_files"
dir = "docs/hypotheses/"
digits = 3
work_prefix = "hypothesis"
work_kind = "hypothesis"

[[mapping]]
type = "numbered_files"
dir = "docs/decisions/"
digits = 4
work_prefix = "adr"
work_kind = "adr"
exclude_suffixes = [".codex-draft.md"]

[[mapping]]
type = "heading_sections"
path = "experiments/RESULTS.md"
heading_prefix = "## Stage "
work_prefix = "stage"
work_kind = "stage"
"###;

    fn cfg() -> SyncConfig {
        SyncConfig::from_toml(CFG).unwrap()
    }

    fn file(path: &str, text: &str) -> ScannedFile {
        ScannedFile {
            path: path.into(),
            oid: "0".repeat(40),
            text: text.into(),
        }
    }

    fn ids(o: &MapOutcome) -> Vec<String> {
        o.works.iter().map(|w| w.work.to_string()).collect()
    }

    #[test]
    fn github_anchors_follow_github_rules() {
        assert_eq!(
            github_anchor("Stage 62 - H027 Context-Utilization Probe"),
            "stage-62---h027-context-utilization-probe"
        );
        assert_eq!(
            github_anchor("Stage 2 · Tiny `model` (v2)!"),
            "stage-2--tiny-model-v2"
        );
        assert_eq!(github_anchor("Çalışma Notları"), "çalışma-notları");
        assert_eq!(github_anchor("snake_case_ok"), "snake_case_ok");
    }

    #[test]
    fn numbered_files_single_files_and_titles() {
        let files = [
            file("AGENT.md", "# Agent guide\n\nrules"),
            file(
                "docs/hypotheses/027-context-utilization.md",
                "# Hypothesis 027\n\nbody\n",
            ),
            file("docs/decisions/0019-window-limit.md", "no heading here\n"),
        ];
        let o = map_files(&cfg(), "cassandra", &files);
        assert_eq!(
            ids(&o),
            vec![
                "work:cassandra/agent-guide",
                "work:cassandra/adr-0019",
                "work:cassandra/hypothesis-027"
            ]
        );
        let by = |id: &str| o.works.iter().find(|w| w.work.as_str() == id).unwrap();
        assert_eq!(by("work:cassandra/hypothesis-027").title, "Hypothesis 027");
        assert_eq!(
            by("work:cassandra/adr-0019").title,
            "0019-window-limit",
            "falls back to the file stem"
        );
        assert_eq!(
            by("work:cassandra/hypothesis-027").kind,
            WorkKind::Hypothesis
        );
        assert!(o.warnings.is_empty() && o.unmapped.is_empty());
    }

    #[test]
    fn heading_sections_become_stage_works_with_locators() {
        let text = "# Results\n\nintro\n\n## Stage 61 - First\nline a\nline b\n\n### detail\nmore\n\n## Stage 62 - H027 Context-Utilization Probe\nverdict\n\n## Appendix\nnot a stage\n";
        let o = map_files(&cfg(), "cassandra", &[file("experiments/RESULTS.md", text)]);
        assert_eq!(
            ids(&o),
            vec!["work:cassandra/stage-61", "work:cassandra/stage-62"]
        );
        let s61 = &o.works[0];
        assert_eq!(s61.section.as_deref(), Some("stage-61---first"));
        assert_eq!(
            (s61.line_start, s61.line_end),
            (Some(5), Some(10)),
            "includes the ### subsection, drops trailing blanks"
        );
        assert_eq!(
            s61.content,
            "## Stage 61 - First\nline a\nline b\n\n### detail\nmore"
        );
        let s62 = &o.works[1];
        assert_eq!(
            s62.section.as_deref(),
            Some("stage-62---h027-context-utilization-probe")
        );
        assert_eq!((s62.line_start, s62.line_end), (Some(12), Some(13)));
        assert_eq!(s62.title, "Stage 62 - H027 Context-Utilization Probe");
    }

    #[test]
    fn odd_heading_forms_and_letter_suffixes() {
        let text = "## Stage 2 · Tiny\na\n## Stage 59 H025 probe\nb\n## Stage 26b - variant\nc\n## Stage - no number\nd\n";
        let o = map_files(&cfg(), "cassandra", &[file("experiments/RESULTS.md", text)]);
        assert_eq!(
            ids(&o),
            vec![
                "work:cassandra/stage-2",
                "work:cassandra/stage-59",
                "work:cassandra/stage-26b"
            ]
        );
        assert!(
            o.warnings.iter().any(|w| w.contains("no id token")),
            "{:?}",
            o.warnings
        );
    }

    #[test]
    fn headings_inside_code_fences_are_not_sections() {
        let text = "## Stage 1 - real\n```\n## Stage 2 - fake\n# not a heading\n```\nafter fence\n## Stage 3 - real too\n";
        let o = map_files(&cfg(), "cassandra", &[file("experiments/RESULTS.md", text)]);
        assert_eq!(
            ids(&o),
            vec!["work:cassandra/stage-1", "work:cassandra/stage-3"]
        );
        assert!(
            o.works[0].content.contains("## Stage 2 - fake"),
            "fenced text stays inside the section"
        );
    }

    #[test]
    fn mapping_is_stable_when_the_input_order_changes() {
        let files = [
            file("docs/hypotheses/002-b.md", "# B"),
            file("AGENT.md", "# A"),
            file("docs/hypotheses/001-a.md", "# A1"),
        ];
        let mut rev = files.to_vec();
        rev.reverse();
        assert_eq!(
            map_files(&cfg(), "cassandra", &files),
            map_files(&cfg(), "cassandra", &rev)
        );
    }

    #[test]
    fn config_validation_catches_unreachable_mappings_and_bad_values() {
        let broken = CFG.replace("dir = \"docs/hypotheses/\"", "dir = \"docs/elsewhere/\"");
        let e = SyncConfig::from_toml(&broken).unwrap_err().to_string();
        assert!(e.contains("not allowed by [policy]"), "{e}");
        let e = SyncConfig::from_toml(&CFG.replace("digits = 3", "digits = 0"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("digits"), "{e}");
        let e = SyncConfig::from_toml(&CFG.replace(
            "repo = \"Cassandra-Collective/CASSANDRA\"",
            "repo = \"nope\"",
        ))
        .unwrap_err()
        .to_string();
        assert!(e.contains("owner/repo"), "{e}");
        let e = SyncConfig::from_toml(
            &CFG.replace("mirror_dir", "git_ref = \"--upload-pack=x\"\nmirror_dir"),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("safe ref"), "{e}");
    }

    #[test]
    fn unmatched_files_are_reported_and_deliberate_exclusions_are_listed_separately() {
        let files = [
            file("docs/hypotheses/README.md", "# Index"),
            file("docs/hypotheses/27-short.md", "# x"),
            file("docs/decisions/0010-x.codex-draft.md", "# draft"),
            file("docs/decisions/sub/0001-x.md", "# nested"),
        ];
        let o = map_files(&cfg(), "cassandra", &files);
        assert!(o.works.is_empty());
        assert_eq!(o.unmapped.len(), 3, "{:?}", o.unmapped);
        assert_eq!(o.excluded, vec!["docs/decisions/0010-x.codex-draft.md"]);
    }

    #[test]
    fn letter_suffixed_numbers_are_mapped() {
        let files = [
            file("docs/hypotheses/009b-ood-validation.md", "# H9b"),
            file("docs/hypotheses/009-base.md", "# H9"),
            file("docs/hypotheses/0a1-nope.md", "# bad"),
            file("docs/hypotheses/010ab-two-letters.md", "# bad"),
        ];
        let o = map_files(&cfg(), "cassandra", &files);
        assert_eq!(
            ids(&o),
            vec![
                "work:cassandra/hypothesis-009",
                "work:cassandra/hypothesis-009b"
            ]
        );
        assert_eq!(o.unmapped.len(), 2);
    }

    #[test]
    fn duplicate_numbers_get_descriptor_ids_and_one_warning_per_group() {
        let text = "## Stage 55 - first\na\n## Stage 55 - second\nb\n## Stage 55 - third\nc\n";
        let o = map_files(&cfg(), "cassandra", &[file("experiments/RESULTS.md", text)]);
        assert_eq!(
            ids(&o),
            vec![
                "work:cassandra/stage-55-first",
                "work:cassandra/stage-55-second",
                "work:cassandra/stage-55-third"
            ]
        );
        assert_eq!(
            o.warnings.len(),
            1,
            "one warning for the group, not one per record: {:?}",
            o.warnings
        );
        assert!(o.warnings[0].contains("`stage-55` is shared by 3 records"));
        // aynı başlık metni: bağlantılar GitHub gibi tekilleşir, kimlikler de ayrışır
        let text = "## Stage 7 - same\na\n## Stage 7 - same\nb\n";
        let o = map_files(&cfg(), "cassandra", &[file("experiments/RESULTS.md", text)]);
        assert_eq!(o.works[0].section.as_deref(), Some("stage-7---same"));
        assert_eq!(o.works[1].section.as_deref(), Some("stage-7---same-1"));
        assert_eq!(
            ids(&o),
            vec![
                "work:cassandra/stage-7-same",
                "work:cassandra/stage-7-same-1"
            ]
        );
    }

    #[test]
    fn inserting_a_new_duplicate_section_never_shifts_the_ids_of_the_others() {
        let before = "## Stage 58 - alpha\na\n## Stage 58 - beta\nb\n## Stage 58 - gamma\nc\n";
        let after = "## Stage 58 - alpha\na\n## Stage 58 - beta\nb\n## Stage 58 - inserted later\nx\n## Stage 58 - gamma\nc\n";
        let a = ids(&map_files(
            &cfg(),
            "cassandra",
            &[file("experiments/RESULTS.md", before)],
        ));
        let b = ids(&map_files(
            &cfg(),
            "cassandra",
            &[file("experiments/RESULTS.md", after)],
        ));
        for id in &a {
            assert!(b.contains(id), "{id} changed after an insertion: {b:?}");
        }
        assert_eq!(b.len(), a.len() + 1);
        // sıra numarası kullanılsaydı gamma `-3` iken `-4` olurdu
        assert!(b.contains(&"work:cassandra/stage-58-gamma".to_string()));
    }

    #[test]
    fn a_number_that_becomes_shared_changes_the_existing_id_once() {
        let one = ids(&map_files(
            &cfg(),
            "cassandra",
            &[file("experiments/RESULTS.md", "## Stage 62 - probe\na\n")],
        ));
        assert_eq!(one, vec!["work:cassandra/stage-62"]);
        let two = ids(&map_files(
            &cfg(),
            "cassandra",
            &[file(
                "experiments/RESULTS.md",
                "## Stage 62 - probe\na\n## Stage 62 - rerun\nb\n",
            )],
        ));
        assert_eq!(
            two,
            vec![
                "work:cassandra/stage-62-probe",
                "work:cassandra/stage-62-rerun"
            ],
            "documented trade-off"
        );
    }

    #[test]
    fn long_and_non_ascii_descriptors_stay_valid_and_distinct() {
        let long_a = format!(
            "## Stage 9 - {} ending a\nx\n",
            "very long heading text that keeps going ".repeat(3)
        );
        let long_b = format!(
            "## Stage 9 - {} ending b\ny\n",
            "very long heading text that keeps going ".repeat(3)
        );
        let o = map_files(
            &cfg(),
            "cassandra",
            &[file("experiments/RESULTS.md", &format!("{long_a}{long_b}"))],
        );
        let got = ids(&o);
        assert_eq!(got.len(), 2);
        assert_ne!(
            got[0], got[1],
            "truncation must not merge different headings: {got:?}"
        );
        assert!(
            got.iter()
                .all(|g| g.len() <= "work:cassandra/".len() + 9 + 40 + 7),
            "{got:?}"
        );

        let o = map_files(
            &cfg(),
            "cassandra",
            &[file(
                "experiments/RESULTS.md",
                "## Stage 5 - Çalışma\na\n## Stage 5 - ÇÖĞŞÜ\nb\n",
            )],
        );
        assert_eq!(o.works.len(), 2, "{:?}", o.warnings);
        assert_ne!(o.works[0].work, o.works[1].work);
        assert_eq!(
            descriptor("ÇÖĞŞÜ").len(),
            6,
            "nothing ASCII left: hash only"
        );
    }

    #[test]
    fn duplicate_adr_numbers_use_the_file_names_and_overrides_pin_ids() {
        let files = [
            file("docs/decisions/0010-phase-2-review.md", "# B"),
            file("docs/decisions/0010-confirmation-report.md", "# A"),
        ];
        let o = map_files(&cfg(), "cassandra", &files);
        assert_eq!(
            ids(&o),
            vec![
                "work:cassandra/adr-0010-confirmation-report",
                "work:cassandra/adr-0010-phase-2-review"
            ]
        );
        assert_eq!(
            o.works[0].path, "docs/decisions/0010-confirmation-report.md",
            "path order, not input order"
        );

        // Sahibi birini sabitler: diğeri artık çakışmaz, sade kimliği alır.
        let mut pinned = cfg();
        pinned.overrides.push(crate::config::IdOverride {
            path: "docs/decisions/0010-phase-2-review.md".into(),
            work_slug: "adr-0010-phase-2".into(),
        });
        let o = map_files(&pinned, "cassandra", &files);
        assert_eq!(
            ids(&o),
            vec!["work:cassandra/adr-0010", "work:cassandra/adr-0010-phase-2"]
        );
        assert!(o.warnings.is_empty(), "{:?}", o.warnings);
    }
}
