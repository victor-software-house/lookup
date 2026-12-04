---
lookup-cli: patch!
---

Strip OpenAPI `default` values from optional request-body properties in `crates/codegen` so generated `lookup-exa-api`, `lookup-firecrawl-api`, and `lookup-perplexity-api` request builders emit `Option<T>` with `skip_serializing_if = "Option::is_none"` and omit unset fields on the wire, fixing Exa `type: "lite"` HTTP 400 errors on `stream`, `contents.livecrawlTimeout`, and `contents.subpages`.
