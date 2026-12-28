---
"lookup": patch
"lookup-core": patch
"lookup-mcp": patch
"lookup-exa-api": patch
"lookup-perplexity-api": patch
"lookup-parallel-api": patch
---

Add Exa (`instant`/`fast`/`deep-lite`/`deep-reasoning`, `--exa-category`, `--until`, validated custom `--output-schema`, `/agent/runs`), Perplexity (`--until`, `--recency`, `--lang`, `--country`, `/v1/context` `criteria` and `max_age_seconds`, `/v1/async/sonar`), and Parallel (`DecideProvider::Parallel` via `/v1/decisions`, multi-query `search_queries`, `/v1/tasks/runs`, `/v1/responses`) provider parity and bounded async research SDK workflows.
