//! arXiv toplayıcısı.
//!
//! İki geçiş vardır ve ikisi de aynı kabul yolundan (`admit`) geçer:
//!
//! 1. **Arama (Atom)**: konu başına `lastUpdatedDate` penceresi, ESKİDEN YENİYE. Pencere bir öncekiyle örtüşür, çünkü
//!    bir makale gönderildiği tarihten günler sonra görünür olabilir. Sayfa sınırı dolarsa kaldığı yer saklanır,
//!    koşu `partial` olur ve sonraki koşu oradan sürer.
//! 2. **Mutabakat (OAI-PMH arXivRaw)**: günde bir, "o gün değişen kayıtlar". Aramanın kaçırdığı sürümleri (ör. uzun
//!    moderasyon) ve geri çekilmeleri bulur. Yeni sürüm bulunduğunda içerik YİNE Atom'dan okunur: aynı sürümün iki
//!    biçimden iki ayrı revision üretmesi böylece mümkün değildir.
//!
//! Yalnızca üst veri ve özet saklanır; tam metin indirilmez, içerikteki bağlantılar izlenmez.

pub mod atom;
pub mod oai;

use std::collections::{BTreeMap, BTreeSet};

use cvm_core::catalog::CatalogTopic;
use cvm_core::envelope::{Locator, SourceDates, WorkKind};
use cvm_core::ids::{RevisionId, WorkId};
use cvm_store::{AddOutcome, NewRevision, TopicCoverage, WorkState, WorkStatus, Writer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::external::ArxivSection;
use crate::http::{encode, utf8, Fetcher, Limits, Provider, RawResponse, Transport};
use crate::ingest::SyncReport;
use crate::pipeline::{Done, Run, RunError, RunResult, Staged};
use crate::scan::Rejection;
use crate::text::cut;
use crate::time::{add_secs, parse_epoch};
use atom::{ArxivId, Feed, Paper};
use oai::Record;

/// arXiv API kullanım koşulları: tek bağlantı, istekler arasında en az 3 saniye.
pub const PROVIDER: Provider = Provider {
    name: "arxiv",
    hosts: &["export.arxiv.org", "oaipmh.arxiv.org"],
    min_gap_secs: 3,
};

const DAY: i64 = 86_400;
/// Sağlayıcı ara sıra, sonuç olduğu halde boş sayfa döndürür.
const EMPTY_PAGE_WAITS: [u64; 2] = [5, 15];
const ID_BATCH: usize = 100;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TopicState {
    /// Bu konunun seçicisi; değişirse pencere baştan başlar.
    selector: String,
    covered_to: Option<String>,
    /// Yarım kalan taramanın süreceği yer.
    resume_from: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OaiState {
    /// Bu GÜN (dahil) mutabık; `YYYY-MM-DD`.
    covered_to: Option<String>,
    checked_at: Option<String>,
}

pub(crate) struct Collector<'a> {
    pub cfg: &'a ArxivSection,
    pub topics: &'a [CatalogTopic],
    pub transport: &'a dyn Transport,
}

/// Koşu boyunca biriken sonuç.
#[derive(Default)]
struct Stage {
    desired: BTreeMap<WorkId, RevisionId>,
    /// Bu koşuda ele alınan (kimlik, sürüm): aynı makale birden çok konuda çıkar.
    handled: BTreeMap<(String, u32), bool>,
    seen: BTreeSet<String>,
}

enum Window {
    Complete,
    /// Sınır doldu; buradan sürülür.
    Cut(String),
}

pub(crate) fn work_id(source_slug: &str, id: &ArxivId) -> RunResult<WorkId> {
    WorkId::parse(&format!("work:{source_slug}/{}", id.slug()))
        .map_err(|e| RunError::Fail(e.to_string()))
}

fn version_number(label: &str) -> Option<u32> {
    label.strip_prefix('v')?.parse().ok()
}

fn epoch(t: &str) -> RunResult<i64> {
    Ok(parse_epoch(t)?)
}

/// `2026-12-20T11:19:23Z` → `202612201119`
fn minute(t: &str) -> String {
    t.chars()
        .filter(char::is_ascii_digit)
        .take(12)
        .collect::<String>()
}

fn day(t: &str) -> String {
    t.chars().take(10).collect()
}

fn add_days(d: &str, n: i64) -> RunResult<String> {
    Ok(day(&add_secs(&format!("{d}T00:00:00Z"), n * DAY)?))
}

/// `{window}`: tarih süzgecinin yeri. Dışlamadan ÖNCE gelmelidir: sağlayıcı `ANDNOT`tan sonraki her koşulu dışlamanın
/// parçası sayar ve tarih süzgeci sessizce etkisiz kalır.
fn selector(t: &CatalogTopic) -> String {
    let either = |fields: &[&str], words: &[String]| {
        words
            .iter()
            .flat_map(|w| fields.iter().map(move |f| format!("{f}:\"{w}\"")))
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    let cats: Vec<String> = t.categories.iter().map(|c| format!("cat:{c}")).collect();
    let mut q = format!(
        "({}) AND ({}){{window}}",
        cats.join(" OR "),
        either(&["ti", "abs"], &t.keywords)
    );
    if !t.exclusions.is_empty() {
        q.push_str(&format!(
            " ANDNOT ({})",
            either(&["ti", "abs"], &t.exclusions)
        ));
    }
    q
}

/// Revision içeriği. Sürüm numarası içeriğin PARÇASIDIR: yalnızca PDF'i değişen yeni sürüm de ayrı bir revision olur.
fn render(p: &Paper, cfg: &ArxivSection) -> String {
    let mut out = format!("# {}\n\narXiv: {}v{}\n", p.title, p.id.as_str(), p.version);
    if let Some((first, rest)) = p.categories.split_first() {
        out.push_str(&format!("Categories: {first} (primary)"));
        for c in rest {
            out.push_str(&format!(", {c}"));
        }
        out.push('\n');
    }
    if cfg.store_authors && !p.authors.is_empty() {
        out.push_str(&format!("Authors: {}\n", p.authors.join(", ")));
    }
    out.push_str(&format!(
        "First submitted: {}\nThis version: {}\n",
        day(&p.published),
        day(&p.updated)
    ));
    if let Some(c) = &p.comment {
        out.push_str(&format!("Comment: {c}\n"));
    }
    if cfg.store_abstract {
        out.push_str(&format!("\n{}\n", p.summary));
    }
    cut(out, cfg.max_item_bytes)
}

impl Collector<'_> {
    pub fn execute(&self, w: &mut Writer, run: &Run<'_>, rep: &mut SyncReport) -> RunResult<Done> {
        let source = &run.runner.source_id;
        w.set_sync_run_config(run.id, &self.config_digest())?;
        let mut stage = Stage::default();
        let mut states = Vec::new();
        let mut partial = false;

        for t in self.topics {
            let key = format!("topic:{}", t.id);
            let wanted = selector(t);
            let mut st: TopicState = w
                .collector_state(source, &key)?
                .filter(|s: &TopicState| s.selector == wanted)
                .unwrap_or_default();
            st.selector = wanted;
            let from = match (&st.resume_from, &st.covered_to) {
                (Some(r), _) => r.clone(),
                (None, Some(c)) => add_secs(c, -self.cfg.overlap_hours * 3600)?,
                (None, None) => add_secs(&run.now, -self.cfg.initial_days * DAY)?,
            };
            match self.search(w, run, rep, &mut stage, t, &st.selector, &from)? {
                Window::Complete => {
                    st.covered_to = Some(run.now.clone());
                    st.resume_from = None;
                }
                Window::Cut(at) => {
                    partial = true;
                    rep.warnings.push(format!(
                        "topic {}: stopped at the page limit ({}); inspected {from} to {at}, the next run continues there",
                        t.id, t.max_pages
                    ));
                    st.resume_from = Some(at);
                }
            }
            states.push((key, t, st));
        }

        let oai = self.reconcile(w, run, rep, &mut stage)?;
        partial |= matches!(oai, Some((_, false)));

        // ---- yayın ----
        let current: BTreeMap<WorkId, RevisionId> =
            w.current_members_of_source(source)?.into_iter().collect();
        let retire = w.withdrawn_members(source)?;
        let set: Vec<(WorkId, RevisionId)> = stage
            .desired
            .into_iter()
            .filter(|(work, rev)| current.get(work) != Some(rev) && !retire.contains(work))
            .collect();
        rep.files_in_scope = stage.seen.len();
        rep.works_mapped = stage.handled.values().filter(|ok| **ok).count();
        rep.works_retired = retire.len();
        let coverage: Vec<TopicCoverage> = states
            .iter()
            .map(|(_, t, st)| TopicCoverage {
                source_id: source.clone(),
                topic: t.id.clone(),
                title: t.title.clone(),
                covered_to: st.covered_to.clone(),
                complete: st.resume_from.is_none(),
                checked_at: run.now.clone(),
            })
            .collect();
        let covered = states
            .iter()
            .map(|(_, _, st)| st.covered_to.as_deref().unwrap_or("none"))
            .min()
            .unwrap_or("none");
        let other_changes = rep.topics_assigned > 0 || w.has_unpublished_topics(source)?;
        let done = run.publish(
            w,
            rep,
            Staged {
                set,
                retire,
                other_changes,
                cursor: format!("arxiv:covered-to:{covered}"),
                partial,
                note: format!("arxiv {} topic(s)", self.topics.len()),
            },
        )?;

        // Durum yayından SONRA ilerler: arada çökülürse aynı pencere yeniden okunur (alım tekrarlanabilir), ama
        // yayımlanmamış bir pencere "bakıldı" sayılmaz.
        for (key, _, st) in &states {
            w.set_collector_state(source, key, st, &run.now)?;
        }
        if let Some((st, _)) = oai {
            w.set_collector_state(source, "oai", &st, &run.now)?;
        }
        w.set_topic_coverage(source, &coverage)?;
        Ok(done)
    }

    fn config_digest(&self) -> String {
        let raw = format!(
            "{:?}|{:?}",
            self.cfg,
            self.topics.iter().map(selector).collect::<Vec<_>>()
        );
        Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn fetch(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        url: &str,
    ) -> RunResult<RawResponse> {
        let r = Fetcher {
            transport: self.transport,
            provider: PROVIDER,
            limits: Limits {
                max_bytes: self.cfg.max_response_bytes,
                timeout_secs: self.cfg.timeout_secs,
            },
        }
        .get(w, run, &mut rep.requests, url, &[])?;
        if r.status == 200 {
            Ok(r)
        } else {
            Err(RunError::Fail(format!("arxiv: http {}", r.status)))
        }
    }

    fn atom(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        query: &str,
    ) -> RunResult<Feed> {
        let url = format!("https://export.arxiv.org/api/query?{query}");
        let body = self.fetch(w, run, rep, &url)?.body;
        Ok(atom::parse(&utf8(body, "arxiv atom")?)?)
    }

    // ---- 1. geçiş: arama --------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn search(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        stage: &mut Stage,
        topic: &CatalogTopic,
        selector: &str,
        from: &str,
    ) -> RunResult<Window> {
        let query = selector.replace(
            "{window}",
            &format!(
                " AND lastUpdatedDate:[{} TO {}]",
                minute(from),
                minute(&run.now)
            ),
        );
        let (lo, hi) = (epoch(from)? - 60, epoch(&run.now)? + 60);
        let topics = [topic.id.clone()];
        let mut start = 0;
        let mut last = from.to_owned();
        let mut ordered = true;
        for _ in 0..topic.max_pages {
            let q = format!(
                "search_query={}&sortBy=lastUpdatedDate&sortOrder=ascending&start={start}&max_results={}",
                encode(&query),
                self.cfg.page_size
            );
            let mut waits = EMPTY_PAGE_WAITS.iter();
            let feed = loop {
                let feed = self.atom(w, run, rep, &q)?;
                if feed.entries() > 0 || feed.total <= start {
                    break feed;
                }
                match waits.next() {
                    Some(s) => run.runner.clock.sleep(*s),
                    None => {
                        return Err(RunError::Fail(format!(
                            "arxiv: empty page at {start} of {} results for topic {}",
                            feed.total, topic.id
                        )))
                    }
                }
            };
            self.reject(rep, stage, &feed);
            for p in &feed.papers {
                // Tarih süzgeci yok sayılırsa (sağlayıcı değişikliği) yanlış pencere "tam" sayılırdı.
                let at = epoch(&p.updated)?;
                if !(lo..=hi).contains(&at) {
                    return Err(RunError::Fail(format!(
                        "arxiv: {} ({}) is outside the requested window; the date filter was not applied",
                        p.id.as_str(),
                        p.updated
                    )));
                }
                ordered &= at >= epoch(&last)? - 60;
                if at > epoch(&last)? {
                    last = p.updated.clone();
                }
                self.admit(w, run, rep, stage, p, &topics)?;
            }
            start += feed.entries();
            if start >= feed.total {
                return Ok(Window::Complete);
            }
        }
        // Sıra bozuksa "son görülen" bir şey kanıtlamaz: pencerenin başından sürülür.
        Ok(Window::Cut(if ordered { last } else { from.to_owned() }))
    }

    fn reject(&self, rep: &mut SyncReport, stage: &mut Stage, feed: &Feed) {
        for (id, why) in &feed.rejected {
            if stage.seen.insert(id.clone()) {
                rep.rejections.push(Rejection {
                    path: id.clone(),
                    reason: why.clone(),
                });
            }
        }
    }

    // ---- ortak kabul yolu -------------------------------------------------------------------------------

    fn admit(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        stage: &mut Stage,
        p: &Paper,
        topics: &[String],
    ) -> RunResult<()> {
        let work = work_id(run.runner.source_id.slug(), &p.id)?;
        stage.seen.insert(p.id.as_str().to_owned());
        let key = (p.id.as_str().to_owned(), p.version);
        let accepted = match stage.handled.get(&key) {
            Some(known) => *known,
            None => {
                let ok = self.admit_version(w, run, rep, stage, p, &work)?;
                stage.handled.insert(key, ok);
                ok
            }
        };
        if accepted {
            rep.topics_assigned += w.assign_topics(&work, topics, &run.now, Some(run.id))?;
        }
        Ok(())
    }

    fn admit_version(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        stage: &mut Stage,
        p: &Paper,
        work: &WorkId,
    ) -> RunResult<bool> {
        let newest = newest_version(w, work)?;
        let status = w.work_status(work)?;
        let withdrawn_at = status
            .as_ref()
            .filter(|s| s.state == WorkState::Withdrawn)
            .map(|s| {
                s.provider_version
                    .as_deref()
                    .and_then(version_number)
                    .unwrap_or(u32::MAX)
            });
        // Geri çekildiği bilinen sürüm ya da dizinin gösterdiği eski bir sürüm güncel kaydı geri almaz.
        if withdrawn_at.is_some_and(|v| p.version <= v) || newest.is_some_and(|v| p.version < v) {
            return Ok(false);
        }
        let content = render(p, self.cfg);
        let rev = RevisionId::from_content(work, content.as_bytes());
        let known = w.latest_locator(&rev)?.is_some();
        if p.withdrawal_hint() && !known {
            match self.raw_record(w, run, rep, &p.id)? {
                Some(r) if r.withdrawn && r.version >= p.version => {
                    self.withdraw(w, run, rep, work, newest.is_some(), &r)?;
                    return Ok(false);
                }
                Some(r) if r.version >= p.version => {}
                // Kayıt henüz bu sürümü göstermiyor: doğrulanamayan bir iddiayla ne geri çekilir ne yayımlanır.
                _ => {
                    rep.rejections.push(Rejection {
                        path: format!("{}v{}", p.id.as_str(), p.version),
                        reason: "says it was withdrawn, but the provider record does not confirm this version yet"
                            .into(),
                    });
                    return Ok(false);
                }
            }
        }
        if !known {
            let outcome = w.add_revision(&NewRevision {
                revision_id: rev.clone(),
                work_id: work.clone(),
                source_id: run.runner.source_id.clone(),
                kind: WorkKind::Preprint,
                sync_run_id: Some(run.id),
                version_label: Some(format!("v{}", p.version)),
                title: p.title.clone(),
                content,
                locator: Locator::External {
                    external_id: format!("arXiv:{}", p.id.as_str()),
                    version: Some(format!("v{}", p.version)),
                    url: format!("https://arxiv.org/abs/{}v{}", p.id.as_str(), p.version),
                    section: None,
                },
                dates: SourceDates {
                    published_at: Some(p.published.clone()),
                    source_updated_at: Some(p.updated.clone()),
                    discovered_at: Some(run.now.clone()),
                    admitted_at: Some(run.now.clone()),
                    reviewed_at: None,
                },
            })?;
            if outcome == AddOutcome::Inserted {
                rep.revisions_added += 1;
            }
        }
        if withdrawn_at.is_some() {
            w.record_work_status(
                work,
                &WorkStatus {
                    state: WorkState::Restored,
                    provider_version: Some(format!("v{}", p.version)),
                    reason: None,
                    observed_at: run.now.clone(),
                },
                Some(run.id),
            )?;
        }
        stage.desired.insert(work.clone(), rev);
        Ok(true)
    }

    /// Doğrulanmış geri çekilme. Hiç alınmamış bir makale için kayıt açılmaz.
    fn withdraw(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        work: &WorkId,
        known: bool,
        r: &Record,
    ) -> RunResult<()> {
        if !known {
            return Ok(());
        }
        let status = WorkStatus {
            state: WorkState::Withdrawn,
            provider_version: (r.version > 0).then(|| format!("v{}", r.version)),
            reason: r.comment.clone().map(|c| cut(c, 1000)),
            observed_at: run.now.clone(),
        };
        if w.record_work_status(work, &status, Some(run.id))? {
            rep.works_withdrawn += 1;
        }
        Ok(())
    }

    fn raw_record(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        id: &ArxivId,
    ) -> RunResult<Option<Record>> {
        let url = format!(
            "https://oaipmh.arxiv.org/oai?verb=GetRecord&metadataPrefix=arXivRaw&identifier={}",
            encode(&format!("oai:arXiv.org:{}", id.as_str()))
        );
        let body = self.fetch(w, run, rep, &url)?.body;
        let page = oai::parse(&utf8(body, "arxiv oai")?)?;
        Ok(page.records.into_iter().find(|r| r.id == *id))
    }

    // ---- 2. geçiş: mutabakat ----------------------------------------------------------------------------

    /// Zamanı gelmediyse `None`; geldiyse yeni durum ve geçişin tamamlanıp tamamlanmadığı.
    fn reconcile(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        stage: &mut Stage,
    ) -> RunResult<Option<(OaiState, bool)>> {
        if self.cfg.reconcile_hours == 0 {
            return Ok(None);
        }
        let mut st: OaiState = w
            .collector_state(&run.runner.source_id, "oai")?
            .unwrap_or_default();
        let today = day(&run.now);
        let behind = st
            .covered_to
            .as_ref()
            .is_some_and(|c| *c < add_days(&today, -1).unwrap_or_default());
        if let (Some(t), false) = (&st.checked_at, behind) {
            if epoch(&run.now)? - epoch(t)? < self.cfg.reconcile_hours * 3600 {
                return Ok(None);
            }
        }
        // Gün tamamlanmadan okunmuş olabilir: son kapsanan gün yeniden okunur. Uzun bir kesintiden sonra pencere
        // parça parça ilerler.
        let from = match &st.covered_to {
            Some(c) => c.clone(),
            None => add_days(&today, -1)?,
        };
        let until = add_days(&from, self.cfg.reconcile_days)?.min(today);

        let mut refresh: BTreeMap<ArxivId, Vec<String>> = BTreeMap::new();
        let mut complete = true;
        for set in &self.cfg.oai_sets {
            let mut args = format!(
                "metadataPrefix=arXivRaw&set={}&from={from}&until={until}",
                encode(set)
            );
            let mut pages = 0;
            loop {
                if pages == self.cfg.oai_max_pages {
                    complete = false;
                    rep.warnings.push(format!(
                        "oai reconciliation of set {set} for {from} to {until} stopped at the page limit ({pages})"
                    ));
                    break;
                }
                pages += 1;
                let url = format!("https://oaipmh.arxiv.org/oai?verb=ListRecords&{args}");
                let body = self.fetch(w, run, rep, &url)?.body;
                let page = oai::parse(&utf8(body, "arxiv oai")?)?;
                for (id, why) in &page.rejected {
                    rep.rejections.push(Rejection {
                        path: id.clone(),
                        reason: why.clone(),
                    });
                }
                for r in &page.records {
                    self.compare(w, run, rep, r, &mut refresh)?;
                }
                match page.next_token {
                    Some(t) => args = format!("resumptionToken={}", encode(&t)),
                    None => break,
                }
            }
        }
        if refresh.len() > self.cfg.max_refresh {
            complete = false;
            rep.warnings.push(format!(
                "oai reconciliation found {} papers to refresh; only {} were read",
                refresh.len(),
                self.cfg.max_refresh
            ));
        }
        let ids: Vec<(&ArxivId, &Vec<String>)> =
            refresh.iter().take(self.cfg.max_refresh).collect();
        for batch in ids.chunks(ID_BATCH) {
            let list: Vec<&str> = batch.iter().map(|(id, _)| id.as_str()).collect();
            let feed = self.atom(
                w,
                run,
                rep,
                &format!("id_list={}&max_results={ID_BATCH}", encode(&list.join(","))),
            )?;
            self.reject(rep, stage, &feed);
            for (id, topics) in batch {
                match feed.papers.iter().find(|p| p.id == **id) {
                    Some(p) => self.admit(w, run, rep, stage, p, topics)?,
                    None => rep.rejections.push(Rejection {
                        path: id.as_str().to_owned(),
                        reason: "listed by OAI but not returned by the search API".into(),
                    }),
                }
            }
        }
        st.checked_at = Some(run.now.clone());
        if complete {
            st.covered_to = Some(until);
        }
        Ok(Some((st, complete)))
    }

    /// Sağlayıcı kaydını depodakiyle karşılaştırır; içeriği yeniden okunması gerekenleri `refresh`'e ekler.
    fn compare(
        &self,
        w: &mut Writer,
        run: &Run<'_>,
        rep: &mut SyncReport,
        r: &Record,
        refresh: &mut BTreeMap<ArxivId, Vec<String>>,
    ) -> RunResult<()> {
        let work = work_id(run.runner.source_id.slug(), &r.id)?;
        let topics: Vec<String> = self
            .topics
            .iter()
            .filter(|t| t.matches(&r.title, &r.summary, &r.categories))
            .map(|t| t.id.clone())
            .collect();
        match newest_version(w, &work)? {
            Some(newest) => {
                let label = (r.version > 0).then(|| format!("v{}", r.version));
                w.record_datestamp(&work, &r.datestamp, label.as_deref(), &run.now)?;
                if r.withdrawn {
                    self.withdraw(w, run, rep, &work, true, r)?;
                } else if r.version > newest {
                    refresh.insert(r.id.clone(), topics);
                }
            }
            // Bilinmeyen makale: yalnızca bir konuya uyuyorsa ve SÜRÜMÜ yeniyse. Datestamp eski bir makalenin üst verisi
            // düzeltildiğinde de değişir; o makale yeni sayılmaz.
            None if !r.withdrawn && !topics.is_empty() => {
                let oldest = epoch(&run.now)? - self.cfg.initial_days.max(30) * DAY;
                let recent = match &r.version_date {
                    Some(d) => epoch(d)? >= oldest,
                    None => false,
                };
                if recent {
                    refresh.insert(r.id.clone(), topics);
                }
            }
            None => {}
        }
        Ok(())
    }
}

fn newest_version(w: &Writer, work: &WorkId) -> RunResult<Option<u32>> {
    Ok(w.version_labels(work)?
        .iter()
        .filter_map(|l| version_number(l))
        .max())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selector_quotes_every_phrase_and_subtracts_exclusions() {
        let t: CatalogTopic = serde_json::from_value(serde_json::json!({
            "id": "t", "title": "T", "categories": ["cs.CL", "stat.ML"],
            "keywords": ["context window", "pre-training"], "exclusions": ["survey"],
            "max_pages": 1, "questions": []
        }))
        .unwrap();
        assert_eq!(
            selector(&t),
            "(cat:cs.CL OR cat:stat.ML) AND (ti:\"context window\" OR abs:\"context window\" OR \
             ti:\"pre-training\" OR abs:\"pre-training\"){window} ANDNOT (ti:\"survey\" OR abs:\"survey\")"
        );
        assert_eq!(minute("2026-12-20T11:19:23Z"), "202612201119");
    }
}
