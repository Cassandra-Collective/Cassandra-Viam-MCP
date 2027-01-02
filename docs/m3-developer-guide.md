# M3 Developer Guide: MCP tools over the store

M3 connects the MCP process to the published store. It is the first vertical slice: a Git commit goes in through M2,
is published by M1, and comes out of an MCP tool with a citation.

| | |
| --- | --- |
| **Crates** | `crates/cvm-query` (new, no MCP SDK), `crates/cvm-mcp` (thin adapter), plus additions to `cvm-store` and `cvm-sync` (migration 0004) |
| **Exit criterion** | R1 and R3 pass on Cassandra fixtures; a pilot engineer can retrieve a hypothesis and its result with citations from a pinned commit |
| **Proved by** | `r1_a_pilot_follows_...` and `r3_age_and_source_gaps_...` in `crates/cvm-e2e/tests/m3_service.rs`; `crates/cvm-e2e/tests/m3_live.rs` against the real repository |

## 1. Quick start

```bash
cargo run -p cvm-sync -- run-once config/cassandra.example.toml viam.db
CVM_DB=viam.db cargo run -p cvm-mcp
```

| Variable | Meaning |
| --- | --- |
| `CVM_DB` | Store to serve. A missing file, an old schema, or an empty value stops the process at startup with a reason on stderr. |
| `CVM_SCOPE_PROJECT` | Project scope of this process. Not a tool argument. Not a security boundary until M7. |

Without `CVM_DB` the process serves the embedded **synthetic** fixture, and every answer carries a warning that says so.

## 2. Tools

Every answer is read from **one** immutable snapshot and says which: `snapshot_id`, and `as_of`, which can be passed back
to read the same snapshot again. Unknown arguments are rejected, so a misspelled filter is never silently ignored.

| Tool | Inputs | Notes |
| --- | --- | --- |
| `search_knowledge` | `query` (1-500 characters), `kinds`, `source_id`, `project`, `scope` (`shared` or `project`), `as_of`, `limit` (1-20, default 5), `cursor` | Filters only narrow the caller's access. One citation per result, on the best matching line. |
| `get_item` | `item_id`, and either `revision_id` or `as_of` | Text (up to 40,000 characters), citation, revisions, `publication_status` (`current`, `superseded`, `withdrawn`), relationships. |
| `get_source_status` | `source_id`, `project` | Freshness, last complete refresh, last attempt and outcome, consecutive failures, published items by type. Error text stays in the server's store because it can contain paths and addresses. |

`search_knowledge` returns a **superset of the frozen `cvm.v1` envelope**. No existing field changed. Added: `snapshot_id`,
`as_of`, `snapshot`, `next_cursor`, and per citation `uri` and `evidence_kind`. Before an answer leaves the service it is
parsed back as the v1 type and run through M0's validator.

### Status

| `status` | Meaning |
| --- | --- |
| `unavailable` | Nothing has ever been published. |
| `partial` | A consulted source has never completed a refresh, its published scan hit a limit, or coverage was not recorded for this snapshot. |
| `stale` | A consulted source is older than its limit (2 hours for Git). The last known answer is still returned. |
| `insufficient_evidence` | Sources are fine and nothing matched. |
| `ok` | None of the above. |

### Errors

| Case | Result |
| --- | --- |
| The caller can fix it | Tool result with `isError: true` and the text `{"error":{"code":"...","message":"..."}}`. No `structuredContent`, which would have to match the output schema. |
| Arguments do not fit the input schema | Also `isError: true`; the SDK writes the text and names the field. |
| Unknown tool, malformed request, server failure | JSON-RPC error. Internal details go to the log only. |

Codes: `invalid_argument`, `invalid_cursor`, `snapshot_unavailable`, `as_of_out_of_range`, `not_found`, `no_snapshot`.
An item or source outside the caller's scope gives exactly the same answer as one that does not exist.

## 3. How it works

```
cvm-mcp    SDK only: schemas, isError vs protocol error, spawn_blocking
cvm-query  service.rs  validation, snapshot selection, coverage, response assembly
           cursor.rs   opaque cursor
           rank.rs     ranking
           links.rs    mentions -> relationships
cvm-store  serving.rs  publication-bound reads; every query is scope-filtered in SQL
```

**One moment per call.** Each call opens its own reader and pins one database snapshot (`Reader::begin_snapshot`), so
results and coverage cannot come from two different moments while a sync is publishing.

**Ranking does not use `bm25()` from FTS5.** FTS5 finds the candidates; the BM25 score is computed from the snapshot's own
visible members. FTS5's statistics belong to the whole index and change with every publication, so page 2 of an old
snapshot would be ordered differently from page 1. `ARCHITECTURE.md` asks for scores that stay fixed for a publication.
It also means private documents cannot change the order a shared caller sees (the leak in ADR 0001) through these tools.
The price: the text of every matching candidate is read on every search. On the real repository (144 items, release build, one
Windows laptop) a search took 44-76 ms and `get_item` 25-30 ms. Measure again before the corpus reaches tens of
thousands of items. Ranking *quality* is still M6.

**Cursor.** Publication id and time, a digest of query, filters, `as_of` and scope, and an offset. `limit` is not part of it.
It stays on its own snapshot however many refreshes happen. It carries a checksum but no secret: anyone could build a valid
one, and that gains nothing, because scope is applied again on every call and old snapshots are readable through `as_of`.

**Coverage.** Migration 0004 records every source's state in the publishing transaction (`publication_source`: full commit, last
complete refresh, whether the scan was complete). Historical reads report that record. Current reads report today's health.
Snapshots published before the migration have no record; they say so instead of showing invented values.

**Review state** is cut off at `as_of`, so a later review does not appear in the past. Without `as_of` it is the latest.

**Relationships** come from text: `Stage 62`, `Stages 61 and 62`, `ADR 0019`, `H027`, `Hypothesis 027`, or a file name such
as `0019-window-limit.md`. Targets are members of the same snapshot and source. Each link cites the line that states it.
The only relation is `mentions`; support and contradiction are M5. A number held by several records (ADR 0010, Stage 58)
gives one link per holder, marked `ambiguous`.

## 4. Problems found in M0-M2 and fixed here

Each has a regression test that failed before the fix, except where noted.

| # | Problem | Fix |
| --- | --- | --- |
| 1 | **A rename could be lost for good.** Locations are stored before publishing. If that publish failed (lost lease, crash), the next run saw "nothing changed" and current search kept citing the old path. | A run also publishes when a current member has a location newer than the current publication. |
| 2 | **Two sources syncing at once made one fail.** A publication was dated at the *start* of its run, so the run that finished last was rejected for going back in time. | Dated at publish time; the shared watermark never moves back. |
| 3 | **Mapping or policy changes were ignored until the next commit**, because the no-op shortcut compared only the commit. | The shortcut also compares a digest of the configuration (`sync_run.config_digest`). |
| 4 | Per-source coverage was not recorded with a publication, although the specification asks for it. | Migration 0004. |
| 5 | Turkish `ı`/`İ` and accented letters matched in the index but not in `best_line`, so the citation could land on the wrong line. | One folding function, `cvm_core::search::fold`. |
| 6 | `validate_utc` accepted dates such as 30 February. | Day checked against the month. |
| 7 | **Fetching over HTTPS never worked on Windows**: the cleared environment lacked `SystemRoot`, which the network library needs. Found by the live test. | `SystemRoot` is passed through. |
| 8 | The test suite did not run on Windows: paths were written into TOML with backslashes (33 failures). | Helpers write forward slashes. The model test no longer requires the symlink step where symlinks are not created. |

## 5. Known limits

| Limit | Plan |
| --- | --- |
| No `topic` filter in M3. | Done in M4, see [`m4-developer-guide.md`](m4-developer-guide.md). |
| Ranking can put a record that quotes another above the record itself: in the real repository a question about hypothesis 027 returns ADR 0019 first and the hypothesis second. Results are judged by the top 5. | M6. |
| Ambiguous numbers add noise: hypothesis 027 has 43 links, most of them to the 28 sections called "Stage 58". At most 50 are returned, unambiguous ones first. | `[[overrides]]` in the sync config, or M5. |
| `uri` assumes `github.com`; the locator does not record the host. | When a second host appears. |
| Two publications in the same second: `as_of` selects the later one. | Accepted; `snapshot_id` shows the difference. |
| After a manual `point_current_at` rollback, `as_of` still selects by time and can return the snapshot that was rolled back. | M8, with the rollback procedure. |
| `Reader::search` keeps FTS5's shared statistics (`scope_isolation` stays ignored). The MCP tools do not use it. | M7. |
| Real MCP clients (Codex, Claude, Gemini) were not tried. Both protocol flows are tested with a scripted client. | M8 pilot. |
