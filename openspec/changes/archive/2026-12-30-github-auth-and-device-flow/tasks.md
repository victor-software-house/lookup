# Tasks: Host-scoped GitHub authentication and App Device Flow

## 1. Configuration and public App manifest

- [x] 1.1 Add `[github]` configuration (`GitHubConfig`) in [crates/core/src/config/github.rs][config-github], wire it into [crates/core/src/config.rs][config-rs], add compiled defaults to [crates/core/src/assets/defaults.toml][defaults-toml], and commit the static public manifest [config/github-app.json][github-app-manifest].
  Verify: `lookup-core` config tests parse default and custom `[github]` tables and reject invalid URLs or zero timeouts.
  Evidence (2026-12-28 UTC): Passed `github_config_parses_defaults_and_rejects_invalid_values` and `lookup` config tests in Linux `mise run -c verify`.

## 2. Host-scoped GitHub auth, `gh` discovery, and rate-limit tracking

- [x] 2.1 Add `ProviderKey::GitHub` (`github` / `GITHUB_TOKEN`) and generic keystore account helpers in [crates/core/src/credentials.rs][credentials-rs].
  Verify: `ProviderKey` parsing, `SecretBroker::set_secret`, `delete_secret`, and `status` cover `github`.
  Evidence (2026-12-28 UTC): Passed `ProviderKey` parsing and `lookup auth status` JSON provider checks on Linux `mise run -c verify`.
- [x] 2.2 Implement `GitHubAuth`, host-scoped precedence ladder, `hosts.yml` parser, bounded `gh auth token` subprocess fallback, `GitHubRateLimitTracker`, and structured `thiserror` `GitHubAuthError` in [crates/core/src/credentials/github.rs][credentials-github].
  Verify: unit and `wiremock` integration tests prove every precedence tier, host isolation, `gh` timeout bounds, and rate-limit header parsing.
  Evidence (2026-12-28 UTC): Passed `github_auth::` precedence, `hosts.yml`, `gh` CLI stub, origin-binding, and rate-limit tests in Linux `mise run -c verify`.
- [x] 2.3 Implement RFC 8628 Device Flow (`request_device_code`, `poll_device_token`, `refresh_oauth_token`), single-flight refresh locking, and `oauth_client_id_url` manifest lookup in [crates/core/src/credentials/github_oauth.rs][credentials-github-oauth].
  Verify: `wiremock` tests prove `authorization_pending`, `slow_down`, `access_denied`, `MissingClientId`, concurrent single-flight refresh, and zero secret leakage.
  Evidence (2026-12-28 UTC): Passed Device Flow, remote manifest, denied/missing client ID, and 4-way concurrent refresh rotation tests on Linux `mise run -c verify`.

## 3. `site:github`, SDK, CLI, and bundle contract surfaces

- [x] 3.1 Wire `GitHubAuth` into `LookupClient`, `SiteContext`, and [crates/core/src/fetch/sites/github.rs][site-github] with strict origin binding, `RedirectPolicy::none()`, and rate-limit recording.
  Verify: `site:github` integration tests confirm Bearer auth injection on trusted endpoints, zero credential leak on non-matching origins/redirects, and rate-limit diagnostics.
  Evidence (2026-12-28 UTC): Passed `site_github_uses_origin_bound_auth_and_records_rate_limits` and `github_auth_blocks_untrusted_origins_redirects_and_reports_rate_limits` on Linux `mise run -c verify`.
- [x] 3.2 Extract [crates/lookup/src/cli/auth.rs][cli-auth], add `lookup auth login github` and `lookup auth logout github`, and extend `lookup auth status` text and JSON output with GitHub auth status.
  Verify: CLI integration tests and `insta` snapshots lock help text, `auth status`, `auth set|delete github`, and `auth logout github`.
  Evidence (2026-12-28 UTC): Passed `lookup` CLI `github_auth`, `cli`, `surface`, and usage snapshot tests in Linux `mise run -c verify`.
- [x] 3.3 Update [crates/lookup/src/cli/skill.rs][cli-skill], [docs/design/lookup.md][design-doc], rustdoc, and `.changeset/github-auth-device-flow.md`, then pass full Linux verification (`mise run -c verify`).
  Verify: `INSTA_UPDATE=no mise run -c verify` and `mise run specs ::: specs:budget` pass with zero errors.
  Evidence (2026-12-28 UTC): `INSTA_UPDATE=no mise run -c verify` and `mise run specs ::: specs:budget` exited 0 on Linux (x86_64).

[config-github]: ../../../../crates/core/src/config/github.rs
[config-rs]: ../../../../crates/core/src/config.rs
[defaults-toml]: ../../../../crates/core/src/assets/defaults.toml
[github-app-manifest]: ../../../../config/github-app.json
[credentials-rs]: ../../../../crates/core/src/credentials.rs
[credentials-github]: ../../../../crates/core/src/credentials/github.rs
[credentials-github-oauth]: ../../../../crates/core/src/credentials/github_oauth.rs
[site-github]: ../../../../crates/core/src/fetch/sites/github.rs
[cli-auth]: ../../../../crates/lookup/src/cli/auth.rs
[cli-skill]: ../../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../../docs/design/lookup.md
