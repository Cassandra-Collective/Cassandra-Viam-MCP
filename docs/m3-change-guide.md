# M3 Change Guide: what was done, what changed, and why

This guide is for the developer who takes over the code. It covers the fixes made to the M0-M2 code and everything added
in M3. The tool contract (inputs, `status` values, error codes) is in a separate document:
[`m3-developer-guide.md`](m3-developer-guide.md).

| Commit | Content |
| --- | --- |
| `796ed85` | Fixes for the problems found while reviewing M0-M2 |
| `dc5bea9` | M3: three MCP tools over the published store |
| `12c49e9` | Fix for an M3 test that failed on Linux |

## 1. In short

**Before:** `cvm-mcp` offered one tool, which searched only the synthetic data embedded in the code. The real records that M2
collected from Git sat in the store, and an MCP client could not reach them.

**Now:** `cvm-mcp` reads that store and offers three tools: `search_knowledge`, `get_item` and `get_source_status`. Every answer
comes from a single publication, and every Git citation is tied to a fixed commit.

```
Git repository ──► cvm-sync ──► cvm-store ──► cvm-query ──► cvm-mcp ──► MCP client
                   (fixed)      (extended)    (NEW)         (rewritten)
```

## 2. What to do after updating

1. **Upgrade existing databases.** The schema went from version 3 to 4. The server refuses an old schema and never migrates.
   `cvm-sync` migrates on its next run. To do it by hand:

   ```bash
   cargo run -p cvm-store -- migrate viam.db
   ```

   Programs built from older code cannot open an upgraded file. Back it up first if that matters.
2. **Set `CVM_DB`.** Without it the server serves the synthetic sample data, and every answer carries a warning that says so.

   ```bash
   cargo run -p cvm-sync -- run-once config/cassandra.example.toml viam.db
   CVM_DB=viam.db cargo run -p cvm-mcp
   ```

   In PowerShell, the second command is `$env:CVM_DB = "viam.db"; cargo run -p cvm-mcp`.
3. The first sync after the upgrade does one full scan even if the commit is unchanged. This is expected (see 3.3).

## 3. Problems fixed in M0-M2

For the first three, a test that showed the problem was written first and seen to fail; then the code was fixed.
Tests: [`sync.rs`](../crates/cvm-sync/tests/sync.rs).

### 3.1 A rename could be lost

- **Symptom:** after a file moved, search kept showing the old path.
- **Cause:** the new location is stored *before* publishing. If the publish failed (lost lease, crash), the next run found the
  location already stored and reported "no change".
- **Fix:** `has_unpublished_locations` ([`ops.rs`](../crates/cvm-store/src/ops.rs)) looks for locations observed after the
  current publication. If there are any, [`ingest.rs`](../crates/cvm-sync/src/ingest.rs) publishes.
- **Test:** `a_rename_observed_by_a_run_that_failed_to_publish_is_published_by_the_next_run`

### 3.2 One of two sources syncing at the same time failed

- **Cause:** a publication was dated at the *start* of its run. A run that finished late looked older than a publication made in
  the meantime, and was rejected.
- **Fix:** `created_at` is now the moment of publishing. The watermark that all sources share never moves back either
  (`current_watermark`).
- **Test:** `two_sources_syncing_at_the_same_time_both_publish`

### 3.3 Configuration changes waited for the next commit

- **Cause:** the "no change" shortcut compared only the commit.
- **Fix:** every run stores a digest of its mapping and policy settings in `sync_run.config_digest`. The shortcut applies only
  when both the commit and the digest match.
- **Keep in mind:** if you add a setting that can change the result for the same commit, add it to
  `SyncEngine::config_digest` too.
- **Test:** `a_mapping_change_applies_without_waiting_for_a_new_commit`

### 3.4 Others

| Problem | Fix | Where |
| --- | --- | --- |
| Fetching over HTTPS did not work on Windows: the cleared environment given to Git lacked `SystemRoot` | That variable is passed through | [`git.rs`](../crates/cvm-sync/src/git.rs) |
| The source state behind a publication was not recorded | `publication_source` table, `publish_from` | [`0004_publication_coverage.sql`](../crates/cvm-store/migrations/0004_publication_coverage.sql) |
| With `ı`, `İ` and accented letters, a citation could land on the wrong line | One folding function, `fold` | [`search.rs`](../crates/cvm-core/src/search.rs) |
| Dates such as 30 February were accepted | Month lengths and leap years are checked | `validate_utc` in [`lib.rs`](../crates/cvm-store/src/lib.rs) |
| 33 tests failed on Windows because paths were written into TOML with backslashes | `toml_path` helper | [`common/mod.rs`](../crates/cvm-sync/tests/common/mod.rs) |

## 4. What M3 added

### 4.1 `cvm-query` (new crate)

All tool logic lives here, with no dependency on the MCP SDK. It can be tested without starting a process, and an SDK change
affects only `cvm-mcp`.

| File | Purpose |
| --- | --- |
| [`service.rs`](../crates/cvm-query/src/service.rs) | `Service::search`, `item`, `source_status`: validation, choice of publication, answer |
| [`request.rs`](../crates/cvm-query/src/request.rs), [`response.rs`](../crates/cvm-query/src/response.rs) | Input and output types. The JSON schemas are generated from them |
| [`cursor.rs`](../crates/cvm-query/src/cursor.rs) | Pagination cursor |
| [`rank.rs`](../crates/cvm-query/src/rank.rs) | Ranking |
| [`links.rs`](../crates/cvm-query/src/links.rs) | Links built from mentions in the text, such as "Stage 62" or "ADR 0019" |
| [`error.rs`](../crates/cvm-query/src/error.rs) | Separates errors the caller can correct from internal ones |

### 4.2 How a search request runs

1. `cvm-mcp` parses the arguments and runs the work on a separate thread, because SQLite calls block.
2. `Service::search` validates the input: length, `limit`, date, cursor.
3. A new reader is opened and pinned to one moment with `begin_snapshot`. A publication made meanwhile is not visible.
4. The publication is chosen: the cursor's if there is one, the one current at `as_of` if given, otherwise the current one.
5. FTS5 finds the candidates and `rank.rs` orders them.
6. Each result gets a citation to its best matching line.
7. The answer is read back as the frozen `cvm.v1` envelope and passed through the M0 validator.

### 4.3 Changes in the other crates

| Where | Change |
| --- | --- |
| [`cvm-store/src/serving.rs`](../crates/cvm-store/src/serving.rs) (new) | Publication-bound reads. Queries that return sources or records apply the scope filter in SQL |
| `cvm-store/src/reader.rs` | Review state can be cut off at `as_of` |
| `cvm-core` | Optional `schema` feature (JSON Schema generation) and `validate_citation` |
| [`cvm-mcp/src/main.rs`](../crates/cvm-mcp/src/main.rs) | Rewritten: three tools, output schemas, `CVM_DB` |

### 4.4 Why it was built this way

| Decision | Reason | Cost |
| --- | --- | --- |
| Order is computed from the publication's own members, not from FTS5's `bm25()` | FTS5 statistics change with every publication, so page 2 would not match page 1. Private documents would also affect the order a shared caller sees | The text of every matching record is read on each search |
| A cursor is bound to the publication, query, filters and scope | A refresh in between neither repeats nor skips results | A changed query makes the cursor invalid |
| The cursor carries no secret | It grants nothing; scope is applied again on every request | Its checksum only detects damage |
| A record outside the scope gives the same answer as a missing one | A different answer would reveal that it exists | A misconfigured scope also looks like "not found" |
| Scope is not a tool argument | A client cannot choose its own access | One process per project until M7 |
| Coverage is not invented for old publications | What was not recorded should look unrecorded | Historical reads of those publications return `partial` |

## 5. Tests

As of 2 January 2027, 214 tests pass on Windows, and the same code passes on GitHub Actions (Linux). Three tests are skipped on
purpose: two need the network and one is the scope gap left for M7.

| File | What it checks |
| --- | --- |
| [`m3_service.rs`](../crates/cvm-e2e/tests/m3_service.rs) | 26 scenarios, most over the real Git pipeline: exit criterion, cursor, `as_of`, deletion, scope |
| [`tools.rs`](../crates/cvm-mcp/tests/tools.rs) | The real server process: schemas, error separation, both protocol flows |
| [`coverage.rs`](../crates/cvm-store/tests/coverage.rs) | Migration 0004, upgrade from v3, date validation |
| [`m3_live.rs`](../crates/cvm-e2e/tests/m3_live.rs) | The real Cassandra repository (needs the network) |

```bash
cargo test --workspace --locked
cargo test -p cvm-e2e --test m3_live --locked -- --ignored --nocapture
```

To check that the tests can fail, 15 bugs were put into the code one at a time. Three went unnoticed in the first round; the
missing tests were added, and all 15 are now caught.

**When writing tests:** do not write `let s = service(&synced());`. The temporary `Env` is dropped at the end of the statement
and deletes the database. Windows hides this; on Linux the test fails. Keep the `Env` in a variable (`12c49e9` fixed this).

## 6. Common changes

- **Adding a filter to search:** add the field in `request.rs`, carry it into `Filter` in `serving.rs`, and add it to the
  `fingerprint` call in `Service::search`. If you forget the last step, an old cursor can be used on the wrong result set.
- **Changing the ranking:** raise `RANKING_VERSION` in `rank.rs`, so that old cursors are rejected.
- **Changing the schema:** do not edit a migration that has been applied; the program refuses it. Add a new file and update
  `MIGRATIONS` and `LATEST_VERSION`.
- **Adding a field to an answer:** do not change existing `cvm.v1` fields, only add.

## 7. Known gaps

- Not tried with real Codex, Claude or Gemini clients.
- In the real repository, a question about hypothesis 027 returns ADR 0019, which mentions it, first and the hypothesis second.
  Ranking quality is M6.
- 28 sections share the name "Stage 58". A mention of that number links to all of them, marked `ambiguous`.
- There is no `topic` filter; records get topics in M4.
- Scope is not a security boundary yet (M7). Do not serve private project data from a shared server.

Full list: [`m3-developer-guide.md`](m3-developer-guide.md), section 5.
