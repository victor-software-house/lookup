# Proposal: Host-scoped GitHub authentication and App Device Flow

## Motivation

Today [github.rs][site-github] reads only a single `GITHUB_TOKEN` environment variable and attaches it only to `https://api.github.com`.
Users authenticated through `gh` CLI, `GH_TOKEN`, or an OS keystore still fall back to unauthenticated 60 req/hr GitHub REST limits, and upcoming public code search requires authenticated GitHub requests.
Manually creating personal access tokens creates friction and static long-lived secrets, whereas a dedicated public GitHub App with OAuth Device Flow lets users authenticate in one browser confirmation with short-lived, rotating tokens stored in [SecretBroker][credentials] (`unixd-secrets`).

## Changes

- Add `[github]` configuration (`host`, `api_base`, `oauth_client_id`, `oauth_client_id_url`, `gh_cli_fallback`, `gh_cli_timeout`) in [config/github.rs][config-github] with compiled defaults in [defaults.toml][defaults-toml] and a static public manifest in [config/github-app.json][github-app-manifest].
- Add host-scoped `GitHubAuth` and `GitHubRateLimitTracker` in [credentials/github.rs][credentials-github] and GitHub App Device Flow + rotating token refresh in [credentials/github_oauth.rs][credentials-github-oauth].
- Resolve GitHub tokens per host in strict precedence: `LOOKUP_GITHUB_TOKEN`, `GITHUB_TOKEN`, `GH_TOKEN`, stored GitHub App OAuth session (with single-flight refresh), stored PAT via `SecretBroker` (`ProviderKey::GitHub`), `gh` `hosts.yml` (`oauth_token`), and optional bounded `gh auth token` subprocess fallback.
- Wire `GitHubAuth` into [site:github][site-github] (`LookupClient` and `SiteContext`), using a non-redirecting HTTPS client bound strictly to the configured API origin and recording `X-RateLimit-*` headers.
- Add `ProviderKey::GitHub` (`github` / `GITHUB_TOKEN`), `lookup auth login github`, `lookup auth logout github`, and GitHub status reporting in `lookup auth status`.
- Update [skill.rs][cli-skill], [lookup.md][design-doc], rustdoc, and integration tests with synthetic `.test` fixtures.

## Capabilities

### New Capabilities

- `github-auth`: Host-scoped GitHub token resolution, `gh` CLI discovery, public GitHub App OAuth Device Flow with rotating refresh tokens in `unixd-secrets`, rate-limit header tracking, and `lookup auth login|logout github`.

### Modified Capabilities

None.

## Impact

- Core SDK (`lookup-core`): adds `[github]` config, `ProviderKey::GitHub`, `credentials::github` (re-exported as `github_auth`), and wires `site:github` through `GitHubAuth`.
- CLI (`lookup`): adds `lookup auth login github` and `lookup auth logout github`, extends `lookup auth status` with GitHub auth details (zero secret output), and accepts `github` in `lookup auth set|delete`.
- Security: tokens are strictly host-scoped, never sent over redirects (`RedirectPolicy::none()`), stored only in `SecretBroker` / `unixd-secrets` (zero plaintext token files), and redacted across all `Debug`, `Display`, error, and cache surfaces.
- Downstream slices: PR 2 (`lookup code`) reuses `GitHubAuth` and `GitHubRateLimitTracker` directly for authenticated GitHub code search.

[site-github]: ../../../../crates/core/src/fetch/sites/github.rs
[credentials]: ../../../../crates/core/src/credentials.rs
[config-github]: ../../../../crates/core/src/config/github.rs
[defaults-toml]: ../../../../crates/core/src/assets/defaults.toml
[github-app-manifest]: ../../../../config/github-app.json
[credentials-github]: ../../../../crates/core/src/credentials/github.rs
[credentials-github-oauth]: ../../../../crates/core/src/credentials/github_oauth.rs
[cli-skill]: ../../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../../docs/design/lookup.md
