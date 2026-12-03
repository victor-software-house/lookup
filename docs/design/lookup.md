# Design: lookup, a web CLI that tries free sources first

- **Status:** Proposed, 2026-09-24.
  Providers selected 2026-10-02; refreshed for Exa `lite`/`decisions`, Perplexity Context/`fast` Search, `jiff`, and `unixd` 2026-12-03.
- **Scope:** every crate in this workspace
- **Platforms:** macOS on Apple Silicon and Linux

## What this decides

| Crate | Owns |
|:--|:--|
| `lookup-cli` | The `lookup` command: fetch order, site handlers, search, provider choice, cache and daemon use, output |
| `exa-api` | The [Exa](https://exa.ai/docs) client, generated from Exa's OpenAPI description |
| `firecrawl-api` | The optional [Firecrawl](https://docs.firecrawl.dev) client, generated from Firecrawl's v2 OpenAPI description |
| `perplexity-api` | The [Perplexity](https://docs.perplexity.ai) Search, Context, and Agent API client, generated from Perplexity's OpenAPI description |
| `codegen` | The program that generates those clients; it is not shipped |

`lookup` answers three kinds of request:

| # | Command | Free path | Paid path |
|--:|:--|:--|:--|
| 1 | `lookup fetch URL` | the fetch order below | [Exa contents](https://exa.ai/docs/contents/quickstart), then [Perplexity Context](https://docs.perplexity.ai/docs/context/quickstart.md) ([Firecrawl scrape](https://docs.firecrawl.dev/features/scrape) optional) |
| 2 | `lookup search QUERY` | [DuckDuckGo](https://html.duckduckgo.com/html/), only as the last resort | [Exa search](https://exa.ai/docs/search/quickstart) (`lite` default), then [Perplexity Search](https://docs.perplexity.ai/docs/search/fast-search.md) (`fast` default) |
| 3 | `lookup answer QUESTION` | none | [Perplexity Agent](https://docs.perplexity.ai/docs/agent-api/quickstart.md), then [Exa answer](https://exa.ai/docs/reference/answer.md) |

Search and answer have no free source of comparable quality, so they are paid by name.
Exa removed its `/context` endpoint from its [API description](https://exa.ai/docs/exa-spec.yaml), so `lookup` has no context command.

## Provider rules

1. In `lookup fetch`, a paid step runs only after the free steps fail, or when the operator asks for it with `--provider NAME`.
2. `--no-paid` removes every paid step.
   A request that then has no path fails and names the missing step.
3. A paid provider is available only when its key is set: `EXA_API_KEY`, `FIRECRAWL_API_KEY`, or `PERPLEXITY_API_KEY`.
   There is no credential store in `lookup`; the operator's environment supplies the key.
4. Every result records the step that produced it, as `method`, in text and in JSON output.
   The operator can always see whether money was spent.
5. No key appears in a log line, an error, a cache key, or output.

## Provider order

Each command tries its providers in order, and the next one runs when the previous one cannot serve the request.
The compiled defaults come from side-by-side provider benchmarks across documentation, code, registries, news, papers, and rendered pages:

| Command | Default order |
|:--|:--|
| `lookup fetch`, paid steps | `exa`, `perplexity` (`firecrawl` optional) |
| `lookup search` | `exa`, `perplexity`, `duckduckgo` |
| `lookup answer` | `perplexity`, `exa` |

1. A provider is skipped when its key is missing, when `--no-paid` applies, or when it fails: a timeout, a network error, any HTTP error, or an empty result.
   The last failure is the command's error.

2. `method` names the provider that produced the result.
   `notes` lists every provider skipped before it, with the reason.

3. `--provider NAME` runs that provider alone, with no fallback.
   The name must be one the command supports.

4. A configuration file can reorder or shorten each list and set a provider's mode.
   It lives at `$XDG_CONFIG_HOME/lookup/config.yaml`, or `~/.config/lookup/config.yaml` when that variable is unset, on macOS as well.
   `LOOKUP_CONFIG` names another path.
   With no file, the defaults apply.

   ```yaml
   answer:
     order: [perplexity, exa]
   search:
     order: [exa, perplexity, duckduckgo]
   fetch:
     paid: [exa, perplexity]  # `firecrawl` is also supported
   perplexity:
     effort: fast   # fast, low, medium, or high (`preset:` alias accepted); or `profile: ID` instead
     search: fast   # fast or web
   exa:
     search: lite   # lite, auto, or deep
   ```

5. The file is read with [`serde-saphyr`](https://crates.io/crates/serde-saphyr) into typed structs that reject unknown keys.
   An unknown provider, or one listed under a command it cannot serve, is an error that names the key.
   The file never stores a key.

6. The file orders only providers that `lookup` already has a client for.
   A new provider arrives as code: its client, its name, and its tests.

## The fetch order

This order is adapted from [oh-my-pi](https://github.com/can1357/oh-my-pi)'s [URL reader](https://github.com/can1357/oh-my-pi/blob/f25ab54c5918481f358779dd701acfdaef98f4a0/packages/coding-agent/src/tools/fetch.ts), read at commit `f25ab54`, and changed where noted.
Each step either returns a result or falls through to the next.

| # | Step | Falls through when |
|--:|:--|:--|
| 0 | Normalize the URL: repair `https:/`, add `https://` when no scheme is given | never |
| 1 | Site handlers (next section) | no handler matches, or the matching handler fails |
| 2 | One GET with `Accept: text/markdown, text/plain;q=0.9, text/html;q=0.8` and `Accept-Encoding: identity` | the request fails |
| 3 | A markdown or plain-text response is the result | the response is HTML |
| 4 | A `<link rel="alternate">` in the head whose type contains `markdown`, or whose href ends in `.md` | absent, or its body fails the quality gate |
| 5 | The `.md` probe: `/a/` → `/a/index.html.md`, `/a.html` → `/a.html.md` | its body fails the quality gate |
| 6 | Main content with [`dom_smoothie`](https://crates.io/crates/dom_smoothie), then markdown with [`htmd`](https://crates.io/crates/htmd) | output fails the quality gate |
| 7 | The [`llms.txt`](https://llmstxt.org) probe (below) | nothing found |
| 8 | [Exa `/contents`](https://exa.ai/docs/contents/quickstart) for the URL | no key, `--no-paid`, or failure |
| 9 | [Perplexity Context](https://docs.perplexity.ai/docs/context/quickstart.md) (`POST /v1/context`) for the URL (or configured `firecrawl`) | no key, `--no-paid`, or failure |

Step 2 fetches markdown in one request instead of fetching HTML first and markdown second.
`Accept-Encoding: identity` is kept because compression breaks [Cloudflare's markdown responses](https://developers.cloudflare.com/fundamentals/reference/markdown-for-agents/).
`dom_smoothie` handles main-content extraction in process without spawning external programs.

### The quality gate

Output passes when it is longer than 100 characters and is not low quality.
Low quality means either of:

1. under 1 KiB and containing a phrase that asks for JavaScript;
2. more than 10 lines, over 70% of them shorter than 40 characters.

When no step passes, the first output longer than 100 characters is returned with a note, rather than an error.

### The llms.txt probe

For `/`: `/.well-known/llms.txt`, `/llms.txt`, `/llms.md`.
For a deeper path: `llms.txt` and `llms.md` in at most three parent directories, deepest first, then the root set, skipping a directory already in the list.
That is at most nine requests.
They run concurrently, each with a timeout of 5 s or the time left before the `--timeout` deadline, whichever is shorter.
The list order decides the result: a passing file wins only after every deeper probe has failed or timed out, even when it answered first.
The probes still in flight are then cancelled.

### Limits

| Limit | Value |
|:--|:--|
| Request timeout | 20 s default, `--timeout` from 1 to 45 s |
| Body read | 50 MiB, then cut and marked `truncated` |
| Redirects | followed; the final URL is reported |
| 429 | one retry, honouring `Retry-After` up to 10 s |

### Documents and binary bodies

A PDF, an Office file, or an image is not converted locally.
Steps 8 and 9 can convert them.
With `--no-paid` or no key, `lookup` fails and names the content type.
Local conversion is a later decision, taken only if the paid path proves too costly.

## Site handlers

A handler turns one site's page into a call to that site's public API.
It matches on the host and a path pattern, and returns `None` when it does not apply.
Handlers run in a fixed order; the first result wins.

The first set covers the sites a coding agent reads most:

| # | Handler | Matches | Source |
|--:|:--|:--|:--|
| 1 | github | `github.com` blob, tree, issue, pull, repo | raw file, or the [GitHub REST API](https://docs.github.com/en/rest); `GITHUB_TOKEN` optional |
| 2 | docs-rs | [`docs.rs`](https://docs.rs) | the crate's rustdoc page through step 6 |
| 3 | crates-io | `crates.io/crates/NAME` | the [crates.io API](https://crates.io/data-access) |
| 4 | npm | `npmjs.com/package/NAME` | the [npm registry API](https://github.com/npm/registry/blob/main/docs/REGISTRY-API.md) |
| 5 | pypi | `pypi.org/project/NAME` | the [PyPI JSON API](https://docs.pypi.org/api/json/) |
| 6 | stackoverflow | Stack Overflow and Stack Exchange questions | the [Stack Exchange API](https://api.stackexchange.com/docs) 2.3 |
| 7 | wikipedia | `LANG.wikipedia.org/wiki/` | the [Wikimedia REST API](https://en.wikipedia.org/api/rest_v1/) summary and page |
| 8 | arxiv | `arxiv.org/abs/` | the [arXiv API](https://info.arxiv.org/help/api/) Atom feed |
| 9 | rfc | [RFC Editor](https://www.rfc-editor.org/) and [IETF Datatracker](https://datatracker.ietf.org/) | the RFC text |

More handlers are added one per change, each with a recorded fixture.

## Search

`lookup search` returns a list of results: title, URL, snippet, and the published date when the provider gives one, plus any warnings, notices, or decision outputs Exa returns.

1. [Exa search](https://exa.ai/docs/search/quickstart) runs first when `EXA_API_KEY` is set.
   Default mode is `lite`, with `--type auto` / `--type deep` and structured `decisions` criteria supported by the generated client.
2. [Perplexity Search](https://docs.perplexity.ai/docs/search/fast-search.md) runs next when `PERPLEXITY_API_KEY` is set.
   Default search type is `fast`, with `web` selectable through configuration or flags.
3. [DuckDuckGo's HTML page](https://html.duckduckgo.com/html/) is scraped only when no paid provider answers, or with `--provider duckduckgo`.
   The page has no API contract and can refuse automated requests, so a failure there names the provider and suggests setting a key.

Search flags map to both providers where both support them: `--limit`, `--include-domain`, `--exclude-domain`, `--since`.
A flag that the chosen provider cannot honour is an error, not a silent drop.

## Answer

`lookup answer QUESTION` returns the answer text and its sources, each a title and a URL.

1. [Perplexity's Agent API](https://docs.perplexity.ai/docs/agent-api/quickstart.md) runs first, with `POST /v1/agent` and the preset from the configuration, `fast` by default.
   Sources come from the response's `search_results` items.
2. [Exa `/answer`](https://exa.ai/docs/reference/answer.md) runs next, with `text: false`.
   Sources come from its `citations`.

Perplexity [presets](https://docs.perplexity.ai/docs/agent-api/presets.md) are not versioned: Perplexity changes the model and tools behind a name when its own evaluations improve.
An operator who needs a fixed configuration saves one as a Perplexity [profile](https://docs.perplexity.ai/docs/agent-api/profiles.md) and sets `perplexity.profile` instead of `preset`; the two are exclusive.

## The generated clients

`exa-api` covers `/search`, `/contents`, and `/answer`.
`perplexity-api` covers `/search`, `/v1/context`, and `/v1/agent`.
`firecrawl-api` covers `/scrape` as an optional configured fetch provider.
Other endpoints stay out until a command needs them.

1. Each description is vendored in its crate under `openapi/`, with the upstream URL and retrieval date in a comment at its head.
2. [`progenitor`](https://github.com/oxidecomputer/progenitor) `0.17.0` generates each client over the caller's [`reqwest`](https://crates.io/crates/reqwest) `0.13` client, mapping OpenAPI `date-time` and `date` strings to [`jiff`](https://crates.io/crates/jiff) types (`Timestamp` and `civil::Date`).
   It accepts only OpenAPI 3.0.
   The `crates/codegen` program calls `progenitor-impl`, because its CLI cannot set the API key as the client's inner value, install the pre-request hook, or register the `jiff` conversions.
   It also removes the generated `Client::new`, which builds its own `reqwest::Client` that follows redirects; callers pass theirs to `Client::new_with_client`.
3. Firecrawl's [v2 description](https://github.com/firecrawl/firecrawl-docs/blob/main/api-reference/v2-openapi.json) is OpenAPI 3.0 and goes to `progenitor` as it is.
4. Exa's [description](https://exa.ai/docs/exa-spec.yaml) and Perplexity's [description](https://docs.perplexity.ai/openapi.json) are OpenAPI 3.1.
   A committed [`jq`](https://jqlang.org) filter per description converts it to 3.0.
   It keeps the operations the crate covers and the components they reach, and rewrites each 3.1-only keyword that description uses; its header lists the rules.
   The converted file is committed next to the original.
5. The generated code is committed.
   A `generate` task writes it; a `generate:check` task in `verify:lint` and `verify` fails when it and the description disagree.
   The generated module expects only the lints `progenitor` triggers, so any lint that stops firing fails the build.
6. `lookup` builds one `reqwest::Client` with `redirect::Policy::none()` and passes it to every generated client.
   Each client adds its own key in a pre-request hook, so no request carries another provider's key.
   `reqwest` drops only `Authorization`, `Cookie`, `Proxy-Authorization`, and `WWW-Authenticate` on a cross-origin redirect, so a followed redirect would carry Exa's `x-api-key` to the new host.
   The fetch steps use a second client that follows redirects and carries no key.
7. `progenitor` is MPL-2.0.
   `deny.toml` admits that license for `progenitor-client` and `progenitor-impl` by name; `lookup` ships their files unmodified.

The official [`firecrawl`](https://crates.io/crates/firecrawl) crate is not used.
It pins an older `reqwest` with native TLS and builds its own client, so `lookup` would carry two HTTP stacks and could not set timeouts or TLS in one place.

## Cache and daemon

`lookup` caches on disk through [`unixd-cache`](https://crates.io/crates/unixd-cache) and optionally coalesces concurrent calls through a socket-activated per-user daemon built on [`unixd`](https://crates.io/crates/unixd).
Direct CLI invocations work without a daemon; when the daemon socket is active, concurrent requests for the same key share one upstream fetch.
There is no remote tier.

| Kind | Fresh | Served stale on error |
|:--|:--|:--|
| fetch | 1 day | 7 days |
| search | 1 hour | 1 day |
| answer | 1 day | 7 days |

1. The key is the command, the normalized URL or query, the provider, and every option that changes the content.
   It never includes a key or an output format.
2. The cache is capped at 256 MiB and 10,000 entries; one entry over 8 MiB is returned but not stored.
3. `--no-cache` skips reading and writing.
   `--refresh` skips reading and writes the new result.
4. `lookup cache path`, `lookup cache prune`, and `lookup cache clear` manage it.

Stale entries are served only for the errors `unixd-cache` lists: a timeout, a network failure, 429, and 5xx.

## Output

`lookup` runs through [ctl-core](https://github.com/victor-software-house/ctl-core)'s `App`.
`--format text` prints the body with a short header (URL, final URL, content type, method, notes).
`--format json` prints one object with the same fields.
`--format markdown` prints the body alone, for piping into another tool.

## Release

CI runs on GitHub-hosted `ubuntu-26.04` runners through `.github/workflows/ci.yml` (`verify / Verify`) and `.github/workflows/template.yml` (`template / Template`).
Release binaries for macOS on Apple Silicon and for Linux attach to GitHub Releases in this repository.

## Non-goals

No browser rendering, no JavaScript execution, no local PDF or Office conversion, no crawl across pages, no credential store, no remote cache, and no provider beyond [DuckDuckGo](https://html.duckduckgo.com/html/), [Exa](https://exa.ai/docs), [Firecrawl](https://docs.firecrawl.dev), and [Perplexity](https://docs.perplexity.ai).
Exa `/findSimilar` is [deprecated upstream](https://exa.ai/docs/exa-spec.yaml) and is not used.

## Sequencing

Each slice is one pull request with its own row in [`tasks.yaml`](../../tasks.yaml).

| Row | Slice | Depends on |
|:--|:--|:--|
| LKP-001 | `exa-api`: vendored description, [`jq`](https://jqlang.org) conversion, generated `jiff` client for `/search`, `/contents`, and `/answer` | none |
| LKP-009 | The configuration file and the provider-order walk, with `--provider` | none |
| LKP-002 | `lookup fetch`, steps 0 to 7, and the quality gate | none |
| LKP-003 | The first nine site handlers | LKP-002 |
| LKP-004 | `firecrawl-api`, and the paid fetch steps 8 and 9 with `--no-paid` | LKP-001, LKP-002, LKP-009 |
| LKP-005 | `lookup search` (with Exa `lite`, `decisions`, and `warnings`) | LKP-001, LKP-009 |
| LKP-006 | `perplexity-api`, and `lookup answer` | LKP-001, LKP-009 |
| LKP-008 | `unixd-cache` disk cache and optional `unixd` socket-activated daemon | LKP-002 |
| LKP-007 | Release binaries | LKP-002 |

## Verification

| # | Step | Proof |
|--:|:--|:--|
| 1 | Generated clients | `generate:check` passes; a recorded response for each endpoint deserializes |
| 2 | Fetch order | a local test server exercises every step and its fall-through; each result names its `method` |
| 3 | Quality gate | a table test covers both low-quality rules and the fallback note |
| 4 | Site handlers | one recorded fixture per handler; a non-matching URL returns `None` |
| 5 | Paid steps | with no key set, `--no-paid` and a missing key both fail and name the step; no request leaves the machine |
| 5a | Provider order | a stub provider that fails makes the next one run, and `notes` names the skipped one; a configuration that reorders a list changes the order; an unknown key or provider fails at load and names the key |
| 6 | No key leaks | a test sets a known key and asserts it is absent from stderr, stdout, errors, and cache keys |
| 7 | Cache | a second identical request makes no network call; a 503 serves the stale entry; a 404 does not |
| 8 | Release | the published archive runs `lookup --version` on both platforms |
