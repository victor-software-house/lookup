---
"lookup": patch!
"lookup-core": patch!
"lookup-firecrawl-api": patch!
"lookup-mcp": patch!
---

Add Firecrawl v2 search (`SearchProvider::Firecrawl`), 0-credit Alexandria tool catalogue discovery (`--source alexandria` / `--domain-tools`), vertical `/search/gov` and `/search/research/papers` routing, bounded `/batch/scrape` and `/extract` polling, and strict no-key-only keyless fallback controlled by `[firecrawl]`.
