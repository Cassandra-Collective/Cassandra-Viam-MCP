# Cassandra-Viam-MCP

Cassandra-Viam-MCP is Cassandra Collective's planned Rust knowledge service for AI research and engineering decisions. It will connect versioned public research to the Collective's decisions, hypotheses, and experiment results. Projects and their MCP clients will be able to see what changed, trace a result to its source, and assess whether it applies to their work.

The first release is designed around LLM architecture, training algorithms, pretraining, post-training, evaluation and agent harnesses, and relevant AI, ML, and data science. It starts with one internal Cassandra repository, arXiv watches, and selected software release feeds. Each response will identify the evidence and source freshness it used.

The repository currently contains design documentation. Mimir is the working name for the MCP server described in the original architecture draft.

## Build documents

| Document | What it covers |
| --- | --- |
| [Architecture](ARCHITECTURE.md) | Rust services, ingestion and publication flow, versioned evidence, retrieval, and deployment boundaries. |
| [Requirements and build plan](docs/specification.md) | Watch catalog, source contracts, MCP tool surface, and implementation phases with acceptance gates. |
| [AI But Simple investigation](docs/research/ai-but-simple.md) | Public-site observations, REA evidence, unresolved questions, and design implications for Viam. |

Phase 0 starts with a pinned Rust and MCP compatibility spike, the first Cassandra source inventory, and evidence fixtures for the initial watch topics.

## Implementation status

Phase 0 (M0: pinned toolchain, v1 contracts, fixtures, stdio MCP process), M1 (SQLite storage, immutable revisions, publications, FTS5 projection), M2 (hardened Git sync, path policy, mapping, leases, scheduling, publication), M3 (`search_knowledge`, `get_item` and `get_source_status` over the published store) and M4 (arXiv and GitHub Releases sources, six watch topics, withdrawals) are implemented and tested. M2 has also been run against the real Cassandra repository: 144 works, every citation verified. A separate crate of [cross-milestone tests](docs/joint-tests.md) checks M0, M1 and M2 together (revision ids identical across layers, M0's validator against real pipeline output, random Git operations against a model). Build and run notes, task status, and known limits are in [Implementation status](docs/implementation.md), the [M1 developer guide](docs/m1-developer-guide.md), the [M2 developer guide](docs/m2-developer-guide.md), the [M3 developer guide](docs/m3-developer-guide.md), the [M3 change guide](docs/m3-change-guide.md), the [M4 developer guide](docs/m4-developer-guide.md) and the [M1 storage design](docs/m1-storage.md). Open design decisions are recorded under [docs/decisions](docs/decisions/0001-fts-ranking-and-scope-isolation.md).

```bash
cargo test --workspace --locked
```
