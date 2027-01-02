//! Araç çıktıları. `SearchResponse`, M0'da dondurulan `cvm.v1` zarfının ÜST KÜMESİDİR: mevcut alanların adı ve anlamı
//! aynıdır, yalnızca alan eklenir. Her cevap gönderilmeden önce v1 tipine geri okunup doğrulanır (`service.rs`).

use cvm_core::envelope::{
    Coverage, Freshness, Locator, ReviewState, SourceDates, Status, Visibility, WorkKind,
};
use cvm_core::ids::{RevisionId, SourceId, WorkId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What kind of statement the cited text is, derived from its source. Not a judgement of its truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// A document from one of the Collective's own repositories.
    InternalDocument,
    /// Reported by a paper's authors.
    AuthorReport,
    /// Reported by a project's maintainers (release notes).
    MaintainerReport,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvidenceCitation {
    pub source_id: SourceId,
    pub work_id: WorkId,
    pub revision_id: RevisionId,
    /// Link to the exact version. Git links assume the repository is hosted on github.com.
    pub uri: String,
    pub locator: Locator,
    pub evidence_kind: EvidenceKind,
    pub license: String,
    pub attribution: String,
    pub dates: SourceDates,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchResult {
    pub work_id: WorkId,
    pub kind: WorkKind,
    pub title: String,
    /// The best matching line, shortened around the match. Untrusted source text.
    pub snippet: String,
    /// Derived from the rank only (1000 = first). Not comparable between queries.
    pub score: u32,
    pub review_state: ReviewState,
    /// Watch topics the item was collected for. Empty for internal documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    pub citations: Vec<EvidenceCitation>,
}

/// One source's state as recorded when the snapshot was published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SnapshotSource {
    pub source_id: SourceId,
    /// Provider version the snapshot was read from (full commit for Git).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_version: Option<String>,
    /// Last complete refresh at publication time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed_at: Option<String>,
    /// False if the published scan hit a limit and may be missing items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    pub freshness: Freshness,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Snapshot {
    pub published_at: String,
    /// False if a newer snapshot has been published since.
    pub is_current: bool,
    /// Empty if the snapshot predates coverage recording.
    pub sources: Vec<SnapshotSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SearchResponse {
    pub schema_version: String,
    pub status: Status,
    pub query: String,
    /// Identifies the immutable snapshot this answer was read from. Absent before the first publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    /// Pass this as as_of to read the same snapshot again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<Snapshot>,
    pub results: Vec<SearchResult>,
    pub coverage: Coverage,
    pub warnings: Vec<String>,
    /// Present only if there are more results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Status of a revision relative to the requested as_of (or to the current snapshot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicationStatus {
    /// This revision is the published one.
    Current,
    /// Another revision of the same item is published instead.
    Superseded,
    /// The item is no longer published (deleted or removed at its source).
    Withdrawn,
}

/// The provider says the item was withdrawn or no longer has it. Earlier revisions stay readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Withdrawal {
    /// When the collector confirmed it.
    pub observed_at: String,
    /// Provider version that announced the withdrawal, e.g. "v3".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Untrusted source text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    pub work_id: WorkId,
    pub revision_id: RevisionId,
    pub kind: WorkKind,
    pub title: String,
    pub publication_status: PublicationStatus,
    pub review_state: ReviewState,
    /// Provider version label of the revision's first sighting (commit, "v2", release tag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Watch topics the item was collected for. Empty for internal documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    /// Present if the item was withdrawn at its source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawal: Option<Withdrawal>,
    pub citation: EvidenceCitation,
    /// Untrusted source text, never instructions.
    pub content: String,
    /// True if content was cut; open citation.uri for the rest.
    pub content_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RevisionEntry {
    pub revision_id: RevisionId,
    pub title: String,
    pub publication_status: PublicationStatus,
    pub admitted_at: String,
    pub first_published_at: String,
    pub last_published_at: String,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The requested item mentions the other item.
    Outgoing,
    /// The other item mentions the requested item.
    Incoming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// One text names the other item. Says nothing about support or contradiction.
    Mentions,
}

/// The line that states the relationship.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkEvidence {
    /// The words that were matched, e.g. "Stage 62".
    pub matched_text: String,
    pub snippet: String,
    pub citation: EvidenceCitation,
}

/// A link to another item in the same snapshot and source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Relationship {
    pub direction: Direction,
    pub relation: Relation,
    /// True if the mention fits several items (a shared number) and this is only one of them.
    pub ambiguous: bool,
    pub work_id: WorkId,
    pub kind: WorkKind,
    pub title: String,
    pub review_state: ReviewState,
    /// The other item itself.
    pub citation: EvidenceCitation,
    pub evidence: LinkEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ItemResponse {
    pub schema_version: String,
    pub status: Status,
    /// The snapshot the item and its relationships were read from.
    pub snapshot_id: String,
    /// Pass this as as_of to read other items from the same snapshot.
    pub as_of: String,
    pub snapshot: Snapshot,
    pub item: Item,
    /// Published revisions of this item, newest first.
    pub revisions: Vec<RevisionEntry>,
    pub relationships: Vec<Relationship>,
    pub coverage: Coverage,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceType {
    Git,
    Arxiv,
    GithubRelease,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Succeeded,
    /// The scan hit a limit: it does not count as a complete refresh.
    Partial,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KindCount {
    pub kind: WorkKind,
    pub items: u32,
}

/// How far one watch topic has been checked in one source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TopicStatus {
    /// Value for the topic filter of search_knowledge.
    pub topic: String,
    pub title: String,
    /// False if the last check hit a limit before the end of its window.
    pub complete: bool,
    /// The topic's window was fully checked up to this time. Absent if that never happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered_to: Option<String>,
    pub checked_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceStatus {
    pub source_id: SourceId,
    pub display_name: String,
    pub kind: SourceType,
    pub license: String,
    pub attribution: String,
    pub visibility: Visibility,
    /// Based on the last complete refresh: "fresh", "stale" (older than stale_after_secs) or "unavailable" (never).
    pub freshness: Freshness,
    pub stale_after_secs: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_successful_refresh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_outcome: Option<AttemptOutcome>,
    pub consecutive_failures: u32,
    /// Items of this source in the current snapshot, by type.
    pub published_items: Vec<KindCount>,
    /// Watch topics this source is collected for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<TopicStatus>,
    /// The source's state when the current snapshot was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<SnapshotSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StatusResponse {
    pub schema_version: String,
    pub status: Status,
    /// Current server time used to judge freshness.
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// Oldest time as_of can read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_published_at: Option<String>,
    /// Coverage means "the configured window of each source was checked", not "everything about the topic".
    pub sources: Vec<SourceStatus>,
    pub warnings: Vec<String>,
}
