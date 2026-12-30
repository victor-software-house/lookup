# github-auth Specification

## Purpose

Define host-scoped GitHub token resolution, `gh` CLI discovery, public GitHub App OAuth Device Flow with rotating refresh tokens, rate-limit tracking, and `lookup auth` integration.

## ADDED Requirements

### Requirement: Host-scoped GitHub token precedence

`GitHubAuth` SHALL resolve tokens for a normalized host in order: `LOOKUP_GITHUB_TOKEN`, `GITHUB_TOKEN`, `GH_TOKEN`, stored OAuth session in `SecretBroker`, stored PAT via `ProviderKey::GitHub`, `gh` `hosts.yml` for that host, and optional bounded `gh auth token`.

#### Scenario: Environment override takes precedence over keystore and `gh`

- **WHEN** `LOOKUP_GITHUB_TOKEN` and a keystore PAT are both present for the configured host
- **THEN** `GitHubAuth` returns the `LOOKUP_GITHUB_TOKEN` value with source `env:LOOKUP_GITHUB_TOKEN` without spawning `gh`.

#### Scenario: `gh` `hosts.yml` resolves only the matching host

- **WHEN** `hosts.yml` defines tokens for `github.com` and `ghe.example.test` and the caller resolves `ghe.example.test`
- **THEN** `GitHubAuth` returns the `ghe.example.test` token and never returns the `github.com` token.

### Requirement: Strict origin binding and redirect isolation

Authenticated GitHub requests SHALL use `RedirectPolicy::none()` and attach `Authorization: Bearer` only to the exact configured API origin for the token's host, with `X-GitHub-Api-Version: 2022-11-28`.

#### Scenario: Token never sent to unrelated host or across redirects

- **WHEN** a request targets a non-matching host or receives an HTTP 302 redirect
- **THEN** `GitHubAuth` does not attach credentials to unrelated hosts and does not follow redirects with credentials.

### Requirement: GitHub App OAuth Device Flow and rotating refresh

`lookup auth login github` SHALL execute RFC 8628 Device Flow against the configured host, persist the session JSON in `SecretBroker`, and single-flight `refresh_token` exchanges before expiry.

#### Scenario: Device Flow handles `authorization_pending` and `slow_down`

- **WHEN** the token endpoint returns `authorization_pending`, then `slow_down`, then an access and refresh token pair
- **THEN** the client increases its polling interval by 5 seconds after `slow_down`, completes login, and stores the session in `SecretBroker`.

#### Scenario: Expiring OAuth token refreshes once across concurrent callers

- **WHEN** two concurrent tasks resolve a stored OAuth token within 120 seconds of expiry
- **THEN** `GitHubAuth` issues one `grant_type=refresh_token` request, persists the rotated tokens in `SecretBroker`, and returns the fresh access token to both callers.

### Requirement: Remote client ID manifest fallback

When `[github].oauth_client_id`, `LOOKUP_GITHUB_CLIENT_ID`, and `--client-id` are unset, Device Flow login SHALL support fetching the public `client_id` from `[github].oauth_client_id_url` over HTTPS with a bounded timeout.

#### Scenario: Static manifest supplies `client_id` when local config is empty

- **WHEN** local `oauth_client_id` is empty and `oauth_client_id_url` returns valid JSON containing `client_id`
- **THEN** login uses that `client_id` without requiring manual GitHub App creation.

### Requirement: Rate-limit header tracking and secret-free status

`GitHubRateLimitTracker` SHALL parse `X-RateLimit-*` and `Retry-After` headers per `(host, resource)`, and `lookup auth status` SHALL report GitHub auth configuration and source without printing secret material.

#### Scenario: `lookup auth status` never leaks token bytes

- **WHEN** `lookup auth status --json` runs with an active GitHub token
- **THEN** output reports host, configured state, and source label while containing zero token bytes.

#### Scenario: `lookup auth logout github` removes stored OAuth session

- **WHEN** `lookup auth logout github` runs after a Device Flow login
- **THEN** the stored OAuth session is deleted from `SecretBroker` and cached memory.
