---
"lookup-core": patch
"lookup-mcp": patch
"lookup-cli": patch
---

Expose Exa `additionalQueries` (`--additional-query` / MCP `additional_queries`, up to 10 variations on `type=deep`) across `search` and `synthesize`, isolate cache keys by additional queries and effective Exa mode, and auto-route multi-claim Exa inline Decisions (`>= 2` questions) and `additionalQueries` requests to `type=deep` unless `--type` is explicitly set.
