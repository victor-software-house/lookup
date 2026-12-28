---
lookup: patch!
---

Add host-scoped GitHub authentication (`GitHubAuth`), `gh` CLI discovery, GitHub App OAuth Device Flow (`lookup auth login github` / `logout github`) backed by `unixd-secrets`, `[github]` configuration, and `X-RateLimit-*` header tracking wired into `site:github` and `lookup auth status`.
