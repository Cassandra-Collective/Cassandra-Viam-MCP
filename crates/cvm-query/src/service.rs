use std::collections::HashSet;
use std::path::{Path, PathBuf};

use cvm_core::envelope::{
    Citation, Coverage, Freshness, Locator, ResponseEnvelope, SourceCoverage, Status, Visibility,
    SCHEMA_VERSION,
};
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use cvm_core::search::{best_line, token_list, Scope};
use cvm_core::validate::{validate, validate_citation};
use cvm_store::{
    validate_utc, Filter, PublicationInfo, Reader, SourceInfo, SourceKind, StoredRevision,
    SyncOutcome, TopicCoverage, VisibilityFilter, WorkState,
};

use crate::cursor::{fingerprint, Cursor};
use crate::error::{ErrorCode, QueryError};
use crate::links::{links, Link};
use crate::rank::{query_terms, rank};
use crate::request::*;
use crate::response::*;

type Result<T> = std::result::Result<T, QueryError>;

const SNIPPET_CHARS: usize = 240;
const MAX_CONTENT_CHARS: usize = 40_000;
const MAX_RELATIONSHIPS: usize = 50;
const MAX_REVISIONS: usize = 50;
const MAX_ID_CHARS: usize = 200;

/// Salt okunur sorgu servisi. Durumsuzdur: her çağrı kendi okuyucusunu açar ve tek bir veritabanı anından okur.
#[derive(Debug, Clone)]
pub struct Service {
    db: PathBuf,
    scope: Scope,
    fixed_now: Option<String>,
    notice: Option<String>,
}

/// Bir çağrının sabitlenmiş okuma bağlamı.
struct Session {
    reader: Reader,
    now: String,
    /// Çağıranın görebildiği bütün kaynaklar.
    sources: Vec<SourceInfo>,
}

impl Service {
    /// Veritabanını bir kez açarak şemayı doğrular: yanlış yol ya da eski şema ilk soruda değil açılışta görülür.
    pub fn open(db: impl AsRef<Path>, scope: Scope) -> Result<Self> {
        Reader::open(db.as_ref())?;
        Ok(Self {
            db: db.as_ref().to_owned(),
            scope,
            fixed_now: None,
            notice: None,
        })
    }

    /// Saati sabitler (testler ve sabit tarihli örnek veri). Varsayılan sistem saatidir.
    pub fn at(mut self, now: impl Into<String>) -> Self {
        self.fixed_now = Some(now.into());
        self
    }

    /// Her cevaba eklenen uyarı (ör. "örnek veri").
    pub fn with_notice(mut self, notice: impl Into<String>) -> Self {
        self.notice = Some(notice.into());
        self
    }

    fn session(&self) -> Result<Session> {
        let reader = Reader::open(&self.db)?;
        reader.begin_snapshot()?;
        let now = match &self.fixed_now {
            Some(n) => n.clone(),
            None => reader.now()?,
        };
        let sources = reader.source_infos(&self.scope, &now)?;
        Ok(Session {
            reader,
            now,
            sources,
        })
    }

    fn warnings(&self) -> Vec<String> {
        self.notice.iter().cloned().collect()
    }

    // ---- search_knowledge --------------------------------------------------------------------------

    pub fn search(&self, req: &SearchRequest) -> Result<SearchResponse> {
        let query = req.query.trim();
        if query.is_empty() {
            return Err(QueryError::invalid("query must not be empty"));
        }
        if query.chars().count() > MAX_QUERY_CHARS {
            return Err(QueryError::invalid(format!(
                "query is longer than {MAX_QUERY_CHARS} characters"
            )));
        }
        let terms = query_terms(query);
        if terms.is_empty() {
            return Err(QueryError::invalid(
                "query has no searchable term; use at least one word or number of 2 or more characters",
            ));
        }
        let limit = req.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(QueryError::invalid(format!(
                "limit must be between 1 and {MAX_LIMIT}"
            )));
        }
        let as_of = req.as_of.as_deref().map(check_time).transpose()?;
        let cursor = req.cursor.as_deref().map(Cursor::decode).transpose()?;

        let s = self.session()?;
        let consulted = select_sources(
            &s.sources,
            req.source_id.as_deref(),
            req.project.as_deref(),
            req.scope,
        )?;
        let (consulted, topic_warnings) = match req.topic.as_deref() {
            Some(t) => narrow_to_topic(&s.reader.topic_coverage(&self.scope)?, consulted, t)?,
            None => (consulted, vec![]),
        };
        let filter = Filter {
            kinds: {
                let mut kinds = Vec::new();
                for k in req.kinds.iter().flatten() {
                    if !kinds.contains(k) {
                        kinds.push(*k);
                    }
                }
                kinds.sort_by_key(|k| format!("{k:?}"));
                kinds
            },
            source: req.source_id.as_deref().map(parse_source).transpose()?,
            project: req.project.clone(),
            visibility: req.scope.map(|f| match f {
                ScopeFilter::Shared => VisibilityFilter::Shared,
                ScopeFilter::Project => VisibilityFilter::Project,
            }),
            topic: req.topic.clone(),
        };
        // Kapsam da özetin içindedir: başka bir kapsam için üretilmiş cursor burada kullanılamaz.
        let print = fingerprint(&(
            query,
            &filter.kinds,
            &req.source_id,
            &req.project,
            req.scope,
            &req.topic,
            as_of,
            format!("{:?}", self.scope),
        ))?;
        if let Some(c) = &cursor {
            if !c.matches_request(&print) {
                return Err(QueryError::new(
                    ErrorCode::InvalidCursor,
                    "cursor belongs to a different request; repeat the original query, filters and as_of, or omit the cursor",
                ));
            }
        }

        let mut warnings = self.warnings();
        warnings.extend(topic_warnings);
        let current = s.reader.current_publication()?;
        let publication = match &cursor {
            Some(c) => Some(
                s.reader
                    .publication(c.publication_id())?
                    .filter(|p| c.is_for(p))
                    .ok_or_else(|| {
                        QueryError::new(
                            ErrorCode::SnapshotUnavailable,
                            "the snapshot behind this cursor is no longer available; omit the cursor to start over",
                        )
                    })?,
            ),
            None => resolve(&s, as_of, &current)?,
        };
        let Some(publication) = publication else {
            warnings.push(
                "no snapshot has been published yet; an empty result says nothing about the evidence".into(),
            );
            return Ok(SearchResponse {
                schema_version: SCHEMA_VERSION.into(),
                status: Status::Unavailable,
                query: query.to_owned(),
                snapshot_id: None,
                as_of: None,
                snapshot: None,
                results: vec![],
                coverage: Coverage {
                    published_watermark: String::new(),
                    sources: consulted.iter().map(|i| live_coverage(i)).collect(),
                },
                warnings,
                next_cursor: None,
            });
        };
        let view = self.view(&s, &publication, &current, as_of, &consulted)?;
        warnings.extend(view.warnings);

        let stats = s
            .reader
            .corpus_stats(publication.id, &self.scope, &filter)?;
        let candidates = s
            .reader
            .candidates(publication.id, &self.scope, &filter, query, as_of)?;
        let ranked = rank(candidates, &terms, stats);

        let offset = cursor.as_ref().map_or(0, Cursor::offset);
        let total = ranked.len();
        let set: HashSet<String> = terms.iter().cloned().collect();
        let mut results = Vec::new();
        for (i, rev) in ranked
            .into_iter()
            .enumerate()
            .skip(offset)
            .take(limit as usize)
        {
            let (line, snippet) = excerpt(&rev.content, &set);
            results.push(SearchResult {
                citations: vec![s.cite(&rev, Some(line))?],
                topics: s.reader.topics_of(publication.id, &rev.work_id)?,
                work_id: rev.work_id,
                kind: rev.kind,
                title: rev.title,
                snippet,
                score: 1000u32.saturating_sub(i as u32).max(1),
                review_state: rev.review_state,
            });
        }
        let end = offset.saturating_add(results.len());
        let next_cursor = (end < total && !results.is_empty())
            .then(|| Cursor::new(&publication, &print, end).encode())
            .transpose()?;

        let mut status = view.status;
        if total == 0 {
            warnings.push("no matching evidence in this snapshot".into());
            if status == Status::Ok {
                status = Status::InsufficientEvidence;
            }
        }
        let response = SearchResponse {
            schema_version: SCHEMA_VERSION.into(),
            status,
            query: query.to_owned(),
            snapshot_id: Some(snapshot_id(&publication)),
            as_of: Some(as_of.unwrap_or(&publication.created_at).to_owned()),
            snapshot: Some(view.snapshot),
            results,
            coverage: view.coverage,
            warnings,
            next_cursor,
        };
        check_v1(&response)?;
        Ok(response)
    }

    // ---- get_item -----------------------------------------------------------------------------------

    pub fn item(&self, req: &ItemRequest) -> Result<ItemResponse> {
        let work = WorkId::parse(bounded(&req.item_id)?).map_err(|e| {
            QueryError::invalid(format!(
                "item_id must look like work:<source>/<item>, as returned in work_id: {e}"
            ))
        })?;
        if req.revision_id.is_some() && req.as_of.is_some() {
            return Err(QueryError::invalid(
                "revision_id and as_of cannot be combined; a revision is already an exact version",
            ));
        }
        let wanted = match req.revision_id.as_deref() {
            Some(id) => {
                let rev = RevisionId::parse(bounded(id)?)
                    .map_err(|e| QueryError::invalid(format!("revision_id: {e}")))?;
                if rev.work_id() != work {
                    return Err(QueryError::invalid(
                        "revision_id belongs to a different item than item_id",
                    ));
                }
                Some(rev)
            }
            None => None,
        };
        let as_of = req.as_of.as_deref().map(check_time).transpose()?;

        let s = self.session()?;
        let current = s.reader.current_publication()?;
        let Some(reference) = resolve(&s, as_of, &current)? else {
            return Err(QueryError::new(
                ErrorCode::NoSnapshot,
                "no snapshot has been published yet; check get_source_status and try again later",
            ));
        };
        // `reference`'a kadar yayımlanmış revision'lar. Görünmeyen, hiç yayımlanmamış ve var olmayan: hepsi boş liste.
        let spans = s.reader.revision_spans(&self.scope, &work, reference.id)?;
        let span = match &wanted {
            Some(rev) => spans.iter().find(|x| x.revision_id == *rev),
            None => spans
                .iter()
                .max_by_key(|x| (x.last_publication, x.first_publication)),
        };
        let Some(span) = span else {
            return Err(QueryError::new(
                ErrorCode::NotFound,
                match (&wanted, as_of) {
                    (Some(rev), _) => format!("no published revision {rev}"),
                    (None, Some(t)) => format!("{work} was not published at or before {t}"),
                    (None, None) => format!("no published item {work}"),
                },
            ));
        };

        let member = s
            .reader
            .member(reference.id, &self.scope, &work, as_of)?
            .map(|m| m.revision_id);
        let status_of = |rev: &RevisionId| match &member {
            Some(m) if m == rev => PublicationStatus::Current,
            Some(_) => PublicationStatus::Superseded,
            None => PublicationStatus::Withdrawn,
        };
        // Okuma, revision'ın üyesi olduğu SON yayından yapılır: eski bir hipotezin bağlantıları da o günkü kayıtlara gider.
        let publication = s
            .reader
            .publication(span.last_publication)?
            .ok_or_else(|| QueryError::Internal("publication row is missing".into()))?;
        let rev = s
            .reader
            .member(publication.id, &self.scope, &work, as_of)?
            .ok_or_else(|| QueryError::Internal("publication member is missing".into()))?;

        let consulted: Vec<&SourceInfo> = s
            .sources
            .iter()
            .filter(|i| i.source_id == rev.source_id)
            .collect();
        let view = self.view(&s, &publication, &current, as_of, &consulted)?;
        let mut warnings = self.warnings();
        warnings.extend(view.warnings);
        let publication_status = status_of(&rev.revision_id);
        match publication_status {
            PublicationStatus::Current => {}
            PublicationStatus::Superseded => warnings.push(format!(
                "this revision was superseded by {}",
                member.as_ref().map(RevisionId::as_str).unwrap_or_default()
            )),
            PublicationStatus::Withdrawn => warnings.push(format!(
                "this item is no longer published; it was last part of the snapshot of {}",
                publication.created_at
            )),
        }

        let members =
            s.reader
                .members_of_source(publication.id, &self.scope, &rev.source_id, as_of)?;
        let found = links(&rev, &members);
        if found.len() > MAX_RELATIONSHIPS {
            warnings.push(format!(
                "{} relationships were found; the first {MAX_RELATIONSHIPS} are listed",
                found.len()
            ));
        }
        let relationships = found
            .iter()
            .take(MAX_RELATIONSHIPS)
            .map(|l| s.relationship(&rev, l))
            .collect::<Result<Vec<_>>>()?;

        let mut revisions: Vec<RevisionEntry> = spans
            .iter()
            .map(|x| RevisionEntry {
                revision_id: x.revision_id.clone(),
                title: x.title.clone(),
                publication_status: status_of(&x.revision_id),
                admitted_at: x.admitted_at.clone(),
                first_published_at: x.first_published_at.clone(),
                last_published_at: x.last_published_at.clone(),
            })
            .collect();
        revisions.reverse();
        if revisions.len() > MAX_REVISIONS {
            warnings.push(format!(
                "{} revisions exist; the newest {MAX_REVISIONS} are listed",
                revisions.len()
            ));
            revisions.truncate(MAX_REVISIONS);
        }

        let withdrawal = match publication_status {
            PublicationStatus::Withdrawn => s
                .reader
                .work_status_at(&work, &reference.created_at)?
                .filter(|w| w.state == WorkState::Withdrawn)
                .map(|w| Withdrawal {
                    observed_at: w.observed_at,
                    version: w.provider_version,
                    reason: w.reason,
                }),
            _ => None,
        };
        if withdrawal.is_some() {
            warnings.push(
                "the item was withdrawn at its source; do not use it as current evidence".into(),
            );
        }
        let citation = s.cite(&rev, None)?;
        let content_truncated = rev.content.chars().count() > MAX_CONTENT_CHARS;
        Ok(ItemResponse {
            schema_version: SCHEMA_VERSION.into(),
            status: view.status,
            snapshot_id: snapshot_id(&publication),
            as_of: as_of
                .filter(|_| publication.id == reference.id)
                .unwrap_or(&publication.created_at)
                .to_owned(),
            snapshot: view.snapshot,
            item: Item {
                work_id: rev.work_id,
                revision_id: rev.revision_id,
                kind: rev.kind,
                title: rev.title,
                publication_status,
                review_state: rev.review_state,
                version: rev.version_label,
                topics: s.reader.topics_of(publication.id, &work)?,
                withdrawal,
                citation,
                content: if content_truncated {
                    rev.content.chars().take(MAX_CONTENT_CHARS).collect()
                } else {
                    rev.content
                },
                content_truncated,
            },
            revisions,
            relationships,
            coverage: view.coverage,
            warnings,
        })
    }

    // ---- get_source_status --------------------------------------------------------------------------

    pub fn source_status(&self, req: &StatusRequest) -> Result<StatusResponse> {
        let s = self.session()?;
        let selected = select_sources(
            &s.sources,
            req.source_id.as_deref(),
            req.project.as_deref(),
            None,
        )?;
        let mut warnings = self.warnings();
        let current = s.reader.current_publication()?;
        let (counts, published) = match &current {
            Some(p) => (
                s.reader.member_counts(p.id, &self.scope)?,
                s.recorded(p, &self.scope)?,
            ),
            None => {
                warnings.push("no snapshot has been published yet".into());
                (vec![], vec![])
            }
        };
        let topics = s.reader.topic_coverage(&self.scope)?;
        let mut sources = Vec::new();
        for i in &selected {
            let published = published
                .iter()
                .find(|p| p.source_id == i.source_id)
                .cloned();
            warnings.extend(source_warnings(i, published.as_ref()));
            let topics: Vec<&TopicCoverage> = topics
                .iter()
                .filter(|t| t.source_id == i.source_id)
                .collect();
            warnings.extend(topics.iter().filter_map(|t| topic_warning(t)));
            sources.push(SourceStatus {
                source_id: i.source_id.clone(),
                display_name: i.display_name.clone(),
                kind: match i.kind {
                    SourceKind::Git => SourceType::Git,
                    SourceKind::Arxiv => SourceType::Arxiv,
                    SourceKind::GithubRelease => SourceType::GithubRelease,
                    SourceKind::Other => SourceType::Other,
                },
                license: i.license.clone(),
                attribution: i.attribution.clone(),
                visibility: i.visibility.clone(),
                freshness: i.freshness,
                stale_after_secs: i.stale_after_secs,
                last_successful_refresh: i.last_success_at.clone(),
                last_attempt_at: i.last_attempt_at.clone(),
                last_attempt_outcome: i.last_attempt_outcome.map(|o| match o {
                    SyncOutcome::Succeeded => AttemptOutcome::Succeeded,
                    SyncOutcome::Partial => AttemptOutcome::Partial,
                    SyncOutcome::Failed => AttemptOutcome::Failed,
                }),
                consecutive_failures: s.reader.sync_stats(&i.source_id)?.consecutive_failures,
                published_items: counts
                    .iter()
                    .filter(|(id, _, _)| *id == i.source_id)
                    .map(|(_, kind, n)| KindCount {
                        kind: *kind,
                        items: *n,
                    })
                    .collect(),
                topics: topics
                    .into_iter()
                    .map(|t| TopicStatus {
                        topic: t.topic.clone(),
                        title: t.title.clone(),
                        complete: t.complete,
                        covered_to: t.covered_to.clone(),
                        checked_at: t.checked_at.clone(),
                    })
                    .collect(),
                published,
            });
        }
        if s.sources.is_empty() {
            warnings.push("no source is configured".into());
        }
        let status = match &current {
            None => Status::Unavailable,
            Some(_) => overall(
                &selected.iter().map(|i| i.freshness).collect::<Vec<_>>(),
                sources.iter().any(|x| incomplete(x.published.as_ref())),
            ),
        };
        Ok(StatusResponse {
            schema_version: SCHEMA_VERSION.into(),
            status,
            snapshot_id: current.as_ref().map(snapshot_id),
            published_at: current.map(|p| p.created_at),
            oldest_published_at: s.reader.earliest_publication()?.map(|p| p.created_at),
            checked_at: s.now,
            sources,
            warnings,
        })
    }

    // ---- ortak --------------------------------------------------------------------------------------

    /// Cevabın dayandığı yayın ve kapsam. Güncel okuma bugünkü sağlığı, geçmiş okuma yayına kaydedilmiş olanı bildirir.
    fn view(
        &self,
        s: &Session,
        publication: &PublicationInfo,
        current: &Option<PublicationInfo>,
        as_of: Option<&str>,
        consulted: &[&SourceInfo],
    ) -> Result<View> {
        let recorded: Vec<SnapshotSource> = s
            .recorded(publication, &self.scope)?
            .into_iter()
            .filter(|r| consulted.iter().any(|i| i.source_id == r.source_id))
            .collect();
        let is_current = current.as_ref().is_some_and(|c| c.id == publication.id);
        let mut warnings = Vec::new();

        let (sources, status) = if is_current && as_of.is_none() {
            for i in consulted {
                let r = recorded.iter().find(|r| r.source_id == i.source_id);
                warnings.extend(source_warnings(i, r));
            }
            let sources: Vec<SourceCoverage> = consulted.iter().map(|i| live_coverage(i)).collect();
            let status = overall(
                &sources.iter().map(|c| c.freshness).collect::<Vec<_>>(),
                recorded.iter().any(|r| incomplete(Some(r))),
            );
            (sources, status)
        } else {
            if !is_current {
                warnings.push(format!(
                    "reading the snapshot of {}, not the current one",
                    publication.created_at
                ));
            }
            if as_of.is_some_and(|t| t > s.now.as_str()) {
                warnings.push(
                    "as_of is in the future; a later publication can change this answer".into(),
                );
            }
            if recorded.is_empty() && !consulted.is_empty() {
                warnings.push("source coverage was not recorded for this snapshot".into());
                (vec![], Status::Partial)
            } else {
                let sources: Vec<SourceCoverage> = recorded
                    .iter()
                    .filter_map(|r| {
                        let i = consulted.iter().find(|i| i.source_id == r.source_id)?;
                        Some(SourceCoverage {
                            source_id: r.source_id.clone(),
                            display_name: i.display_name.clone(),
                            freshness: r.freshness,
                            last_successful_refresh: r.refreshed_at.clone(),
                        })
                    })
                    .collect();
                for r in &recorded {
                    if r.freshness != Freshness::Fresh {
                        warnings.push(format!(
                            "source {} was {} when this snapshot was published",
                            r.source_id,
                            freshness_word(r.freshness)
                        ));
                    }
                    if incomplete(Some(r)) {
                        warnings.push(incomplete_warning(&r.source_id));
                    }
                }
                let status = overall(
                    &sources.iter().map(|c| c.freshness).collect::<Vec<_>>(),
                    recorded.iter().any(|r| incomplete(Some(r))),
                );
                (sources, status)
            }
        };
        Ok(View {
            snapshot: Snapshot {
                published_at: publication.created_at.clone(),
                is_current,
                sources: recorded,
            },
            coverage: Coverage {
                published_watermark: publication.watermark.clone(),
                sources,
            },
            status,
            warnings,
        })
    }
}

struct View {
    snapshot: Snapshot,
    coverage: Coverage,
    status: Status,
    warnings: Vec<String>,
}

impl Session {
    fn recorded(&self, p: &PublicationInfo, scope: &Scope) -> Result<Vec<SnapshotSource>> {
        Ok(self
            .reader
            .publication_sources(p.id, scope)?
            .into_iter()
            .map(|r| SnapshotSource {
                source_id: r.source_id,
                source_version: r.cursor,
                refreshed_at: r.refreshed_at,
                complete: r.complete,
                freshness: r.freshness,
            })
            .collect())
    }

    /// `line`: içeriğe göre göreli satır; verilirse atıf o satıra daraltılır.
    fn cite(&self, rev: &StoredRevision, line: Option<u32>) -> Result<EvidenceCitation> {
        let source = self
            .sources
            .iter()
            .find(|i| i.source_id == rev.source_id)
            .ok_or_else(|| QueryError::Internal(format!("source of {} is missing", rev.work_id)))?;
        let mut locator = rev.locator.clone();
        if let (
            Some(n),
            Locator::Git {
                line_start,
                line_end,
                ..
            },
        ) = (line, &mut locator)
        {
            // Bölüm kayıtlarında `line_start` dosyaya göre mutlaktır, `n` içeriğe göre göreli.
            let absolute = line_start.unwrap_or(1) + n - 1;
            *line_start = Some(absolute);
            *line_end = Some(absolute);
        }
        let citation = EvidenceCitation {
            source_id: rev.source_id.clone(),
            work_id: rev.work_id.clone(),
            revision_id: rev.revision_id.clone(),
            uri: uri(&locator),
            locator,
            evidence_kind: match source.kind {
                SourceKind::Git => EvidenceKind::InternalDocument,
                SourceKind::Arxiv => EvidenceKind::AuthorReport,
                SourceKind::GithubRelease => EvidenceKind::MaintainerReport,
                SourceKind::Other => EvidenceKind::Other,
            },
            license: source.license.clone(),
            attribution: source.attribution.clone(),
            dates: rev.dates.clone(),
        };
        let problems = validate_citation(&Citation {
            source_id: citation.source_id.clone(),
            work_id: citation.work_id.clone(),
            revision_id: citation.revision_id.clone(),
            locator: citation.locator.clone(),
            license: citation.license.clone(),
            attribution: citation.attribution.clone(),
            dates: citation.dates.clone(),
        });
        if problems.is_empty() {
            Ok(citation)
        } else {
            Err(QueryError::Internal(format!(
                "invalid citation: {problems:?}"
            )))
        }
    }

    fn relationship(&self, item: &StoredRevision, l: &Link<'_>) -> Result<Relationship> {
        let stated_in = match l.direction {
            Direction::Outgoing => item,
            Direction::Incoming => l.other,
        };
        let line = stated_in
            .content
            .lines()
            .nth(l.mention.line as usize - 1)
            .unwrap_or_default();
        let around: HashSet<String> = token_list(&l.mention.text).into_iter().collect();
        Ok(Relationship {
            direction: l.direction,
            relation: Relation::Mentions,
            ambiguous: l.ambiguous,
            work_id: l.other.work_id.clone(),
            kind: l.other.kind,
            title: l.other.title.clone(),
            review_state: l.other.review_state,
            citation: self.cite(l.other, None)?,
            evidence: LinkEvidence {
                matched_text: l.mention.text.clone(),
                snippet: shorten(line, &around),
                citation: self.cite(stated_in, Some(l.mention.line))?,
            },
        })
    }
}

fn snapshot_id(p: &PublicationInfo) -> String {
    format!("pub:{}", p.id)
}

/// `as_of` verilmediyse güncel yayın. Hiç yayın yoksa `None`; yayın var ama hepsi daha yeniyse açık hata.
fn resolve(
    s: &Session,
    as_of: Option<&str>,
    current: &Option<PublicationInfo>,
) -> Result<Option<PublicationInfo>> {
    let Some(t) = as_of else {
        return Ok(current.clone());
    };
    if let Some(p) = s.reader.publication_as_of(t)? {
        return Ok(Some(p));
    }
    match s.reader.earliest_publication()? {
        None => Ok(None),
        Some(first) => Err(QueryError::new(
            ErrorCode::AsOfOutOfRange,
            format!(
                "no snapshot is retained for {t}; the oldest one was published at {}",
                first.created_at
            ),
        )),
    }
}

fn check_time(t: &str) -> Result<&str> {
    validate_utc(t).map_err(|_| {
        QueryError::invalid("as_of must be a real UTC time in the form YYYY-MM-DDTHH:MM:SSZ")
    })?;
    Ok(t)
}

/// Hata metinlerinde girdi yankılandığı için kimliklerin boyu sınırlıdır.
fn bounded(id: &str) -> Result<&str> {
    if id.len() > MAX_ID_CHARS {
        return Err(QueryError::invalid(format!(
            "ids are at most {MAX_ID_CHARS} characters"
        )));
    }
    Ok(id)
}

fn parse_source(id: &str) -> Result<SourceId> {
    SourceId::parse(bounded(id)?).map_err(|e| QueryError::invalid(format!("source_id: {e}")))
}

/// Süzgece uyan görünür kaynaklar. Süzgeç verilip hiçbiri uymazsa hata: "sonuç yok" demek kaynağın tarandığını ima ederdi.
/// Yetki dışı kaynak ile var olmayan kaynak aynı metni alır.
fn select_sources<'a>(
    sources: &'a [SourceInfo],
    source_id: Option<&str>,
    project: Option<&str>,
    scope: Option<ScopeFilter>,
) -> Result<Vec<&'a SourceInfo>> {
    let wanted = source_id.map(parse_source).transpose()?;
    if let Some(p) = project {
        bounded(p)?;
    }
    let out: Vec<&SourceInfo> = sources
        .iter()
        .filter(|i| wanted.as_ref().is_none_or(|w| *w == i.source_id))
        .filter(|i| {
            project.is_none_or(|p| matches!(&i.visibility, Visibility::Project(x) if x == p))
        })
        .filter(|i| match scope {
            None => true,
            Some(ScopeFilter::Shared) => i.visibility == Visibility::Shared,
            Some(ScopeFilter::Project) => matches!(i.visibility, Visibility::Project(_)),
        })
        .collect();
    if out.is_empty() && (wanted.is_some() || project.is_some() || scope.is_some()) {
        return Err(QueryError::new(
            ErrorCode::NotFound,
            "no source you can read matches source_id, project and scope; call get_source_status without arguments to list sources",
        ));
    }
    Ok(out)
}

/// Konuyu izleyen kaynaklar. Konusu olmayan kaynak (iç belgeler) sessizce değil, uyarıyla dışarıda kalır: "sonuç yok"
/// onlar için bir şey söylemez.
fn narrow_to_topic<'a>(
    topics: &[TopicCoverage],
    consulted: Vec<&'a SourceInfo>,
    topic: &str,
) -> Result<(Vec<&'a SourceInfo>, Vec<String>)> {
    bounded(topic)?;
    let of = |i: &SourceInfo| {
        topics
            .iter()
            .find(|t| t.source_id == i.source_id && t.topic == topic)
    };
    let (kept, left): (Vec<&SourceInfo>, Vec<&SourceInfo>) =
        consulted.into_iter().partition(|i| of(i).is_some());
    if kept.is_empty() {
        let mut known: Vec<&str> = topics.iter().map(|t| t.topic.as_str()).collect();
        known.dedup();
        return Err(QueryError::new(
            ErrorCode::NotFound,
            if known.is_empty() {
                "no source you can read collects watch topics; omit topic".to_owned()
            } else {
                format!(
                    "no selected source collects that topic; known topics: {}",
                    known.join(", ")
                )
            },
        ));
    }
    let mut warnings: Vec<String> = kept.iter().filter_map(|i| topic_warning(of(i)?)).collect();
    if !left.is_empty() {
        warnings.push(format!(
            "topic was set, so these sources were not searched: {}",
            left.iter()
                .map(|i| i.source_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok((kept, warnings))
}

fn topic_warning(t: &TopicCoverage) -> Option<String> {
    (!t.complete).then(|| {
        format!(
            "topic {} is only partly checked in {} (complete up to {}); items may be missing",
            t.topic,
            t.source_id,
            t.covered_to.as_deref().unwrap_or("no point yet")
        )
    })
}

fn live_coverage(i: &SourceInfo) -> SourceCoverage {
    SourceCoverage {
        source_id: i.source_id.clone(),
        display_name: i.display_name.clone(),
        freshness: i.freshness,
        last_successful_refresh: i.last_success_at.clone(),
    }
}

fn freshness_word(f: Freshness) -> &'static str {
    match f {
        Freshness::Fresh => "fresh",
        Freshness::Stale => "stale",
        Freshness::Unavailable => "unavailable",
    }
}

fn incomplete(r: Option<&SnapshotSource>) -> bool {
    r.is_some_and(|r| r.complete == Some(false))
}

fn incomplete_warning(source: &SourceId) -> String {
    format!("the published scan of {source} hit a limit; items may be missing")
}

fn source_warnings(i: &SourceInfo, published: Option<&SnapshotSource>) -> Vec<String> {
    let mut out = Vec::new();
    match (i.freshness, &i.last_success_at) {
        (Freshness::Stale, Some(t)) => out.push(format!(
            "source {} is stale: last complete refresh {t}",
            i.source_id
        )),
        (Freshness::Unavailable, _) => out.push(format!(
            "source {} is unavailable: it has never completed a refresh",
            i.source_id
        )),
        _ => {}
    }
    if let (Some(SyncOutcome::Failed), Some(t)) = (i.last_attempt_outcome, &i.last_attempt_at) {
        out.push(format!(
            "the latest refresh of {} failed at {t}; older published data is served",
            i.source_id
        ));
    }
    if incomplete(published) {
        out.push(incomplete_warning(&i.source_id));
    }
    out
}

/// Eksik kapsam bayatlıktan ağır basar (M0 kuralı).
fn overall(freshness: &[Freshness], incomplete: bool) -> Status {
    if incomplete || freshness.contains(&Freshness::Unavailable) {
        Status::Partial
    } else if freshness.contains(&Freshness::Stale) {
        Status::Stale
    } else {
        Status::Ok
    }
}

/// En iyi eşleşen satır ve eşleşmenin çevresinden kısaltılmış metni.
fn excerpt(content: &str, terms: &HashSet<String>) -> (u32, String) {
    let (line, _) = best_line(content, terms);
    let text = content.lines().nth(line as usize - 1).unwrap_or_default();
    (line, shorten(text, terms))
}

/// Uzun satırda (tek satırlık paragraflar) pencere eşleşen ilk terimin az öncesinden başlar; baştan kesmek eşleşmeyi gizlerdi.
fn shorten(line: &str, terms: &HashSet<String>) -> String {
    let line = line.trim();
    if line.chars().count() <= SNIPPET_CHARS {
        return line.to_owned();
    }
    let mut first = 0usize;
    let mut word_start: Option<(usize, usize)> = None; // (karakter, bayt)
    for (n, (at, c)) in line.char_indices().chain([(line.len(), ' ')]).enumerate() {
        match (c.is_alphanumeric(), word_start) {
            (true, None) => word_start = Some((n, at)),
            (false, Some((start, byte))) => {
                if token_list(&line[byte..at])
                    .iter()
                    .any(|t| terms.contains(t))
                {
                    first = start;
                    break;
                }
                word_start = None;
            }
            _ => {}
        }
    }
    let start = first.saturating_sub(SNIPPET_CHARS / 4);
    let window: String = line.chars().skip(start).take(SNIPPET_CHARS).collect();
    let more = line.chars().count() > start + SNIPPET_CHARS;
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        window.trim(),
        if more { "…" } else { "" }
    )
}

/// Kesin sürüme bağlantı.
fn uri(l: &Locator) -> String {
    match l {
        Locator::External { url, .. } => url.clone(),
        Locator::Git {
            repo,
            commit,
            path,
            line_start,
            line_end,
            ..
        } => {
            let mut encoded = String::new();
            for b in path.bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
                    encoded.push(char::from(b));
                } else {
                    encoded.push_str(&format!("%{b:02X}"));
                }
            }
            // `plain=1`: GitHub satır bağlantısını yalnızca kaynak görünümünde çözer, işlenmiş Markdown'da değil.
            let lines = match (line_start, line_end) {
                (Some(a), Some(b)) if a == b => format!("?plain=1#L{a}"),
                (Some(a), Some(b)) => format!("?plain=1#L{a}-L{b}"),
                _ => String::new(),
            };
            format!("https://github.com/{repo}/blob/{commit}/{encoded}{lines}")
        }
    }
}

/// Cevap, dondurulmuş v1 zarfı olarak da okunabilmeli ve onun kurallarından geçmeli.
fn check_v1(response: &SearchResponse) -> Result<()> {
    let internal = |m: String| QueryError::Internal(format!("response violates cvm.v1: {m}"));
    let json = serde_json::to_value(response).map_err(|e| internal(e.to_string()))?;
    let v1: ResponseEnvelope = serde_json::from_value(json).map_err(|e| internal(e.to_string()))?;
    let problems = validate(&v1);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(internal(problems.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_line_is_shortened_around_the_match() {
        let line = format!("{} needle ğüş {}", "filler ".repeat(60), "tail ".repeat(60));
        let terms: HashSet<String> = ["needle".to_owned()].into();
        let s = shorten(&line, &terms);
        assert!(
            s.contains("needle") && s.starts_with('…') && s.ends_with('…'),
            "{s}"
        );
        assert!(s.chars().count() <= SNIPPET_CHARS + 2);
        assert_eq!(shorten("  short needle ", &terms), "short needle");
    }

    #[test]
    fn a_git_uri_pins_the_commit_and_escapes_the_path() {
        let l = Locator::Git {
            repo: "o/r".into(),
            git_ref: "main".into(),
            commit: "a".repeat(40),
            path: "docs/a b#ş.md".into(),
            section: None,
            line_start: Some(3),
            line_end: Some(5),
        };
        assert_eq!(
            uri(&l),
            format!(
                "https://github.com/o/r/blob/{}/docs/a%20b%23%C5%9F.md?plain=1#L3-L5",
                "a".repeat(40)
            )
        );
    }
}
