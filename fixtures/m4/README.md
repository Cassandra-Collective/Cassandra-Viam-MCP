# M4 fixtures

Everything here is small, trimmed and committed so that tests never need the network.

| Path | What it is | Rights |
| --- | --- | --- |
| `arxiv/<topic>.xml` | Real arXiv API (Atom) metadata, three papers per watch topic, recorded on 2027-01-02. The feed header counts were adjusted to the trimmed size. | arXiv offers its metadata, including abstracts, under CC0 1.0. No paper text is stored. |
| `github/<repo>.json` | Two real releases and their tags per watched repository, recorded on 2027-01-02. Only the fields the collector reads are kept. Notes are cut to 1,400 characters, and contributor handles are removed. | Release notes of repositories under Apache-2.0 (`trl`), MIT (`lm-evaluation-harness`) and BSD-3-Clause (`torchtitan`). Attribution: the respective maintainers. |
| `internal/` | Synthetic hypotheses, the internal half of the "internal + external" questions in `config/watch-topics.json`. | Written for this repository. They describe no real experiment. |

Edge cases (edited releases, withdrawals, hostile responses) are generated inside the tests and are not recordings.
