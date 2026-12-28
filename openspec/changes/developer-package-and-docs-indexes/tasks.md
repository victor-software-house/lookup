# Tasks: Developer Package, Security, and Docs Indexes

- [x] **T1: Add `ruzstd`, `effective_user_agent`, `site:pkg-go-dev`, and `ProviderKey::Context7`.**
  Add pure-Rust `ruzstd` to [`Cargo.toml`][root-toml] and
  [`crates/core/Cargo.toml`][core-toml], add `effective_user_agent` in
  [`http.rs`][http], add `site:pkg-go-dev` in [`sites.rs`][sites] and
  [`packages.rs`][packages], and add `ProviderKey::Context7` in
  [`credentials.rs`][creds].
  Verify: unit and `wiremock` tests verify default/custom `User-Agent`,
  `site:pkg-go-dev`, and `ProviderKey::Context7`.
  *Evidence (2026-12-28 UTC):* Added `ruzstd 0.9.1`, `effective_user_agent`, `site:pkg-go-dev`, and `ProviderKey::Context7`; all unit and `wiremock` tests in [`dev_indexes.rs`][core-tests] passed on Linux (x86_64).

- [x] **T2: Add `[pkg]`, `[docs]`, and cache TTL configuration.**
  Add `PkgProvider` and `DocsProvider` in [`providers.rs`][providers],
  `[pkg]` and `[docs]` config in [`config/dev_indexes.rs`][cfg-dev],
  `[cache.ttl.pkg]` and `[cache.ttl.docs]` in [`config/limits.rs`][cfg-limits],
  and `"pkg"` / `"docs"` in [`defaults.toml`][defaults].
  Verify: config tests validate defaults, overrides, and unknown-key errors.
  *Evidence (2026-12-28 UTC):* Added `[pkg]`, `[docs]`, `[cache.ttl.pkg]`, `[cache.ttl.docs]`, and default MCP tools; all config tests in [`config.rs`][cfg-tests] passed on Linux (x86_64).

- [x] **T3: Implement `providers/pkg.rs` and `providers/docs.rs` engines.**
  Implement `crates-io`, `npm`, `pkg-go-dev`, `deps-dev`, and `osv` under
  [`providers/pkg.rs`][pkg-mod], plus `context7`, `docs-rs` (`ruzstd` with
  32 MiB cap), `deepwiki` MCP, and `alexandria` under
  [`providers/docs.rs`][docs-mod], and wire `LookupClient::pkg` /
  `LookupClient::docs` in [`client/dev_indexes.rs`][client-dev].
  Verify: `wiremock` tests in [`dev_indexes.rs`][core-tests] cover every
  engine, zstd decoding, keyless vs keyed Context7, `--no-paid`, and caching.
  *Evidence (2026-12-28 UTC):* Implemented all 5 package/advisory engines and all 4 docs engines (including RFC 8878 zstd `ruzstd` decoding); all `wiremock` tests in [`dev_indexes.rs`][core-tests] passed on Linux (x86_64).

- [x] **T4: Wire CLI, MCP, `SkillDoc`, design doc, and changeset.**
  Add `lookup pkg` ([`cli/pkg.rs`][cli-pkg]), `lookup docs`
  ([`cli/docs.rs`][cli-docs]), MCP `pkg` ([`mcp/src/pkg.rs`][mcp-pkg]) and
  `docs` ([`mcp/src/docs.rs`][mcp-docs]), update [`skill.rs`][skill] and
  [`docs/design/lookup.md`][design-doc], and add
  [`.changeset/dev-package-docs-indexes.md`][changeset].
  Verify: `mise run -c verify` and `openspec validate --all --strict` pass on
  Linux and all updated snapshots are reviewed.
  *Evidence (2026-12-28 UTC):* Wired CLI, MCP, [`skill.rs`][skill], [`docs/design/lookup.md`][design-doc], and [`.changeset/dev-package-docs-indexes.md`][changeset]; reviewed all 12 new/updated snapshots; `mise run -c verify` and `openspec validate --all --strict` passed on Linux (x86_64).

[root-toml]: ../../../Cargo.toml
[core-toml]: ../../../crates/core/Cargo.toml
[http]: ../../../crates/core/src/http.rs
[sites]: ../../../crates/core/src/fetch/sites.rs
[packages]: ../../../crates/core/src/fetch/sites/packages.rs
[creds]: ../../../crates/core/src/credentials.rs
[providers]: ../../../crates/core/src/providers.rs
[cfg-dev]: ../../../crates/core/src/config/dev_indexes.rs
[cfg-limits]: ../../../crates/core/src/config/limits.rs
[defaults]: ../../../crates/core/src/assets/defaults.toml
[pkg-mod]: ../../../crates/core/src/providers/pkg.rs
[docs-mod]: ../../../crates/core/src/providers/docs.rs
[client-dev]: ../../../crates/core/src/client/dev_indexes.rs
[core-tests]: ../../../crates/core/tests/it/dev_indexes.rs
[cfg-tests]: ../../../crates/lookup/tests/it/config.rs
[cli-pkg]: ../../../crates/lookup/src/cli/pkg.rs
[cli-docs]: ../../../crates/lookup/src/cli/docs.rs
[mcp-pkg]: ../../../crates/mcp/src/pkg.rs
[mcp-docs]: ../../../crates/mcp/src/docs.rs
[skill]: ../../../crates/lookup/src/cli/skill.rs
[design-doc]: ../../../docs/design/lookup.md
[changeset]: ../../../.changeset/dev-package-docs-indexes.md
