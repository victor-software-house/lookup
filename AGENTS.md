# lookup

A public Rust CLI and library workspace that searches, fetches, scrapes, and synthesizes web content.
It tries free sources before paid ones.
The command is `lookup`; the top-level CLI and facade crate is `lookup` (`crates/lookup`).

Read [`docs/design/lookup.md`](docs/design/lookup.md) before writing code.
It is the contract, not a sketch.

This repository's queue is [`tasks.yaml`](tasks.yaml) (`LKP-###`), run with [qctl](https://github.com/victor-software-house/qctl) through `mise run q`.

## Layout

```text
Cargo.toml              # workspace root, no root package
crates/core/            # `lookup-core` pure Rust SDK
crates/mcp/             # `lookup-mcp` rmcp server over `lookup-core`
crates/lookup/          # `lookup` (`lookup` binary + feature-gated Rust facade)
crates/api-auth/        # `lookup-api-auth` shared sensitive header auth macro
crates/exa-api/         # `lookup-exa-api` generated Exa OpenAPI client
crates/firecrawl-api/   # `lookup-firecrawl-api` generated Firecrawl OpenAPI client
crates/parallel-api/    # `lookup-parallel-api` generated Parallel OpenAPI client
crates/perplexity-api/  # `lookup-perplexity-api` generated Perplexity OpenAPI client
crates/typesafe-api/    # `lookup-typesafe-api` generated TypeSafe OpenAPI client
crates/codegen/         # generates the API clients; `mise run generate`
docs/design/
```

## Rules

1. **Free sources first in fetch.**
   A paid fetch step runs only after the free steps fail, or when the caller requests it explicitly by flag.
   Search and answer are paid by name.
2. **`unsafe` is denied** at the workspace level, and every lint group is denied.
   Do not relax a lint to land a change.
3. **No credential in a log line, an error, a cache key, or output.**
4. **Public repository hygiene and fictional test fixtures.**
   Never commit local filesystem paths, personal hostnames, private repository names, or credentials.
   Test fixtures under `crates/**/tests/**` must use fictional data and IANA/ICANN reserved domains (preferring `.test` subdomains alongside RFC 2606 `example.{com,org,net}` and `.example`), never raw third-party web captures or real personal names.
   `mise run check:test-domains` enforces this rule, allowing explicit non-fixture exceptions only in `.config/test-domains.toml` with a reason.
5. **Always open pull requests.**
   Never push directly to `main`.
   Branch names follow `type/short-desc`.
   Never pass `--no-verify`.
6. **Verification is named per change.**
   Every behaviour claim carries the check that proves it.

## Development

The repository setup comes from the shared Copier template (`project: rust-crate`, `layout: workspace`): `.copier-answers.yml` records its tag and answers.
Take a new tag with `copier update --defaults` and check `git diff --check` before committing.

```sh
mise run format
mise run lint
mise run test
mise run verify
```

`mise run verify` is the offline verification gate.
`mise run generate` regenerates the API client crates, and `mise run generate:check` joins `verify:lint` and `verify` to fail on any drift between committed generated code and the pinned OpenAPI descriptions.

## Changes

Plan a behaviour or contract change as an [OpenSpec](https://github.com/Fission-AI/OpenSpec) change in `openspec/changes/<name>/` before writing code.
`openspec/config.yaml` holds this repository's context and rules, and `openspec validate <name>` checks the change.
One change maps to one `tasks.yaml` row.
