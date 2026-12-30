# Design: lookup, a fast web SDK, CLI, and MCP server that tries free sources first

- **Status:** Active architecture, updated 2026-12-04.
- **Scope:** every crate in this workspace
- **Platforms:** macOS on Apple Silicon (signed `.pkg` / helper bundle and CLI) and Linux (static musl and native binaries)

## What this decides

`lookup` is layered around a pure Rust SDK crate so the CLI, the embedded MCP server, the background daemon, and future language bindings (`napi-rs`, `PyO3`, `UniFFI`, or C ABI) share one core engine with zero duplicated logic:

```text
api-auth ──► exa-api        ┐
             perplexity-api ├─► core (lookup-core: fetch, search, answer, decide, map, crawl,
             firecrawl-api  │    │    tiered cache, host capability cache, OS credentials)
             typesafe-api   ┘    │
                        ┌────────┼────────┬────────────────────┐
                        ▼        ▼        ▼                    ▼
                       mcp      lookup                 future bindings
                   (lookup-mcp) (`lookup` binary +     (napi-rs / PyO3 /
                                 `mcp` + `daemon` +    UniFFI / C ABI)
                                 `auth` + facade)
```

| Path | Package | Owns |
|:--|:--|:--|
| `crates/core` | `lookup-core` | Pure Rust SDK (`LookupClient::builder()`): TOML config, provider walking, fast-fallback fetch, site handlers, search, answer, typed decisions (`noul`, `choice`, `score`), bounded map/crawl, disk + memory caching, per-host capability cache, and OS credential resolution (`unixd-secrets`) |
| `crates/mcp` | `lookup-mcp` | Reusable [`rmcp`](https://crates.io/crates/rmcp) MCP server over `lookup-core`: `search`, `fetch` (paginated + page resources + optional `decide`), `synthesize`, `answer`, `decide`, `map`, and `crawl` returning both clean Markdown text and `structuredContent` |
| `crates/lookup` | `lookup` | Top-level `lookup` binary (`default = ["cli"]` with `ctl-core` presentation, `fetch`, `search`, `synthesize`, `answer`, `decide`, `map`, `crawl`, `cache`, `auth`, `daemon`, and embedded `lookup mcp` over stdio) and feature-gated Rust facade (`--no-default-features` -> `lookup-core`, `mcp`, `providers`) |
| `crates/api-auth` | `lookup-api-auth` | Shared `SensitiveHeader` and `define_api_auth!` macro used by every generated API crate |
| `crates/exa-api` | `lookup-exa-api` | The [Exa](https://exa.ai/docs) client, generated from Exa's OpenAPI description |
| `crates/perplexity-api` | `lookup-perplexity-api` | The [Perplexity](https://docs.perplexity.ai) Search, Context, Agent, and Decisions API client, generated from Perplexity's OpenAPI description |
| `crates/firecrawl-api` | `lookup-firecrawl-api` | The optional [Firecrawl](https://docs.firecrawl.dev) client, generated from Firecrawl's v2 OpenAPI description |
| `crates/parallel-api` | `lookup-parallel-api` | The optional [Parallel](https://docs.parallel.ai) Search and Extract client, generated from Parallel's OpenAPI description |
| `crates/typesafe-api` | `lookup-typesafe-api` | The [TypeSafe](https://api.typesafe.ai/docs) System One client, generated from TypeSafe's OpenAPI description |
| `crates/codegen` | `codegen` | The program that generates those API clients; it is not shipped |

`lookup` serves six core operations:

| # | Command | Free path | Paid path |
|--:|:--|:--|:--|
| 1 | `lookup fetch URL` | fast-fallback free order below | [Exa contents](https://exa.ai/docs/contents/quickstart), then [Perplexity Context](https://docs.perplexity.ai/docs/context/quickstart.md) ([Firecrawl scrape](https://docs.firecrawl.dev/features/scrape) and [Parallel extract](https://docs.parallel.ai/api-reference/extract) optional); optional `--decide` post-fetch evaluation |
| 2 | `lookup search QUERY` | [DuckDuckGo](https://html.duckduckgo.com/html/), last resort | [Exa search](https://exa.ai/docs/search/quickstart) (`lite` default, `--type auto\|deep`, typed `--decision`), then [Perplexity Search](https://docs.perplexity.ai/docs/search/fast-search.md) (`fast` default) ([Parallel search](https://docs.parallel.ai/api-reference/search) optional); optional `--decide` post-search evaluation |
| 3 | `lookup answer QUESTION` | none | [Perplexity Agent](https://docs.perplexity.ai/docs/agent-api/quickstart.md), then [Exa answer](https://exa.ai/docs/reference/answer.md); optional [Parallel responses](https://docs.parallel.ai/api-reference/responses) |
| 4 | `lookup decide` | none | Short context (`<= 96 KiB`): [TypeSafe System One](https://api.typesafe.ai/docs) (`jev-latest`), then [Perplexity Decisions](https://docs.perplexity.ai/api-reference/decisions-post) (`pplx-decider-flash-latest`); long context (`> 96 KiB`): Perplexity (`pplx-decider-latest`), then TypeSafe long-context opt-in |
| 5 | `lookup map URL` | `llms.txt`, `sitemap.xml` (including indexes), and optional 1-hop links | [Firecrawl map](https://docs.firecrawl.dev/features/map) |
| 6 | `lookup crawl URL` | bounded BFS through the free-first `fetch` pipeline and cache | paid `fetch` fallbacks or Exa `/contents` `subpages` |

Search, answer, and decide have no free source of comparable quality, so they are paid by name.
Exa removed its `/context` endpoint from its [API description](https://exa.ai/docs/exa-spec.yaml), so `lookup` has no context command.

## Provider rules

1. In `lookup fetch` and `lookup map`, a paid step runs only after the free steps fail, or when the caller asks for it with `--provider NAME`.
2. `--no-paid` removes every paid step.
   A request that then has no path fails and names the missing step.
3. Every result records the step that produced it, as `method`, in text and in JSON output.
   The caller can always see whether money was spent.
4. No secret or credential ever appears in a log line, an error, a cache key, or output.

## Configuration (TOML)

Configuration lives in TOML at `$XDG_CONFIG_HOME/lookup/config.toml`, or `~/.config/lookup/config.toml` when unset (on macOS and Linux).
`LOOKUP_CONFIG` or `--config PATH` names another path.
Every setting has a measured compiled default and can be customized opt-in; unknown keys, invalid durations, or unsupported providers fail at load time and name the key.
The daemon watches `config.toml` and reloads valid changes live while keeping the last valid copy on error.

```toml
[fetch]
paid = ["exa", "perplexity"]       # firecrawl and parallel are also supported

[search]
order = ["exa", "perplexity", "duckduckgo"] # parallel is also supported

[answer]
order = ["perplexity", "exa"]
retry_429_max_retries = 2          # max Perplexity HTTP 429 retries before fallback
retry_429_max_wait = "5s"          # total Retry-After wait budget before fallback

[decide]
short_order = ["typesafe", "perplexity"]   # parallel is also supported
long_order = ["perplexity", "typesafe"]
long_context_bytes = 98304         # 96 KiB cutoff between short and long routes
typesafe_model = "jev-latest"
perplexity_short_model = "pplx-decider-flash-latest"
perplexity_long_model = "pplx-decider-latest"
parallel_model = "fast"
allow_typesafe_long_context = true # opt-in for TypeSafe-Danger-Zone-Long-Context
noul_unsettled_low = 0.15
noul_unsettled_high = 0.85
min_confidence = 0.75
exa_dilution_limit = 5             # warn when Exa inline --decision runs with limit > 5

[exa]
search = "lite"                    # instant, fast, lite, auto, deep-lite, deep, or deep-reasoning

[parallel]
search = "fast"                    # turbo, fast, basic, or advanced
# max_age_seconds = 600            # optional fetch_policy freshness ceiling (>= 600)

[perplexity]
effort = "fast"                    # fast, low, medium, or high; or profile = "ID"
search = "fast"                    # fast or web
# max_age_seconds = 3600           # optional /v1/context freshness ceiling (>= 1)

[http]
connect_timeout = "3s"
ttfb_timeout = "5s"
probe_timeout = "1500ms"
timeout = "20s"
max_body_bytes = 52428800          # 50 MiB
max_redirects = 10
retry_429_max_wait = "2s"          # fails fast to paid when Retry-After exceeds this; 10s under --no-paid
host_cache_ttl = "15m"             # 0s disables per-host capability memory
allow_private_hosts = false        # opt-in for loopback/private/link-local targets

[cache.disk]
max_entry_bytes = 8388608          # 8 MiB
hard_entries = 10000
hard_bytes = 268435456             # 256 MiB
target_entries = 8000
target_bytes = 209715200           # 200 MiB
unused_after = "30d"
sweep_every = "24h"
touch_after = "1h"

[cache.memory]
max_bytes = 67108864               # 64 MiB daemon hot cache; 0 disables
max_entries = 1000

[cache.ttl.fetch]
fresh = "24h"
stale = "168h"                     # 7 days

[cache.ttl.search]
fresh = "1h"
stale = "24h"

[cache.ttl.answer]
fresh = "24h"
stale = "168h"

[cache.ttl.decide]
fresh = "24h"
stale = "168h"

[crawl]
max_pages = 10
max_depth = 2
concurrency = 8
child_prefix_only = true
ignore_query_params = true

[daemon]
idle_timeout = "10m"
drain_timeout = "5s"
reclaim_on_idle = true
max_concurrent_rpc = 64

[secrets]
idle = "10m"
max_age = "2h"
# command = ["secret-helper", "get"]  # optional live secret command broker
# command_timeout = "5s"

[mcp]
tools = ["fetch", "search", "code", "pkg", "docs", "synthesize", "extract", "research", "answer", "map", "crawl", "decide"]
default_read_chars = 20000
max_read_chars = 40000
max_session_pages = 64
max_session_bytes = 33554432       # 32 MiB LRU session store
retain_artifacts = true
max_session_artifacts = 64
max_session_artifact_bytes = 16777216 # 16 MiB LRU session artifact store

[code]
order = ["grep-app", "github", "sourcegraph", "gitlab", "firecrawl"]
default_limit = 10
grep_app_mcp_url = "https://mcp.grep.app"
sourcegraph_endpoint = "https://sourcegraph.com"
gitlab_base_url = "https://gitlab.com"

[github]
host = "github.com"
oauth_client_id = "Iv23liOPgB60djspFdpw" # Lookup Search public GitHub App; overridable via LOOKUP_GITHUB_CLIENT_ID or --client-id
oauth_client_id_url = "https://raw.githubusercontent.com/victor-software-house/lookup/main/config/github-app.json"
gh_cli_fallback = true
gh_cli_timeout = "2s"
```

Provider ordering rules:

1. A provider is skipped when its credential is unavailable, when `--no-paid` applies, or when it fails (timeout, network error, HTTP error, or empty result).
   The last failure is the command's error.
2. `method` names the provider that produced the result, and `notes` lists every skipped provider with its reason.
3. `--provider NAME` runs that provider alone with no fallback.
4. Configuration never stores raw API keys.

## Fast-fallback fetch pipeline

Each step returns immediately on a passing result or escalates as fast as possible without repeating doomed work.

| # | Step | Fast-path and fall-through rules |
|--:|:--|:--|
| 0 | Normalize the URL: repair `https:/`, add `https://` when omitted | rejects non-HTTP(S) schemes; a custom `reqwest` DNS resolver filters loopback, private, link-local, and metadata IPs at connect time (defeating DNS rebinding), re-checked on every redirect hop and crawled link unless `http.allow_private_hosts = true` |
| 1 | Site handlers (next section) | runs before generic HTTP when host and path match |
| 2 | One GET with `Accept: text/markdown, text/plain;q=0.9, text/html;q=0.8`, `Accept-Encoding: identity`, and conditional `If-None-Match` / `If-Modified-Since` on revalidation | separate `connect_timeout` (3 s) and `ttfb_timeout` (5 s); `304 Not Modified` extends cache freshness with zero body read; `429` with `Retry-After > retry_429_max_wait` fails fast to paid when allowed |
| 3 | Direct `text/markdown`, `text/plain`, or non-HTML text returns immediately | binary/PDF/Office skips HTML steps and jumps directly to paid steps |
| 4 | Single-parse HTML analysis with [`yolowhtml`](https://crates.io/crates/yolowhtml) (`ProcessWorkspace` arena, zero `unsafe`) + concurrent alternate/`.md` probe race | extracts `<link rel="alternate">` candidates, main-content Markdown, metadata, full-page links, `Coverage`, and `Barrier` (Cloudflare/DataDome/paywall) from one DOM parse while racing same-origin `.md` mirrors under `probe_timeout` (1.5 s); a detected `Barrier` or 403 challenge skips remaining free probes and jumps straight to paid |
| 5 | Embedded SPA JSON fallback (`__NEXT_DATA__`, `__NUXT_DATA__`, JSON-LD) when DOM extraction fails the quality gate | avoids paid rendering when structured content is already embedded in the HTML |
| 6 | Concurrent deepest-first `llms-full.txt` / `llms.txt` / `llms.md` probe (up to 9 candidates, 5 s cap, aborted once deepest passing match completes) | skipped when per-host capability cache already knows the host has none |
| 7 | [Exa `/contents`](https://exa.ai/docs/contents/quickstart) | skipped when no key, `--no-paid`, or failure |
| 8 | [Perplexity Context](https://docs.perplexity.ai/docs/context/quickstart.md) (`POST /v1/context`, or configured `firecrawl`) | skipped when no key, `--no-paid`, or failure |

Why `yolowhtml` replaces `dom_smoothie` + `htmd`: on our 13-page release benchmark (5.7 MB HTML across docs, GitHub, Wikipedia, RFC 9110, SQLite, React, Next.js, and Hacker News), `yolowhtml` scored 35/36 recall in 28.8 ms vs `dom_smoothie` + `htmd` at 33/36 in 105.8 ms (3.7x faster, 7.2x faster on 2 MB SQLite docs, fewer total crates, and single-parse `Barrier` + `Metadata` + `links`).

`Accept-Encoding: identity` is kept on free fetches because compression breaks [Cloudflare's markdown responses](https://developers.cloudflare.com/fundamentals/reference/markdown-for-agents/).

### Quality gate and per-host capability memory

Output passes when it is longer than 100 characters, triggers no `yolowhtml` anti-bot/paywall `Barrier`, and is not low quality:

1. under 1 KiB and containing a JavaScript-required gate phrase;
2. more than 10 lines, over 70% of them shorter than 40 characters.

When no free or paid step passes, the first output longer than 100 characters is returned with a note rather than an error.

Inside the daemon, a bounded short-TTL (`http.host_cache_ttl`, default 15 minutes) per-host capability table records observed host traits (`accepts_markdown`, `no_md_suffix`, `no_llms_txt`, `needs_paid`, cached `llms.txt` URL) so subsequent URLs on the same host skip doomed probes immediately.

## Site handlers

A handler turns one site's page into a call to that site's public API.
It matches on the host and a path pattern, and returns `None` when it does not apply.

| # | Handler | Matches | Source |
|--:|:--|:--|:--|
| 1 | github | `github.com` blob, tree, issue, pull, repo | raw file, or the [GitHub REST API](https://docs.github.com/en/rest); `GITHUB_TOKEN` optional |
| 2 | docs-rs | [`docs.rs`](https://docs.rs) | the crate's rustdoc page through step 4 |
| 3 | crates-io | `crates.io/crates/NAME` | the [crates.io API](https://crates.io/data-access) |
| 4 | npm | `npmjs.com/package/NAME` | the [npm registry API](https://github.com/npm/registry/blob/main/docs/REGISTRY-API.md) |
| 5 | pypi | `pypi.org/project/NAME` | the [PyPI JSON API](https://docs.pypi.org/api/json/) |
| 6 | stackoverflow | Stack Overflow and Stack Exchange questions | the [Stack Exchange API](https://api.stackexchange.com/docs) 2.3 |
| 7 | wikipedia | `LANG.wikipedia.org/wiki/` | the [Wikimedia REST API](https://en.wikipedia.org/api/rest_v1/) summary and page |
| 8 | arxiv | `arxiv.org/abs/` | the [arXiv API](https://info.arxiv.org/help/api/) Atom feed |
| 9 | rfc | [RFC Editor](https://www.rfc-editor.org/) and [IETF Datatracker](https://datatracker.ietf.org/) | the RFC text |

## Search, answer, map, and crawl

### Search

`lookup search QUERY` returns title, URL, snippet, optional publication date, Exa `decisions` answers when `--decision` is passed, optional 0-credit Alexandria `tools` contracts when requested via Firecrawl, and surfaced warnings/notices.
Default order is Exa (`lite` default, `--type auto|deep`), Perplexity (`fast` default, `web` option), then DuckDuckGo HTML fallback, with optional `parallel` and `firecrawl` providers.
Supported flags: `--limit`, `--include-domain`, `--exclude-domain`, `--since`, `--type`, `--additional-query`, `--decision`, `--source`, `--category`, `--lane`, `--domain-tools`, `--gov-jurisdiction`, `--gov-court`, `--paper-author`, `--paper-category`, `--provider`, `--no-paid`, `--no-cache`, `--refresh`.
Firecrawl v2 search (`--provider firecrawl`) routes `--gov-jurisdiction` / `--gov-court` to `POST /search/gov`, `--paper-author` / `--paper-category` to `GET /search/research/papers`, and general queries (including 0-credit `--source alexandria` and `--domain-tools`) to `POST /search`; `LookupClient` also exposes bounded async polling for `/batch/scrape` and `/extract` under `[firecrawl]`.
Firecrawl keyless fallback runs only when `FIRECRAWL_API_KEY` is absent and `[firecrawl].keyless_fallback` is enabled, recording an explicit diagnostic note; configured keys never downgrade to keyless on error.
Exa `--additional-query` (up to 10 non-empty query variations, also available on `lookup synthesize` and MCP `search` / `synthesize`) serializes `additionalQueries` on the wire only when set, auto-routes Exa to `type=deep` when `--type` is omitted, and rejects explicit `--type lite` or `--type auto`.
Any flag the chosen provider cannot honour is an error, not a silent drop.

### Developer package, security, and docs indexes (`lookup pkg`, `lookup docs`)

`lookup pkg QUERY` queries free public package registries (`crates-io`, `npm`, `pkg-go-dev`, `deps-dev` v3) and `OSV.dev` v1 security advisories, sending `lookup/<version> (+<repository>)` by default or honoring `[http].user_agent` overrides, and caching responses under `[cache.ttl.pkg]` (`1h` fresh / `24h` stale).
`lookup fetch` also recognizes `pkg.go.dev/<module>` URLs at Step 1 (`site:pkg-go-dev`).

`lookup docs QUERY` walks `context7` (using `CONTEXT7_API_KEY` over a non-redirecting client when configured, or keyless access when unset), `docs-rs` (pure-Rust `ruzstd` decompression of rustdoc `.json.zst` under a 32 MiB output cap), `deepwiki` (official MCP Streamable HTTP for `owner/repo` slugs), and paid Firecrawl `alexandria` (`/search/developer` or catalogued `POST /scrape` tool execution via `--alexandria-tool devdocs|docs-rs|pkg-go-dev|github-releases`, honoring `[http].user_agent` and skipped under `--no-paid`), caching responses under `[cache.ttl.docs]` (`6h` fresh / `72h` stale).

### Answer

`lookup answer QUESTION` returns answer prose and cited sources (`title`, `url`).
Default order is Perplexity Agent (`POST /v1/agent`, honoring mutually exclusive `effort` or `profile`), then Exa `/answer` (`text: false`), with optional `--provider parallel` (`POST /v1/responses`).

### Typed Decisions (`lookup decide`, `fetch --decide`, `search --decide`, `search --decision`)

`lookup decide` evaluates one or more typed System-1 questions (`noul`, `choice`, `score`) in one batched request over `--text`, `--file`, `--url`, or piped stdin.
`lookup fetch --decide` evaluates against the full fetched page body, and `lookup search --decide` evaluates over the returned search evidence across any search provider.
`lookup search --decision` forwards typed `noul`, `choice`, and `score` questions directly to Exa inline Decisions and appends a dilution warning note whenever `--limit` exceeds `decide.exa_dilution_limit` (default `5`).
When two or more inline `--decision` questions are passed without an explicit `--type`, Exa auto-routes from `lite` to `type=deep` so multi-claim evidence is not truncated by a single `lite` highlight pass, and emits a recall hint when `--limit <= decide.exa_dilution_limit` suggesting higher `--limit` (10..20) and `--additional-query` for survey-style recall (noting the recall-versus-dilution trade-off).

Calibration marks borderline answers `unsettled: true` rather than forcing a coin flip: `noul` probabilities strictly inside `(0.15, 0.85)` become `verdict: "unsettled"`, `choice` and `score` answers with `confidence < 0.75` set `unsettled: true`, and refusals always set `unsettled: true`.
Context routing sends inputs up to `decide.long_context_bytes` (default `96 KiB`) to TypeSafe `jev-latest` first (falling back to Perplexity `pplx-decider-flash-latest`), and inputs over `96 KiB` to Perplexity `pplx-decider-latest` first (falling back to TypeSafe with `TypeSafe-Danger-Zone-Long-Context: true` and an explicit `long_context_danger_zone` warning when allowed).
When a dense input under `96 KiB` still hits TypeSafe's HTTP 400 `max_tokens_exceeded` cap, auto-routing fails over to Perplexity `pplx-decider-latest` or retries TypeSafe with the long-context opt-in header and warning.

### Bounded map and crawl

1. **`lookup map URL`:** Discovers candidate URLs on the seed host (opt-in `--include-subdomains`), reading `llms.txt`, `sitemap.xml` (including nested sitemap indexes), and optional 1-hop HTML links from `yolowhtml`, with Firecrawl `/v2/map` as paid fallback.
   Supports `--search`, `--include-path`, `--exclude-path`, `--ignore-query-params`, and `--limit`.
2. **`lookup crawl URL` (and `lookup fetch --subpages N`):** Strictly bounded breadth-first fetch (`max_pages = 10`, `max_depth = 2`, `concurrency = 8`, `child_prefix_only = true`, `ignore_query_params = true` by default).
   Every page flows through the free-first `fetch` pipeline and tiered cache, with Exa `/contents` `subpages` / `subpageTarget` available as a fast paid path.

## Credentials and OS security

Credentials resolve in strict precedence so both interactive shells and socket-activated background daemons work with zero plaintext keys on disk:

1. **Process environment:** `EXA_API_KEY`, `PERPLEXITY_API_KEY`, `FIRECRAWL_API_KEY`, `TYPESAFE_API_KEY`, `PARALLEL_API_KEY` (and host-scoped GitHub tokens: `LOOKUP_GITHUB_TOKEN`, `GITHUB_TOKEN`, `GH_TOKEN`).
2. **Configured secret command (`secrets.command`):** Spawns an operator-supplied command (such as `op read` or a local secret helper) with bounded timeout and single-flight coalescing so a burst of requests calls the broker once.
3. **Native OS credential store (`lookup auth set|status|delete|login|logout`):**
   - **GitHub App Device Flow (`lookup auth login github` / `logout github`):** Implements RFC 8628 Device Flow against the configured GitHub host, persisting short-lived access and rotating refresh tokens as JSON inside `SecretBroker` (`unixd-secrets`) with single-flight refresh before expiry. When no env/keystore token exists, `GitHubAuth` also reads host-scoped `gh` `hosts.yml` and optional bounded `gh auth token --hostname <host>`, enforcing `RedirectPolicy::none()`, strict API origin matching, and `X-RateLimit-*` tracking.
   - **macOS:** Uses the shared [`unixd-secrets`](https://crates.io/crates/unixd-secrets) Data Protection Keychain backend (`kSecUseDataProtectionKeychain`, `kSecAttrSynchronizable` iCloud Keychain sync, `kSecAttrAccessibleAfterFirstUnlock`, Developer ID signature verification) on signed Tier 2 `.app`/`.pkg` builds carrying the `keychain-access-groups` entitlement, with zero Legacy Login Keychain or ad-hoc signing fallbacks. Tier 1 signed tarballs (no provisioning profile) and unsigned builds expose no native macOS store: `lookup auth` returns an explicit error, leaving process environment and `secrets.command` as the credential sources.
   - **Linux:** Checks `$CREDENTIALS_DIRECTORY` (`systemd` `LoadCredential` / `LoadCredentialEncrypted`), then pure-Rust D-Bus Secret Service ([`oo7`](https://crates.io/crates/oo7), zero `libdbus`/`openssl-sys` C link dependencies so static musl builds stay clean), then Linux kernel `keyutils` (`unixd-secrets`) on headless hosts without D-Bus.

Inside the daemon, resolved keys stay solely in [`unixd-secrets`](https://crates.io/crates/unixd-secrets) (`SecretStore<String>`), which enforces `RLIMIT_CORE = 0`, Linux `PR_SET_DUMPABLE = 0`, `SecretBox` zeroization on expiry/drop, monotonic `Epoch` fencing, and zero-wakeup sweeping.
The macOS Data Protection Keychain and Linux `CREDENTIALS_DIRECTORY`/`keyutils` implementations live in `unixd-secrets` (`UXD-013`) so `lookup`, `unixd-mcp`, and other Rust tools share one audited backend, while `lookup-core` layers `oo7` Secret Service on Linux behind the same keystore seam.

## Cache and daemon

`lookup` uses a two-tier cache shared through a per-user socket-activated [`unixd`](https://crates.io/crates/unixd) daemon:

1. **In-memory hot tier (daemon only):** Bounded byte-weighted [`quick_cache`](https://crates.io/crates/quick_cache) (`cache.memory.max_bytes = 64 MiB`, `max_entries = 1,000`, `0` disables) for sub-millisecond warm hits without disk I/O or deserialization.
2. **Bounded on-disk tier (`unixd-cache`):** Shared across CLI and daemon (`cache.disk`, defaulting to 256 MiB / 10,000 entries / 8 MiB per entry / 30-day unused sweep) with cross-process key locks, atomic writes, `ETag`/`Last-Modified` validators for `304` revalidation, and stale-if-error fallback on timeout, network failure, 429, and 5xx.
3. **Request coalescing:** Concurrent calls for the same cache key share one upstream fetch through `unixd::tokio::AsyncSingleFlight`.

Cache keys include the command, normalized URL or query, provider selection or order, and content-affecting options — never API keys or output formats.

## Embedded MCP server (`lookup mcp`)

`lookup-mcp` builds on the official [`rmcp`](https://crates.io/crates/rmcp) crate (MCP `2026-07-28`, stdio transport, `schemars` input and output schemas) and embeds into the `lookup` binary as `lookup mcp`.
It shares `lookup-core`, `config.toml`, the daemon/cache tiers, and `unixd-secrets`, never writes non-protocol bytes to stdout, and serves:

- `Implementation` metadata (`title`, `description`, `websiteUrl`), tool `title`, semantic `ToolAnnotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`), and typed root-object `outputSchema` on every tool,
- `fetch` (stores full page in a bounded LRU session store capped by `[mcp].max_session_pages` and `max_session_bytes`, returning a bounded slice with `offset`/`length` or `offset`/`until` pagination, optional `decide` specs evaluated against the full page, and a canonical `lookup://pages/{id}` resource URI while still accepting legacy `lookup-page://{id}` on read),
- `decide` (evaluates typed `noul`/`choice`/`score` questions over inline `state` or a retained `lookup://pages/{id}` resource in one batched call),
- `search`, `code`, `pkg`, `docs`, `synthesize`, `answer`, `map`, and `crawl` (filterable via `[mcp].tools`), with `notifications/progress` on batch `fetch` and `crawl` when the caller supplies `_meta.progressToken`,
- bounded, secret-free session artifact snapshots at `lookup://artifacts/{id}` (capped by `[mcp].retain_artifacts`, `max_session_artifacts`, and `max_session_artifact_bytes`, or disabled per run via `lookup mcp --no-artifacts`) plus `list_resource_templates` and resource `Annotations` (`audience`, `priority`, `lastModified`),
- both clean human/model text and typed `structuredContent`, with explicit provider `method`, `notes`, degradation warnings, and honest per-call `telemetry` (`cache_status`, `duration_ms`, and real upstream `cost_usd` / `avoided_cost_usd` when providers report spend, never fabricated estimates).

## Generated API clients

- `lookup-api-auth` provides the shared `SensitiveHeader`, `define_api_auth!`, and `progeny` runtime support for all API crates.
- `lookup-exa-api` covers `/search`, `/contents`, and `/answer`.
- `lookup-perplexity-api` covers `/search`, `/v1/context`, `/v1/agent`, and `/v1/decisions`.
- `lookup-firecrawl-api` covers `/scrape`, `/map`, and `/search/developer`.
- `lookup-typesafe-api` covers `/v1/models` and `/v1/systemone`.
- `lookup-parallel-api` covers `/v1/search` and `/v1/extract`.
- Each client is generated directly from its vendored OpenAPI 3.0/3.1 JSON or YAML spec by the excluded `codegen/` workspace using [`progeny`](https://crates.io/crates/progeny) `0.3.0` and `askama` `.rs.j2` templates over `reqwest 0.13` with `jiff` timestamps/dates and `redirect::Policy::none()`, verified by `mise run generate:check` on every PR.
- Each generated client attaches its own sensitive credential header through `progeny`'s credential store and removes `Client::new` / `Default` so callers must pass a redirect-free `reqwest::Client`.
  `reqwest` preserves custom headers such as Exa's `x-api-key` on cross-origin redirects, so authenticated clients never follow redirects; free fetch, probe, and crawl steps use a separate redirect-following client carrying zero credentials.

## Output

`lookup` (`crates/lookup`) runs through [ctl-core](https://github.com/victor-software-house/ctl-core)'s `App`:

- `--format text` (default): short header (`url`, `final_url`, `content_type`, `method`, `notes`) plus body.
- `--format json`: single JSON object with zero ANSI escapes even under `CLICOLOR_FORCE=1`.
- `--format markdown`: verbatim Markdown body alone for piping.

## Release and signing

CI runs on GitHub-hosted runners (`verify / Verify`, `template / Template`, `secrets`).
A weekly scheduled workflow (`.github/workflows/openapi-freshness.yml`) runs `mise run generate:check-upstream` against all five pinned provider OpenAPI descriptions with exponential backoff on transient HTTP `408`/`429`/`5xx` outages.
Breaking upstream removals or unresolved `$ref` targets open or update a single GitHub issue and fail the workflow without modifying `main`, while validated additive updates regenerate clients, verify `mise run generate:check`, and open or update an automated pull request.
Releases use `verctl` declarative macOS signing and packaging in two tiers:

- Tier 1: Developer ID signed, notarized macOS Apple Silicon `.tar.gz` (`macos_signing: app` with embedded `Info.plist`) plus signed `packslip` manifest;
- Tier 2: Developer ID signed, notarized, stapled macOS Apple Silicon `.pkg` and `.app.zip` (`macos_signing: installer` with embedded provisioning profile for `keychain-access-groups` and `SMAppService` LaunchAgent);
- Static Linux (`x86_64` and `aarch64`) binaries and checksums.

## Non-goals

No headless browser bundled in the binary, no local OCR or Office/PDF conversion (paid steps handle binary documents and JS-only SPAs), no remote shared cache, and no provider without a generated typed client.
Exa `/findSimilar` is [deprecated upstream](https://exa.ai/docs/exa-spec.yaml) and is not used.

## Sequencing

Each slice is one pull request tracked in [`tasks.yaml`](../../tasks.yaml):

| Row | Slice | Status / Depends on |
|:--|:--|:--|
| LKP-001, LKP-002, LKP-008, LKP-009, LKP-004, LKP-005, LKP-006 | Generated clients (`exa-api`, `perplexity-api`, `firecrawl-api`), free + paid `fetch`, `search`, `answer`, `unixd-cache`, `unixd` daemon | completed |
| LKP-010 | TOML configuration (`config.toml`) and full resource customization | active |
| LKP-011 | Layered `lookup-core` SDK crate and embedded `lookup mcp` (`rmcp`) | LKP-010 |
| LKP-012 | Fast-fallback fetch (`yolowhtml`, split timeouts, raced probes, `304`, daemon `quick_cache`, host capability cache, `llms-full.txt`, SPA JSON) | LKP-011 |
| LKP-013 | Native OS credentials, `secrets.command`, `unixd-secrets`, and `lookup auth` | LKP-011 |
| LKP-003 | First nine site API handlers | LKP-002 |
| LKP-014 | Bounded `lookup map` and `lookup crawl` / `--subpages` | LKP-012 |
| LKP-007 | Signed macOS `.pkg` and Linux release binaries | LKP-002 |

## Verification

| # | Step | Proof |
|--:|:--|:--|
| 1 | Generated clients | `generate:check` passes; recorded responses for every endpoint deserialize |
| 2 | Fetch and fast fallback | local test server proves every free step, split-timeout failover, barrier short-circuit, `304` revalidation, host cache, and paid fallback |
| 3 | SDK and MCP | `lookup-core` builds without CLI/MCP deps; `lookup mcp` serves typed tools and page resources over stdio in integration tests |
| 4 | Credentials | unit and integration tests prove precedence, `secrets.command` coalescing, `unixd-secrets` expiry/zeroization, and zero secret leakage |
| 5 | Map and crawl | recorded `llms.txt`, sitemap index, HTML links, and Firecrawl `/v2/map` fixtures verify bounds and deduplication |
| 6 | Release | signed macOS `.pkg` and Linux archives run `lookup --version` cleanly |
