//! GitHub Releases toplayıcısı (REST).
//!
//! * Önce KOŞULLU istek: son tarama eksiksizse ve ayarlar aynıysa saklanan doğrulayıcılar (ETag / Last-Modified)
//!   gönderilir. Bütün sayfalar 304 dönerse "değişiklik yok" başarılı bir kontroldür.
//! * Tek sayfa bile değiştiyse pencere baştan, koşulsuz okunur: yarısı eski yarısı yeni bir listeden silinmiş sürüm
//!   sonucu çıkarılmaz.
//! * Sürümün kimliği sağlayıcının sayısal kimliğidir; etiket ve ad düzenlenebilir.
//! * Listede görünmeyen sürüm, tek tek sorulup 404 alınmadan geri çekilmiş sayılmaz.
//! * Sürümü olmayan etiketler kapsam dışıdır; dosya ekleri indirilmez.

use std::collections::{BTreeMap, BTreeSet};

use cvm_core::catalog::CatalogTopic;
use cvm_core::envelope::{Locator, SourceDates, WorkKind};
use cvm_core::ids::{RevisionId, WorkId};
use cvm_store::{AddOutcome, NewRevision, TopicCoverage, WorkState, WorkStatus, Writer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::external::ReleaseSection;
use crate::http::{check_url, utf8, Fetcher, Limits, Provider, RawResponse, Transport};
use crate::ingest::{RunStatus, SyncReport};
use crate::pipeline::{Done, Run, RunError, RunResult, Staged};
use crate::scan::Rejection;
use crate::text::{clean, cut, one_line};
use crate::SyncError;

pub const PROVIDER: Provider = Provider {
    name: "github",
    hosts: &["api.github.com"],
    min_gap_secs: 0,
};
/// Sabitlenmiş REST sürümü. Yükseltmek bilinçli bir değişikliktir (alan anlamları sürüme bağlıdır).
pub const API_VERSION: &str = "2026-03-10";
const PER_PAGE: usize = 100;
/// Bir koşuda en çok bu kadar eksik sürüm tek tek sorulur.
const MAX_MISSING_CHECKS: usize = 20;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Validator {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

/// Doğrulayıcılar yalnızca EKSİKSİZ ve yayımlanmış bir taramadan sonra dolar.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ReleaseState {
    config: String,
    /// Son eksiksiz taramanın özeti; yayın kaydındaki `cursor`.
    cursor: String,
    pages: Vec<Validator>,
    covered_to: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    id: u64,
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    target_commitish: String,
    #[serde(default)]
    draft: bool,
    prerelease: bool,
    /// Sağlayıcı, sürümü değiştirilemez olarak işaretlemiş mi?
    #[serde(default)]
    immutable: bool,
    created_at: String,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Tag {
    name: String,
    commit: TagCommit,
}
#[derive(Debug, Deserialize)]
struct TagCommit {
    sha: String,
}

struct Listing<T> {
    items: Vec<T>,
    validators: Vec<Validator>,
    complete: bool,
}

pub(crate) struct Collector<'a> {
    pub cfg: &'a ReleaseSection,
    pub topics: &'a [CatalogTopic],
    pub transport: &'a dyn Transport,
    pub token: Option<String>,
}

/// `Link` başlığındaki `rel="next"` adresi.
fn next_link(header: Option<&str>) -> Option<String> {
    header?.split(',').find_map(|part| {
        let (url, params) = part.trim().split_once('>')?;
        params
            .split(';')
            .any(|p| p.trim() == "rel=\"next\"")
            .then(|| url.trim_start_matches('<').to_owned())
    })
}

fn slug(id: u64) -> String {
    format!("release-{id}")
}

fn title(repo: &str, r: &Release) -> String {
    let project = repo.rsplit('/').next().unwrap_or(repo);
    let tag = one_line(&r.tag_name);
    let name = r.name.as_deref().map(one_line).unwrap_or_default();
    let mut out = if name.is_empty() || name == tag {
        format!("{project} {tag}")
    } else if name.to_lowercase().contains(&project.to_lowercase()) {
        name
    } else {
        format!("{project} {name}")
    };
    if r.prerelease {
        out.push_str(" (prerelease)");
    }
    cut(out, 300)
}

fn render(cfg: &ReleaseSection, r: &Release, commit: Option<&str>) -> String {
    let mut out = format!(
        "# {}\n\nRepository: {}\nTag: {}\nCommit: {}\nTarget: {}\nPrerelease: {}\nImmutable at the provider: {}\nPublished: {}\n",
        title(&cfg.repo, r),
        cfg.repo,
        one_line(&r.tag_name),
        commit.unwrap_or("unknown"),
        one_line(&r.target_commitish),
        if r.prerelease { "yes" } else { "no" },
        if r.immutable { "yes" } else { "no" },
        r.published_at.as_deref().unwrap_or(&r.created_at),
    );
    if cfg.store_notes {
        if let Some(body) = r.body.as_deref().map(clean) {
            let body = body.trim();
            if !body.is_empty() {
                out.push_str(&format!("\n{body}\n"));
            }
        }
    }
    cut(out, cfg.max_item_bytes)
}

impl Collector<'_> {
    pub fn execute(&self, w: &mut Writer, run: &Run<'_>, rep: &mut SyncReport) -> RunResult<Done> {
        let source = &run.runner.source_id;
        let config = self.config_digest();
        w.set_sync_run_config(run.id, &config)?;
        let state: Option<ReleaseState> = w.collector_state(source, "releases")?;
        let last_covered = state.as_ref().and_then(|s| s.covered_to.clone());
        let coverage = |w: &mut Writer, complete: bool| {
            let covered_to = if complete {
                Some(run.now.clone())
            } else {
                last_covered.clone()
            };
            let rows: Vec<TopicCoverage> = self
                .topics
                .iter()
                .map(|t| TopicCoverage {
                    source_id: source.clone(),
                    topic: t.id.clone(),
                    title: t.title.clone(),
                    covered_to: covered_to.clone(),
                    complete,
                    checked_at: run.now.clone(),
                })
                .collect();
            w.set_topic_coverage(source, &rows)
        };

        if let Some(st) = state.filter(|s| s.config == config) {
            if self.unchanged(w, run, rep, &st)? {
                coverage(w, true)?;
                rep.status = RunStatus::NoChange;
                return Ok(Done {
                    cursor: Some(st.cursor),
                    partial: false,
                });
            }
        }

        let base = format!("https://api.github.com/repos/{}", self.cfg.repo);
        let releases: Listing<Release> = self.list(
            w,
            run,
            rep,
            &format!("{base}/releases?per_page={PER_PAGE}"),
            |_| false,
        )?;
        // Sürümün gösterdiği commit etiket listesinden okunur (sürüm kaydı yalnızca dal adı taşıyabilir). Bazı depolarda
        // binlerce CI etiketi vardır: bütün sürüm etiketleri bulununca okuma durur.
        let wanted: BTreeSet<&str> = releases.items.iter().map(|r| r.tag_name.as_str()).collect();
        let tags: Listing<Tag> = self.list(
            w,
            run,
            rep,
            &format!("{base}/tags?per_page={PER_PAGE}"),
            |tags: &[Tag]| {
                let found: BTreeSet<&str> = tags.iter().map(|t| t.name.as_str()).collect();
                wanted.is_subset(&found)
            },
        )?;
        let mut partial = !releases.complete;
        if partial {
            rep.warnings.push(format!(
                "stopped at the page limit ({}) after {} releases; nothing was withdrawn",
                self.cfg.max_pages,
                releases.items.len()
            ));
        }
        let commits: BTreeMap<&str, &str> = tags
            .items
            .iter()
            .filter(|t| {
                t.commit.sha.len() == 40 && t.commit.sha.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .map(|t| (t.name.as_str(), t.commit.sha.as_str()))
            .collect();

        let unresolved = wanted.iter().filter(|t| !commits.contains_key(**t)).count();
        if unresolved > 0 {
            rep.warnings
                .push(format!("{unresolved} release tag(s) have no known commit"));
        }

        let current: BTreeMap<WorkId, RevisionId> =
            w.current_members_of_source(source)?.into_iter().collect();
        let topics: Vec<String> = self.topics.iter().map(|t| t.id.clone()).collect();
        let mut desired: BTreeMap<WorkId, RevisionId> = BTreeMap::new();
        let mut listed: BTreeSet<u64> = BTreeSet::new();
        for r in &releases.items {
            // Taslak yalnızca yazma yetkili bir anahtarla görünür ve yayımlanmış değildir.
            if r.draft || !listed.insert(r.id) {
                continue;
            }
            match self.admit(w, run, rep, r, commits.get(r.tag_name.as_str()).copied())? {
                Ok((work, rev)) => {
                    rep.topics_assigned +=
                        w.assign_topics(&work, &topics, &run.now, Some(run.id))?;
                    desired.insert(work, rev);
                }
                Err(why) => rep.rejections.push(Rejection {
                    path: format!("release {}", r.id),
                    reason: why,
                }),
            }
        }
        rep.files_in_scope = listed.len();
        rep.works_mapped = desired.len();

        if !partial {
            let missing: Vec<u64> = current
                .keys()
                .filter_map(|k| k.as_str().rsplit_once("/release-")?.1.parse().ok())
                .filter(|id| !listed.contains(id))
                .collect();
            if missing.len() > MAX_MISSING_CHECKS {
                partial = true;
                rep.warnings.push(format!(
                    "{} published releases are missing from the list; only {MAX_MISSING_CHECKS} were checked",
                    missing.len()
                ));
            }
            for id in missing.iter().take(MAX_MISSING_CHECKS) {
                let r = self.request(w, run, rep, &format!("{base}/releases/{id}"), None)?;
                match r.status {
                    404 | 410 => {
                        let work = self.work(run, *id)?;
                        let status = WorkStatus {
                            state: WorkState::Withdrawn,
                            provider_version: None,
                            reason: Some("the release no longer exists at the provider".into()),
                            observed_at: run.now.clone(),
                        };
                        if w.record_work_status(&work, &status, Some(run.id))? {
                            rep.works_withdrawn += 1;
                        }
                    }
                    200 => rep.warnings.push(format!(
                        "release {id} is missing from the list but still exists; kept"
                    )),
                    s => return Err(RunError::Fail(format!("github: http {s} for release {id}"))),
                }
            }
        }

        let retire = w.withdrawn_members(source)?;
        rep.works_retired = retire.len();
        let mut h = Sha256::new();
        for (work, rev) in &desired {
            h.update(format!("{work} {rev}\n"));
        }
        let digest: String = h
            .finalize()
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect();
        let cursor = format!("releases:{digest}");
        let set: Vec<(WorkId, RevisionId)> = desired
            .into_iter()
            .filter(|(work, rev)| current.get(work) != Some(rev) && !retire.contains(work))
            .collect();
        let other_changes = rep.topics_assigned > 0 || w.has_unpublished_topics(source)?;
        let done = run.publish(
            w,
            rep,
            Staged {
                set,
                retire,
                other_changes,
                cursor: cursor.clone(),
                partial,
                note: format!("github releases {}", self.cfg.repo),
            },
        )?;
        // Eksik taramada doğrulayıcı SAKLANMAZ: sonraki 304, hiç görülmemiş sayfaları "değişmedi" gösterirdi.
        let st = if partial {
            ReleaseState {
                covered_to: last_covered.clone(),
                ..Default::default()
            }
        } else {
            ReleaseState {
                config,
                cursor,
                pages: releases
                    .validators
                    .into_iter()
                    .chain(tags.validators)
                    .collect(),
                covered_to: Some(run.now.clone()),
            }
        };
        w.set_collector_state(source, "releases", &st, &run.now)?;
        coverage(w, !partial)?;
        Ok(done)
    }

    fn work(&self, run: &Run<'_>, id: u64) -> RunResult<WorkId> {
        WorkId::parse(&format!(
            "work:{}/{}",
            run.runner.source_id.slug(),
            slug(id)
        ))
        .map_err(|e| RunError::Fail(e.to_string()))
    }

    fn config_digest(&self) -> String {
        let topics: Vec<&str> = self.topics.iter().map(|t| t.id.as_str()).collect();
        let raw = format!(
            "{API_VERSION}|{:?}|{topics:?}|{}",
            self.cfg,
            self.token.is_some()
        );
        Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn request(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        url: &str,
        validator: Option<&Validator>,
    ) -> RunResult<RawResponse> {
        let mut headers = vec![
            ("accept", "application/vnd.github+json".to_owned()),
            ("x-github-api-version", API_VERSION.to_owned()),
        ];
        if let Some(t) = &self.token {
            headers.push(("authorization", format!("Bearer {t}")));
        }
        if let Some(v) = validator {
            if let Some(e) = &v.etag {
                headers.push(("if-none-match", e.clone()));
            } else if let Some(m) = &v.last_modified {
                headers.push(("if-modified-since", m.clone()));
            }
        }
        let r = Fetcher {
            transport: self.transport,
            provider: PROVIDER,
            limits: Limits {
                max_bytes: self.cfg.max_response_bytes,
                timeout_secs: self.cfg.timeout_secs,
            },
        }
        .get(w, run, &mut rep.requests, url, &headers)?;
        if r.status == 304 && validator.is_none() {
            return Err(RunError::Fail(
                "github: http 304 without a conditional request".into(),
            ));
        }
        Ok(r)
    }

    /// Saklanan pencerenin BÜTÜN sayfaları 304 mü?
    fn unchanged(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        st: &ReleaseState,
    ) -> RunResult<bool> {
        if st.pages.is_empty()
            || st
                .pages
                .iter()
                .any(|p| p.etag.is_none() && p.last_modified.is_none())
        {
            return Ok(false);
        }
        // Yayımlanmamış bir geri çekilme ya da konu ataması varsa kısa yol kullanılmaz.
        let source = &run.runner.source_id;
        if w.has_unpublished_topics(source)?
            || !w.withdrawn_members(source)?.is_empty()
            || w.published_complete(source)? == Some(false)
        {
            return Ok(false);
        }
        for p in &st.pages {
            let r = self.request(w, run, rep, &p.url, Some(p))?;
            if r.status != 304 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn list<T: serde::de::DeserializeOwned>(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        first: &str,
        enough: impl Fn(&[T]) -> bool,
    ) -> RunResult<Listing<T>> {
        let mut out = Listing {
            items: Vec::new(),
            validators: Vec::new(),
            complete: false,
        };
        let mut url = first.to_owned();
        for _ in 0..self.cfg.max_pages {
            let r = self.request(w, run, rep, &url, None)?;
            if r.status != 200 {
                return Err(RunError::Fail(format!(
                    "github: http {} for {}",
                    r.status, self.cfg.repo
                )));
            }
            let next = next_link(r.header("link"));
            out.validators.push(Validator {
                url: url.clone(),
                etag: r.header("etag").map(str::to_owned),
                last_modified: r.header("last-modified").map(str::to_owned),
            });
            let text = utf8(r.body, "github")?;
            let page: Vec<T> = serde_json::from_str(&text)
                .map_err(|e| SyncError::Provider(format!("github: unexpected response: {e}")))?;
            out.items.extend(page);
            match next {
                None => {
                    out.complete = true;
                    break;
                }
                Some(_) if enough(&out.items) => break,
                Some(n) => {
                    check_url(&n, PROVIDER.hosts).map_err(|_| {
                        RunError::Fail("github: next page points to an unapproved address".into())
                    })?;
                    url = n;
                }
            }
        }
        Ok(out)
    }

    #[allow(clippy::type_complexity)]
    fn admit(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        r: &Release,
        commit: Option<&str>,
    ) -> RunResult<std::result::Result<(WorkId, RevisionId), String>> {
        let published = r.published_at.as_ref().unwrap_or(&r.created_at);
        for t in [Some(published), r.updated_at.as_ref()]
            .into_iter()
            .flatten()
        {
            if cvm_store::validate_utc(t).is_err() {
                return Ok(Err("bad timestamp".into()));
            }
        }
        if one_line(&r.tag_name).is_empty() {
            return Ok(Err("empty tag name".into()));
        }
        let expected = format!("https://github.com/{}/releases/", self.cfg.repo);
        let url = if r
            .html_url
            .to_lowercase()
            .starts_with(&expected.to_lowercase())
            && r.html_url.bytes().all(|b| (0x21..0x7f).contains(&b))
        {
            r.html_url.clone()
        } else {
            return Ok(Err(
                "release page is not under the configured repository".into()
            ));
        };
        let work = self.work(run, r.id)?;
        let content = render(self.cfg, r, commit);
        let rev = RevisionId::from_content(&work, content.as_bytes());
        let tag = one_line(&r.tag_name);
        let outcome = w.add_revision(&NewRevision {
            revision_id: rev.clone(),
            work_id: work.clone(),
            source_id: run.runner.source_id.clone(),
            kind: WorkKind::Release,
            sync_run_id: Some(run.id),
            version_label: Some(tag.clone()),
            title: title(&self.cfg.repo, r),
            content,
            locator: Locator::External {
                external_id: format!("github:{}/releases/{}", self.cfg.repo, r.id),
                version: Some(tag),
                url,
                section: None,
            },
            dates: SourceDates {
                published_at: Some(published.clone()),
                source_updated_at: r.updated_at.clone(),
                discovered_at: Some(run.now.clone()),
                admitted_at: Some(run.now.clone()),
                reviewed_at: None,
            },
        })?;
        if outcome == AddOutcome::Inserted {
            rep.revisions_added += 1;
        }
        if w.work_status(&work)?
            .is_some_and(|s| s.state == WorkState::Withdrawn)
        {
            w.record_work_status(
                &work,
                &WorkStatus {
                    state: WorkState::Restored,
                    provider_version: None,
                    reason: None,
                    observed_at: run.now.clone(),
                },
                Some(run.id),
            )?;
        }
        Ok(Ok((work, rev)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_next_relation_is_followed() {
        let h = r#"<https://api.github.com/r?page=1>; rel="prev", <https://api.github.com/r?page=3>; rel="next", <https://api.github.com/r?page=9>; rel="last""#;
        assert_eq!(
            next_link(Some(h)).unwrap(),
            "https://api.github.com/r?page=3"
        );
        assert_eq!(
            next_link(Some(r#"<https://api.github.com/r?page=1>; rel="first""#)),
            None
        );
        assert_eq!(next_link(Some("garbage")), None);
        assert_eq!(next_link(None), None);
    }
}
