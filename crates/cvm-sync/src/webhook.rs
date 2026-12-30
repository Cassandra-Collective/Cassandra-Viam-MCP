//! İmzalı GitHub webhook kapısı. HTTP dinleyicisi M7'dedir (TLS, kimlik); burada yalnızca karar mantığı var:
//! imza doğrulanır → olay türü ve hedef kontrol edilir → YALNIZCA onaylı bir kaynak için senkronizasyon istenir.
//! Webhook bir hızlandırıcıdır, doğruluk kaynağı değildir: kaybolursa yedek yoklama aynı sonucu üretir.

use cvm_core::ids::SourceId;
use sha2::{Digest, Sha256};

use crate::config::SyncConfig;
use crate::Result;

const MAX_BODY: usize = 1024 * 1024;

pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner);
    outer.finalize().into()
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Sabit zamanlı karşılaştırma.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `X-Hub-Signature-256: sha256=<hex>` başlığını doğrular.
pub fn verify_signature(secret: &[u8], body: &[u8], header: &str) -> bool {
    let Some(hex) = header.strip_prefix("sha256=") else {
        return false;
    };
    let Some(given) = hex_decode(hex) else {
        return false;
    };
    ct_eq(&hmac_sha256(secret, body), &given)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approved {
    /// `owner/repo`, küçük harf.
    pub repo: String,
    pub git_ref: String,
    pub source: SourceId,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WebhookError {
    #[error("missing signature header")]
    MissingSignature,
    #[error("signature does not match")]
    BadSignature,
    #[error("payload rejected: {0}")]
    BadPayload(String),
    #[error("repository is not an approved source")]
    NotApproved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookOutcome {
    /// Bu kaynak için senkronizasyon iste.
    Enqueue { source: SourceId, reason: String },
    /// Geçerli ama işlem gerektirmeyen olay (ping, izlenmeyen dal, silinen dal...).
    Ignored(&'static str),
}

pub struct WebhookGate {
    secret: Vec<u8>,
    approved: Vec<Approved>,
}

impl WebhookGate {
    pub fn new(secret: impl Into<Vec<u8>>, approved: Vec<Approved>) -> Self {
        Self {
            secret: secret.into(),
            approved,
        }
    }

    /// Yapılandırmadaki tek kaynağı onaylı liste yapar.
    pub fn from_config(secret: impl Into<Vec<u8>>, cfg: &SyncConfig) -> Result<Self> {
        Ok(Self::new(
            secret,
            vec![Approved {
                repo: cfg.git.repo.to_lowercase(),
                git_ref: cfg.git.git_ref.clone(),
                source: cfg.source_id()?,
            }],
        ))
    }

    /// `event`: `X-GitHub-Event` başlığı. İmza HER ŞEYDEN ÖNCE doğrulanır; gövde ancak sonra ayrıştırılır.
    pub fn handle(
        &self,
        event: &str,
        signature: Option<&str>,
        body: &[u8],
    ) -> std::result::Result<WebhookOutcome, WebhookError> {
        let sig = signature.ok_or(WebhookError::MissingSignature)?;
        if !verify_signature(&self.secret, body, sig) {
            return Err(WebhookError::BadSignature);
        }
        if body.len() > MAX_BODY {
            return Err(WebhookError::BadPayload("body too large".into()));
        }
        match event {
            "ping" => return Ok(WebhookOutcome::Ignored("ping")),
            "push" => {}
            _ => return Ok(WebhookOutcome::Ignored("unsupported event")),
        }
        let v: serde_json::Value =
            serde_json::from_slice(body).map_err(|e| WebhookError::BadPayload(e.to_string()))?;
        let repo = v["repository"]["full_name"]
            .as_str()
            .ok_or_else(|| WebhookError::BadPayload("repository.full_name missing".into()))?
            .to_lowercase();
        let git_ref = v["ref"]
            .as_str()
            .ok_or_else(|| WebhookError::BadPayload("ref missing".into()))?;

        let candidates: Vec<&Approved> = self.approved.iter().filter(|a| a.repo == repo).collect();
        if candidates.is_empty() {
            return Err(WebhookError::NotApproved);
        }
        let Some(hit) = candidates
            .into_iter()
            .find(|a| git_ref == format!("refs/heads/{}", a.git_ref))
        else {
            return Ok(WebhookOutcome::Ignored("ref is not tracked"));
        };
        if v["deleted"].as_bool() == Some(true) {
            return Ok(WebhookOutcome::Ignored("branch deleted"));
        }
        let after = v["after"].as_str().unwrap_or("");
        let short: String = after.chars().take(12).collect();
        Ok(WebhookOutcome::Enqueue {
            source: hit.source.clone(),
            reason: format!("webhook push {short}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn hmac_matches_rfc_4231_vectors() {
        // Test Case 1
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // Test Case 2
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test Case 6: anahtar blok boyutundan uzun (131 bayt)
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn signature_header_parsing_is_strict() {
        let good = format!("sha256={}", hex(&hmac_sha256(b"k", b"body")));
        assert!(verify_signature(b"k", b"body", &good));
        assert!(!verify_signature(b"k", b"body!", &good), "tampered body");
        assert!(!verify_signature(b"other", b"body", &good), "wrong secret");
        assert!(
            !verify_signature(b"k", b"body", &good.replace("sha256=", "sha1=")),
            "wrong scheme"
        );
        assert!(!verify_signature(b"k", b"body", "sha256=zz"), "not hex");
        assert!(!verify_signature(b"k", b"body", "sha256=abc"), "odd length");
        assert!(!verify_signature(b"k", b"body", "sha256="), "empty");
        assert!(
            !verify_signature(b"k", b"body", &good[..good.len() - 2]),
            "truncated"
        );
    }

    fn gate() -> WebhookGate {
        WebhookGate::new(
            b"s3cret".to_vec(),
            vec![Approved {
                repo: "cassandra-collective/cassandra".into(),
                git_ref: "main".into(),
                source: SourceId::parse("src:cassandra").unwrap(),
            }],
        )
    }
    fn sign(body: &[u8]) -> String {
        format!("sha256={}", hex(&hmac_sha256(b"s3cret", body)))
    }
    fn push(repo: &str, git_ref: &str) -> Vec<u8> {
        format!(r#"{{"ref":"{git_ref}","after":"0123456789abcdef0123","repository":{{"full_name":"{repo}"}}}}"#).into_bytes()
    }

    #[test]
    fn an_approved_push_enqueues_exactly_the_configured_source() {
        let body = push("Cassandra-Collective/CASSANDRA", "refs/heads/main");
        let out = gate().handle("push", Some(&sign(&body)), &body).unwrap();
        assert_eq!(
            out,
            WebhookOutcome::Enqueue {
                source: SourceId::parse("src:cassandra").unwrap(),
                reason: "webhook push 0123456789ab".into()
            }
        );
    }

    #[test]
    fn everything_unsigned_or_forged_is_refused_before_parsing() {
        let body = push("cassandra-collective/cassandra", "refs/heads/main");
        assert_eq!(
            gate().handle("push", None, &body),
            Err(WebhookError::MissingSignature)
        );
        assert_eq!(
            gate().handle("push", Some("sha256=00"), &body),
            Err(WebhookError::BadSignature)
        );
        // imza geçerli olmadıkça bozuk JSON bile "payload" hatası vermez: bilgi sızdırılmaz
        assert_eq!(
            gate().handle("push", Some("sha256=00"), b"not json"),
            Err(WebhookError::BadSignature)
        );
    }

    #[test]
    fn unapproved_repositories_and_untracked_refs_are_not_enqueued() {
        let other = push("evil/repo", "refs/heads/main");
        assert_eq!(
            gate().handle("push", Some(&sign(&other)), &other),
            Err(WebhookError::NotApproved)
        );
        let branch = push("cassandra-collective/cassandra", "refs/heads/feature");
        assert_eq!(
            gate().handle("push", Some(&sign(&branch)), &branch),
            Ok(WebhookOutcome::Ignored("ref is not tracked"))
        );
        let tag = push("cassandra-collective/cassandra", "refs/tags/main");
        assert_eq!(
            gate().handle("push", Some(&sign(&tag)), &tag),
            Ok(WebhookOutcome::Ignored("ref is not tracked"))
        );
    }

    #[test]
    fn other_events_malformed_payloads_and_deleted_branches() {
        let body = push("cassandra-collective/cassandra", "refs/heads/main");
        assert_eq!(
            gate().handle("ping", Some(&sign(&body)), &body),
            Ok(WebhookOutcome::Ignored("ping"))
        );
        assert_eq!(
            gate().handle("issues", Some(&sign(&body)), &body),
            Ok(WebhookOutcome::Ignored("unsupported event"))
        );

        let bad = b"{not json";
        assert!(matches!(
            gate().handle("push", Some(&sign(bad)), bad),
            Err(WebhookError::BadPayload(_))
        ));
        let missing = br#"{"ref":"refs/heads/main"}"#;
        assert!(matches!(
            gate().handle("push", Some(&sign(missing)), missing),
            Err(WebhookError::BadPayload(_))
        ));

        let del = br#"{"ref":"refs/heads/main","deleted":true,"repository":{"full_name":"cassandra-collective/cassandra"}}"#;
        assert_eq!(
            gate().handle("push", Some(&sign(del)), del),
            Ok(WebhookOutcome::Ignored("branch deleted"))
        );

        let huge = vec![b' '; MAX_BODY + 1];
        assert!(
            matches!(gate().handle("push", Some(&sign(&huge)), &huge), Err(WebhookError::BadPayload(m)) if m.contains("too large"))
        );
    }
}
