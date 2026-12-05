# Changelog

## lookup-cli 0.0.1-rc.5

- Add `lookup completion <shell>`, `--usage-spec` KDL generation, and signed `packslip.sigstore.json` release manifests ([`c5d6658`](https://github.com/victor-software-house/lookup/commit/c5d665867e8968814878786c5bd0a4ce19eb2cd5)).

## lookup-cli 0.0.1-rc.4

### Breaking

- Add the generated `lookup-parallel-api` OpenAPI client (`POST /v1/search` and `POST /v1/extract`) and optional `parallel` search and paid-fetch provider support (`PARALLEL_API_KEY`, `[parallel]` config with `search` mode and `max_age_seconds` freshness routing, and full-content forum extraction) ([`2cf0509`](https://github.com/victor-software-house/lookup/commit/2cf0509fa672409da0ba44782ac9ae03d1e3fb25)).

## lookup-cli 0.0.1-rc.3

### Breaking

- Strip OpenAPI `default` values from optional request-body properties in `crates/codegen` so generated `lookup-exa-api`, `lookup-firecrawl-api`, and `lookup-perplexity-api` request builders emit `Option<T>` with `skip_serializing_if = "Option::is_none"` and omit unset fields on the wire, fixing Exa `type: "lite"` HTTP 400 errors on `stream`, `contents.livecrawlTimeout`, and `contents.subpages` ([`54f1db2`](https://github.com/victor-software-house/lookup/commit/54f1db2394823f3bf285f8800e86103c4239918a)).

## lookup-cli 0.0.1-rc.2

### Breaking

- Add typed System-1 Decisions (`noul`, `choice`, `score`) across `lookup-core`, `lookup-mcp`, and `lookup-cli`, generated `lookup-typesafe-api` and Perplexity `/v1/decisions` clients, shared `lookup-api-auth`, calibrated `unsettled` detection, short and long context routing, and uniform crate directory names under `crates/` ([`524479c`](https://github.com/victor-software-house/lookup/commit/524479cda037fb634fbb6f09c7dba1ef70809c34)).

## lookup-cli 0.0.1-rc.1

- Initial release candidate for `lookup-cli`, `lookup-core`, `lookup-mcp`, and the generated API crates (`lookup-exa-api`, `lookup-perplexity-api`, `lookup-firecrawl-api`) ([`07552c8`](https://github.com/victor-software-house/lookup/commit/07552c871a2979f32183d867dca202bc06849393)).
