---
lookup: patch!
---

Add multi-engine public code search (`lookup code`, `LookupClient::code`, and the MCP `code` tool) across `grep-app` MCP (`https://mcp.grep.app`), GitHub REST (`GitHubAuth`), Sourcegraph SSE, GitLab v4, and Firecrawl's generated `/search/developer` endpoint, plus `[code]` configuration, `[cache.ttl.code]`, and `ProviderKey::Sourcegraph` / `ProviderKey::GitLab`.
