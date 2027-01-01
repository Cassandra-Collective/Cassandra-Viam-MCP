#![allow(dead_code)]
//! Test altyapısı: gerçek `git` ile geçici uzak depolar, elle yönetilen saat, hazır motor.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use cvm_core::envelope::Locator;
use cvm_core::search::Scope;
use cvm_store::{Reader, Writer};
use cvm_sync::time::{Clock, ManualClock};
use cvm_sync::{SyncConfig, SyncEngine};

pub const T0: &str = "2026-11-08T10:00:00Z";

/// Gerçek bir Git deposu (uzak olarak kullanılır). Her commit saati 1 saat ilerler → belirlenimci.
pub struct Remote {
    pub dir: tempfile::TempDir,
    seq: Cell<i64>,
}

impl Remote {
    pub fn new() -> Self {
        let r = Remote {
            dir: tempfile::tempdir().unwrap(),
            seq: Cell::new(0),
        };
        r.git(&["init", "-q", "-b", "main"]);
        r
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn git(&self, args: &[&str]) -> String {
        let date = format!("{} +0000", 1_793_000_000 + self.seq.get() * 3600);
        let out = Command::new("git")
            .current_dir(self.path())
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    pub fn write(&self, rel: &str, content: &str) {
        self.write_bytes(rel, content.as_bytes());
    }

    pub fn write_bytes(&self, rel: &str, bytes: &[u8]) {
        let p = self.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    pub fn remove(&self, rel: &str) {
        self.git(&["rm", "-q", rel]);
    }

    pub fn mv(&self, from: &str, to: &str) {
        std::fs::create_dir_all(self.path().join(to).parent().unwrap()).unwrap();
        self.git(&["mv", from, to]);
    }

    #[cfg(unix)]
    pub fn symlink(&self, rel: &str, target: &str) {
        let p = self.path().join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, p).unwrap();
    }

    /// Gerçek submodule kurmadan bir gitlink (mod 160000) girdisi ekler.
    pub fn gitlink(&self, rel: &str) {
        let oid = self.head();
        self.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{oid},{rel}"),
        ]);
    }

    pub fn commit(&self, msg: &str) -> String {
        self.seq.set(self.seq.get() + 1);
        self.git(&["add", "--ignore-removal", "."]);
        self.git(&["commit", "-q", "--allow-empty", "-m", msg]);
        self.head()
    }

    pub fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// `commit:path` içeriği (LF'e normalize).
    pub fn show(&self, commit: &str, path: &str) -> String {
        self.git(&["show", &format!("{commit}:{path}")])
            .replace("\r\n", "\n")
    }
}

/// Atıf gerçekten çözülüyor mu? Locator'daki commit + yol (+ satır aralığı), saklanan içerikle birebir aynı metni vermeli.
pub fn assert_citation_resolves(remote: &Remote, loc: &Locator, stored_content: &str) {
    let Locator::Git {
        commit,
        path,
        line_start,
        line_end,
        ..
    } = loc
    else {
        panic!("not a git locator")
    };
    let file = remote.show(commit, path);
    let resolved = match (line_start, line_end) {
        (Some(a), Some(b)) => file
            .split('\n')
            .skip(*a as usize - 1)
            .take((*b - *a + 1) as usize)
            .collect::<Vec<_>>()
            .join("\n"),
        _ => file,
    };
    assert_eq!(
        resolved.trim_end(),
        stored_content.trim_end(),
        "locator {loc:?} does not resolve to the stored content"
    );
}

pub fn path_of(l: &Locator) -> String {
    match l {
        Locator::Git { path, .. } => path.clone(),
        _ => panic!("not a git locator"),
    }
}

pub fn commit_of(l: &Locator) -> String {
    match l {
        Locator::Git { commit, .. } => commit.clone(),
        _ => panic!("not a git locator"),
    }
}

/// TOML dizgesine güvenle gömülebilen yol. Windows'taki `\` TOML'da kaçış karakteridir; Git `/` ile de çalışır.
pub fn toml_path(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// Cassandra'ya benzeyen izinli düzen.
pub fn config_toml(
    remote: &Path,
    mirror: &Path,
    max_files: usize,
    max_bytes: u64,
    scope: &str,
) -> String {
    let scope_line = if scope == "shared" {
        "scope = \"shared\"".to_owned()
    } else {
        format!("scope = \"project\"\nproject = \"{scope}\"")
    };
    format!(
        r###"
[source]
id = "src:cassandra"
display_name = "Cassandra (test)"
license = "internal-only"
attribution = "Test"
{scope_line}

[git]
repo = "Cassandra-Collective/CASSANDRA"
remote = "{remote}"
git_ref = "main"
mirror_dir = "{mirror}"
max_files = {max_files}
command_timeout_secs = 30

[schedule]
poll_secs = 1800
jitter_percent = 10
backoff_base_secs = 60
backoff_cap_secs = 3600
lease_ttl_secs = 900

[policy]
max_bytes = {max_bytes}
[[policy.rules]]
prefix = "AGENT.md"
extensions = ["md"]
attribution = "Test"
license = "internal-only"
[[policy.rules]]
prefix = "docs/hypotheses/"
extensions = ["md"]
attribution = "Test"
license = "internal-only"
[[policy.rules]]
prefix = "docs/decisions/"
extensions = ["md"]
attribution = "Test"
license = "internal-only"
[[policy.rules]]
prefix = "experiments/tiny_language_lab/RESULTS.md"
extensions = ["md"]
attribution = "Test"
license = "internal-only"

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
exclude_suffixes = [".codex-draft.md"]

[[mapping]]
type = "numbered_files"
dir = "docs/decisions/"
digits = 4
work_prefix = "adr"
work_kind = "adr"
exclude_suffixes = [".codex-draft.md"]

[[mapping]]
type = "heading_sections"
path = "experiments/tiny_language_lab/RESULTS.md"
heading_prefix = "## Stage "
work_prefix = "stage"
work_kind = "stage"
"###,
        remote = toml_path(remote),
        mirror = toml_path(mirror),
    )
}

pub const RESULTS_V1: &str = "# Results\n\nIntro.\n\n## Stage 61 - baseline\nbaseline numbers\n\n## Stage 62 - H027 Context-Utilization Probe\nprobe outcome text\n";

/// Çekirdek (R1) senaryo deposu: hipotez + ADR + stage bölümleri + kapsam dışı dosyalar.
pub fn seed_cassandra_like(r: &Remote) -> String {
    r.write("AGENT.md", "# Agent guide\n\nHow agents work here.\n");
    r.write(
        "docs/hypotheses/027-context-utilization.md",
        "# Hypothesis 027\n\nContext utilization and coherence. See Stage 62 and ADR 0019.\n",
    );
    r.write(
        "docs/decisions/0019-window-limit.md",
        "# ADR 0019\n\nCoherence is a window limit; adopt the longer context arm.\n",
    );
    r.write("experiments/tiny_language_lab/RESULTS.md", RESULTS_V1);
    r.write("src/main.rs", "fn main() {}\n");
    r.write("docs/other.md", "# not in scope\n");
    r.commit("seed")
}

pub struct Env {
    pub remote: Remote,
    pub dir: tempfile::TempDir,
    pub clock: Arc<ManualClock>,
    pub writer: Writer,
    pub db_path: PathBuf,
}

impl Env {
    pub fn new() -> Self {
        Self::with(|_| {})
    }

    pub fn with(seed: impl FnOnce(&Remote)) -> Self {
        let remote = Remote::new();
        seed(&remote);
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("viam.db");
        let writer = Writer::open(&db_path).unwrap();
        Env {
            remote,
            dir,
            clock: Arc::new(ManualClock::new(T0)),
            writer,
            db_path,
        }
    }

    pub fn mirror_dir(&self) -> PathBuf {
        self.dir.path().join("mirror.git")
    }

    pub fn config(&self, max_files: usize, max_bytes: u64, scope: &str) -> SyncConfig {
        SyncConfig::from_toml(&config_toml(
            self.remote.path(),
            &self.mirror_dir(),
            max_files,
            max_bytes,
            scope,
        ))
        .unwrap()
    }

    pub fn engine(&self) -> SyncEngine {
        self.engine_with(self.config(100, 100_000, "shared"), "worker-1")
    }

    pub fn engine_with(&self, cfg: SyncConfig, holder: &str) -> SyncEngine {
        SyncEngine::new(cfg, self.clock.clone() as Arc<dyn Clock>, holder).unwrap()
    }

    pub fn reader(&self) -> Reader {
        Reader::open(&self.db_path).unwrap()
    }

    /// Güncel yayında arama: (work, yol) listesi.
    pub fn hits(&self, query: &str) -> Vec<(String, String)> {
        let r = self.reader();
        let Some(p) = r.current_publication().unwrap() else {
            return vec![];
        };
        r.search(p.id, &Scope::SharedOnly, query, 20)
            .unwrap()
            .into_iter()
            .map(|h| (h.revision.work_id.to_string(), path_of(&h.revision.locator)))
            .collect()
    }

    pub fn advance(&self, secs: i64) {
        self.clock.advance(secs);
    }

    pub fn notes_of_last_run(&self) -> Option<String> {
        self.writer
            .raw()
            .query_row(
                "SELECT notes FROM sync_run ORDER BY sync_run_id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    pub fn run_outcomes(&self) -> Vec<String> {
        let mut st = self
            .writer
            .raw()
            .prepare("SELECT outcome FROM sync_run ORDER BY sync_run_id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|x| x.unwrap())
            .collect()
    }
}
