# Cross-Milestone (Joint) Tests: M0 x M1 x M2

> This describes the 16 joint tests written with M2. M3 added `m3_service.rs` (26 tests) and `m3_live.rs` to the same
> crate; see [`m3-developer-guide.md`](m3-developer-guide.md).

Per-crate tests prove that each layer works alone. They cannot see the **contracts between layers**: a value one layer
writes and another reads, an identity two layers must derive identically, a guarantee one layer makes that another
depends on. The joint tests exercise M0 (contracts, fixtures), M1 (store), and M2 (Git sync) **together**.

| | |
| --- | --- |
| **Crate** | `crates/cvm-e2e` (tests only; no production code) |
| **Size** | 16 tests in 4 files |
| **Run** | `cargo test -p cvm-e2e` (about 25 s; the model-based file dominates) |
| **Needs** | `git` on `PATH`; no network |
| **Related** | [`m2-developer-guide.md`](m2-developer-guide.md), [`m1-developer-guide.md`](m1-developer-guide.md) |

## 1. What the joint tests found

Writing them exposed three real problems that all 148 earlier tests had missed. All three are fixed and now covered.

| # | Finding | Why per-crate tests could not see it | Resolution |
| --- | --- | --- | --- |
| 1 | **A foreign cursor crashed the sync.** The M1 fixture importer records a *timestamp* as `staging_cursor`; M2 assumed the cursor is a *commit id* and asked Git whether that "commit" was an ancestor. Syncing a Git source into a store that had been populated by the importer failed. | M1 tests never run M2; M2 tests never see importer data. | A cursor that is not a commit id now means "previous state unknown" and skips the force-push check (`git::is_commit_id`). |
| 2 | **A citation could name a commit that does not exist.** M2 kept an existing location whenever the file had not moved, even when its recorded commit was unreachable (the fixture's placeholder commit, or one dropped by a force push). The citation looked valid and could not be resolved. | Needs M0 data, M1 storage, and M2 sync in one place. | The rule is no longer "did the file move?" but "is the recorded commit still reachable from the new commit?", asked once per distinct commit. This also made force-push handling more precise: only citations on dropped commits are refreshed. |
| 3 | **Line-precise citations were not reproduced, and the obvious fix would have been wrong.** M0's reference search narrows each citation to the best matching line. The store-backed path did not. M0 counts that line relative to the content, but a *section* work's locator holds absolute file lines, so a naive port cites the wrong line. | M0 never had sections; M2 never narrows. | The test adapter translates (`line_start + relative - 1`). M0's `best_line` and `tokens` became public so M3 can reuse them. A regression test checks the cited line against the real file. |

## 2. Layout and helpers

```
crates/cvm-e2e/tests/
  common/mod.rs        Lab (several sources, one store), fixture-layout configs, the adapter, canonical store dump
  fixture_roundtrip.rs M0 fixture <-> real Git <-> store (5 tests)
  m0_contract.rs       M0 envelope validator x real pipeline output (6 tests)
  determinism.rs       Same history -> identical store; restart is a no-op (2 tests)
  model_based.rs       Random Git operations vs an in-memory ground-truth model (3 tests)
```

The Git infrastructure (real repositories, manual clock, citation resolver) is reused from `cvm-sync/tests/common`
through a `#[path]` include, so there is a single implementation.

`envelope_from_store` is the key helper. It turns store data into M0's `ResponseEnvelope`, so M0's own validator can
judge what M2 published. It is a **test-side prototype of what M3 will do**: it never exposes the raw `bm25` score
(ADR 0001), narrows citations to the matching line, and returns `Unavailable` on a cold start.

## 3. Test matrix

### `fixture_roundtrip` (M0 fixture, Git, store)

Revision ids are derived from content, so identical text must get an identical id in every layer.

| Test | Proves |
| --- | --- |
| `git_built_content_gets_the_same_revision_ids_as_the_m0_fixture` | The M0 fixture's hypothesis, stage, ADR, and private note, written as files in real repositories and synced by M2, come out with the **same revision ids and content** as the fixture. Locators keep the fixture's paths, carry the real commit instead of the placeholder, and resolve against Git. |
| `every_m0_gate_question_is_answered_from_the_combined_store` | All three M0 gate questions pass against a store built from two Git syncs plus the importer. |
| `the_internal_to_external_question_spans_...` | The spec's internal-to-external question returns a Git-located internal result **and** an externally-located preprint in one result set. |
| `private_evidence_stays_private_across_all_three_layers` | The private note is invisible to shared and other-project callers, in search and in the source coverage list. |
| `syncing_git_content_identical_to_an_imported_fixture_...` | Importing the full fixture, then syncing identical content from Git, adds **zero** revisions and only moves three locations. Other sources' membership is untouched, the old publication still shows the placeholder commit, the current one shows the real commit, and `verify()` is clean. (Finding 1 and 2.) |

### `m0_contract` (M0 envelope contract x real output)

| Test | Proves |
| --- | --- |
| `everything_the_git_pipeline_publishes_satisfies_the_m0_envelope_contract` | For five queries, M0's validator reports nothing; coverage is fresh; the JSON round-trips to an equal envelope. |
| `the_validator_catches_real_tampering_...` | Eight kinds of tampering (bad commit, no citations, empty license or attribution, reviewed without a date, path escape, revision of another work, wrong schema version) are each rejected, so the positive results mean something. |
| `a_cold_start_is_an_explicit_unavailable_envelope_...` | No snapshot yields `Unavailable` with a warning, not an empty success. |
| `nothing_found_is_insufficient_evidence_...` | A query with no hits is `InsufficientEvidence`, not `Unavailable`. |
| `the_store_backed_envelope_matches_the_m0_reference_search_...` | For both scopes and all gate questions, every work found by both M0's reference search and the store has **identical citations** (ids, locator, license, attribution, dates). No private leakage in either. |
| `line_precise_citations_point_at_the_matching_line_...` | Each cited line, read from the real file at the cited commit, equals the result's snippet; for section works it lies inside the section's range. (Finding 3.) |

### `determinism`

| Test | Proves |
| --- | --- |
| `the_same_git_history_produces_byte_identical_stores_...` | Two independent runs of the same six-step history (edit, rename, delete, section growth, out-of-scope change) produce **identical dumps** of publications, members, revisions, locations, runs, and sources. |
| `restarting_the_process_changes_nothing_...` | A new process on the same database file records exactly one new run and changes nothing else. |

### `model_based` (random operations against a ground-truth model)

Three fixed seeds, 35 operations each. Operations: add, edit, rename, delete hypotheses; add and edit or delete ADRs
(numbers collide on purpose); add, edit, delete stage sections (stage numbers collide on purpose); out-of-scope
changes; CRLF conversion; hostile symlinks; **force pushes**, some of which re-add a file that existed only on a dropped
commit. After every operation the engine syncs and these invariants are checked:

1. The current membership equals what the model expects.
2. Every member's content, path, section, and lines match; the citation **resolves against real Git**; its commit is reachable from `HEAD`.
3. Each member is found by a unique token from its own content.
4. No revision is ever lost; publication count and watermark never go backwards.
5. `verify()` is clean.
6. No-op operations (out-of-scope, CRLF, symlink) publish nothing; force pushes are detected; symlinks are reported.

A diversity check requires at least ten distinct operation kinds per seed and a force push in two of the seeds, so a
passing run cannot be a lucky run of easy operations.

## 4. Do the tests have teeth? (mutation checks)

A test that has never failed has not been shown to work. These deliberate bugs were injected into the engine, the tests
were run, and the code was restored:

| Injected bug | Caught by |
| --- | --- |
| Treat a line number as absolute without translating it | `line_precise_citations_...` (it cited line 1 of `RESULTS.md`) |
| Ignore whether the recorded commit is reachable | `fixture_roundtrip` (locations stay on the placeholder commit); `cvm-sync` force-push scenario; **and, after the model was strengthened, `model_based` seeds 1 and 2** |
| Never retire works that disappeared | `model_based`, all three seeds |

The second row records an honest correction: `model_based` did **not** catch that bug at first, because its force-push
operation never re-added a file that existed only on the dropped commit. The operation was changed to do so, and the
mutation is now caught there too.

## 5. Limits of the joint tests

- **The model reuses `map_files`** to compute expected works, so it validates the pipeline (Git, scan, store,
  publication) against a ground truth, but a bug inside the mapper itself is covered only by the mapper's unit tests.
- **Random does not mean exhaustive.** Three seeds of 35 operations is a sample. The seeds are fixed so failures
  reproduce; adding seeds is a one-line change (`run(seed, ops)`).
- **The adapter is test code.** M3 must implement the real conversion. The MCP process (`cvm-mcp`) is not part of these
  tests because it is not wired to the store yet.
- **Linux only**, and `git` must be a stock build. In the development sandbox the `git` binary ignored repository
  hooks; the hook test there returned early with `INCONCLUSIVE` (see the M2 guide, section 7).
- **No scale or concurrency testing.** Two workers racing is covered by lease unit scenarios, not by a parallel stress test.

## 6. Adding a joint test

1. Put it in `crates/cvm-e2e/tests/` and start with `mod common; use common::*;`.
2. Build the world with `Lab` (several sources, one store) or `Env` (one Cassandra-like source) from `common`.
3. Drive it through the **real** engine and the **real** importer, never through store internals.
4. Assert across layers: the same id in two layers, a validator accepting real output, a citation resolving against Git.
5. Prove it can fail: break the code on purpose and watch the test go red before you rely on it.
