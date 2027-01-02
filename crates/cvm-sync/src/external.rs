//! Dış kaynakların yapılandırması ve motoru. Kaynak türü, dosyadaki bölümden anlaşılır:
//! `[git]`, `[arxiv]` ya da `[github_release]` (tam olarak biri).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cvm_core::catalog::{CatalogTopic, WatchCatalog};
use cvm_core::ids::SourceId;
use cvm_store::{SourceKind, Writer};
use serde::Deserialize;

use crate::config::{ScheduleConfig, SourceSection, SyncConfig};
use crate::http::{NetTransport, Transport};
use crate::ingest::{SyncEngine, SyncReport};
use crate::pipeline::{Done, Run, RunResult, Runner};
use crate::time::Clock;
use crate::{arxiv, releases, Result, SyncError};

/// Kaynak türüne göre yoklama aralığı varsayılanı (spec: sürümler 4 saat, arXiv 12 saat).
const ARXIV_POLL_SECS: i64 = 12 * 3600;
const RELEASE_POLL_SECS: i64 = 4 * 3600;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArxivSection {
    /// İzleme kataloğu; göreli yol yapılandırma dosyasının klasörüne göredir.
    pub topics_file: PathBuf,
    /// Katalogdan yalnızca bu konular. Boş = hepsi.
    #[serde(default)]
    pub topics: Vec<String>,
    /// İlk taramada kaç gün geriye bakılır.
    #[serde(default = "d_initial_days")]
    pub initial_days: i64,
    /// Ardışık pencerelerin örtüşmesi. Makaleler gönderimden günler sonra görünür olur (hafta sonu, tatil).
    #[serde(default = "d_overlap")]
    pub overlap_hours: i64,
    #[serde(default = "d_page_size")]
    pub page_size: u32,
    /// OAI-PMH mutabakatının aralığı; 0 = kapalı.
    #[serde(default = "d_reconcile")]
    pub reconcile_hours: i64,
    /// Bir mutabakat geçişinin en çok kapsadığı gün (kesinti sonrası parça parça yetişir).
    #[serde(default = "d_reconcile_days")]
    pub reconcile_days: i64,
    #[serde(default = "d_oai_sets")]
    pub oai_sets: Vec<String>,
    #[serde(default = "d_oai_pages")]
    pub oai_max_pages: u32,
    /// Bir mutabakatta en çok kaç makale yeniden okunur.
    #[serde(default = "d_refresh")]
    pub max_refresh: usize,
    /// Saklanan alanlar. Başlık, kimlik, kategori ve tarihler her zaman saklanır.
    #[serde(default = "yes")]
    pub store_abstract: bool,
    #[serde(default = "yes")]
    pub store_authors: bool,
    #[serde(default = "d_item_bytes")]
    pub max_item_bytes: usize,
    #[serde(default = "d_arxiv_bytes")]
    pub max_response_bytes: u64,
    #[serde(default = "d_timeout")]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSection {
    /// `owner/repo`
    pub repo: String,
    /// Verilirse, bu depoyu `release_repos` içinde sayan konular atanır.
    #[serde(default)]
    pub topics_file: Option<PathBuf>,
    /// Anahtarın okunacağı ortam değişkeni (isteğe bağlı; sırlar dosyaya girmez).
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default = "d_release_pages")]
    pub max_pages: u32,
    /// Sürüm notları saklansın mı? Lisansı incelenmemiş depoda `false` yapın: yalnızca üst veri kalır.
    #[serde(default)]
    pub store_notes: bool,
    #[serde(default = "d_item_bytes")]
    pub max_item_bytes: usize,
    #[serde(default = "d_release_bytes")]
    pub max_response_bytes: u64,
    #[serde(default = "d_timeout")]
    pub timeout_secs: u64,
}

fn yes() -> bool {
    true
}
fn d_initial_days() -> i64 {
    7
}
fn d_overlap() -> i64 {
    120
}
fn d_page_size() -> u32 {
    200
}
fn d_reconcile() -> i64 {
    24
}
fn d_reconcile_days() -> i64 {
    2
}
fn d_oai_sets() -> Vec<String> {
    vec!["cs".into(), "stat:stat:ML".into()]
}
fn d_oai_pages() -> u32 {
    12
}
fn d_refresh() -> usize {
    300
}
fn d_item_bytes() -> usize {
    60_000
}
fn d_arxiv_bytes() -> u64 {
    16_000_000
}
fn d_release_bytes() -> u64 {
    8_000_000
}
fn d_timeout() -> u64 {
    60
}
fn d_release_pages() -> u32 {
    5
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExternalFile {
    source: SourceSection,
    arxiv: Option<ArxivSection>,
    github_release: Option<ReleaseSection>,
    #[serde(default)]
    schedule: ScheduleConfig,
}

#[derive(Debug, Clone)]
pub enum Section {
    Arxiv(ArxivSection),
    Release(ReleaseSection),
}

#[derive(Debug, Clone)]
pub struct ExternalConfig {
    pub source: SourceSection,
    pub section: Section,
    pub schedule: ScheduleConfig,
    /// Bu kaynağa düşen konular.
    pub topics: Vec<CatalogTopic>,
}

/// Herhangi bir kaynağın yapılandırması.
#[derive(Debug, Clone)]
pub enum SourceConfig {
    Git(SyncConfig),
    External(ExternalConfig),
}

fn bad<T>(m: impl Into<String>) -> Result<T> {
    Err(SyncError::Config(m.into()))
}

impl SourceConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let base = path.parent().unwrap_or(Path::new("."));
        Self::from_toml(&std::fs::read_to_string(path)?, base)
    }

    pub fn from_toml(text: &str, base: &Path) -> Result<Self> {
        let table: toml::Table =
            toml::from_str(text).map_err(|e| SyncError::Config(e.to_string()))?;
        let has = |k: &str| table.contains_key(k);
        match (has("git"), has("arxiv"), has("github_release")) {
            (true, false, false) => Ok(Self::Git(SyncConfig::from_toml(text)?)),
            (false, true, false) | (false, false, true) => {
                Ok(Self::External(ExternalConfig::from_table(table, base)?))
            }
            _ => bad("exactly one of [git], [arxiv] and [github_release] is required"),
        }
    }

    pub fn source(&self) -> &SourceSection {
        match self {
            Self::Git(c) => &c.source,
            Self::External(c) => &c.source,
        }
    }

    pub fn schedule(&self) -> &ScheduleConfig {
        match self {
            Self::Git(c) => &c.schedule,
            Self::External(c) => &c.schedule,
        }
    }
}

impl ExternalConfig {
    fn from_table(mut table: toml::Table, base: &Path) -> Result<Self> {
        let default_poll = if table.contains_key("arxiv") {
            ARXIV_POLL_SECS
        } else {
            RELEASE_POLL_SECS
        };
        if let toml::Value::Table(s) = table
            .entry("schedule")
            .or_insert(toml::Value::Table(Default::default()))
        {
            s.entry("poll_secs")
                .or_insert(toml::Value::Integer(default_poll));
        }
        let file: ExternalFile = toml::Value::Table(table)
            .try_into()
            .map_err(|e: toml::de::Error| SyncError::Config(e.to_string()))?;
        file.source.source_id()?;
        file.source.visibility()?;
        file.schedule.validate()?;
        let read = |p: &Path| -> Result<WatchCatalog> {
            let path = base.join(p);
            let text = std::fs::read_to_string(&path)
                .map_err(|e| SyncError::Config(format!("topics_file {}: {e}", path.display())))?;
            WatchCatalog::from_json(&text).map_err(SyncError::Config)
        };
        let (section, topics) = match (file.arxiv, file.github_release) {
            (Some(a), None) => {
                a.validate()?;
                // arXiv üst veriyi günde bir yeniler; daha sık sormak sağlayıcıya yüktür.
                if file.schedule.poll_secs < 3600 {
                    return bad("schedule.poll_secs must be at least 3600 for arXiv");
                }
                let all = read(&a.topics_file)?.topics;
                if let Some(t) = a.topics.iter().find(|t| !all.iter().any(|c| c.id == **t)) {
                    return bad(format!("arxiv.topics: `{t}` is not in the catalog"));
                }
                let chosen = all
                    .into_iter()
                    .filter(|t| a.topics.is_empty() || a.topics.contains(&t.id))
                    .collect();
                (Section::Arxiv(a), chosen)
            }
            (None, Some(r)) => {
                r.validate()?;
                if file.schedule.poll_secs < 300 {
                    return bad("schedule.poll_secs must be at least 300 for GitHub releases");
                }
                let topics = match &r.topics_file {
                    Some(p) => read(p)?
                        .topics
                        .into_iter()
                        .filter(|t| {
                            t.release_repos
                                .iter()
                                .any(|x| x.eq_ignore_ascii_case(&r.repo))
                        })
                        .collect(),
                    None => vec![],
                };
                (Section::Release(r), topics)
            }
            _ => return bad("exactly one of [arxiv] and [github_release] is required"),
        };
        Ok(Self {
            source: file.source,
            section,
            schedule: file.schedule,
            topics,
        })
    }
}

fn check_limits(name: &str, item: usize, response: u64, timeout: u64) -> Result<()> {
    if !(1_000..=1_000_000).contains(&item) {
        return bad(format!("{name}.max_item_bytes must be 1000-1000000"));
    }
    if !(10_000..=64_000_000).contains(&response) {
        return bad(format!("{name}.max_response_bytes must be 10000-64000000"));
    }
    if !(5..=300).contains(&timeout) {
        return bad(format!("{name}.timeout_secs must be 5-300"));
    }
    Ok(())
}

impl ArxivSection {
    fn validate(&self) -> Result<()> {
        check_limits(
            "arxiv",
            self.max_item_bytes,
            self.max_response_bytes,
            self.timeout_secs,
        )?;
        for (name, ok) in [
            (
                "initial_days must be 1-90",
                (1..=90).contains(&self.initial_days),
            ),
            (
                "overlap_hours must be 24-720",
                (24..=720).contains(&self.overlap_hours),
            ),
            // Sağlayıcının tek istek sınırı 2000'dir.
            (
                "page_size must be 1-2000",
                (1..=2000).contains(&self.page_size),
            ),
            (
                "reconcile_hours must be 0 or 12-168",
                self.reconcile_hours == 0 || (12..=168).contains(&self.reconcile_hours),
            ),
            (
                "reconcile_days must be 1-30",
                (1..=30).contains(&self.reconcile_days),
            ),
            (
                "oai_max_pages must be 1-100",
                (1..=100).contains(&self.oai_max_pages),
            ),
            (
                "max_refresh must be 1-2000",
                (1..=2000).contains(&self.max_refresh),
            ),
            (
                "oai_sets must be set names such as cs or stat:stat:ML",
                self.oai_sets.len() <= 10
                    && (self.reconcile_hours == 0 || !self.oai_sets.is_empty())
                    && self.oai_sets.iter().all(|s| {
                        !s.is_empty()
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-'))
                    }),
            ),
        ] {
            if !ok {
                return bad(format!("arxiv.{name}"));
            }
        }
        Ok(())
    }
}

impl ReleaseSection {
    fn validate(&self) -> Result<()> {
        check_limits(
            "github_release",
            self.max_item_bytes,
            self.max_response_bytes,
            self.timeout_secs,
        )?;
        let part = |s: &str| {
            !s.is_empty()
                && !s.starts_with('.')
                && s.len() <= 100
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        if !self
            .repo
            .split_once('/')
            .is_some_and(|(o, r)| part(o) && part(r))
        {
            return bad(format!(
                "github_release.repo must be owner/repo (got {})",
                self.repo
            ));
        }
        if !(1..=20).contains(&self.max_pages) {
            return bad("github_release.max_pages must be 1-20");
        }
        Ok(())
    }
}

/// arXiv ya da GitHub Releases kaynağının motoru. Arayüzü [`SyncEngine`] ile aynıdır.
pub struct ExternalEngine {
    cfg: ExternalConfig,
    transport: Arc<dyn Transport>,
    token: Option<String>,
    runner: Runner,
}

impl ExternalEngine {
    pub fn new(
        cfg: ExternalConfig,
        transport: Arc<dyn Transport>,
        clock: Arc<dyn Clock>,
        holder: impl Into<String>,
    ) -> Result<Self> {
        let token = match &cfg.section {
            Section::Release(ReleaseSection {
                token_env: Some(var),
                ..
            }) => {
                let t = std::env::var(var).map_err(|_| {
                    SyncError::Config(format!("environment variable {var} is not set"))
                })?;
                if t.is_empty() || !t.bytes().all(|b| b.is_ascii_graphic()) {
                    return bad(format!("environment variable {var} is not a usable token"));
                }
                Some(t)
            }
            _ => None,
        };
        let runner = Runner {
            source_id: cfg.source.source_id()?,
            kind: match &cfg.section {
                Section::Arxiv(_) => SourceKind::Arxiv,
                Section::Release(_) => SourceKind::GithubRelease,
            },
            display_name: cfg.source.display_name.clone(),
            license: cfg.source.license.clone(),
            attribution: cfg.source.attribution.clone(),
            visibility: cfg.source.visibility()?,
            schedule: cfg.schedule.clone(),
            clock,
            holder: holder.into(),
            before_publish: None,
        };
        Ok(Self {
            cfg,
            transport,
            token,
            runner,
        })
    }

    #[doc(hidden)]
    pub fn with_before_publish_hook(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.runner.before_publish = Some(Box::new(f));
        self
    }

    pub fn source_id(&self) -> &SourceId {
        &self.runner.source_id
    }

    /// Zamanı geldiyse bir koşu yapar. Sağlayıcı "bekle" dediyse süre dolana kadar koşu BAŞLATILMAZ (boş yere
    /// başarısız koşu kaydedilmez).
    pub fn run_if_due(&self, w: &mut Writer) -> Result<Option<SyncReport>> {
        let provider = match &self.cfg.section {
            Section::Arxiv(_) => arxiv::PROVIDER,
            Section::Release(_) => releases::PROVIDER,
        };
        if w.provider_block(provider.name, &self.runner.clock.now())?
            .is_some()
        {
            return Ok(None);
        }
        match self.runner.due(w)? {
            None => Ok(None),
            Some(requested) => self
                .runner
                .run(w, requested, |w, run, rep| self.execute(w, run, rep))
                .map(Some),
        }
    }

    pub fn run_once(&self, w: &mut Writer) -> Result<SyncReport> {
        self.runner
            .run(w, false, |w, run, rep| self.execute(w, run, rep))
    }

    fn execute(&self, w: &mut Writer, run: &Run<'_>, rep: &mut SyncReport) -> RunResult<Done> {
        match &self.cfg.section {
            Section::Arxiv(cfg) => arxiv::Collector {
                cfg,
                topics: &self.cfg.topics,
                transport: self.transport.as_ref(),
            }
            .execute(w, run, rep),
            Section::Release(cfg) => releases::Collector {
                cfg,
                topics: &self.cfg.topics,
                transport: self.transport.as_ref(),
                token: self.token.clone(),
            }
            .execute(w, run, rep),
        }
    }
}

/// Türü ne olursa olsun bir kaynağın motoru (CLI bunu kullanır).
pub enum Engine {
    Git(SyncEngine),
    External(ExternalEngine),
}

impl Engine {
    pub fn new(cfg: SourceConfig, clock: Arc<dyn Clock>, holder: String) -> Result<Self> {
        Ok(match cfg {
            SourceConfig::Git(c) => Self::Git(SyncEngine::new(c, clock, holder)?),
            SourceConfig::External(c) => Self::External(ExternalEngine::new(
                c,
                Arc::new(NetTransport::new()),
                clock,
                holder,
            )?),
        })
    }

    pub fn source_id(&self) -> &SourceId {
        match self {
            Self::Git(e) => e.source_id(),
            Self::External(e) => e.source_id(),
        }
    }

    pub fn run_if_due(&self, w: &mut Writer) -> Result<Option<SyncReport>> {
        match self {
            Self::Git(e) => e.run_if_due(w),
            Self::External(e) => e.run_if_due(w),
        }
    }

    pub fn run_once(&self, w: &mut Writer) -> Result<SyncReport> {
        match self {
            Self::Git(e) => e.run_once(w),
            Self::External(e) => e.run_once(w),
        }
    }
}
