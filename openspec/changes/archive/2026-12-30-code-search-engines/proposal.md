# Proposal: Multi-engine public code search (`lookup code`)

## Motivation

`lookup search` targets general web search engines, which lack literal/regex source-code matching, repository and path scoping, and code-host authentication.
With host-scoped [GitHubAuth][github-auth] in place, `lookup` can unify free and authenticated public code search across `grep.app`, GitHub REST search, Sourcegraph streaming search, GitLab search, and Firecrawl's semantic developer index under one `lookup code` command, SDK method, and MCP tool.

## Changes

- Extend [openapi-providers.toml][openapi-providers] so [lookup-firecrawl-api][firecrawl-api] generates the typed `/search/developer` endpoint.
- Add `[code]` configuration (`order`, `default_limit`, `sourcegraph_endpoint`, `gitlab_base_url`, `grep_app_mcp_url`) in [config/code.rs][config-code], `[cache.ttl.code]` in [config/limits.rs][config-limits], and `ProviderKey::Sourcegraph` / `ProviderKey::GitLab` in [credentials.rs][credentials-rs].
- Implement `CodeProvider` (`grep-app`, `github`, `sourcegraph`, `gitlab`, `firecrawl`), `CodeSearchScope` (`code`, `repos`, `issues`, `commits`), ordered fallback walking, and per-engine adapters under [providers/code/][providers-code].
- Add cached `LookupClient::code` in [client.rs][client-rs], `lookup code` CLI subcommand in [cli/code.rs][cli-code], and the `code` tool in [lookup-mcp][mcp-lib].
- Update [skill.rs][cli-skill], [lookup.md][design-doc], `.changeset/code-search-engines.md`, and synthetic `.test` `wiremock` integration tests across `lookup-core`, `lookup`, and `lookup-mcp`.

## Capabilities

### New Capabilities

- `code-search`: Multi-engine source-code, repository, issue, and commit search with free-first fallback across `grep.app` MCP, GitHub REST, Sourcegraph SSE, GitLab v4, and Firecrawl `/search/developer`.

### Modified Capabilities

None.

## Impact

- Core SDK (`lookup-core`): adds `code` module (`CodeQuery`, `CodeResult`, `CodeHit`, `CodeError`), `[code]` config, `[cache.ttl.code]`, `ProviderKey::Sourcegraph`/`GitLab`, and `LookupClient::code`.
- Generated client (`lookup-firecrawl-api`): adds typed `/search/developer` operations via `codegen`.
- CLI & MCP (`lookup`, `lookup-mcp`): adds `lookup code` and the read-only `code` MCP tool (included in default `[mcp].tools`).
- Safety: never calls anti-bot-gated `grep.app/api/search` (uses official `https://mcp.grep.app`); every authenticated call uses `RedirectPolicy::none()`.

[github-auth]: ../../../../crates/core/src/credentials/github.rs
[openapi-providers]: ../../../../.config/openapi-providers.toml
[firecrawl-api]: ../../../../crates/firecrawl-api/src/lib.rs
[config-code]: ../../../../crates/core/src/config/code.rs
[config-limits]: ../../../../crates/core/src/config/limits.rs
[credentials-rs]: ../../../../crates/core/src/credentials.rs
[providers-code]: ../../../../crates/core/src/providers/code.rs
[client-rs]: ../../../../crates/core/src/client.rs
[cli-code]: ../../../../crates/lookup/src/cli/code.rs
[mcp-lib]: ../../../../crates/mcp/src/lib.rs
[cli-skill]: ../../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../../docs/design/lookup.md
