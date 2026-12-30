//! Bir commit'in değişmez ağacını yol politikasıyla tarar. İçerik ancak politikayı geçen dosyalar için okunur.

use cvm_core::policy::{Deny, PathPolicy};

use crate::git::{EntryKind, GitMirror};
use crate::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    pub path: String,
    pub oid: String,
    /// Satır sonları LF'e normalize edilmiştir (autocrlf farkı sahte revision üretmesin).
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct Scan {
    pub files: Vec<ScannedFile>,
    /// Kapsam İÇİNDE olup reddedilenler (symlink, submodule, aşırı büyük, UTF-8 değil...).
    pub rejections: Vec<Rejection>,
    /// Kapsam dışı ya da izinli olmayan uzantılı yollar (sessizce atlanır, sayılır).
    pub skipped: usize,
    /// Politikayı geçen toplam dosya (sınır uygulanmadan önce).
    pub in_scope_total: usize,
    /// `max_files` aşıldı: yalnızca ilk `max_files` dosya (yola göre sıralı) okundu.
    pub truncated: bool,
}

fn in_scope_prefix(policy: &PathPolicy, path: &str) -> bool {
    policy.rules.iter().any(|r| path.starts_with(&r.prefix))
}

pub fn scan_commit(
    mirror: &GitMirror,
    commit: &str,
    policy: &PathPolicy,
    max_files: usize,
) -> Result<Scan> {
    let mut entries = mirror.list_tree(commit)?;
    entries.sort_by(|a, b| a.raw_path.cmp(&b.raw_path));

    let mut scan = Scan::default();
    let mut accepted: Vec<(String, String)> = Vec::new(); // (path, oid)

    for e in entries {
        let Some(path) = e.path.clone() else {
            // UTF-8 olmayan yol: bir kural önekiyle başlıyorsa kapsam içi sayılır ve reddedilir.
            let lossy = String::from_utf8_lossy(&e.raw_path).into_owned();
            if policy
                .rules
                .iter()
                .any(|r| e.raw_path.starts_with(r.prefix.as_bytes()))
            {
                scan.rejections.push(Rejection {
                    path: lossy,
                    reason: "path is not valid UTF-8".into(),
                });
            } else {
                scan.skipped += 1;
            }
            continue;
        };
        if !in_scope_prefix(policy, &path) {
            scan.skipped += 1;
            continue;
        }
        match e.kind {
            EntryKind::Submodule => {
                scan.rejections.push(Rejection {
                    path,
                    reason: "submodule (gitlink) is never traversed".into(),
                });
                continue;
            }
            EntryKind::Other => {
                scan.rejections.push(Rejection {
                    path,
                    reason: "unsupported tree entry".into(),
                });
                continue;
            }
            _ => {}
        }
        let is_symlink = e.kind == EntryKind::Symlink;
        match policy.resolve(&path, e.size, is_symlink) {
            Ok(_) => {
                scan.in_scope_total += 1;
                accepted.push((path, e.oid));
            }
            Err(Deny::Extension) | Err(Deny::OutOfScope) => scan.skipped += 1,
            Err(Deny::Symlink) => scan.rejections.push(Rejection {
                path,
                reason: "symlink".into(),
            }),
            Err(Deny::TooLarge) => scan.rejections.push(Rejection {
                path,
                reason: format!("too large ({} bytes, limit {})", e.size, policy.max_bytes),
            }),
            Err(Deny::DotGit) => scan.rejections.push(Rejection {
                path,
                reason: "path contains .git".into(),
            }),
            Err(Deny::Empty) | Err(Deny::Absolute) | Err(Deny::Malformed) => {
                scan.rejections.push(Rejection {
                    path,
                    reason: "malformed path".into(),
                })
            }
        }
    }

    if accepted.len() > max_files {
        scan.truncated = true;
        accepted.truncate(max_files);
    }

    let oids: Vec<String> = accepted.iter().map(|(_, o)| o.clone()).collect();
    let blobs = mirror.read_blobs(&oids)?;
    for ((path, oid), bytes) in accepted.into_iter().zip(blobs) {
        if bytes.contains(&0) {
            scan.rejections.push(Rejection {
                path,
                reason: "binary content (NUL byte)".into(),
            });
            continue;
        }
        match String::from_utf8(bytes) {
            Ok(text) => scan.files.push(ScannedFile {
                path,
                oid,
                text: text.replace("\r\n", "\n"),
            }),
            Err(_) => scan.rejections.push(Rejection {
                path,
                reason: "content is not valid UTF-8".into(),
            }),
        }
    }
    Ok(scan)
}
