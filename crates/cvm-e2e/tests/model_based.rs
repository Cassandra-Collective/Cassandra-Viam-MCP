//! Model tabanlı (diferansiyel) test: ~35 rastgele Git işlemi (ekle, düzenle, yeniden adlandır, sil, bölüm ekle/sil,
//! kapsam dışı değişiklik, CRLF, symlink, FORCE-PUSH). Her işlemden sonra senkronize edilir ve depo, testin KENDİ bellek
//! içi modelinden hesaplanan beklenenle karşılaştırılır. Tek bir senaryo değil, sistem değişmezleri sınanır.
//!
//! Değişmezler (her adımda):
//!  1. Güncel yayının üyeliği == modelin beklediği (work → revision) kümesi.
//!  2. Her üyenin içeriği, yol/bölüm/satır aralığı beklenenle aynı; atıf gerçek Git'ten ÇÖZÜLÜR ve commit HEAD'den erişilebilir.
//!  3. Her üye, içeriğindeki benzersiz bir belirteçle aranınca bulunur.
//!  4. Hiçbir revision kaybolmaz (geçmiş değişmez). Yayın sayısı ve watermark geriye gitmez.
//!  5. `verify()` temiz.
//!  6. Etkisiz işlemler (kapsam dışı, CRLF, symlink) yeni yayın ÜRETMEZ; force-push algılanır.

mod common;
use common::*;
use std::collections::{BTreeMap, BTreeSet};

use cvm_core::ids::{RevisionId, SourceId, WorkId};
use cvm_sync::mapping::{map_files, Mapped};
use cvm_sync::scan::ScannedFile;
use cvm_sync::{RunStatus, SyncConfig};

const WORDS: [&str; 8] = [
    "alpha", "bravo", "delta", "echo", "foxtrot", "golf", "hotel", "india",
];
const RESULTS_PATH: &str = "experiments/tiny_language_lab/RESULTS.md";

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Deponun "olması gereken" durumu. Anahtar: (numara, slug) → numaralar BİLEREK çakışabilir (ADR 0010 senaryosu).
#[derive(Clone, Default)]
struct Model {
    hyp: BTreeMap<(u32, String), String>,
    adr: BTreeMap<(u32, String), String>,
    agent: Option<String>,
    sections: Vec<(u32, String, String)>, // (stage no, başlık, gövde)
    ctr: u64,
}

impl Model {
    fn token(&mut self) -> String {
        self.ctr += 1;
        format!("zz{}x", self.ctr)
    }
    fn body(&mut self, label: &str) -> String {
        let t = self.token();
        format!("# {label}\n\nBody with token {t} about the topic.\n")
    }
    fn files(&self) -> BTreeMap<String, String> {
        let mut f = BTreeMap::new();
        for ((n, slug), b) in &self.hyp {
            f.insert(format!("docs/hypotheses/{n:03}-{slug}.md"), b.clone());
        }
        for ((n, slug), b) in &self.adr {
            f.insert(format!("docs/decisions/{n:04}-{slug}.md"), b.clone());
        }
        if let Some(a) = &self.agent {
            f.insert("AGENT.md".into(), a.clone());
        }
        let mut r = String::from("# Results\n\nintro text\n\n");
        for (n, title, body) in &self.sections {
            r.push_str(&format!("## Stage {n} - {title}\n{body}\n\n"));
        }
        f.insert(RESULTS_PATH.into(), r);
        f
    }
}

fn pick_key(m: &BTreeMap<(u32, String), String>, rng: &mut Rng) -> Option<(u32, String)> {
    if m.is_empty() {
        None
    } else {
        m.keys().nth(rng.below(m.len())).cloned()
    }
}

fn in_scope(p: &str) -> bool {
    p == "AGENT.md"
        || p.starts_with("docs/hypotheses/")
        || p.starts_with("docs/decisions/")
        || p == RESULTS_PATH
}

/// Çalışma ağacını modele eşitler (kapsam içi, symlink olmayan fazlalık dosyalar silinir).
fn materialize(r: &Remote, m: &Model) {
    let want = m.files();
    for path in r.git(&["ls-files"]).lines() {
        let is_symlink_name = path.starts_with("docs/hypotheses/9") && path.ends_with("-link.md");
        if in_scope(path) && !want.contains_key(path) && !is_symlink_name {
            r.remove(path);
        }
    }
    for (p, t) in &want {
        r.write(p, t);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Expect {
    /// Sonuç ne olursa olsun `Failed` olmamalı.
    Any,
    /// Etkisiz işlem: yeni yayın ÜRETMEMELİ.
    NoChange,
    /// Geçmiş yeniden yazımı algılanmalı.
    Rewritten,
}

struct Applied {
    name: &'static str,
    expect: Expect,
    committed: String,
}

fn apply(
    op: usize,
    m: &mut Model,
    rng: &mut Rng,
    r: &Remote,
    snaps: &[(String, Model)],
    symlinks: &mut u32,
) -> Applied {
    let word = |rng: &mut Rng| WORDS[rng.below(WORDS.len())].to_string();
    let mut name: &'static str;
    let mut expect = Expect::Any;
    let mut op = op;
    // Uygulanamayan işlem → ekleme.
    if matches!(op, 2..=5) && m.hyp.is_empty()
        || matches!(op, 7) && m.adr.is_empty()
        || op == 9 && m.sections.is_empty()
        || op == 10 && m.sections.is_empty()
    {
        op = 0;
    }
    if op == 12 && snaps.len() < 3 {
        op = 11;
    }
    match op {
        0 | 1 => {
            name = "add hypothesis";
            let key = (1 + rng.below(12) as u32, word(rng));
            let b = m.body(&format!("Hypothesis {}", key.0));
            m.hyp.insert(key, b);
        }
        2 | 3 => {
            name = "edit hypothesis";
            let k = pick_key(&m.hyp, rng).unwrap();
            let b = m.body("Hypothesis (edited)");
            m.hyp.insert(k, b);
        }
        4 => {
            name = "rename hypothesis";
            let k = pick_key(&m.hyp, rng).unwrap();
            let b = m.hyp.remove(&k).unwrap();
            m.hyp.insert((k.0, format!("{}-renamed", k.1)), b);
        }
        5 => {
            name = "delete hypothesis";
            let k = pick_key(&m.hyp, rng).unwrap();
            m.hyp.remove(&k);
        }
        6 => {
            name = "add ADR";
            let key = (1 + rng.below(6) as u32, word(rng)); // dar aralık → numara çakışmaları (iki dosya, bir numara)
            let b = m.body(&format!("ADR {}", key.0));
            m.adr.insert(key, b);
        }
        7 => {
            name = "edit or delete ADR";
            let k = pick_key(&m.adr, rng).unwrap();
            if rng.below(2) == 0 {
                m.adr.remove(&k);
            } else {
                let b = m.body("ADR (edited)");
                m.adr.insert(k, b);
            }
        }
        8 => {
            name = "add stage section";
            let n = 1 + rng.below(5) as u32; // dar aralık → aynı numaralı çok bölüm
            let t = word(rng);
            let tok = m.token();
            let at = rng.below(m.sections.len() + 1);
            m.sections.insert(at, (n, t, format!("result line {tok}")));
        }
        9 => {
            name = "edit stage section";
            let i = rng.below(m.sections.len());
            let tok = m.token();
            m.sections[i].2 = format!("result line {tok} edited\nsecond line");
        }
        10 => {
            name = "delete stage section";
            let i = rng.below(m.sections.len());
            m.sections.remove(i);
        }
        11 => {
            name = "out-of-scope change";
            expect = Expect::NoChange;
            let t = m.token();
            r.write("src/lib.rs", &format!("// {t}\n"));
            m.ctr += 0;
            return Applied {
                name,
                expect,
                committed: r.commit(name),
            };
        }
        12 => {
            name = "force push";
            expect = Expect::Rewritten;
            let k = rng.below(snaps.len() - 1); // son commit'ten KESİN olarak daha eski bir anlık görüntü
            let dropped = snaps.last().expect("snapshots").1.clone();
            r.git(&["reset", "-q", "--hard", &snaps[k].0]);
            *m = snaps[k].1.clone();
            m.ctr += 1000; // yeniden yazılmış dalda yeni belirteçler
                           // Düşen commit'lerde var olup yeni dalda bulunmayan bir dosya AYNI içerikle geri eklenir: revision zaten
                           // biliniyor, ama tek konumu artık erişilemeyen bir commit'te → atıf yenilenmeli.
            let readd = dropped
                .hyp
                .iter()
                .find(|(key, _)| !m.hyp.contains_key(*key))
                .map(|(key, body)| (key.clone(), body.clone()));
            match readd {
                Some((key, body)) => {
                    name = "force push (re-adds a dropped file)";
                    m.hyp.insert(key, body);
                }
                None => {
                    let b = m.body("Hypothesis (after force push)");
                    m.hyp.insert((900 - k as u32 % 50, "forced".into()), b);
                }
            }
        }
        13 => {
            name = "CRLF conversion";
            expect = Expect::NoChange;
            if let Some((path, text)) = m
                .files()
                .into_iter()
                .find(|(p, _)| p.starts_with("docs/hypotheses/"))
            {
                r.write_bytes(&path, text.replace('\n', "\r\n").as_bytes());
                return Applied {
                    name,
                    expect,
                    committed: r.commit(name),
                };
            }
            name = "CRLF conversion (nothing to convert)";
        }
        _ => {
            #[cfg(unix)]
            {
                name = "hostile symlink";
                expect = Expect::NoChange;
                *symlinks += 1;
                r.symlink(
                    &format!("docs/hypotheses/9{:02}-link.md", *symlinks),
                    "../../AGENT.md",
                );
                return Applied {
                    name,
                    expect,
                    committed: r.commit(name),
                };
            }
            #[cfg(not(unix))]
            {
                let _ = symlinks;
                name = "agent guide edit";
                let b = m.body("Agent guide");
                m.agent = Some(b);
            }
        }
    }
    materialize(r, m);
    Applied {
        name,
        expect,
        committed: r.commit(name),
    }
}

fn expected_members(cfg: &SyncConfig, model: &Model) -> BTreeMap<WorkId, (RevisionId, Mapped)> {
    let scanned: Vec<ScannedFile> = model
        .files()
        .into_iter()
        .map(|(path, text)| ScannedFile {
            path,
            oid: "0".repeat(40),
            text,
        })
        .collect();
    map_files(cfg, "cassandra", &scanned)
        .works
        .into_iter()
        .map(|m| {
            (
                m.work.clone(),
                (RevisionId::from_content(&m.work, m.content.as_bytes()), m),
            )
        })
        .collect()
}

fn token_of(content: &str) -> Option<String> {
    let i = content.find("zz")?;
    let rest = &content[i..];
    let end = rest.find('x')?;
    Some(rest[..=end].to_owned())
}

struct History {
    all_revs: BTreeSet<RevisionId>,
    last: Option<(i64, String)>,
    pub_count: i64,
}

fn check(env: &mut Env, cfg: &SyncConfig, model: &Model, h: &mut History, ctx: &str) {
    let src = SourceId::parse("src:cassandra").unwrap();
    let expected = expected_members(cfg, model);
    let actual: BTreeMap<WorkId, RevisionId> = env
        .writer
        .current_members_of_source(&src)
        .unwrap()
        .into_iter()
        .collect();

    // 1. üyelik
    assert_eq!(
        actual.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>(),
        "{ctx}: set of current works differs"
    );
    for (work, (rev, _)) in &expected {
        assert_eq!(
            &actual[work], rev,
            "{ctx}: {work} has the wrong current revision"
        );
    }

    let reader = env.reader();
    for (work, (rev, m)) in &expected {
        let stored = reader
            .revision(rev, &cvm_core::search::Scope::SharedOnly)
            .unwrap()
            .unwrap_or_else(|| panic!("{ctx}: {rev} missing"));
        // 2. içerik + konum + atıf
        assert_eq!(stored.content, m.content, "{ctx}: {work} content");
        let cvm_core::envelope::Locator::Git {
            path,
            section,
            line_start,
            line_end,
            commit,
            ..
        } = &stored.locator
        else {
            panic!()
        };
        assert_eq!(
            (path, section, line_start, line_end),
            (&m.path, &m.section, &m.line_start, &m.line_end),
            "{ctx}: {work} location"
        );
        assert_citation_resolves(&env.remote, &stored.locator, &stored.content);
        env.remote
            .git(&["merge-base", "--is-ancestor", commit, "HEAD"]);
        // 3. aranabilirlik
        let tok = token_of(&m.content).unwrap_or_else(|| panic!("{ctx}: {work} has no token"));
        let found = env.hits(&tok);
        assert!(
            found.contains(&(work.to_string(), m.path.clone())),
            "{ctx}: token {tok} does not find {work}: {found:?}"
        );
        h.all_revs.insert(rev.clone());
    }
    // 4. geçmiş + monotonluk
    for rev in &h.all_revs {
        assert!(
            reader
                .revision(rev, &cvm_core::search::Scope::SharedOnly)
                .unwrap()
                .is_some(),
            "{ctx}: history lost {rev}"
        );
    }
    let count = reader.publication_count().unwrap();
    assert!(
        count >= h.pub_count,
        "{ctx}: publication count went backwards"
    );
    h.pub_count = count;
    if let Some(p) = reader.current_publication().unwrap() {
        if let Some((id, mark)) = &h.last {
            assert!(
                p.id >= *id && p.watermark >= *mark,
                "{ctx}: publication or watermark went backwards"
            );
        }
        h.last = Some((p.id, p.watermark));
    }
    // 5. bütünlük
    drop(reader);
    assert_eq!(
        env.writer.verify().unwrap(),
        Vec::<String>::new(),
        "{ctx}: store integrity"
    );
}

fn run(seed: u64, ops: usize) -> BTreeMap<&'static str, usize> {
    let mut coverage: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut rng = Rng(seed);
    let mut model = Model::default();
    let agent = model.body("Agent guide");
    model.agent = Some(agent);
    for _ in 0..3 {
        let k = (1 + rng.below(12) as u32, WORDS[rng.below(8)].to_string());
        let b = model.body("Hypothesis");
        model.hyp.insert(k, b);
    }
    let b = model.body("ADR");
    model.adr.insert((1, "first".into()), b);
    let tok = model.token();
    model
        .sections
        .push((1, "baseline".into(), format!("result line {tok}")));

    let mut env = Env::new();
    let cfg = env.config(100, 100_000, "shared");
    materialize(&env.remote, &model);
    let first = env.remote.commit("initial");
    let mut snaps: Vec<(String, Model)> = vec![(first, model.clone())];
    let mut symlinks = 0u32;
    let mut h = History {
        all_revs: BTreeSet::new(),
        last: None,
        pub_count: 0,
    };

    let rep = env.engine().run_once(&mut env.writer).unwrap();
    assert_eq!(
        rep.status,
        RunStatus::Published,
        "seed {seed}: initial sync {rep:?}"
    );
    check(
        &mut env,
        &cfg,
        &model,
        &mut h,
        &format!("seed {seed} initial"),
    );

    for step in 1..=ops {
        let op = rng.below(15);
        let before_pubs = env.reader().publication_count().unwrap();
        let applied = apply(op, &mut model, &mut rng, &env.remote, &snaps, &mut symlinks);
        *coverage.entry(applied.name).or_default() += 1;
        snaps.push((applied.committed.clone(), model.clone()));
        env.advance(3600);
        let rep = env.engine().run_once(&mut env.writer).unwrap();
        let ctx = format!("seed {seed} step {step} ({})", applied.name);

        assert!(
            !matches!(rep.status, RunStatus::Failed(_)),
            "{ctx}: {rep:?}"
        );
        match applied.expect {
            Expect::NoChange => {
                assert_eq!(
                    rep.status,
                    RunStatus::NoChange,
                    "{ctx}: a no-op must not publish: {rep:?}"
                );
                assert_eq!(
                    env.reader().publication_count().unwrap(),
                    before_pubs,
                    "{ctx}: no new publication"
                );
            }
            Expect::Rewritten => {
                assert!(rep.history_rewritten, "{ctx}: force push was not detected")
            }
            Expect::Any => {}
        }
        if applied.name == "hostile symlink" {
            assert!(
                rep.rejections.iter().any(|x| x.reason == "symlink"),
                "{ctx}: symlink must be reported"
            );
        }
        check(&mut env, &cfg, &model, &mut h, &ctx);
    }
    eprintln!("seed {seed} coverage: {coverage:?}");
    coverage
}

/// "Hata bulunmadı" yalnızca işlemler gerçekten çeşitliyse bir anlam taşır.
fn assert_diverse(c: &BTreeMap<&'static str, usize>, needs_force_push: bool) {
    assert!(
        c.len() >= 10,
        "only {} distinct operation kinds were exercised: {c:?}",
        c.len()
    );
    for must_have in [
        "add hypothesis",
        "edit hypothesis",
        "rename hypothesis",
        "delete hypothesis",
        "add ADR",
        "edit stage section",
        "CRLF conversion",
        // Sembolik bağ işlemi yalnızca unix'te üretilir; başka yerde `apply` onu zararsız bir düzenlemeyle değiştirir.
        #[cfg(unix)]
        "hostile symlink",
    ] {
        assert!(
            c.get(must_have).copied().unwrap_or(0) >= 1,
            "`{must_have}` never ran: {c:?}"
        );
    }
    if needs_force_push {
        let n: usize = c
            .iter()
            .filter(|(k, _)| k.starts_with("force push"))
            .map(|(_, v)| *v)
            .sum();
        assert!(n >= 1, "no force push was exercised: {c:?}");
    }
}

#[test]
fn random_git_operations_never_break_the_pipeline_invariants_seed_1() {
    let c = run(1, 35);
    assert_diverse(&c, true);
}

#[test]
fn random_git_operations_never_break_the_pipeline_invariants_seed_2() {
    let c = run(20_261_208, 35);
    assert_diverse(&c, true);
}

#[test]
fn random_git_operations_never_break_the_pipeline_invariants_seed_3() {
    let c = run(0xC0FFEE, 35);
    assert_diverse(&c, false);
}
