//! Araç girdileri. Alan açıklamaları doğrudan araç şemasına gider (İngilizce).
//! Bilinmeyen alan reddedilir: yazım hatası yapılmış bir süzgeç sessizce yok sayılırsa cevap yanıltıcı olur.

use cvm_core::envelope::WorkKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MAX_QUERY_CHARS: usize = 500;
pub const MAX_LIMIT: u32 = 20;
pub const DEFAULT_LIMIT: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeFilter {
    /// Only sources open to every caller.
    Shared,
    /// Only sources restricted to the caller's own project.
    Project,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    /// Free-text question or keywords, e.g. "What was decided in ADR 0019?" (1-500 characters).
    #[schemars(length(min = 1, max = 500))]
    pub query: String,
    /// Only return these item types. Omit for all types.
    #[serde(default)]
    pub kinds: Option<Vec<WorkKind>>,
    /// Only search this source, e.g. "src:cassandra". Use get_source_status to list sources.
    #[serde(default)]
    pub source_id: Option<String>,
    /// Only search sources that belong to this project. Cannot widen the caller's access.
    #[serde(default)]
    pub project: Option<String>,
    /// Only search shared sources, or only project-restricted ones. Cannot widen the caller's access.
    #[serde(default)]
    pub scope: Option<ScopeFilter>,
    /// Only return papers and releases collected for this watch topic, e.g. "evaluation-and-agents". get_source_status
    /// lists the topics. Internal documents have no topic and are left out.
    #[serde(default)]
    pub topic: Option<String>,
    /// Read the snapshot that was current at this UTC time (YYYY-MM-DDTHH:MM:SSZ). Omit for the current snapshot.
    #[serde(default)]
    pub as_of: Option<String>,
    /// Maximum number of results per page (1-20, default 5).
    #[serde(default)]
    #[schemars(range(min = 1, max = 20))]
    pub limit: Option<u32>,
    /// Opaque next_cursor from the previous page. Repeat the same query, filters and as_of with it.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemRequest {
    /// Stable item ID (work_id) from a search result or relationship, e.g. "work:cassandra/hypothesis-027".
    pub item_id: String,
    /// Exact immutable revision to read. Cannot be combined with as_of.
    #[serde(default)]
    pub revision_id: Option<String>,
    /// Read the item as it was at this UTC time (YYYY-MM-DDTHH:MM:SSZ). Pass a previous response's as_of to stay on
    /// the same snapshot while following relationships.
    #[serde(default)]
    pub as_of: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusRequest {
    /// Only report this source, e.g. "src:cassandra". Omit for every source the caller may see.
    #[serde(default)]
    pub source_id: Option<String>,
    /// Only report sources that belong to this project.
    #[serde(default)]
    pub project: Option<String>,
}
