# Design: Host-scoped GitHub authentication and App Device Flow

## Context

`lookup` already centralizes paid provider keys in [SecretBroker][credentials] (`unixd-secrets` zeroized in-memory store, single-flight `[secrets].command`, `$CREDENTIALS_DIRECTORY`, and native OS keystore).
However, [site:github][site-github] bypasses `SecretBroker` completely and only checks `GITHUB_TOKEN` in process environment variables.
Adding GitHub code search next requires reliable, low-friction GitHub authentication that respects existing developer tooling (`gh`, `GITHUB_TOKEN`, `GH_TOKEN`) while offering a one-step native OAuth Device Flow (`lookup auth login github`) that never forces users to register their own GitHub App or create static PATs.

## Decisions

### 1. Host-scoped token precedence ladder

`GitHubAuth::resolve(host)` resolves credentials for a normalized GitHub host (default `github.com`) in strict order:

1. `LOOKUP_GITHUB_TOKEN` (explicit `lookup` override for the configured default host).
2. `GITHUB_TOKEN` (standard CI and developer token for `github.com` or matching `GH_HOST`).
3. `GH_TOKEN` (GitHub CLI environment token for `github.com` or matching `GH_HOST`).
4. Stored GitHub App OAuth session in `SecretBroker` under keystore account `GITHUB_OAUTH_TOKEN_<HOST_KEY>` (e.g. `GITHUB_OAUTH_TOKEN_GITHUB_COM`), auto-refreshed under `AsyncSingleFlight` when expiring within 120 seconds.
5. Stored GitHub PAT in `SecretBroker` (`ProviderKey::GitHub` -> `GITHUB_TOKEN`, covering `[secrets].command`, `$CREDENTIALS_DIRECTORY`, and OS keystore).
6. GitHub CLI `hosts.yml` (`$GH_CONFIG_DIR/hosts.yml` or `$XDG_CONFIG_HOME/gh/hosts.yml` or `~/.config/gh/hosts.yml`) parsing only the `oauth_token:` scalar under the exact requested host block (zero extra YAML crate dependency; line-oriented host-block parser).
7. Optional bounded `gh auth token --hostname <host>` subprocess (`[github].gh_cli_fallback = true`, bounded by `[github].gh_cli_timeout = "2s"`, `kill_on_drop(true)`, stdin null, stdout capped at 8 KiB, zero interactive prompts via `GH_PROMPT_DISABLED=1`).

Process environment variables for `github.com` are never reused against an unrelated GitHub Enterprise host unless `GH_HOST` matches that host or `LOOKUP_GITHUB_TOKEN` is scoped to the configured `[github].host`.

### 2. GitHub App Device Flow and client ID rotation

`lookup auth login github` implements [RFC 8628][rfc-8628] against GitHub's [Device Flow][gh-device-flow]:

1. Resolve `client_id` in order: `--client-id` CLI flag, `LOOKUP_GITHUB_CLIENT_ID` env var, `[github].oauth_client_id` in config/defaults, and finally an optional HTTPS `GET` of `[github].oauth_client_id_url` (defaulting to the static raw GitHub manifest [config/github-app.json][github-app-manifest]).
   Hosting the static manifest as a versioned JSON file in the repository requires zero auth, costs nothing, and lets us rotate or supply the public `client_id` without forcing a binary upgrade.
2. `POST https://{host}/login/device/code` with `Accept: application/json` and form body `client_id=<id>` (and optional `scope` only if explicitly requested).
3. Emit `verification_uri` and `user_code` cleanly via a callback/UI writer on `stderr` so stdout stays clean for `--json`.
4. Poll `POST https://{host}/login/oauth/access_token` with `grant_type=urn:ietf:params:oauth:grant-type:device_code`, honoring `interval`, `authorization_pending`, `slow_down` (adding 5 seconds per RFC 8628), `expired_token`, `access_denied`, and `expires_in`.
5. Persist the resulting `GitHubOAuthSession` (`access_token`, `expires_at`, `refresh_token`, `refresh_token_expires_at`, `client_id`, `host`, `token_type`) as JSON inside `SecretBroker`'s OS keystore and `unixd-secrets` memory cache. No plaintext token cache file is written to disk.

When an OAuth access token is within 120 seconds of `expires_at` and carries a `refresh_token`, `GitHubAuth` coalesces concurrent callers via `AsyncSingleFlight` and exchanges `grant_type=refresh_token` once, writing the rotated pair back to `SecretBroker`.

### 3. Strict origin binding and redirect isolation

All authenticated GitHub API calls use a dedicated `reqwest::Client` built with `RedirectPolicy::none()`.
Tokens are attached ONLY when the request URL matches the authorized API origin (`https://api.github.com` for `github.com`, `https://{host}/api/v3` for GHE, or an explicitly injected test endpoint in `SiteEndpoints` / `GitHubEndpoints`).
Every GitHub REST request sets `X-GitHub-Api-Version: 2022-11-28` and `Accept`.

### 4. Rate-limit tracking and actionable diagnostics

`GitHubRateLimitTracker` parses `x-ratelimit-limit`, `x-ratelimit-remaining`, `x-ratelimit-used`, `x-ratelimit-reset`, `x-ratelimit-resource`, and `retry-after` from GitHub API responses into an in-memory map keyed by `(host, resource)`.
When a request receives `403` with `remaining == 0` or `429`, `GitHubAuthError::RateLimited` reports the resource, reset epoch or retry delay, and whether the call ran unauthenticated (suggesting `lookup auth login github`).

### 5. Configuration and CLI surface

- `[github]` in [config/github.rs][config-github] with compiled defaults in [defaults.toml][defaults-toml] (`#[derive(bok::Defaults)]`).
- `ProviderKey::GitHub` added to [credentials.rs][credentials] so `lookup auth set github` and `lookup auth delete github` manage PATs consistently.
- CLI auth handling moves to [crates/lookup/src/cli/auth.rs][cli-auth] to keep [cli.rs][cli-rs] under file-size limits, adding `lookup auth login github` and `lookup auth logout github` and enriching `lookup auth status` with a `github` section (host, configured, source, token expiry if OAuth, never token material).

## Risks and mitigations

- **Rotating refresh-token race:** Single-flighting refreshes per host prevents two concurrent tasks from invalidating each other's single-use refresh token.
- **Slow or broken `gh` binary on PATH:** Bounded `gh_cli_timeout` (default `2s`), `GH_PROMPT_DISABLED=1`, `kill_on_drop(true)`, and negative caching ensure `gh` never stalls fetches.
- **Unregistered public App ID before browser confirmation:** `oauth_client_id` starts empty in defaults until the public GitHub App is registered, while `--client-id`, `LOOKUP_GITHUB_CLIENT_ID`, `[github].oauth_client_id`, and `oauth_client_id_url` work end-to-end immediately and are tested offline against `wiremock`.

[credentials]: ../../../../crates/core/src/credentials.rs
[site-github]: ../../../../crates/core/src/fetch/sites/github.rs
[config-github]: ../../../../crates/core/src/config/github.rs
[defaults-toml]: ../../../../crates/core/src/assets/defaults.toml
[github-app-manifest]: ../../../../config/github-app.json
[cli-auth]: ../../../../crates/lookup/src/cli/auth.rs
[cli-rs]: ../../../../crates/lookup/src/cli.rs
[rfc-8628]: https://datatracker.ietf.org/doc/html/rfc8628
[gh-device-flow]: https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-user-access-token-for-a-github-app#using-the-device-flow-to-generate-a-user-access-token
