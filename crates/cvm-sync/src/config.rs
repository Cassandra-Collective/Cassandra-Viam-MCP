//! Kaynak yapılandırması (TOML). Örnek: `config/cassandra.example.toml`.

use std::path::PathBuf;

use cvm_core::envelope::{Visibility, WorkKind};
use cvm_core::ids::SourceId;
use cvm_core::policy::PathPolicy;
use serde::Deserialize;

use crate::{Result, SyncError};

#[derive(Debug, Clone, Deserialize)]
pub struct SyncConfig {
    pub source: SourceSection,
    pub git: GitSection,
    #[serde(default)]
    pub schedule: ScheduleConfig,
    pub policy: PathPolicy,
    #[serde(default)]
    pub mapping: Vec<MappingRule>,
    /// Çakışan work kimliklerini sahibin kararıyla sabitler (yol → slug).
    #[serde(default)]
    pub overrides: Vec<IdOverride>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SourceSection {
    pub id: String,
    pub display_name: String,
    pub license: String,
    pub attribution: String,
    /// `shared` ya da `project`.
    #[serde(default = "default_scope")]
    pub scope: String,
    pub project: Option<String>,
}

fn default_scope() -> String {
    "shared".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitSection {
    /// `owner/repo` (locator'a yazılır).
    pub repo: String,
    /// Getirme adresi. Gizli bilgi (token) içeriyorsa `remote_env` kullanın.
    pub remote: String,
    /// Doluysa `remote` yerine bu ortam değişkeninin değeri kullanılır (sırlar dosyaya girmez).
    pub remote_env: Option<String>,
    #[serde(default = "default_ref")]
    pub git_ref: String,
    pub mirror_dir: PathBuf,
    /// Taranan (izinli) dosya sayısı üst sınırı; aşılırsa koşu `partial` olur.
    #[serde(default = "default_max_files")]
    pub max_files: usize,
    #[serde(default = "default_timeout")]
    pub command_timeout_secs: u64,
}

fn default_ref() -> String {
    "main".into()
}
fn default_max_files() -> usize {
    2000
}
fn default_timeout() -> u64 {
    120
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ScheduleConfig {
    /// Yedek yoklama aralığı (spec: Git için 30 dk).
    pub poll_secs: u64,
    pub jitter_percent: u64,
    pub backoff_base_secs: u64,
    pub backoff_cap_secs: u64,
    pub lease_ttl_secs: u64,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            poll_secs: 1800,
            jitter_percent: 10,
            backoff_base_secs: 60,
            backoff_cap_secs: 3600,
            lease_ttl_secs: 900,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MappingRule {
    /// `dir/NNN-ad.md` → `<work_prefix>-NNN`
    NumberedFiles {
        dir: String,
        digits: usize,
        work_prefix: String,
        work_kind: WorkKind,
        #[serde(default)]
        exclude_suffixes: Vec<String>,
    },
    /// Tek dosya = tek work.
    SingleFile {
        path: String,
        work_slug: String,
        work_kind: WorkKind,
    },
    /// Bir dosyanın `heading_prefix` ile başlayan her H2 bölümü ayrı bir work: `<work_prefix>-<jeton>`
    HeadingSections {
        path: String,
        heading_prefix: String,
        work_prefix: String,
        work_kind: WorkKind,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct IdOverride {
    pub path: String,
    pub work_slug: String,
}

impl ScheduleConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        let bad = |m: String| Err(SyncError::Config(m));
        let s = self;
        if s.poll_secs < 60 {
            return bad("schedule.poll_secs must be at least 60".into());
        }
        if s.jitter_percent > 50 {
            return bad("schedule.jitter_percent must be at most 50".into());
        }
        if s.backoff_base_secs == 0 || s.backoff_cap_secs < s.backoff_base_secs {
            return bad("schedule.backoff_cap_secs must be >= backoff_base_secs > 0".into());
        }
        if s.lease_ttl_secs < 60 {
            return bad("schedule.lease_ttl_secs must be at least 60".into());
        }
        Ok(())
    }
}

impl SourceSection {
    pub fn source_id(&self) -> Result<SourceId> {
        SourceId::parse(&self.id).map_err(|e| SyncError::Config(format!("source.id: {e}")))
    }

    pub fn visibility(&self) -> Result<Visibility> {
        match (self.scope.as_str(), &self.project) {
            ("shared", None) => Ok(Visibility::Shared),
            ("project", Some(p)) if !p.is_empty() => Ok(Visibility::Project(p.clone())),
            ("shared", Some(_)) => Err(SyncError::Config(
                "source.project is only valid with scope = \"project\"".into(),
            )),
            ("project", _) => Err(SyncError::Config(
                "scope = \"project\" requires source.project".into(),
            )),
            (other, _) => Err(SyncError::Config(format!(
                "source.scope must be shared or project (got {other})"
            ))),
        }
    }
}

impl SyncConfig {
    pub fn from_toml(text: &str) -> Result<Self> {
        let cfg: SyncConfig = toml::from_str(text).map_err(|e| SyncError::Config(e.to_string()))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &std::path::Path) -> Result<Self> {
        Self::from_toml(&std::fs::read_to_string(path)?)
    }

    pub fn source_id(&self) -> Result<SourceId> {
        self.source.source_id()
    }

    pub fn visibility(&self) -> Result<Visibility> {
        self.source.visibility()
    }

    /// Getirme adresi: `remote_env` doluysa ortamdan okunur.
    pub fn remote_url(&self) -> Result<String> {
        match &self.git.remote_env {
            Some(var) => std::env::var(var)
                .map_err(|_| SyncError::Config(format!("environment variable {var} is not set"))),
            None => Ok(self.git.remote.clone()),
        }
    }

    fn validate(&self) -> Result<()> {
        let bad = |m: String| Err(SyncError::Config(m));
        self.source_id()?;
        self.visibility()?;
        let (owner, repo) = match self.git.repo.split_once('/') {
            Some(p) => p,
            None => {
                return bad(format!(
                    "git.repo must be owner/repo (got {})",
                    self.git.repo
                ))
            }
        };
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return bad(format!(
                "git.repo must be owner/repo (got {})",
                self.git.repo
            ));
        }
        if self.git.git_ref.is_empty()
            || self.git.git_ref.starts_with('-')
            || self.git.git_ref.contains("..")
        {
            return bad(format!(
                "git.git_ref `{}` is not a safe ref name",
                self.git.git_ref
            ));
        }
        if self.git.max_files == 0 {
            return bad("git.max_files must be positive".into());
        }
        self.schedule.validate()?;
        if self.policy.rules.is_empty() {
            return bad("policy needs at least one rule".into());
        }
        if self.mapping.is_empty() {
            return bad("at least one [[mapping]] rule is required".into());
        }
        // Her eşleme kuralı, yol politikasının izin verdiği bir alanı hedeflemeli; aksi halde sessizce hiçbir şey üretmez.
        for rule in &self.mapping {
            let (target, is_dir) = match rule {
                MappingRule::NumberedFiles {
                    dir,
                    digits,
                    work_prefix,
                    ..
                } => {
                    if *digits == 0 || *digits > 8 {
                        return bad(format!("mapping for {dir}: digits must be 1..=8"));
                    }
                    check_slug_part(work_prefix)?;
                    (dir.as_str(), true)
                }
                MappingRule::SingleFile {
                    path, work_slug, ..
                } => {
                    check_slug_part(work_slug)?;
                    (path.as_str(), false)
                }
                MappingRule::HeadingSections {
                    path,
                    heading_prefix,
                    work_prefix,
                    ..
                } => {
                    if !heading_prefix.starts_with("## ") {
                        return bad(format!(
                            "mapping for {path}: heading_prefix must start with \"## \""
                        ));
                    }
                    check_slug_part(work_prefix)?;
                    (path.as_str(), false)
                }
            };
            let probe = if is_dir {
                format!("{target}probe.md")
            } else {
                target.to_owned()
            };
            if self.policy.resolve(&probe, 1, false).is_err() {
                return bad(format!(
                    "mapping target `{target}` is not allowed by [policy]"
                ));
            }
        }
        for o in &self.overrides {
            check_slug_part(&o.work_slug)?;
        }
        Ok(())
    }
}

fn check_slug_part(s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 48
        && s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(SyncError::Config(format!(
            "`{s}` is not a valid work slug (lowercase letters, digits, . _ -)"
        )))
    }
}
