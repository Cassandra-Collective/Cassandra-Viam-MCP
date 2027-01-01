# M1 Developer Guide: Storage and Versioning Layer

This guide documents what Milestone 1 built, how it works, how it was tested, and what is still open.
It is written for developers who will extend the store (M2 and later) or review it.

> **Update (M2):** migration `0003_sync_support.sql` and the `revision_location`, `source_lease`, and `sync_request`
> tables were added after this guide was written, and test counts have grown. See [`m2-developer-guide.md`](m2-developer-guide.md)
> for the current state. Everything below describes the M1 release.

| | |
| --- | --- |
| **Crate** | `crates/cvm-store` |
| **Exit criterion** | With fixture data, revision insertion, publication, and FTS rebuild tests pass. |
| **Status** | Met. `cargo test --workspace --locked`: **84 passed, 0 failed, 1 ignored** (deliberate, see [Known gaps](#6-known-gaps-and-open-decisions)). |
| **Toolchain** | Rust 1.89.0 (pinned in `rust-toolchain.toml`), `rmcp =3.11.0`, `rusqlite =0.40.2` (bundled SQLite with FTS5). |
| **Related** | [`m1-storage.md`](m1-storage.md) (design notes), [`decisions/0001-fts-ranking-and-scope-isolation.md`](decisions/0001-fts-ranking-and-scope-isolation.md) (open decision) |

---

## 1. What M1 delivers

M1 is the storage layer only. It does not fetch anything, and it is not yet wired into the MCP server.

**In scope (done):**

- SQLite schema with versioned, checksummed migrations.
- Immutable source revisions, with the "current" revision expressed as publication membership.
- Atomic publication: a new snapshot becomes visible in one transaction, or nothing changes.
- Separate date fields: `published_at`, `source_updated_at`, `discovered_at`, `admitted_at` on the revision, and `reviewed_at` on an append-only review event.
- Source health that distinguishes the last attempt from the last complete success.
- An FTS5 index that is a rebuildable projection of published revisions.
- Scope-aware reads (shared vs. project-private) enforced inside SQL.
- A single `Writer` and a read-only `Reader`.
- A maintenance CLI (`cvm-store`) and an importer that loads the M0 fixture corpus through the real ingestion path.

**Out of scope (later milestones):**

| Not in M1 | Where it lands |
| --- | --- |
| Git, arXiv and GitHub Releases adapters, sync scheduling, webhooks | M2 / M4 |
| Wiring `cvm-mcp` tools to the store (cursor, `as_of`, `get_item`, `get_source_status`) | M3 |
| Claim and review workflow | M5 |
| Ranking quality (relevance targets) | M6 |
| Authentication and hard scope isolation | M7 |
| Backup and restore drills | M8 |

## 2. Repository layout

```
crates/cvm-core     Domain core from M0 (IDs, v1 envelope, fixtures, path policy, M0 in-memory search)
crates/cvm-mcp      M0 stdio MCP adapter (still uses the in-memory search)
crates/cvm-store    M1 storage layer
  migrations/       0001_initial_schema.sql, 0002_fts_projection.sql
  src/migrate.rs    Embedded migration runner (versioned, checksummed)
  src/db.rs         Connection setup (pragmas, read-only mode, schema version check)
  src/model.rs      Input and output types (NewSource, NewRevision, PublishRequest, Hit, ...)
  src/writer.rs     The single writer
  src/reader.rs     The read-only reader
  src/fts.rs        FTS5 query construction and Turkish folding
  src/import.rs     Fixture importer (M0 corpus -> store)
  src/bin/          cvm-store maintenance CLI
  tests/            Integration tests (see section 5)
fixtures/m0         Synthetic corpus and gate data from M0
```

`cvm-store` reuses M0's domain types: `WorkId`, `RevisionId`, `SourceId`, `Locator`, `Visibility`, `ReviewState`,
`WorkKind`, `SourceDates`, and `Scope`.

## 3. Quick start

```bash
cargo test --workspace --locked          # full suite (needs no network after the first fetch)

# maintenance CLI
cargo run -p cvm-store -- migrate        viam.db
cargo run -p cvm-store -- import-fixture viam.db       # empty store only
cargo run -p cvm-store -- check          viam.db       # exit code 1 if any problem is found
cargo run -p cvm-store -- rebuild-fts    viam.db       # rebuilds the index, then verifies
cargo run -p cvm-store -- stats          viam.db
cargo run -p cvm-store -- search         viam.db "context compaction" --project proj-alpha --limit 5
```

Exit codes: `0` success, `1` error or integrity problem, `2` usage error.
`*.db`, `*.db-wal`, and `*.db-shm` are git-ignored.

## 4. How it works

### 4.1 Data model

```
source ─┬─< work ─< source_revision ─< review_event       revisions are immutable; reviews are append-only
        ├─< sync_run                                      staging_cursor is NOT the publication watermark
        └── source_health                                 last attempt is separate from last complete success

publication ─< publication_member >─ source_revision      each publication lists exactly one revision per work
current_publication (single row)                          the snapshot readers see
published_revision (view) ──> revision_fts (FTS5)         only revisions that were ever published are indexed
```

**"Current" is not a property of a revision. It is membership in a publication.** When a new version arrives, the
old revision is neither deleted nor flagged. A new publication simply lists a different revision for that work.
Because of this, `as_of` reads, rollback, and change history need no extra mechanism.

Identifier formats (frozen in M0):

| ID | Format | Notes |
| --- | --- | --- |
| Source | `src:<slug>` | e.g. `src:cassandra-synthetic` |
| Work | `work:<source-slug>/<slug>` | The source slug must match the work's source. |
| Revision | `rev:<source-slug>/<slug>@<16 hex>` | Derived from the content: first 8 bytes of SHA-256, hex. |

Timestamps are RFC 3339 UTC text in the exact form `YYYY-MM-DDTHH:MM:SSZ`, validated by `validate_utc`.
Lexicographic order equals chronological order, which `as_of` selection relies on.

### 4.2 Tables

| Table | Purpose | Mutable? |
| --- | --- | --- |
| `source` | Configured source: kind, license, attribution, visibility, `stale_after_secs` | Descriptive fields yes; **visibility frozen** |
| `sync_run` | One fetch attempt: outcome, `staging_cursor`, counts, error | Finished once (`running` to a final outcome) |
| `source_health` | `last_attempt_at`, `last_attempt_outcome`, `last_success_at` | Updated with each finished run |
| `work` | Stable entity (hypothesis, stage, ADR, preprint, release, note) | **Identity frozen** (`work_id`, `source_id`, `kind`) |
| `source_revision` | Immutable content, locator, and four of the five dates | **Immutable** |
| `review_event` | Review state changes and the time they occurred (`reviewed_at`) | **Append-only** |
| `publication` | One published snapshot: `created_at`, `watermark`, `note` | **Immutable** |
| `publication_member` | `(publication, work) -> revision` | **Immutable**; the revision must belong to the work |
| `current_publication` | Single row pointing at the visible publication | Moved only by `publish` / `point_current_at` |
| `published_revision` | View: revisions that appear in any publication; feeds FTS | View |
| `revision_fts` | FTS5 external-content index over `published_revision` | Projection (rebuildable) |

### 4.3 Invariants and how they are enforced

Immutability is enforced by SQL triggers, not by application code, so a bug (or a raw SQL session) cannot bypass it.

| Invariant | Mechanism |
| --- | --- |
| Revisions never change or disappear | `BEFORE UPDATE` / `BEFORE DELETE` triggers abort |
| Publications and memberships never change | Same |
| Review history is append-only | Same |
| A work's identity never changes | Trigger on `work_id`, `source_id`, `kind` |
| A source's visibility never changes | Trigger (changing it would silently re-scope history) |
| A revision ID matches its content | Checked in `add_revision`; re-checked by `verify()` |
| A membership row pairs a revision with its own work | `BEFORE INSERT` trigger on `publication_member` |
| `discovered_at <= admitted_at` | `CHECK` constraint plus an application check |
| Project sources carry a project; shared sources do not | `CHECK` constraint |
| Foreign keys hold | `PRAGMA foreign_keys = ON`; `verify()` runs `foreign_key_check` |

### 4.4 Write path (`Writer`)

| Method | Behavior |
| --- | --- |
| `Writer::open(path)` | Opens read-write, sets WAL, `synchronous = FULL`, `foreign_keys = ON`, `trusted_schema = OFF`, 5 s busy timeout, then runs pending migrations. |
| `upsert_source` | Insert or update descriptive fields. Changing visibility fails. |
| `start_sync_run` / `finish_sync_run` | A finished run updates `source_health` in the same transaction. **Only `Succeeded` advances `last_success_at`**; `Partial` and `Failed` do not. |
| `add_revision` | Idempotent. Same ID and same content returns `AlreadyPresent`; same ID with different content returns `RevisionConflict`. Rejects an ID that does not match the content, a work that does not belong to the source, a changed work identity, missing or malformed dates. |
| `record_review` | Appends a review event. An identical event is not duplicated. |
| `publish` | See below. |
| `point_current_at(id)` | Rollback: repoints `current_publication` at an existing publication. Creates nothing. |
| `rebuild_fts` | Rebuilds the FTS5 index from `published_revision`. |
| `verify` | Integrity report (empty list means healthy). See section 4.7. |

**`publish` runs in one `BEGIN IMMEDIATE` transaction:**

1. `created_at` and `watermark` may not move backwards relative to the current publication.
2. Each revision must exist, belong to the stated work, and have been admitted at or before `created_at`.
3. The previous membership is copied forward, then `set` is applied and `retire` is removed. A work may appear only once in a request.
4. If membership and watermark are both unchanged, **no new publication is created** (safe replay). If only the watermark advances, a new publication is created ("checked, nothing changed" is information).
5. Revisions published for the first time are added to the FTS5 index.
6. `current_publication` advances.

If any step fails, nothing changes and the previous publication stays readable.

### 4.5 Read path (`Reader`)

`Reader::open` uses `SQLITE_OPEN_READ_ONLY` plus `PRAGMA query_only = ON` and **never runs migrations**. If the schema
version differs from what the build expects it returns `SchemaMismatch`.

| Method | Behavior |
| --- | --- |
| `current_publication`, `publication_as_of(ts)`, `publication_count` | Snapshot selection. `as_of` returns the latest publication created at or before `ts`. |
| `members(publication_id, scope)` | Membership (work to revision), scope-filtered. |
| `search(publication_id, scope, query, limit)` | FTS5 search over the members of that publication. `limit` is clamped to 1..=50. |
| `revision(id, scope)` | One revision, or `None` if it does not exist **or is not visible** (the two cases are indistinguishable). |
| `history(work, scope)` | All revisions of a work in admission order. |
| `source_coverage(scope, now)` | Freshness per visible source (see below). |
| `counts()` | Row counts for diagnostics. |

**Scope** is applied inside SQL, before ranking and `LIMIT`. Invisible rows are never scored, counted, or listed.
A shared-scope caller does not even see that a private source exists in the coverage list.

**Freshness** is computed at read time:
no complete success means `Unavailable`; `now - last_success_at > stale_after_secs` means `Stale`; otherwise `Fresh`.
Default thresholds by `SourceKind`: Git 2 h, GitHub Releases 12 h, arXiv 36 h, Other 24 h.
These defaults are hard-coded for now (see known gaps).

### 4.6 The FTS5 projection

- `revision_fts` is an **external-content** table whose content source is the view `published_revision`.
  Incremental indexing at publish time and `rebuild` read from the same view, so a rebuilt index gives
  bit-identical rankings (tested).
- **Only published revisions are indexed.** Staged content never affects search results or ranking statistics.
- **Query construction** (`fts::match_expression`): user text is never passed to `MATCH` directly. It is split on
  non-alphanumeric characters, folded, deduplicated, capped at 16 terms, each term quoted, and joined with `OR`.
  FTS5 syntax characters (`"`, `*`, `NEAR`, `:`, `-`, `AND`/`OR`/`NOT`) therefore cannot be executed. A query with no
  usable terms returns an empty result, not an error.
- **Turkish folding.** `unicode61` strips diacritics on `ç ş ğ ö ü` but does not equate dotless `ı` or dotted `İ`
  with `i`. The view and `fts::fold` apply the same fold, so `calisma` matches `çalışma`.
- **Ranking:** `bm25(revision_fts, 4.0, 1.0)` (title weight 4, body weight 1), ordered by score and then `work_id`
  for deterministic ties. In SQLite a *smaller* bm25 value is better. The value is not comparable across queries or
  publications and must not be exposed to MCP clients (see the decision record).

### 4.7 Integrity checking (`verify`)

`Writer::verify()` (also `cvm-store check`) reports a problem if any of these fail:

1. SQLite `integrity_check`.
2. `foreign_key_check`.
3. Schema version equals the latest known migration.
4. FTS5 `integrity-check` against the content view.
5. The number of indexed documents equals the number of published revisions.
6. Publications exist but none is current.
7. Any revision whose stored digest or ID no longer matches its content (recomputed for every revision).

### 4.8 Migrations

- Migrations are embedded SQL files, applied in order inside one `BEGIN IMMEDIATE` transaction.
- Each applied migration is recorded in `schema_migrations` with a SHA-256 checksum. Line endings are normalized
  (CRLF to LF) before hashing, so a Windows checkout produces the same checksum.
- The runner refuses to start if an applied migration was edited, if the applied list is not a prefix of the known
  list, or if the database contains a migration this build does not know (newer database).
- **Rule:** never edit a migration that has been applied anywhere. Add a new numbered file instead.

To add a migration: create `migrations/000N_name.sql`, append it to `MIGRATIONS` in `migrate.rs`, bump
`LATEST_VERSION`, and add a test.

### 4.9 Fixture importer

`import_corpus` loads the M0 corpus through the same path real ingestion will use: sources, one sync run per source,
revisions (idempotent), review events (only for non-`discovered` items), then publications.
If any work has a superseded revision, it creates **two** publications: a history snapshot and the current snapshot.
This exercises `as_of` and "only the current revision is searchable" with real data. It refuses to run against a
store that already has publications.

### 4.10 Error model

| `StoreError` variant | Meaning |
| --- | --- |
| `Sqlite`, `Json` | Underlying failures |
| `Invalid` | Bad input (dates, IDs, identity change, visibility change, populated store on import) |
| `RevisionConflict` | Same revision ID, different content |
| `PublishRejected` | A publish validation failed; nothing changed |
| `Migration` | Edited, unknown, or failed migration |
| `SchemaMismatch { found, expected }` | A reader opened a database with a different schema version |

## 5. Testing

### 5.1 Approach

- **Real SQLite, no mocks.** Every test creates a temporary database file (`tempfile`) and uses the real writer,
  reader, triggers, and FTS5. Triggers are tested by issuing raw SQL through `Writer::raw()` / `Reader::raw()`.
- **Failure paths are tested, not only happy paths:** rejected publishes, edited migrations, hostile queries,
  invalid dates, damaged indexes.
- **The M0 gates are re-run against the store** so the move from in-memory search to SQLite cannot silently
  regress what M0 guaranteed.
- **The CLI is tested as a real binary** (`CARGO_BIN_EXE_cvm-store`), end to end.

### 5.2 Test matrix (`cvm-store`: 55 run, 1 ignored)

| Suite | Tests | What it verifies |
| --- | ---: | --- |
| `migrations` | 7 | Fresh database migrates to latest; re-run is a no-op; an **edited historical migration is refused**; a **database from the future is refused**; the reader refuses an unmigrated file; the reader connection **cannot write**; checksums ignore line endings; migration versions are consecutive. |
| `revisions` | 10 | Replaying the same revision is safe; **ID must match content**; work must belong to its source; **work identity is frozen**; revisions **cannot be updated or deleted**; date rules (missing, backwards, malformed, impossible); the **five dates are stored separately**; review history is append-only and the latest event wins; **source visibility is frozen**; project/shared `CHECK` constraint. |
| `publish` | 12 | Staged revisions are invisible until published; **a rejected publish changes nothing** (pointer, count, index); untouched works carry forward; a newer revision replaces the old one in current while **history and `as_of` still return the old one**; retiring a work; request validation (time and watermark order, duplicates, retiring an unpublished work); no publishing before admission; **identical replay creates no new publication**; membership must pair a revision with its own work; publications and memberships are immutable; **rollback of the current pointer**; **sync runs track last complete success separately from attempts** (failed and partial runs do not count). |
| `search_and_scope` | 7 | **Private evidence is invisible outside its project** across `search`, `members`, `revision`, `history`, and coverage; hidden and nonexistent revisions look identical; **scope is applied before `LIMIT`**; **hostile queries never error and never widen results** (quotes, `*`, `NEAR`, SQL injection strings, NUL, Unicode, 10 000-character input); empty queries return nothing; title matches outrank body matches; deterministic tie-break and limit clamping. |
| `fts` | 5 | **Rebuild reproduces the incremental index exactly** (bit-identical scores); `verify` detects a deliberately damaged index and `rebuild` repairs it; **unpublished content never enters the index or its statistics**; diacritics and Turkish `ı`/`İ` fold correctly; the index is an external-content projection over a view. |
| `fixture_import` | 8 | The M0 corpus imports through the real ingestion path (3 sources, 5 works, 6 revisions, 2 publications, 3 review events) and passes `verify`; import into a populated store is refused; **every M0 gate question still finds its expected works in the top 5**; **store and M0 core agree on who can see what** for three scopes; the private note is visible only to its project; the versioned preprint has two revisions and `as_of` selects the right one; review state and all dates **round-trip** exactly; coverage is fresh at the watermark and stale later. |
| `scope_isolation` | 1 (+1 ignored) | A sound-comparison control passes. The **ignored** test is the executable acceptance test for the known gap in section 6. |
| `cli` | 2 | `migrate`, `import-fixture`, `check`, `rebuild-fts`, and `search` end to end through the real binary, including shared vs. project scope and refusal to re-import; usage errors exit with code 2. |
| unit (`fts.rs`) | 3 | Syntax characters are neutralized; terms are deduplicated and capped; Turkish dotted/dotless `i` folding. |

The rest of the 84: `cvm-core` 26 tests and `cvm-mcp` 3 end-to-end stdio tests (unchanged behavior from M0, now compiling and passing).

### 5.3 Running tests

```bash
cargo test --workspace --locked                                   # everything (CI runs this)
cargo test -p cvm-store                                           # storage layer only
cargo test -p cvm-store --test publish                            # one suite
cargo test -p cvm-store --test scope_isolation -- --ignored       # the known-gap test (fails today, by design)
cargo fmt --all --check                                           # CI formatting check
```

CI (`.github/workflows/ci.yml`) runs: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked`,
`cargo test --workspace --locked`, and a fixture-digest check (`scripts/rehash_corpus.py` must not change
`fixtures/m0/corpus.json`).

### 5.4 What was verified outside the test suite

- A clean extraction of the deliverable was built and tested from scratch with `--locked`.
- The CI steps were run literally in a fresh clone of the repository: `fmt`, `test --locked`, and the digest check all passed.
- A manual CLI session confirmed migrate, import, check, rebuild, and search (including shared vs. project scope).

### 5.5 What is NOT tested

Be explicit about these when reviewing:

- **Concurrency:** no test runs two writers or a writer and reader in parallel across processes. Multi-process writers rely on SQLite's own locking.
- **Crash and power-loss safety:** not exercised.
- **Performance and scale:** the corpus is 6 revisions. No benchmarks, no large-corpus behavior, no query-latency numbers.
- **Platforms:** tested on Linux only. Line-ending logic is unit-tested, not run on Windows or macOS.
- **Ranking quality:** not measured (the corpus is too small; see known gaps).
- **Static analysis:** `clippy` was not run.
- **Formatting:** verified with the distribution's `rustfmt` (not Rust 1.89's). If CI's `fmt --check` disagrees, run `cargo fmt --all` and commit.
- **Real MCP clients** (Codex, Claude, Gemini): not tested. `cvm-mcp` still uses the M0 in-memory search.
- **Backup and restore:** not implemented or tested (M8).
- **Fuzzing and property-based testing:** not used.

## 6. Known gaps and open decisions

| # | Gap | Impact | Plan |
| --- | --- | --- | --- |
| 1 | **bm25 degenerates on tiny corpora.** In the 6-document fixture many terms appear in over half the documents, so IDF is about 0. Example: the query "What was the outcome recorded in ADR 0019?" ranks the ADR second. | M0's "expected work in top 5" gate passes; top-1 quality is not representative. | Tune against the real corpus in **M6** (target: at least 80% expected-source recall in the top 5). |
| 2 | **Ranking statistics are shared across scopes (measured).** Adding private documents can reverse the order a shared-scope caller sees. Result lists and counts do not leak; the order does. | Not a security boundary until authentication exists (M7). | Per-scope indexes in **M7**; acceptance test already present as the ignored test. **Until then, do not run a shared server with project-private evidence.** M3 must not expose raw `bm25`. See ADR 0001. |
| 3 | **"Single writer" is enforced by type within one process**, and by SQLite locking across processes. A second writer waits up to 5 s, then errors; data is not corrupted. | Operational. | Run exactly one sync process. |
| 4 | **Staleness thresholds are hard-coded** in `SourceKind::default_stale_after_secs`. | Config drift from the spec. | Read from the watch catalog in M2. |
| 5 | **No pagination cursor.** `limit` is clamped to 1..=50. | Large result sets cannot be paged. | Done in M3, in `cvm-query`. |
| 6 | **Backups:** WAL mode creates `-wal` and `-shm` files; copying only the `.db` file can produce an inconsistent backup. | Data safety. | Use the SQLite backup API or `VACUUM INTO` (M8). |

## 7. Changes made to M0 code

The M0 archive did not compile when M1 started. These fixes were required before any M1 work:

1. `cvm-core/src/policy.rs`: added the missing `PartialEq, Eq` derive on `PathRule` (10 test compile errors).
2. `cvm-mcp`: `rmcp 3.8.0` resolved to `rmcp-macros 3.16.0`, which expects an API that 3.8.0 lacks
   (`reject_cursor` not found). Both are now pinned to `=3.11.0` and `main.rs` was updated to the 3.11 API
   (`ToolRouter` field, `#[tool_handler(router = ...)]`, `ServerConfig::new(...)`).
3. `cargo fmt --all` was applied. M0 files had not been through rustfmt, so CI's `fmt --check` would have failed.
   These are mechanical formatting changes only.
4. The toolchain pin moved from 1.88.0 to 1.89.0, because only 1.89 was ever built and tested.
   `rusqlite` stays at `=0.40.2` (the tested version).

No M0 fixture data or contract was changed; the fixture-digest CI check confirms `corpus.json` is unchanged.

## 8. Developer notes and troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| `SchemaMismatch { found: 0, expected: 3 }` from a reader | The file was never migrated. Run `cvm-store migrate <db>` (or open it once with `Writer`). |
| `migration N was edited after it was applied` | Someone changed an applied migration. Revert it and add a new migration instead. |
| `database has migration N which this build does not know` | The database is newer than the binary. Upgrade the binary; do not downgrade the database. |
| `database is locked` after about 5 s | Another process holds the write lock. Only one writer should run. |
| Compile error mentioning `reject_cursor` | `rmcp` and `rmcp-macros` versions drifted apart. Both must be pinned to the same exact version. |
| `cvm-store check` reports an FTS problem | Run `cvm-store rebuild-fts <db>`. The index is a projection and can always be rebuilt. |
| `publish rejected: ... admitted at ..., after this publication` | `created_at` is earlier than the revision's `admitted_at`. Use a publication time at or after admission. |
| Search returns nothing for a short or symbolic query | Terms under 2 characters are dropped; a query with no usable terms returns an empty result by design. |

Conventions:

- Keep SQL in migrations and in `writer.rs` / `reader.rs`. The only SDK-dependent code in the workspace is `cvm-mcp`.
- Every new invariant should be enforced by a trigger or constraint **and** have a test that tries to violate it through raw SQL.
- Do not expose `Hit::bm25` through any API that crosses a trust boundary (for example MCP responses).
- Timestamps are always `YYYY-MM-DDTHH:MM:SSZ`; use `validate_utc` at every entry point.

## 9. Handoff to M2

M2 (internal Git sync and publication) should build on these store contracts:

- Call `upsert_source`, then `start_sync_run` / `finish_sync_run`, passing a `staging_cursor` that is separate from the publication `watermark`.
- Admit content with `add_revision` (idempotent, so replays and webhook retries are safe) and publish with `publish`.
- Express deletions and withdrawals with `PublishRequest::retire`; history remains readable.
- Report a run as `Succeeded` only after the configured window was completely checked; use `Partial` otherwise so freshness is not overstated.
- Decide where stale thresholds come from (known gap 4) before M2 ships.
- Version labels for Git revisions (`version_label`) are available but not yet populated by any adapter; M2 should store the resolved commit there.
