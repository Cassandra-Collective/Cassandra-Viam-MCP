//! Sertleştirilmiş Git erişimi: `git` komut satırı, çıplak (bare) mirror, ÇALIŞMA AĞACI YOK.
//!
//! * Checkout yapılmadığı için checkout hook'ları çalışamaz; ayrıca `core.hooksPath=/dev/null`.
//! * Kullanıcı/sistem yapılandırması okunmaz (`GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_NOSYSTEM=1`).
//! * Submodule'lere girilmez (`--no-recurse-submodules`); `ls-tree` yalnızca ağacı okur.
//! * Gelen nesneler doğrulanır (`transfer.fsckObjects`); yalnızca `https`, `ssh`, `file` protokolleri.
//! * Her komutun zaman aşımı vardır; takılan komut öldürülür.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::{Result, SyncError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    File {
        executable: bool,
    },
    Symlink,
    /// Gitlink (mod 160000): içine ASLA girilmez.
    Submodule,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// UTF-8 olmayan yollar `None`.
    pub path: Option<String>,
    pub raw_path: Vec<u8>,
    pub kind: EntryKind,
    pub oid: String,
    pub size: u64,
}

pub struct GitMirror {
    dir: PathBuf,
    remote: String,
    timeout: Duration,
}

/// Tam (40 haneli, küçük harf) bir Git nesne kimliği mi? Başka bir sistemin yazdığı cursor'lar (ör. M1 fixture
/// aktarıcısının zaman damgası) commit kimliği DEĞİLDİR ve atalık sorgusuna sokulmamalıdır.
pub fn is_commit_id(s: &str) -> bool {
    is_oid(s)
}

fn is_oid(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl GitMirror {
    pub fn new(dir: impl Into<PathBuf>, remote: impl Into<String>, timeout_secs: u64) -> Self {
        Self {
            dir: dir.into(),
            remote: remote.into(),
            timeout: Duration::from_secs(timeout_secs.max(1)),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn base_command(&self) -> Command {
        let mut c = Command::new("git");
        c.arg("--no-pager")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(["-c", "core.fsmonitor=false"])
            .args(["-c", "protocol.version=2"])
            .args(["-c", "transfer.fsckObjects=true"])
            .args(["-c", "fetch.recurseSubmodules=false"])
            .args(["-c", "submodule.recurse=false"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "https:ssh:file")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C");
        // Kimlik doğrulama yalnızca açıkça verilen ortam değişkenleriyle (ör. SSH ajanı) geçer.
        // `SystemRoot` gizli bilgi değildir: o olmadan Windows'ta ağ kütüphanesi (Winsock) açılmaz ve HTTPS getirme
        // "getaddrinfo() thread failed to start" ile başarısız olur.
        for var in ["SSH_AUTH_SOCK", "GIT_SSH_COMMAND", "HOME", "SystemRoot"] {
            if let Some(v) = std::env::var_os(var) {
                c.env(var, v);
            }
        }
        c
    }

    fn git_dir_args(&self) -> [String; 2] {
        [
            "--git-dir".to_owned(),
            self.dir.to_string_lossy().into_owned(),
        ]
    }

    /// Komutu çalıştırır, stdout'u döndürür. `stdin` verilirse yazılır.
    fn run(&self, mut cmd: Command, stdin: Option<Vec<u8>>, what: &str) -> Result<Vec<u8>> {
        cmd.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| SyncError::Git(format!("{what}: cannot start git: {e}")))?;

        let writer = stdin.map(|data| {
            let mut si = child.stdin.take().expect("piped stdin");
            thread::spawn(move || {
                let _ = si.write_all(&data);
            })
        });
        let mut so = child.stdout.take().expect("piped stdout");
        let mut se = child.stderr.take().expect("piped stderr");
        let out_t = thread::spawn(move || {
            let mut v = Vec::new();
            let _ = so.read_to_end(&mut v);
            v
        });
        let err_t = thread::spawn(move || {
            let mut v = Vec::new();
            let _ = se.read_to_end(&mut v);
            v
        });

        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait()? {
                Some(s) => break s,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SyncError::Git(format!(
                        "{what}: timed out after {}s",
                        self.timeout.as_secs()
                    )));
                }
                None => thread::sleep(Duration::from_millis(10)),
            }
        };
        if let Some(w) = writer {
            let _ = w.join();
        }
        let out = out_t.join().unwrap_or_default();
        let err = err_t.join().unwrap_or_default();
        if status.success() {
            Ok(out)
        } else {
            let msg = String::from_utf8_lossy(&err);
            Err(SyncError::Git(format!("{what}: {}", redact(msg.trim()))))
        }
    }

    fn git(&self, args: &[&str], stdin: Option<Vec<u8>>, what: &str) -> Result<Vec<u8>> {
        let mut c = self.base_command();
        c.args(self.git_dir_args()).args(args);
        self.run(c, stdin, what)
    }

    /// Mirror yoksa boş şablonla (hook YOK) oluşturur; sonra ilgili ref'i getirir.
    pub fn fetch(&self, git_ref: &str) -> Result<()> {
        if !self.dir.join("HEAD").exists() {
            if let Some(parent) = self.dir.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut c = self.base_command();
            c.args(["init", "--bare", "--quiet", "--template="])
                .arg(&self.dir);
            self.run(c, None, "git init")?;
        }
        // Adres her seferinde yazılır: yapılandırma değişirse mirror takip eder.
        self.git(
            &["config", "remote.origin.url", &self.remote],
            None,
            "git config",
        )?;
        let spec = format!("+refs/heads/{git_ref}:refs/viam/{git_ref}");
        // `--prune` yok: tek ref getiriyoruz; `--no-tags`: etiket nesneleri gerekmez.
        self.git(
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-recurse-submodules",
                "--force",
                "origin",
                &spec,
            ],
            None,
            "git fetch",
        )?;
        Ok(())
    }

    /// `refs/viam/<ref>` → 40 haneli commit kimliği.
    pub fn resolve(&self, git_ref: &str) -> Result<String> {
        let name = format!("refs/viam/{git_ref}^{{commit}}");
        let out = self.git(
            &["rev-parse", "--verify", "--quiet", &name],
            None,
            "git rev-parse",
        )?;
        let oid = String::from_utf8_lossy(&out).trim().to_owned();
        if is_oid(&oid) {
            Ok(oid)
        } else {
            Err(SyncError::Git(format!(
                "ref {git_ref} did not resolve to a commit"
            )))
        }
    }

    /// `ancestor`, `descendant`'ın atası mı? Nesne mirror'da yoksa `Ok(false)` (geçmiş yeniden yazılmış sayılır).
    pub fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        if !is_oid(ancestor) || !is_oid(descendant) {
            return Err(SyncError::Git("is_ancestor needs full commit ids".into()));
        }
        let mut c = self.base_command();
        c.args(self.git_dir_args())
            .args(["merge-base", "--is-ancestor", ancestor, descendant]);
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status = c
            .status()
            .map_err(|e| SyncError::Git(format!("git merge-base: {e}")))?;
        match status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Ok(false), // bilinmeyen nesne vb. → ata olarak doğrulanamadı
        }
    }

    /// Commit'in değişmez ağacındaki tüm blob/symlink/gitlink girdileri.
    pub fn list_tree(&self, commit: &str) -> Result<Vec<TreeEntry>> {
        if !is_oid(commit) {
            return Err(SyncError::Git("list_tree needs a full commit id".into()));
        }
        let out = self.git(
            &["ls-tree", "-r", "-z", "--long", commit],
            None,
            "git ls-tree",
        )?;
        let mut entries = Vec::new();
        for rec in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            // "<mode> SP <type> SP <oid> SP+ <size> TAB <path>"
            let tab = rec
                .iter()
                .position(|b| *b == b'\t')
                .ok_or_else(|| SyncError::Git("unexpected ls-tree record".into()))?;
            let meta = String::from_utf8_lossy(&rec[..tab]).into_owned();
            let raw_path = rec[tab + 1..].to_vec();
            let mut parts = meta.split_whitespace();
            let (mode, _ty, oid, size) = (parts.next(), parts.next(), parts.next(), parts.next());
            let (Some(mode), Some(oid), Some(size)) = (mode, oid, size) else {
                return Err(SyncError::Git(format!("unexpected ls-tree record: {meta}")));
            };
            let kind = match mode {
                "100644" | "100664" => EntryKind::File { executable: false },
                "100755" => EntryKind::File { executable: true },
                "120000" => EntryKind::Symlink,
                "160000" => EntryKind::Submodule,
                _ => EntryKind::Other,
            };
            entries.push(TreeEntry {
                path: String::from_utf8(raw_path.clone()).ok(),
                raw_path,
                kind,
                oid: oid.to_owned(),
                size: size.parse().unwrap_or(0), // gitlink için "-"
            });
        }
        Ok(entries)
    }

    /// Birden çok blob'u TEK süreçle okur (`cat-file --batch`). Sıra girdiyle aynıdır.
    pub fn read_blobs(&self, oids: &[String]) -> Result<Vec<Vec<u8>>> {
        if oids.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(bad) = oids.iter().find(|o| !is_oid(o)) {
            return Err(SyncError::Git(format!("not an object id: {bad}")));
        }
        let mut input = Vec::new();
        for o in oids {
            input.extend_from_slice(o.as_bytes());
            input.push(b'\n');
        }
        let out = self.git(&["cat-file", "--batch"], Some(input), "git cat-file")?;
        let mut pos = 0usize;
        let mut blobs = Vec::with_capacity(oids.len());
        for expected in oids {
            let nl = out[pos..]
                .iter()
                .position(|b| *b == b'\n')
                .ok_or_else(|| SyncError::Git("truncated cat-file output".into()))?;
            let header = String::from_utf8_lossy(&out[pos..pos + nl]).into_owned();
            let mut p = header.split(' ');
            let (oid, ty, size) = (p.next(), p.next(), p.next());
            if oid != Some(expected.as_str()) || ty != Some("blob") {
                return Err(SyncError::Git(format!(
                    "unexpected cat-file header `{header}` for {expected}"
                )));
            }
            let size: usize = size
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| SyncError::Git("bad blob size".into()))?;
            let start = pos + nl + 1;
            let end = start + size;
            if out.len() < end {
                return Err(SyncError::Git("truncated blob".into()));
            }
            blobs.push(out[start..end].to_vec());
            pos = end + 1; // blob'dan sonraki LF
        }
        Ok(blobs)
    }

    /// `path`'i en son değiştiren commit'in zamanı (Unix saniyesi). Geçmişte yoksa `None`.
    pub fn last_change_time(&self, commit: &str, path: &str) -> Result<Option<i64>> {
        let out = self.git(
            &["log", "-1", "--format=%ct", commit, "--", path],
            None,
            "git log",
        )?;
        Ok(String::from_utf8_lossy(&out).trim().parse().ok())
    }
}

/// Hata iletilerinden URL içindeki kimlik bilgilerini (`https://user:token@host`) siler.
pub fn redact(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(i) = rest.find("://") {
        out.push_str(&rest[..i + 3]);
        let after = &rest[i + 3..];
        let end = after
            .find(|c: char| c.is_whitespace() || c == '/' || c == '\'' || c == '"')
            .unwrap_or(after.len());
        let authority = &after[..end];
        match authority.rfind('@') {
            Some(at) => out.push_str(&authority[at + 1..]),
            None => out.push_str(authority),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_removed_from_error_messages() {
        assert_eq!(
            redact("fatal: unable to access 'https://x-access-token:ghp_SECRET@github.com/o/r.git/': 403"),
            "fatal: unable to access 'https://github.com/o/r.git/': 403"
        );
        assert_eq!(redact("no urls here"), "no urls here");
        assert_eq!(
            redact("ssh://git@host/o/r and https://h/p"),
            "ssh://host/o/r and https://h/p"
        );
    }

    #[test]
    fn oid_shape_check() {
        assert!(is_oid(&"a".repeat(40)));
        assert!(!is_oid(&"A".repeat(40)));
        assert!(!is_oid("abc"));
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn git_keeps_the_one_variable_windows_networking_needs() {
        let cmd = GitMirror::new("m", "r", 1).base_command();
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k.eq_ignore_ascii_case("SystemRoot") && v.is_some()));
    }
}
