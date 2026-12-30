# Design: Multi-engine public code search (`lookup code`)

## Context

General web search providers (`Exa`, `Perplexity`, `Parallel`, `DuckDuckGo`) rank prose pages rather than exact source lines, regex patterns, repository paths, or commit history.
Developers and coding agents need a dedicated `lookup code` pipeline that tries free public indexes first, seamlessly leverages existing developer credentials (`GitHubAuth`, `SRC_ACCESS_TOKEN`, `GITLAB_TOKEN`), and falls back to semantic developer search (`Firecrawl /search/developer`) when paid providers are enabled.

## Decisions

### 1. Ordered provider walk and capability routing

Default `[code].order` is `["grep-app", "github", "sourcegraph", "gitlab", "firecrawl"]`:

1. **`grep-app`** (free, zero key): calls the official [grep.app MCP server][grep-app-mcp] (`POST https://mcp.grep.app`, JSON-RPC 2.0 `tools/call` for `searchGitHub`, accepting both `application/json` and `text/event-stream` responses). Supports `--regex` (`useRegexp`), `--case-sensitive` (`matchCase`), `--whole-word` (`matchWholeWords`), `--lang`, `--repo`, and `--path`. Rejects `--kind repos|issues|commits` or `--org` (skips cleanly to next provider in walk, or errors under explicit `--provider grep-app`). Detects `isError: true` (including upstream `Too Many Requests`) and fails over cleanly. Never calls `grep.app/api/search`.
2. **`github`** (uses [GitHubAuth][github-auth], zero marginal dollar cost): calls `{api_base}/search/code` (`--kind code`, requires auth), `/search/repositories` (`--kind repos`), `/search/issues` (`--kind issues`), and `/search/commits` (`--kind commits`) with `Accept: application/vnd.github.text-match+json` and `X-GitHub-Api-Version: 2022-11-28`, recording rate-limit headers in `GitHubRateLimitTracker`. Because GitHub REST `/search/code` does not support regex, `--regex` skips `github` with a note in walk mode (or errors under `--provider github`).
3. **`sourcegraph`** (`SRC_ENDPOINT` / `[code].sourcegraph_endpoint`, optional `SRC_ACCESS_TOKEN` via `ProviderKey::Sourcegraph`): streams `GET {endpoint}/.api/search/stream?q=...` with `Accept: text/event-stream` and `RedirectPolicy::none()`. Supports regex (`patternType:regexp`), case sensitivity (`case:yes`), `lang:`, `repo:`, `file:`, `count:`, and `--kind code|repos|commits`. Skips gracefully on missing hits, rate limits, or auth requirements during fallback walks.
4. **`gitlab`** (`GITLAB_HOST` / `[code].gitlab_base_url`, token via `GITLAB_TOKEN` / `GL_TOKEN` / `ProviderKey::GitLab` / `glab` `config.yml`): queries `/api/v4/search` (or project/group scoped search when `--repo`/`--org` is given) with `scope=blobs|projects|issues|commits` and `search_type=zoekt` for regex queries over `RedirectPolicy::none()`.
5. **`firecrawl`** (paid, skipped when `--no-paid` or `FIRECRAWL_API_KEY` is missing): calls the generated typed [lookup-firecrawl-api][firecrawl-api] `/search/developer` endpoint (`POST /search/developer`) mapping `--kind` to `types` (`issue`, `pull_request`, `readme`, `doc`), `--repo` to `repos`, and `--lang` to `language`.

Empty result sets from an earlier engine in walk mode record a note and continue to the next engine (for example when `grep.app`'s top-1M corpus misses a smaller repository that `github` indexes). Explicit `--provider <name>` runs only that engine with no fallback.

### 2. Typed models, caching, and output surfaces

- `CodeQuery`, `CodeHit` (`provider`, `scope`, `repo`, `path`, `title`, `url`, `snippet`, `language`, `ref_name`, `line`), `CodeResult` (`query`, `scope`, `method`, `results`, `notes`, `telemetry`), and structured `thiserror` `CodeError` live in [providers/code.rs][providers-code] with engine adapters in `crates/core/src/providers/code/`.
- `LookupClient::code` caches results in `unixd-cache` under `[cache.ttl.code]` (default `1h` fresh, `24h` stale); cache keys include query, scope, filters, provider selection, and `PaidMode`, never tokens.
- `lookup code <query>` (`--kind`, `--lang`, `--repo`, `--org`, `--path`, `--regex`, `--case-sensitive`, `--whole-word`, `--limit`, `--provider`, `--timeout`, `--no-paid`, `--no-cache`, `--refresh`) renders clean text, JSON, and Markdown via `ctl-core`.
- `lookup-mcp` registers the read-only, idempotent, open-world `code` tool with `CodeToolParams` and `CodeToolOutput` (`outputSchema` + session artifact URI) and includes `"code"` in default `[mcp].tools`.

## Risks and mitigations

- **Upstream `grep.app` rate limits (`isError: true`):** Handled as a structured `CodeError::ProviderFailed` that immediately fails over to `github` / `sourcegraph` with an explanatory note.
- **File size and module structure limits:** Engine implementations live in separate submodules under `crates/core/src/providers/code/` (each < 250 lines) and CLI code lives in `crates/lookup/src/cli/code.rs`.

[grep-app-mcp]: https://mcp.grep.app
[github-auth]: ../../../../crates/core/src/credentials/github.rs
[firecrawl-api]: ../../../../crates/firecrawl-api/src/lib.rs
[providers-code]: ../../../../crates/core/src/providers/code.rs
