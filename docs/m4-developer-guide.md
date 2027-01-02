# M4 Developer Guide: arXiv and GitHub Releases

M4 adds two external sources. Papers and release notes go through the same path as Git documents: lease, fetch, immutable
revisions, one publishing transaction, and the same three MCP tools.

| | |
| --- | --- |
| **New code** | `cvm-sync`: `http.rs`, `text.rs`, `arxiv/`, `releases.rs`, `external.rs`, `pipeline.rs`. `cvm-store`: `external.rs`, migration 0005 |
| **Changed** | `cvm-query` and `cvm-mcp` (topic filter, withdrawals, topic coverage), `cvm-core` (watch catalog), `ingest.rs` (uses the shared pipeline) |
| **Exit criterion** | Replay, overlapping window, edited release, versioned preprint and withdrawal go through the same ingestion path; partial, stale and unavailable states are reported correctly |
| **Proved by** | `crates/cvm-sync/tests/arxiv.rs`, `releases.rs`, `net.rs`; `crates/cvm-e2e/tests/m4_external.rs`; `live_external.rs` against the real services |

## 1. Quick start

```bash
cargo run -p cvm-sync -- run-once config/arxiv.example.toml             viam.db
cargo run -p cvm-sync -- run-once config/github-trl.example.toml        viam.db
cargo run -p cvm-sync -- run-once config/github-torchtitan.example.toml viam.db
cargo run -p cvm-sync -- run-once config/github-lm-eval.example.toml    viam.db
CVM_DB=viam.db cargo run -p cvm-mcp
```

Use `run-if-due` from a scheduler. Git, arXiv and releases can share one database; every process that talks to arXiv
**must** share one, because that is where the request gate lives.

The source type is the section in the file: `[git]`, `[arxiv]` or `[github_release]`. Unknown keys are rejected. Secrets are
never written in the file: `token_env` names an environment variable. No token is needed (GitHub allows 60 requests per hour
without one).

## 2. Watch catalog

`config/watch-topics.json` holds the six topics of the specification. Each has an ID, arXiv categories, keywords, exclusions,
release repositories, a page budget, and two questions with expected answers. It is validated when a source is loaded.

- A paper belongs to a topic if the topic's query returned it. It can belong to several.
- A release belongs to every topic that lists its repository.
- Assignments are append-only and visible from the first publication after they were made, so `as_of` reads do not change.
- Changing a selector makes that topic start again from `initial_days`.
- Internal Git documents have no topic.

`fixtures/m0/watch_topics.json` is still the placeholder for the synthetic M0 corpus. The collectors do not read it.

## 3. How collection works

### arXiv

1. **Search (Atom).** Per topic, by `lastUpdatedDate`, oldest first. Each window starts 120 hours before the last covered
   time, because a paper can appear days after its submission date. At the page limit the run is `partial`, what was read is
   published, and the next run continues from there.
2. **Reconciliation (OAI-PMH `arXivRaw`).** Once a day, "records changed on these days". It finds versions and withdrawals the
   search missed. New content is then read from Atom, so one version cannot produce two revisions in two formats. OAI
   datestamps are stored in `provider_datestamp`, never as publication dates.

The version is part of the stored text, so a new version whose title and abstract did not change is still a new revision. An
older version returned by a lagging index never replaces a newer one.

**Withdrawals.** arXiv's search marks them only in a free-text comment. The word alone proves nothing, so the collector asks
for the OAI record and withdraws only if the newest version is an empty one. Unconfirmed claims are reported and change
nothing. A withdrawn paper leaves the publication; its revisions stay readable, and a later version restores it.

### GitHub Releases

Identity is GitHub's numeric release ID, so a renamed tag is the same release. The REST version is pinned to `2026-03-10`.

- The first phase is conditional. If **every** stored page answers 304, the check is complete and nothing changed.
- If any page changed, the whole list is read again without conditions.
- Validators are stored only after a complete, published scan with the same configuration. A 304 to an unconditional request is
  an error.
- The commit comes from the tag list, so a moved tag creates a new revision even if the release text did not change.
- A release missing from the list is withdrawn only if asking for it directly returns 404 or 410. At most 20 are checked per run.
- Prereleases are labelled. Drafts, tags without a release, and attached files are ignored.

### Network rules (`http.rs`)

| Rule | Detail |
| --- | --- |
| Hosts | `export.arxiv.org`, `oaipmh.arxiv.org`, `api.github.com`, in code, not configurable. HTTPS only. |
| Redirects | At most 3, each checked against the same list. |
| Addresses | If a name resolves to any private, local or reserved address, nothing is contacted. |
| Limits | Response bytes, total time, pages, XML nodes, item size. No DTDs. Compressed responses are refused. |
| Rate | One request at a time per provider; for arXiv, at least 3 seconds between requests, across processes. |
| Waiting | `Retry-After` and GitHub's quota headers stop all requests to that provider until the stated time (at most 24 hours), also in later runs. |
| Retries | Network errors and 5xx: two more tries, after 5 and 20 seconds. |
| Proxies | Not supported: a proxy would resolve names itself and bypass the address check. |

### Stored fields and rights

| Source | Stored | Not stored |
| --- | --- | --- |
| arXiv | Title, authors, categories, dates, comment, abstract (metadata is CC0) | Full text, PDF |
| Releases | Tag, commit, dates, labels; notes only with `store_notes = true` | Author accounts, attached files |

`store_notes` is off by default. Turn it on after checking the repository's licence; the three example files do.

## 4. What MCP clients see

All additions to `cvm.v1` are optional fields; nothing existing changed.

| Tool | Addition |
| --- | --- |
| `search_knowledge` | Input `topic`. Results carry `topics`. Sources that do not collect the topic are not searched, and a warning names them. An unknown topic is an error that lists the known ones. |
| `get_item` | `topics`, and `withdrawal` (when, which version, the provider's reason) plus a warning. |
| `get_source_status` | `topics` per source: complete or not, covered up to when, last check. |

The topic is part of the cursor, so a cursor cannot be reused with another topic. Stale limits are 36 hours for arXiv and 12
hours for releases.

## 5. Problems found while building this

| Problem | Fix |
| --- | --- |
| **arXiv silently ignored the date window.** A date filter placed after `ANDNOT` is treated as part of the exclusion, and the first live run got papers from 2002. | The window goes before the exclusion, and a result outside the requested window fails the run. |
| **A publication stayed marked `partial`** after the missing part was read and contained nothing new. | A run also publishes when the published completeness flag is out of date. |
| TorchTitan has hundreds of CI tags; reading them all would spend the page budget for nothing. | Tag pages stop once every release tag is resolved. |

## 6. Tests

| File | What it covers |
| --- | --- |
| `cvm-sync/tests/arxiv.rs` | 26 tests with an in-memory arXiv: replay, overlap, late papers, versions, withdrawals, reconciliation, page limits and resume, provider errors, request gate, lost leases |
| `cvm-sync/tests/releases.rs` | 24 tests with an in-memory GitHub: edits, moved and renamed tags, prereleases, deletions, 304 rules, pagination, rate limits, redirects, configuration errors |
| `cvm-sync/tests/net.rs` | The real HTTP client against local sockets: size limit, slow server, truncated body, redirects, private addresses |
| `cvm-store/tests/external.rs` | Topics, status events, request gate under contention, upgrade from schema 4 |
| `cvm-e2e/tests/m4_external.rs` | The shipped catalog and configs with recorded data and internal documents in one store: all 12 catalog questions in the top 5, topic filter, withdrawal, stale provider |
| `cvm-mcp/tests/tools.rs` | The same additions through the real binary, checked against the advertised schemas |
| `cvm-sync/tests/live_external.rs` | Real arXiv and GitHub, about 10 requests, ignored by default |

```bash
cargo test --workspace --locked
cargo test -p cvm-sync --test live_external -- --ignored --nocapture --test-threads=1
```

To check that the tests can fail, 30 bugs were put into a copy of the code one at a time. Three went unnoticed in the first
round; the tests were tightened, and all 30 are now caught.

Live run on 2027-01-02: all six topics were read completely with 10 requests in about one minute (466 papers), plus 135 releases
from the three repositories.

Recorded fixtures and their rights are described in `fixtures/m4/README.md`.

## 7. Known limits

| Limit | Note |
| --- | --- |
| Duplicates are merged only by provider ID. | The plan also allows a reviewed mapping; none is defined. A paper and its release stay separate records. |
| There is no automatic retention deletion. | Raw responses are discarded after parsing. Stored revisions are kept. |
| Topic assignment is a keyword match. | Expect some unrelated papers. The selectors were checked against one week of results; tune them in the pilot. |
| The 12 questions run against a small recorded set. | They show that the path works, not ranking quality on a large corpus (M6). |
| A topic assignment is never removed, even if a selector changes. | The history stays reproducible. |
| The daily OAI pass reads about 4 MB per thousand changed records. | Set `reconcile_hours = 0` to turn it off; withdrawals are then seen only if the search returns the paper again. |
| The `ring` TLS provider is marked deprecated because it has no post-quantum key exchange. | Only public data is read. The alternative needs CMake and NASM to build. |
| External records have no relationships. | Support and contradiction links are M5. |
