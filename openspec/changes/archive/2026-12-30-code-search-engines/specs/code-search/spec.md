# code-search Specification

## Purpose

Define multi-engine public source-code search (`lookup code`), provider routing, authentication, caching, CLI output, and MCP `code` tool behavior.

## ADDED Requirements

### Requirement: Free-first multi-engine code search fallback

`lookup code` SHALL walk `[code].order` (default `grep-app`, `github`, `sourcegraph`, `gitlab`, `firecrawl`), skipping unsupported or rate-limited engines with diagnostic notes and falling through on empty hits unless `--provider` selects one engine.

#### Scenario: `grep-app` rate limit fails over to authenticated `github`

- **WHEN** `grep-app` returns an MCP `isError: true` rate-limit response during a default code search
- **THEN** `lookup code` records the skip note and queries `github` REST `/search/code` using `GitHubAuth`.

#### Scenario: `--regex` skips GitHub REST and routes to regex-capable engines

- **WHEN** a caller passes `--regex` without `--provider`
- **THEN** `github` is skipped with an explicit note and regex-capable engines (`grep-app`, `sourcegraph`, `gitlab`) execute.

### Requirement: Official `grep.app` MCP transport only

The `grep-app` engine SHALL call the official MCP Streamable HTTP endpoint (`https://mcp.grep.app` `searchGitHub`) and SHALL NOT call anti-bot-gated `grep.app/api/search`.

#### Scenario: `grep-app` parses JSON and SSE MCP responses

- **WHEN** the configured `grep.app` MCP endpoint returns a JSON-RPC `tools/call` payload (direct JSON or SSE `data:` frame)
- **THEN** `grep-app` extracts repository, path, URL, and snippet hits into `CodeResult` with `method = "grep-app"`.

### Requirement: Authenticated GitHub, Sourcegraph, GitLab, and Firecrawl developer engines

Each authenticated code engine SHALL use `RedirectPolicy::none()`, honor its host/token configuration, and never leak credentials into errors, notes, or cache keys.

#### Scenario: Firecrawl developer search respects `--no-paid`

- **WHEN** a caller runs `lookup code` with `--no-paid`
- **THEN** `firecrawl` is skipped (or rejected under `--provider firecrawl`) while free/authenticated code hosts remain eligible.

#### Scenario: Sourcegraph parses SSE match streams

- **WHEN** Sourcegraph `/.api/search/stream` emits `event: matches` and `event: done` frames
- **THEN** `sourcegraph` extracts structured `CodeHit` entries up to the requested `limit`.

### Requirement: CLI, SDK caching, and MCP `code` tool parity

`LookupClient::code`, `lookup code`, and the MCP `code` tool SHALL share one core implementation, cache under `[cache.ttl.code]`, and expose typed `structuredContent` and Markdown rendering.

#### Scenario: MCP `code` tool returns structured hits and Markdown

- **WHEN** an MCP client invokes `code` with a query and filters
- **THEN** `lookup-mcp` returns both rendered Markdown text and schema-validated `structuredContent` matching `CodeToolOutput`.
