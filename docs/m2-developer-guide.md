# M2 Developer Guide: Internal Git Sync and Publication

This guide documents what Milestone 2 built, how it works, how it was tested, what the first run against the real
Cassandra repository taught us, and what is still open. It is written for developers who will extend the sync layer
(M3 and later) or review it.

| | |
| --- | --- |
| **Crate** | `crates/cvm-sync` (new), plus additions to `crates/cvm-store` (migration 0003) |
| **Exit criterion** | Idempotent fetch and publish, replay, deletion, and failed-publish tests pass; the previous snapshot stays readable. |
| **Status** | Met. `cargo test --workspace --locked`: **164 passed, 0 failed, 2 ignored** (both deliberate, see section 7). 16 of the passing tests are cross-milestone tests, see [`joint-tests.md`](joint-tests.md). |
| **Real-data check** | Synced the public Cassandra repository: 144 works, 144 of 144 citations verified against the mirror (section 6). |
| **Toolchain** | Rust 1.89.0 (pinned), `git` 2.x on `PATH` at runtime, `rmcp =3.11.0`, `rusqlite =0.40.2`, `toml 1`. |
| **Related** | [`joint-tests.md`](joint-tests.md), [`m1-developer-guide.md`](m1-developer-guide.md), [`m1-storage.md`](m1-storage.md), [`decisions/0001-fts-ranking-and-scope-isolation.md`](decisions/0001-fts-ranking-and-scope-isolation.md) |

---

## 1. What M2 delivers

M2 turns a Git repository into published, citable knowledge. One command fetches a repository, reads only what the
path policy allows, maps files to works, stores immutable revisions, and publishes a new snapshot atomically.

**In scope (done):**

- A hardened Git mirror: bare repository, no working tree, hooks and submodules disabled, bounded commands.
- Path-policy enforcement: symlinks, submodules, out-of-scope paths, oversized, binary, and non-UTF-8 files are rejected or skipped.
- File-to-work mapping for numbered files (hypotheses, ADRs), single files, and heading sections (experiment stages).
- Citations (locators) that carry `owner/repo`, ref, **resolved commit**, path, section, and line range.
- Rename, deletion, edit, and force-push handling.
- A run lifecycle with a per-source lease, a 30-minute fallback poll, jitter, and bounded exponential backoff.
- Partial-scan handling: a truncated scan publishes what it read and retires nothing.
- A signed GitHub webhook gate (decision logic only) that can enqueue a sync for an approved source.
- A CLI (`cvm-sync`): `run-once`, `run-if-due`, `watch`, `status`.
- Store additions: source leases, sync requests, run notes, and append-only **revision locations**.

**Out of scope (later milestones):**

| Not in M2 | Where it lands |
| --- | --- |
| arXiv and GitHub Releases adapters | M4 (done, see [`m4-developer-guide.md`](m4-developer-guide.md)) |
| Wiring `cvm-mcp` tools to the store | M3 |
| An HTTP listener for webhooks, TLS, authentication | M7 |
| Claim and review workflow | M5 |
| Backup, restore, and operational drills | M8 |

## 2. Repository layout

```
crates/cvm-sync
  src/config.rs     TOML configuration and validation
  src/git.rs        Hardened git CLI wrapper (mirror, tree listing, batched blob reads)
  src/scan.rs       Applies the path policy to a commit's immutable tree
  src/mapping.rs    Files -> works: identity, titles, sections, locators
  src/ingest.rs     One sync run (SyncEngine) and the run_if_due driver
  src/schedule.rs   Poll interval, backoff, deterministic jitter
  src/webhook.rs    HMAC-SHA256 verification and the approved-source gate
  src/time.rs       Dependency-free UTC arithmetic and the Clock abstraction
  src/bin/          cvm-sync CLI
  tests/            Integration tests against real git repositories (section 5)
crates/cvm-store
  migrations/0003_sync_support.sql
config/cassandra.example.toml   Ready-to-edit configuration for the real repository
```

## 3. Quick start

```bash
cp config/cassandra.example.toml sync.toml        # edit mirror_dir and the OWNER decisions
cargo run -p cvm-sync -- run-once   sync.toml viam.db     # one run, ignores the schedule
cargo run -p cvm-sync -- status     sync.toml viam.db     # last run, cursor, failures, next due, freshness
cargo run -p cvm-sync -- run-if-due sync.toml viam.db     # runs only when due or when a request is pending
cargo run -p cvm-sync -- watch      sync.toml viam.db --tick-secs 30
cargo run -p cvm-store -- search    viam.db "context utilization"
```

Exit codes: `0` success, no change, or not due; `1` the run failed or an error occurred; `2` usage error.
For a private repository, do not put a token in the file: set `remote_env = "CVM_CASSANDRA_REMOTE"` and export
that variable with the full URL. Credentials are stripped from error messages and run records.

## 4. How it works

### 4.1 Run lifecycle

`SyncEngine::run_once` performs these steps. Any failure after step 4 ends the run as `failed`; the previous
publication is never touched.

1. **Source row.** Upsert the source (visibility is frozen after the first insert).
2. **Lease.** Acquire the per-source lease. If another worker holds it, return `LeaseHeld`; nothing is recorded.
3. **Pending request.** If the run was triggered by a request (webhook), consume it now (only after the lease is held, so a blocked attempt never loses the request).
4. **Run record.** `start_sync_run`.
5. **Fetch** the one configured ref into the mirror, **resolve** it to a commit.
6. **No-op fast path.** If the commit equals the cursor of the last *succeeded* run, finish as `NoChange`.
7. **History check.** If the previous cursor is no longer an ancestor of the new commit (force push), flag it with a warning. A cursor that is not a commit id (for example the timestamp written by the M1 fixture importer) means "previous state unknown" and is skipped.
8. **Scan** the commit's immutable tree under the path policy, then **map** files to works.
9. **Stage.** For each work: add the revision (idempotent) or, if the content is already known, add a new *location* when its place changed or its recorded commit is no longer reachable from the new commit.
10. **Decide.** Compute `set` (works whose current revision differs) and `retire` (works no longer present, only on a *complete* scan). If nothing changed and no location moved, finish as `NoChange` without publishing.
11. **Lease check, then publish.** Renew the lease (a worker that lost it aborts), then publish in one transaction.
12. **Finish.** Record outcome, cursor, counts, warnings, and rejections; update source health; release the lease.

The cursor (the commit last fully processed) advances **only** on a `succeeded` run. A `partial` or `failed` run never
moves it, so the next run re-examines the same commit.

### 4.2 Hardened Git access

Content from a repository is untrusted. The mirror is a **bare** repository: no checkout ever happens, so no
checkout hook can run, and only the immutable object database is read.

| Measure | Mechanism |
| --- | --- |
| No hooks | `core.hooksPath=/dev/null` on every command; the mirror is created with an empty template (`--template=`) |
| No submodules | `fetch.recurseSubmodules=false`, `--no-recurse-submodules`; gitlinks (mode 160000) are rejected, never entered |
| No user or system config | `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_NOSYSTEM=1`, environment cleared except `PATH` and explicit auth variables |
| No prompts | `GIT_TERMINAL_PROMPT=0` |
| Protocol allow-list | `GIT_ALLOW_PROTOCOL=https:ssh:file` |
| Object validation | `transfer.fsckObjects=true` |
| Bounded time | Every command has a timeout (default 120 s); a hung command is killed |
| Safe ref names | Config rejects refs that start with `-` or contain `..` |
| No credential leaks | URL credentials are redacted from every error message |

Only the tree is listed (`git ls-tree -r -z --long`) and blobs are read in one batch (`git cat-file --batch`).
Unusual path bytes are handled with NUL-separated output.

### 4.3 Scan and path policy

`scan_commit` lists the tree and classifies each entry. Reads happen only for files that pass the policy.

| Situation | Result |
| --- | --- |
| Outside every allowed prefix | Skipped silently, counted |
| Allowed prefix, disallowed extension | Skipped silently, counted |
| Symlink, gitlink, oversized, binary (NUL byte), not UTF-8, `.git` path, malformed path | **Rejected**, reported with a reason |
| More in-scope files than `max_files` | Scan is **truncated**: the first `max_files` by path are read |

Rejections are information, not failures: a run with rejections still succeeds. Line endings are normalized
(CRLF to LF) so a repository-wide line-ending change does not create revisions.

### 4.4 Mapping and identity

Mapping rules are configured, ordered, and the first match wins:

| Rule | Example | Result |
| --- | --- | --- |
| `single_file` | `AGENT.md` | `work:cassandra/agent-guide` |
| `numbered_files` | `docs/hypotheses/027-x.md`, `009b-x.md` | `work:cassandra/hypothesis-027`, `hypothesis-009b` |
| `heading_sections` | `## Stage 62 - ...` in `RESULTS.md` | `work:cassandra/stage-62`, with `section` and line range |

Section boundaries run to the next level-1 or level-2 heading. Headings inside code fences are ignored. Section
anchors follow GitHub's rule (lowercase, punctuation removed, spaces to hyphens, duplicates suffixed `-1`, `-2`).

**Identity is the number, not the path.** Renaming a file keeps the same work; only its location changes.

**When several records share a number** (real data: ADR 0010 has two files, Stage 58 has 28 sections), every one of
them gets its own descriptor: `adr-0010-confirmation-report`, `stage-58-mixture-step-5000-checkpoint`. One warning is
emitted per group. Descriptors are lowercase ASCII, at most 40 characters; a truncated or non-ASCII descriptor gets a
6-character hash suffix so different headings cannot merge.

This replaced an earlier design that numbered duplicates (`stage-58-2`, `stage-58-3`, ...). The first run against the
real repository showed why that was fragile: inserting one section in the middle would silently shift the identity of
every later one and mix their histories. Descriptor ids are unaffected by insertions (tested). The cost, accepted
knowingly: **when a number goes from unique to shared, the existing record's id changes once** (its old work is
retired, a new one is created). Owners can pin ids permanently with `[[overrides]]`.

### 4.5 Staging and publication

- **New content** becomes a new immutable revision. Its `source_updated_at` is the time of the last commit that
  touched the file; `discovered_at` and `admitted_at` are the run time; `version_label` is the commit.
- **Known content** (same work, same bytes) adds no revision. If its place changed (path, section, or line range), or
  its recorded commit is not reachable from the new commit (for example it was dropped by a force push, or never existed), a new
  **location** is appended. Reachability is asked once per distinct commit.
- **`set`** lists works whose current revision differs from the scan. **`retire`** lists works that disappeared, but only
  when the scan was complete.
- **Publishing** happens when `set` or `retire` is non-empty, or when a location moved. A location-only change must
  publish because reads resolve locations as of the publication's creation time (4.6).
- **No-op runs do not publish.** A run that finds nothing new records itself and renews source health, but creates no
  publication, so a 30-minute poll does not produce 48 identical snapshots a day.
- **Partial scans** (cap hit) publish updates for the files that were read, retire nothing, record outcome `partial`, and
  leave the cursor where it was.

### 4.6 Locations: why a rename needs a new record

A revision's id is derived from its content, so a pure rename produces the *same* revision. The revision's stored
locator is its first-seen location and, being immutable, cannot be updated. M2 therefore added an append-only
`revision_location` table. Reads show a revision at its latest location **observed at or before the publication's
creation time**:

- The current publication cites the new path.
- An older publication (`as_of`) still cites the path that was current then.
- Both resolve to real content: a location always names a commit, a path, and an optional line range.

### 4.7 Scheduling

| Rule | Value |
| --- | --- |
| Fallback poll | `poll_secs` (default 1800 s) |
| Backoff after n consecutive failures | `backoff_base_secs * 2^(n-1)`, capped at `backoff_cap_secs` (60 s to 3600 s) |
| Jitter | Within plus or minus `jitter_percent` (default 10%), derived from a hash of (source, run count): deterministic, no RNG, different per source |
| Cold start | Due immediately |
| Pending request | Due immediately (poll interval ignored) |

`partial` runs neither extend nor reset the failure streak. A `succeeded` run resets it.

### 4.8 Leases

One worker per source. A lease has a holder, an acquisition time, and an exclusive expiry. It can be re-acquired by
its holder, taken over once expired, and renewed only by its holder before expiry. Before publishing, the worker renews
the lease; if that fails (another worker took over after expiry), the run ends as `failed` with "lease lost" and publishes
nothing. A crash needs no cleanup: the lease simply expires.

### 4.9 Webhook gate

`WebhookGate::handle(event, signature_header, body)` decides; it does not listen.

1. The signature (`X-Hub-Signature-256`, HMAC-SHA256, constant-time comparison) is verified **before** anything is parsed.
2. `ping` and unsupported events are ignored.
3. A push from a repository that is not approved is an error; a push to an untracked ref, or a deleted branch, is ignored.
4. Only an approved push returns `Enqueue { source }`, which the caller stores with `enqueue_sync_request`.

A webhook is a speed-up, never the source of truth. If one is lost, the fallback poll produces the same result.

### 4.10 Store changes (migration 0003)

| Addition | Purpose |
| --- | --- |
| `source_lease` | One active worker per source |
| `sync_request` | A pending "check this source now" request (one per source) |
| `sync_run.notes` | Warnings, rejected paths, excluded files, history rewrites |
| `revision_location` | Append-only places where a revision's content was observed; backfilled for existing revisions |
| `Writer::add_location`, `acquire_lease`, `renew_lease`, `release_lease`, `holds_lease`, `enqueue_sync_request`, `take_sync_request`, `sync_stats`, `current_members_of_source`, `latest_locator` | The operations above |
| `migrate_up_to(conn, n)` | Lets tests exercise upgrade paths |

## 5. Testing

### 5.1 Approach

- **Real `git`, no mocks.** Integration tests build actual repositories (commits, renames, deletions, symlinks,
  gitlinks, history rewrites) and sync them through the real engine into a real SQLite database.
- **Deterministic time.** A manual clock drives leases, backoff, and staleness; commits get fixed dates.
- **Citations are verified, not assumed.** A helper reads `commit:path` from the source repository, slices the line
  range, and requires it to equal the stored content.
- **Failure paths are first-class:** failed fetch, failed publish, lost lease, truncated scan, force push.

### 5.2 Test matrix (`cvm-sync`: 54 run, 1 ignored)

| Suite | Tests | What it verifies |
| --- | ---: | --- |
| `mapping` (unit) | 14 | GitHub-style anchors; numbered, single-file, and heading-section mapping; titles; headings inside code fences ignored; letter-suffixed numbers (`009b`); unmatched files reported and deliberate exclusions listed separately; descriptor ids for duplicates with one warning per group; **inserting a section never shifts other ids**; the documented unique-to-shared id change; long and non-ASCII descriptors stay valid and distinct; overrides pin ids; stable under input reordering; config validation |
| `schedule` (unit) | 5 | Backoff doubles then caps (no overflow); jitter is bounded, deterministic, and spreads sources; cold start and requests are due immediately; not due until the jittered interval passes; failures shorten the wait to the backoff |
| `webhook` (unit) | 6 | **HMAC-SHA256 against RFC 4231 vectors** (including a key longer than the block size); strict signature parsing; approved push enqueues only the configured source; forged or unsigned requests refused before parsing; unapproved repository, untracked ref, other events, malformed or oversized payloads |
| `time` (unit) | 4 | Epoch conversions checked against independently computed values; month, year, and leap boundaries; malformed input; manual clock |
| `git` (unit) | 2 | Credentials removed from error messages; object-id shape check |
| `sync` (integration) | 21 | See the table below |
| `cli` (integration) | 2 | `run-once`, `status`, `run-if-due` through the real binary, including failure exit codes and the missing-database error; usage and config errors |
| `live_cassandra` | 1 (ignored) | The real public repository (section 6) |

The 21 end-to-end scenarios:

| Scenario | Verifies |
| --- | --- |
| First sync | **Hypothesis, stage section, and ADR linked at one commit; every citation resolves**; one query finds all three; locator carries section and line range; dates; run record, cursor, health, notes |
| Same commit again | No new publication; source health still renewed |
| Edit a file | One new revision; old publication still shows old content; history has both |
| Line shift only | Location-only change **publishes**; old publication cites old lines, current one cites shifted lines; both resolve |
| Pure rename | Same work, no new revision; current search cites the new path; the former path is gone from current search but present `as_of` the old publication |
| Deletion | Work retired from current search; history and the revision stay readable |
| Hostile entries | Symlink, oversized, binary, non-UTF-8, gitlink rejected and reported; PNG skipped; draft excluded; none ingested; symlink target not read twice |
| File becomes a symlink | Work retired, symlink not followed |
| Planted hook | A hook in the mirror never runs (see the caveat in section 7) |
| Cap hit | `partial`; publishes only what was read; **retires nothing**; cursor not advanced; a later full run completes |
| Failed fetch | Recorded as failed; snapshot untouched and readable; backoff observed (not due at 30 s, due after the backoff); recovery resets the streak |
| Failed publish | Previous snapshot intact; revisions staged but unpublished; **retry succeeds idempotently** |
| Cold start, nothing in scope | Succeeds without inventing a snapshot; freshness reflects the successful check |
| Missing branch | Fails cleanly; source reports `Unavailable` |
| Held lease | Blocked run records nothing; expired lease is taken over; lease released after the run |
| Lost lease | A stalled worker cannot publish and does not steal the lease back |
| Force push | Detected; warning recorded; a file whose only location was a dropped commit is refreshed to a reachable commit; every citation is reachable and resolves |
| Duplicate ADR numbers | Distinct descriptor ids; one recorded warning |
| Line endings | CRLF to LF conversion creates no new revision |
| Project scope | A project-scoped source is invisible to shared and other-project readers |
| Scheduling and webhook | Cold start runs; not due again; signed webhook makes it due; request consumed; **request survives a held lease**; forged signature enqueues nothing |

Store additions (`cvm-store`, 10 tests in `sync_support`): upgrade from schema v2 backfills locations; a new
location supersedes the old for current reads; location rules and append-only triggers; **historical publications show
the location they had then**; lease acquire, expiry, renew, and release rules; request deduplication and single
consumption; run statistics (trailing failures, partial runs, last good cursor); members of one source; run notes
persist.

### 5.3 What testing caught

- **A silently skipped patch.** The change that stores `sync_run.notes` in the M1 writer was applied by a text
  replacement that found no match and said nothing. Four end-to-end tests failed because notes were never saved. A
  regression test now persists and reads back notes and errors separately. Lesson: patches must assert that they matched.
- **Two design flaws, found by the real-data run** (section 6): fragile numbered duplicate ids, and letter-suffixed
  hypothesis numbers (`009b`) not being mapped.
- **Two defects and one gap, found later by the cross-milestone tests** ([`joint-tests.md`](joint-tests.md)): a cursor written by
  the M1 importer crashed the sync; a citation could keep naming a commit that does not exist; line-precise citations
  need a relative-to-absolute line translation for section works. All fixed and covered.

### 5.4 Running tests

```bash
cargo test --workspace --locked                                              # everything (CI)
cargo test -p cvm-sync                                                       # sync layer
cargo test -p cvm-sync --test sync                                           # end-to-end scenarios
cargo test -p cvm-sync --test live_cassandra -- --ignored --nocapture        # needs network; real repository
cargo test -p cvm-store --test scope_isolation -- --ignored                  # known gap (fails today, by design)
```

## 6. First run against the real repository

Command: the live test with `config/cassandra.example.toml` (public `Cassandra-Collective/CASSANDRA`, commit
`fb3476f`). The whole run, including the network clone, took about three seconds.

| Measure | Result |
| --- | --- |
| In-scope files / skipped paths | 52 / 199 |
| Works | **144**: 27 hypotheses, 19 ADRs, 97 stage sections, 1 agent guide |
| Citations verified against the mirror | **144 of 144** (commit, path, and line range reproduce the stored content exactly) |
| Second run on the same commit | No change, no new publication |
| Unmapped files | 0 |
| Excluded by rule | 4 draft ADRs (`*.codex-draft.md`): **owner decision needed** |
| Duplicate-number groups | `adr-0010` (2), `stage-55` (2), `stage-58` (28), `stage-59` (7), `stage-61` (3) |

The first attempt produced 143 works, left `009b-...` unmapped, and emitted dozens of per-record warnings. It exposed the
two design flaws in section 5.3, both fixed before this guide was written. The repository moves, so counts will differ on later runs.

## 7. Known gaps and open decisions

| # | Gap | Impact | Plan |
| --- | --- | --- | --- |
| 1 | **The hook test could not be verified in the development sandbox.** The sandbox's `git` ignores repository hooks and most settings, so the test's control step (the planted hook firing under plain git) never ran and the test returns early, printing `INCONCLUSIVE`. | The hardening flags are in place, but their effect on hooks is **unproven until CI**, where the control step is meaningful. | The first GitHub Actions run is the first real verification. Check the job log for `INCONCLUSIVE`. |
| 2 | Private repositories and token authentication were **not tested** against a real private repository. | Redaction is unit-tested; the full auth path is not. | Verify with a real token before relying on it. |
| 3 | Only the file-level time is known: section works inherit their file's last-change time, and `published_at` is empty. | Source dates for stage sections are approximate. | Revisit if M3 needs per-section dates. |
| 4 | A number that becomes shared changes the existing record's id once (4.4). | One-time history split for that record. | Pin ids with `[[overrides]]` for records that matter. |
| 5 | A crashed worker leaves its `sync_run` row in `running` forever; there is no sweeper. | Stale rows accumulate (they are ignored by scheduling). | Add a sweeper with the operational work in M8. |
| 6 | The no-op fast path trusts the cursor. A manual `point_current_at` rollback is not re-applied until the next real change. | Operational. | Document the procedure; revisit in M8. |
| 7 | Lease renewal happens before publish only. A scan that outlasts the TTL is detected at publish time (safe), not earlier. | Wasted work, never wrong data. | Renew during long scans if repositories grow large. |
| 8 | The webhook listener, TLS, and authentication do not exist. | Webhooks cannot be received yet. | M7. |
| 9 | `watch` has no signal handling; stopping it relies on lease expiry. | None for correctness. | Optional. |
| 10 | Developed on Linux. The suite also passes on Windows 11 since M3, where symlink and hook tests are not compiled. HTTPS fetches on Windows needed `SystemRoot` in the cleared environment. | Portability. | Add a Windows CI job if needed. |
| 11 | No scale test. Blobs are re-read on every scan of a changed commit (no object-id cache). | Fine at 52 files; unknown at thousands. | Measure before raising `max_files`. |
| 12 | Partial scans publish a subset. The alternative (publish nothing until the scan is complete) is stricter but can stall ingestion forever if the cap is too low. | Design choice. | Revisit with real operations data. |

Inherited from M1 and unchanged: ranking quality (M6) and scope-isolated ranking statistics (M7, see ADR 0001).

## 8. Troubleshooting

| Symptom | Cause and fix |
| --- | --- |
| `git: ... timed out after Ns` | A fetch or listing exceeded `command_timeout_secs`. Raise it for large repositories or slow networks. |
| `git fetch: ... could not read Username` | The remote needs credentials. Set `remote_env` and export the URL with a token. |
| `scan truncated` warning, outcome `partial` | More in-scope files than `max_files`. Raise the limit. Nothing was retired. |
| `\`stage-58\` is shared by 28 records` | Expected for repeated numbers; each record has its own id. Pin ids with `[[overrides]]` if you need permanence. |
| `lease lost before publish` | Another worker took over (this run outlasted `lease_ttl_secs`). Safe: nothing was published. |
| `publish rejected: ... before the current publication` | The system clock moved backwards. Fix the clock; the next run completes. |
| Status shows `Stale` or `Unavailable` | No complete success within the threshold (Git: 2 h). Look at `cvm-sync status` and the last run's notes. |
| `mapping target ... is not allowed by [policy]` at startup | A `[[mapping]]` points somewhere the `[policy]` rules do not allow. Add the rule or fix the path. |
| Unmapped file reported | It passed the policy but no mapping rule matched its name. Add a rule or leave it. |

Inspect a run directly:

```bash
sqlite3 viam.db "SELECT sync_run_id, outcome, staging_cursor, items_seen, items_admitted, error, notes FROM sync_run ORDER BY sync_run_id DESC LIMIT 5;"
```

## 9. Handoff to M3

> M3 is done: see [`m3-developer-guide.md`](m3-developer-guide.md). Its section 4 lists problems it found in M2 and fixed.

M3 wires the MCP tools to the store. What it can rely on:

- `Reader::search(publication_id, scope, ...)` returns each hit's locator **as of that publication**, so citations are
  right for `as_of` reads.
- `Reader::sync_stats` and `source_coverage` give the inputs for `get_source_status`: last attempt, consecutive failures,
  last complete success, and freshness. Run notes explain warnings and rejections to operators.
- A cold start has no publication: `current_publication()` returns `None` and freshness reflects the last check. M3 must
  say so instead of returning an empty success.
- Do not expose `Hit::bm25` (ADR 0001).
- Line-precise citations: reuse `cvm_core::search::best_line` and `tokens` (now public). `best_line` counts relative to the
  content, so for section works translate with `locator.line_start + relative - 1`. A working prototype of the whole
  store-to-envelope conversion lives in `crates/cvm-e2e/tests/common/mod.rs` (`envelope_from_store`) and is checked against
  M0's validator and the real files.
- Locators are `Git { repo, git_ref, commit, path, section, line_start, line_end }`. Section works carry an anchor and an
  inclusive 1-based line range that was verified to reproduce the stored content.
